//! Running the tool calls of one assistant message: each passes the gate, the
//! allowed ones run, and every result, in order, goes into one user message.

use crate::gate::{Call, Gated, Ready, TURN_ENDED};
use crate::guard::{self, Print, Repeat};
use crate::hooks::{because, context_note, millis};
use crate::session::AgentSession;
use crate::turn::TurnState;
use keel_core::CancellationToken;
use keel_core::event::{EventKind, TurnEnd};
use keel_core::hooks::{HookOutcome, HookVerdict};
use keel_core::message::{ContentBlock, Message, Role, ToolResultContent};
use keel_core::store::StoreError;
use keel_core::tool::{AccessKind, ProgressSink, ToolContext, ToolError, ToolLimits, ToolOutput};
use std::path::PathBuf;
use std::time::Duration;

/// The result for the last call of a reply the output limit cut.
const CUT_CALL: &str =
    "your reply hit the output limit while writing this call; send it again, smaller";

/// The result for a call the user's interrupt stopped or kept from starting.
const INTERRUPTED: &str = "interrupted by the user";

/// How long an interrupted call may take to stop what it started, such as a
/// shell that ends its process group, before it is dropped.
const GRACE: Duration = Duration::from_secs(5);

/// What the model reads of a tool that gave nothing back.
const NO_OUTPUT: &str = "(no output)";

pub(crate) fn interrupted() -> ToolOutput {
    ToolOutput::error(INTERRUPTED).with_display("interrupted")
}

/// A call that has its answer.
struct Finished {
    /// What the model reads.
    output: ToolOutput,
    /// The call and what the tool itself gave, for the repeat guard. `None`
    /// for a call that waits for something, which may well be made again.
    print: Option<Print>,
    /// A hook ended the turn at this call.
    stop: bool,
}

impl Finished {
    /// A call answered without running.
    fn answered(call: &Call, output: ToolOutput, stop: bool) -> Self {
        Self {
            print: Some(Print::of(&call.name, &call.input, &output)),
            output,
            stop,
        }
    }
}

impl AgentSession {
    /// Gate and run every call of `reply`. Returns the one user message that
    /// answers them all, in order, and why the turn ends here, if it does.
    /// Under `cut_last` the last call (cut by the output limit) is answered
    /// with an error instead of running.
    ///
    /// A call is judged only once the calls before it that change something
    /// have run, so it meets the files, the mode and the hooks as they are by
    /// then. Reads that follow each other run side by side.
    pub(crate) async fn run_calls(
        &mut self,
        reply: &Message,
        cut_last: bool,
        t: &mut TurnState,
        cancel: &CancellationToken,
    ) -> Result<(Message, Option<TurnEnd>), StoreError> {
        let mut calls: Vec<Call> = reply
            .tool_uses()
            .map(|(id, name, input)| Call {
                id: id.to_string(),
                name: name.to_string(),
                input: input.clone(),
            })
            .collect();
        let count = calls.len();
        let mut finished: Vec<Option<Finished>> = (0..count).map(|_| None).collect();
        let mut reads: Vec<(usize, Ready)> = Vec::new();

        for i in 0..count {
            let gated = if cancel.is_cancelled() {
                Gated::Answered(interrupted())
            } else if halted(&finished) {
                Gated::Answered(ToolOutput::error(TURN_ENDED))
            } else if cut_last && i + 1 == count {
                Gated::Answered(ToolOutput::error(CUT_CALL))
            } else {
                self.gate(&mut calls[i], cancel).await?
            };
            let done = match gated {
                Gated::Answered(output) => Finished::answered(&calls[i], output, false),
                Gated::Halted(output) => Finished::answered(&calls[i], output, true),
                Gated::Ready(ready) if ready.access == AccessKind::Read => {
                    // Not every read leaves the files alone: a subagent may
                    // edit them.
                    if ready.tool.changes_files(&calls[i].input) {
                        self.checkpoint(t, cancel).await?;
                    }
                    reads.push((i, ready));
                    continue;
                }
                Gated::Ready(ready) => {
                    let waiting = std::mem::take(&mut reads);
                    self.run_reads(&calls, waiting, &mut finished, cancel)
                        .await?;
                    if halted(&finished) {
                        Finished::answered(&calls[i], ToolOutput::error(TURN_ENDED), false)
                    } else {
                        if ready.tool.changes_files(&calls[i].input) {
                            self.checkpoint(t, cancel).await?;
                        }
                        self.execute(&calls[i], ready, cancel).await?
                    }
                }
            };
            finished[i] = Some(done);
        }
        self.run_reads(&calls, reads, &mut finished, cancel).await?;

        let mut end = halted(&finished).then_some(TurnEnd::Stopped);
        if cancel.is_cancelled() {
            end = Some(TurnEnd::Interrupted);
        }
        let mut content = Vec::with_capacity(count);
        for (call, done) in calls.into_iter().zip(finished.into_iter().flatten()) {
            let mut output = done.output;
            if end.is_none()
                && let Some(print) = done.print
            {
                match t.guard.note(t.model_calls, print) {
                    Repeat::Fine => {}
                    Repeat::Tell => add_text(&mut output, guard::REPEATING),
                    Repeat::Stop => {
                        self.log.warn(guard::STUCK);
                        end = Some(TurnEnd::Stuck);
                    }
                }
            }
            content.push(ContentBlock::ToolResult {
                tool_use_id: call.id,
                content: output.content,
                is_error: output.is_error,
            });
        }
        Ok((Message::new(Role::User, content), end))
    }

    /// Run the reads that wait, side by side, each into its place.
    async fn run_reads(
        &self,
        calls: &[Call],
        reads: Vec<(usize, Ready)>,
        finished: &mut [Option<Finished>],
        cancel: &CancellationToken,
    ) -> Result<(), StoreError> {
        let running = reads.into_iter().map(|(i, ready)| async move {
            let done = self.execute(&calls[i], ready, cancel).await?;
            Ok::<_, StoreError>((i, done))
        });
        for result in futures::future::join_all(running).await {
            let (i, done) = result?;
            finished[i] = Some(done);
        }
        Ok(())
    }

    /// Run one allowed call, with `ToolStarted` before and `ToolFinished`
    /// after, then the hooks. A call the interrupt reaches before it starts
    /// never starts.
    async fn execute(
        &self,
        call: &Call,
        ready: Ready,
        cancel: &CancellationToken,
    ) -> Result<Finished, StoreError> {
        if cancel.is_cancelled() {
            return Ok(Finished::answered(call, interrupted(), false));
        }
        self.log
            .persist(EventKind::ToolStarted {
                call_id: call.id.clone(),
                name: call.name.clone(),
                input: call.input.clone(),
                description: ready.description,
            })
            .await?;
        let ctx = self.tool_context(&call.id, cancel);
        let started = tokio::time::Instant::now();
        let result = {
            // Dropped at the end of this block, and with it what still runs.
            let mut running = ready.tool.call(call.input.clone(), &ctx);
            tokio::select! {
                biased;
                r = &mut running => r,
                _ = cancel.cancelled() => tokio::time::timeout(GRACE, running)
                    .await
                    .unwrap_or(Err(ToolError::Cancelled)),
            }
        };
        let mut output = match result {
            Ok(output) => output,
            Err(ToolError::Cancelled) if cancel.is_cancelled() => interrupted(),
            Err(e) => e.into_output(),
        };
        if output.content.is_empty() {
            add_text(&mut output, NO_OUTPUT);
        }
        let polls = ready.tool.polls(&call.input);
        let print = (!polls).then(|| Print::of(&call.name, &call.input, &output));
        let mut output = self.fit(output, &call.id).await;
        let duration_ms = millis(started.elapsed());
        self.log
            .persist(EventKind::ToolFinished {
                call_id: call.id.clone(),
                name: call.name.clone(),
                is_error: output.is_error,
                duration_ms,
                display: output.display.clone(),
            })
            .await?;

        let mut hook = HookOutcome::default();
        // An interrupted call has no result for a hook to look at.
        if !cancel.is_cancelled() {
            let text = output.text_content();
            hook = self
                .fire_post_tool(call, &text, output.is_error, duration_ms, cancel)
                .await?;
        }
        apply_hooks(&mut output, &ready.notes, &hook);
        Ok(Finished {
            output,
            print,
            stop: hook.stop.is_some(),
        })
    }

    /// What a call runs with.
    fn tool_context(&self, call_id: &str, cancel: &CancellationToken) -> ToolContext {
        let log = self.log.clone();
        let progress_id = call_id.to_string();
        ToolContext {
            session_id: self.log.session_id().clone(),
            call_id: call_id.to_string(),
            cwd: self.opts.meta.cwd.clone(),
            cancel: cancel.child_token(),
            files: self.deps.files.clone(),
            limits: ToolLimits::default(),
            guard: self.deps.guard.clone(),
            inbox: self.deps.inbox.clone(),
            mode: self.mode,
            progress: ProgressSink::new(move |line| {
                log.show(EventKind::ToolProgress {
                    call_id: progress_id.clone(),
                    line: line.to_string(),
                });
            }),
        }
    }

    /// Hold each text of `output` to the default limits, a last guard against
    /// a tool that gave back too much. With a spill directory the full text
    /// is kept in a file there and the model is told where.
    async fn fit(&self, mut output: ToolOutput, call_id: &str) -> ToolOutput {
        let limits = ToolLimits::default();
        let mut part = 0usize;
        for content in &mut output.content {
            let ToolResultContent::Text { text } = content else {
                continue;
            };
            let fitted = limits.fit(text);
            if fitted == *text {
                continue;
            }
            part += 1;
            let note = match self.spill(text, call_id, part).await {
                Some(path) => format!(
                    "\n[the output was shortened; all of it is in {}]",
                    path.display()
                ),
                None => String::new(),
            };
            *text = fitted + &note;
        }
        output
    }

    /// Write `text` to the spill directory; the file's path, when it worked.
    async fn spill(&self, text: &str, call_id: &str, part: usize) -> Option<PathBuf> {
        let dir = self.opts.spill_dir.as_ref()?;
        let safe_id: String = call_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let path = dir.join(format!(
            "{}-{safe_id}-{part}.txt",
            self.log.session_id().as_str()
        ));
        let written = async {
            tokio::fs::create_dir_all(dir).await?;
            tokio::fs::write(&path, text).await
        }
        .await;
        match written {
            Ok(()) => Some(path),
            Err(e) => {
                tracing::warn!("could not keep the full output in {}: {e}", path.display());
                None
            }
        }
    }
}

/// Whether a hook ended the turn at a call that is answered already.
fn halted(finished: &[Option<Finished>]) -> bool {
    finished.iter().flatten().any(|done| done.stop)
}

/// Add a line of keel's or a hook's beside a result.
pub(crate) fn add_text(output: &mut ToolOutput, text: &str) {
    output.content.push(ToolResultContent::text(text));
}

/// Change a result as the hooks asked: `after`, the hooks that saw it, may
/// replace it; what they and the hooks before the call (`notes`) add follows.
fn apply_hooks(output: &mut ToolOutput, notes: &[String], after: &HookOutcome) {
    if let Some(text) = &after.updated_output {
        let text = match text.trim() {
            "" => NO_OUTPUT.to_string(),
            _ => ToolLimits::default().fit(text),
        };
        output.content = vec![ToolResultContent::text(text)];
    }
    for note in notes {
        add_text(output, note);
    }
    if let Some(context) = &after.context {
        add_text(output, &context_note(context));
    }
    if after.blocked || after.verdict == Some(HookVerdict::Deny) {
        let objection = because("[keel] A hook objects to this result", &after.reason);
        add_text(output, &objection);
    }
}
