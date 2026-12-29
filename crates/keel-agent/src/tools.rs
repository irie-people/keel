//! Running the tool calls of one assistant message: gating each call by the
//! policy and the user, running the allowed ones, and collecting
//! every result, in order, into one user message.

use crate::session::AgentSession;
use keel_core::CancellationToken;
use keel_core::event::EventKind;
use keel_core::message::{ContentBlock, Message, Role, ToolResultContent};
use keel_core::permission::{Approval, Decision, PermissionRequest, PolicyCall};
use keel_core::store::StoreError;
use keel_core::tool::{
    AccessKind, ProgressSink, Tool, ToolContext, ToolError, ToolLimits, ToolOutput, validate_input,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The result for the last call of a reply the output limit cut.
const CUT_CALL: &str =
    "your reply hit the output limit while writing this call; send it again, smaller";

/// The result for a call the user's interrupt stopped or kept from starting.
const INTERRUPTED: &str = "interrupted by the user";

/// One tool call of the reply.
struct Call {
    id: String,
    name: String,
    input: Value,
}

/// What becomes of a call once it has been gated.
enum Slot {
    /// Answered without running.
    Done(ToolOutput),
    /// Allowed: run it.
    Run {
        tool: Arc<dyn Tool>,
        access: AccessKind,
        description: String,
    },
}

fn interrupted() -> ToolOutput {
    ToolOutput::error(INTERRUPTED).with_display("interrupted")
}

impl AgentSession {
    /// Gate and run every call of `reply`. Returns the one user message that
    /// answers them all, in order, and whether the user interrupted. Under
    /// `cut_last` the last call (cut by the output limit) is answered with an
    /// error instead of running.
    pub(crate) async fn run_calls(
        &mut self,
        reply: &Message,
        cut_last: bool,
        cancel: &CancellationToken,
    ) -> Result<(Message, bool), StoreError> {
        let calls: Vec<Call> = reply
            .tool_uses()
            .map(|(id, name, input)| Call {
                id: id.to_string(),
                name: name.to_string(),
                input: input.clone(),
            })
            .collect();
        let cwd = self.opts.meta.cwd.clone();

        let mut slots = Vec::with_capacity(calls.len());
        for (i, call) in calls.iter().enumerate() {
            let slot = if cancel.is_cancelled() {
                Slot::Done(interrupted())
            } else if cut_last && i + 1 == calls.len() {
                Slot::Done(ToolOutput::error(CUT_CALL))
            } else {
                self.gate(call, &cwd, cancel).await?
            };
            slots.push(slot);
        }

        let this = &*self;
        let all_read = slots.iter().all(|s| match s {
            Slot::Done(_) => true,
            Slot::Run { access, .. } => *access == AccessKind::Read,
        });
        let outputs: Vec<ToolOutput> = if all_read {
            futures::future::join_all(
                calls
                    .iter()
                    .zip(slots)
                    .map(|(call, slot)| this.settle(call, slot, &cwd, cancel)),
            )
            .await
            .into_iter()
            .collect::<Result<_, _>>()?
        } else {
            let mut out = Vec::with_capacity(calls.len());
            for (call, slot) in calls.iter().zip(slots) {
                out.push(this.settle(call, slot, &cwd, cancel).await?);
            }
            out
        };

        let content = calls
            .iter()
            .zip(outputs)
            .map(|(call, output)| {
                let mut content = output.content;
                if content.is_empty() {
                    content.push(ToolResultContent::text("(no output)"));
                }
                ContentBlock::ToolResult {
                    tool_use_id: call.id.clone(),
                    content,
                    is_error: output.is_error,
                }
            })
            .collect();
        Ok((Message::new(Role::User, content), cancel.is_cancelled()))
    }

    /// Decide whether a call may run: it must name a tool, fit its schema,
    /// and be allowed by the mode or the user.
    async fn gate(
        &mut self,
        call: &Call,
        cwd: &Path,
        cancel: &CancellationToken,
    ) -> Result<Slot, StoreError> {
        let Some(tool) = self.deps.tools.get(&call.name) else {
            let names = self.deps.tools.names();
            let known = if names.is_empty() {
                "there are no tools in this session".to_string()
            } else {
                format!("the tools are: {}", names.join(", "))
            };
            return Ok(Slot::Done(ToolOutput::error(format!(
                "unknown tool {}; {known}",
                call.name
            ))));
        };
        if let Err(why) = validate_input(&tool.spec().input_schema, &call.input) {
            return Ok(Slot::Done(ToolOutput::error(why)));
        }
        let access = tool.access(&call.input);
        let paths = tool.paths(&call.input, cwd);
        let description = tool.describe(&call.input);
        let decision = self.deps.policy.evaluate(&PolicyCall {
            tool: &call.name,
            input: &call.input,
            access,
            paths: &paths,
            cwd,
            mode: self.mode,
            contained: tool.contained(&call.input),
        });
        match decision {
            Decision::Allow => {}
            Decision::Deny { reason } => {
                return Ok(Slot::Done(ToolOutput::error(format!(
                    "not allowed: {reason}"
                ))));
            }
            Decision::Ask if self.allowed_tools.contains(&call.name) => {}
            Decision::Ask => {
                let request = PermissionRequest {
                    tool: call.name.clone(),
                    description: description.clone(),
                    access,
                    input: call.input.clone(),
                    call_id: Some(call.id.clone()),
                    always: None,
                };
                self.log
                    .persist(EventKind::PermissionAsked {
                        call_id: call.id.clone(),
                        request: request.clone(),
                    })
                    .await?;
                let approver = self.deps.approver.clone();
                let approval = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Ok(Slot::Done(interrupted())),
                    a = approver.ask(&request) => a,
                };
                self.log
                    .persist(EventKind::PermissionAnswered {
                        call_id: call.id.clone(),
                        approval: approval.clone(),
                    })
                    .await?;
                match approval {
                    Approval::AllowOnce => {}
                    Approval::AllowAlways { .. } => {
                        self.allowed_tools.insert(call.name.clone());
                    }
                    Approval::Deny { feedback } => {
                        let feedback = feedback.trim();
                        let text = if feedback.is_empty() {
                            "The user declined this call.".to_string()
                        } else {
                            format!("The user declined this call: {feedback}")
                        };
                        return Ok(Slot::Done(ToolOutput::error(text)));
                    }
                }
            }
        }
        Ok(Slot::Run {
            tool,
            access,
            description,
        })
    }

    /// The output of a gated call: its answer, or the result of running it.
    async fn settle(
        &self,
        call: &Call,
        slot: Slot,
        cwd: &Path,
        cancel: &CancellationToken,
    ) -> Result<ToolOutput, StoreError> {
        match slot {
            Slot::Done(output) => Ok(output),
            Slot::Run {
                tool, description, ..
            } => self.execute(call, tool, description, cwd, cancel).await,
        }
    }

    /// Run one allowed call, with `ToolStarted` before and `ToolFinished`
    /// after. A call the interrupt reaches before it starts never starts.
    async fn execute(
        &self,
        call: &Call,
        tool: Arc<dyn Tool>,
        description: String,
        cwd: &Path,
        cancel: &CancellationToken,
    ) -> Result<ToolOutput, StoreError> {
        if cancel.is_cancelled() {
            return Ok(interrupted());
        }
        self.log
            .persist(EventKind::ToolStarted {
                call_id: call.id.clone(),
                name: call.name.clone(),
                input: call.input.clone(),
                description,
            })
            .await?;
        let log = self.log.clone();
        let progress_id = call.id.clone();
        let ctx = ToolContext {
            session_id: self.log.session_id().clone(),
            call_id: call.id.clone(),
            cwd: cwd.to_path_buf(),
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
        };
        let started = tokio::time::Instant::now();
        let result = tokio::select! {
            biased;
            r = tool.call(call.input.clone(), &ctx) => r,
            _ = cancel.cancelled() => Err(ToolError::Cancelled),
        };
        let output = match result {
            Ok(output) => output,
            Err(ToolError::Cancelled) if cancel.is_cancelled() => interrupted(),
            Err(e) => e.into_output(),
        };
        let output = self.fit(output, &call.id).await;
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.log
            .persist(EventKind::ToolFinished {
                call_id: call.id.clone(),
                name: call.name.clone(),
                is_error: output.is_error,
                duration_ms,
                display: output.display.clone(),
            })
            .await?;
        Ok(output)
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
