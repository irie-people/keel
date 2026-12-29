//! Running the user's hooks: what each moment tells them, and what becomes of
//! what they say that is the same for every moment.
//!
//! The fields are Claude Code's, from its public hooks page.

use crate::gate::Call;
use crate::session::{AgentSession, StartContext};
use keel_core::CancellationToken;
use keel_core::event::{EventKind, TurnEnd};
use keel_core::hooks::{HookAgent, HookCall, HookEvent, HookOutcome, HookVerdict};
use keel_core::provider::ProviderError;
use keel_core::store::StoreError;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::task::JoinHandle;

/// How long the next prompt, or the session's end, waits for the hooks of the
/// turn before it. A hook may run for minutes; the user may not have to.
const SETTLE: Duration = Duration::from_secs(5);

/// The hooks of a turn that is over, still running: nobody waits for them, and
/// what they say changes nothing.
pub(crate) struct Afterwards {
    event: HookEvent,
    subject: String,
    hooks: JoinHandle<(HookOutcome, Duration)>,
}

/// Why a turn gave up.
#[derive(Clone, Debug)]
pub(crate) struct Failure {
    /// Claude Code's name for it.
    pub(crate) kind: &'static str,
    /// What the user was shown.
    pub(crate) text: String,
}

/// Claude Code's name for a failure of the model's side.
pub(crate) fn error_type(e: &ProviderError) -> &'static str {
    match e {
        ProviderError::Auth(_) => "authentication_failed",
        ProviderError::RateLimited { .. } => "rate_limit",
        ProviderError::Overloaded(_) | ProviderError::Server { .. } => "server_error",
        ProviderError::ContextTooLong(_) | ProviderError::InvalidRequest(_) => "invalid_request",
        ProviderError::UnknownModel(_) => "model_not_found",
        ProviderError::Network(_)
        | ProviderError::Stream(_)
        | ProviderError::Cancelled
        | ProviderError::Other(_) => "unknown",
    }
}

/// A hook's context, as the model reads it.
pub(crate) fn context_note(context: &str) -> String {
    format!("[keel] A hook adds: {context}")
}

/// Everything a moment's hooks said, on the lines the log keeps.
fn said(outcome: &HookOutcome) -> String {
    let mut lines: Vec<&str> = outcome.messages.iter().map(String::as_str).collect();
    lines.push(&outcome.reason);
    lines.extend(outcome.stop.as_deref());
    // A silent change to a call or its result should be findable in the log.
    if outcome.updated_input.is_some() {
        lines.push("changed the call's input");
    }
    if outcome.updated_output.is_some() {
        lines.push("replaced the result");
    }
    lines.retain(|line| !line.trim().is_empty());
    lines.join("\n")
}

/// What the hooks make of something the user said.
pub(crate) enum PromptCheck {
    /// It may go to the model, with what the hooks add.
    Fine(Option<String>),
    /// It may not, for this reason.
    Refused(String),
    /// A hook ended the turn.
    Stopped,
    /// The user interrupted the hooks, which may not have said their no.
    Interrupted,
}

impl AgentSession {
    pub(crate) fn is_subagent(&self) -> bool {
        self.opts.meta.parent.is_some()
    }

    /// The agent definition a subagent runs as; empty when it has no name.
    fn agent_kind(&self) -> String {
        self.opts.meta.agent.clone().unwrap_or_default()
    }

    /// Run the hooks of one moment, if any are configured. `subject` is what
    /// matchers are compared with; `fields` builds the moment's own fields (a
    /// JSON object) and is called only when a hook wants them. The user is
    /// shown what the hooks said and why they ended a turn, and the log keeps
    /// it; acting on the outcome is the caller's.
    pub(crate) async fn fire(
        &self,
        event: HookEvent,
        subject: Option<&str>,
        fields: impl FnOnce() -> Value,
        cancel: &CancellationToken,
    ) -> Result<HookOutcome, StoreError> {
        if !self.deps.hooks.wants(event) {
            return Ok(HookOutcome::default());
        }
        let call = self.moment(event, subject, fields());
        let started = tokio::time::Instant::now();
        let outcome = self.deps.hooks.run(call, cancel).await;
        self.keep(event, subject, &outcome, started.elapsed())
            .await?;
        Ok(outcome)
    }

    /// What the hooks of `event` are told.
    fn moment(&self, event: HookEvent, subject: Option<&str>, fields: Value) -> HookCall {
        let fields = match fields {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        let id = self.log.session_id().clone();
        HookCall {
            event,
            cwd: self.opts.meta.cwd.clone(),
            mode: self.mode,
            transcript_path: self.deps.store.transcript_path(&id),
            agent: self.is_subagent().then(|| HookAgent {
                id: id.to_string(),
                kind: self.agent_kind(),
            }),
            session_id: id,
            subject: subject.map(str::to_string),
            fields,
        }
    }

    /// Log what the hooks of a moment said, and show the user their lines.
    async fn keep(
        &self,
        event: HookEvent,
        subject: Option<&str>,
        outcome: &HookOutcome,
        took: Duration,
    ) -> Result<(), StoreError> {
        if outcome.is_empty() {
            return Ok(());
        }
        self.log
            .persist(EventKind::HookRan {
                event,
                subject: subject.map(str::to_string),
                verdict: outcome.verdict,
                message: said(outcome),
                duration_ms: millis(took),
            })
            .await?;
        for line in &outcome.messages {
            self.log.warn(line.clone());
        }
        if let Some(reason) = &outcome.stop {
            self.log.warn(ended_by(event, reason));
        }
        Ok(())
    }

    /// The turn is over as `end` says, and `failure` says what went wrong.
    /// Each prompt the hooks were shown ends in a `Stop`, a `StopFailure` or
    /// an `Interrupt`, so that who watches through them never takes a session
    /// for working that waits. A turn a `Stop` hook ended had its `Stop`; a
    /// subagent's end is its parent's to see.
    ///
    /// The hooks run on their own: after an interrupt the user has the prompt
    /// back at once.
    pub(crate) fn fire_over(&mut self, end: &TurnEnd, at_stop: bool, failure: Option<Failure>) {
        let gave_up = |why: &str| Failure {
            kind: "unknown",
            text: why.to_string(),
        };
        let interrupt = |source: &str, reason: &str| {
            let fields = json!({"source": source, "reason": reason});
            (HookEvent::Interrupt, source.to_string(), fields)
        };
        let failure = match end {
            TurnEnd::Completed => return,
            TurnEnd::Stopped if at_stop => return,
            TurnEnd::Stopped | TurnEnd::Interrupted => None,
            TurnEnd::Error => failure.or_else(|| Some(gave_up("the turn failed"))),
            TurnEnd::MaxTurns => Some(gave_up("the turn reached its limit of model calls")),
            TurnEnd::Refusal => Some(gave_up("the model declined")),
            TurnEnd::Stuck => Some(gave_up("the model kept making the same call")),
        };
        let (event, subject, fields) = match failure {
            Some(f) => (
                HookEvent::StopFailure,
                f.kind.to_string(),
                json!({"error": f.kind, "last_assistant_message": f.text}),
            ),
            None if *end == TurnEnd::Stopped => interrupt("system", "other"),
            None => interrupt("user", "stop"),
        };
        if self.is_subagent() || !self.deps.hooks.wants(event) {
            return;
        }
        let call = self.moment(event, Some(&subject), fields);
        let runner = self.deps.hooks.clone();
        self.afterwards = Some(Afterwards {
            event,
            subject,
            hooks: tokio::spawn(async move {
                let started = tokio::time::Instant::now();
                // The turn's own token may be what ended it.
                let outcome = runner.run(call, &CancellationToken::new()).await;
                (outcome, started.elapsed())
            }),
        });
    }

    /// Wait for the hooks of the last turn, so that no hook hears of the next
    /// prompt, or of the session's end, before it heard how that turn went.
    /// One that takes longer than [`SETTLE`] is left to itself.
    pub(crate) async fn settle(&mut self) -> Result<(), StoreError> {
        let Some(after) = self.afterwards.take() else {
            return Ok(());
        };
        let Ok(ended) = tokio::time::timeout(SETTLE, after.hooks).await else {
            let event = after.event;
            self.log
                .warn(format!("went on without a {event} hook that still runs"));
            return Ok(());
        };
        // A runner that panicked said nothing.
        let Ok((outcome, took)) = ended else {
            return Ok(());
        };
        self.keep(after.event, Some(&after.subject), &outcome, took)
            .await
    }

    /// The session began, or was resumed. The hooks' context waits for the
    /// first message of the user's; a hook that ends the turn ends the first.
    pub(crate) async fn fire_start(&mut self, resumed: bool) -> Result<(), StoreError> {
        let (event, subject, fields) = if self.is_subagent() {
            let kind = self.agent_kind();
            let fields = json!({"agent_id": self.session_id(), "agent_type": kind});
            (HookEvent::SubagentStart, kind, fields)
        } else {
            let source = if resumed { "resume" } else { "startup" };
            let fields = json!({"source": source, "model": self.deps.model.id});
            (HookEvent::SessionStart, source.to_string(), fields)
        };
        // Nothing can interrupt a session that is still opening.
        let cancel = CancellationToken::new();
        let outcome = self.fire(event, Some(&subject), || fields, &cancel).await?;
        self.start_context = outcome
            .context
            .map(|text| StartContext { text, sent: None });
        self.stop_first = outcome.stop.map(|reason| ended_by(event, &reason));
        Ok(())
    }

    /// Show the `UserPromptSubmit` hooks something the user said. A subagent's
    /// task was written by a model, so they do not see it.
    pub(crate) async fn check_prompt(
        &self,
        text: &str,
        cancel: &CancellationToken,
    ) -> Result<PromptCheck, StoreError> {
        let event = HookEvent::UserPromptSubmit;
        if self.is_subagent() || !self.deps.hooks.wants(event) {
            return Ok(PromptCheck::Fine(None));
        }
        let hook = self
            .fire(event, None, || json!({"prompt": text}), cancel)
            .await?;
        Ok(if hook.blocked || hook.verdict == Some(HookVerdict::Deny) {
            PromptCheck::Refused(hook.reason)
        } else if hook.stop.is_some() {
            PromptCheck::Stopped
        } else if cancel.is_cancelled() {
            PromptCheck::Interrupted
        } else {
            PromptCheck::Fine(hook.context)
        })
    }

    /// The model answered with `reply` and the turn is about to end. `active`
    /// says a stop hook already sent the model back to work in this turn.
    pub(crate) async fn fire_stop(
        &self,
        reply: &str,
        active: bool,
        cancel: &CancellationToken,
    ) -> Result<HookOutcome, StoreError> {
        if !self.is_subagent() {
            return self
                .fire(
                    HookEvent::Stop,
                    None,
                    || json!({"stop_hook_active": active, "last_assistant_message": reply}),
                    cancel,
                )
                .await;
        }
        let kind = self.agent_kind();
        let id = self.session_id();
        self.fire(
            HookEvent::SubagentStop,
            Some(&kind),
            || {
                json!({
                    "stop_hook_active": active,
                    "last_assistant_message": reply,
                    "agent_id": id,
                    "agent_type": kind,
                    "agent_transcript_path": self.deps.store.transcript_path(id),
                })
            },
            cancel,
        )
        .await
    }

    /// A tool ran, or failed when `error`, and gave `text` back.
    pub(crate) async fn fire_post_tool(
        &self,
        call: &Call,
        text: &str,
        error: bool,
        duration_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<HookOutcome, StoreError> {
        let event = if error {
            HookEvent::PostToolUseFailure
        } else {
            HookEvent::PostToolUse
        };
        let fields = || {
            let mut fields = json!({
                "tool_name": call.name,
                "tool_input": call.input,
                "tool_use_id": call.id,
                "duration_ms": duration_ms,
            });
            if error {
                fields["error"] = json!(text);
                // An interrupted call runs no hooks, so this one failed by itself.
                fields["is_interrupt"] = json!(false);
            } else {
                fields["tool_response"] = json!(text);
            }
            fields
        };
        self.fire(event, Some(&call.name), fields, cancel).await
    }
}

/// The line that tells the user which moment's hook ended a turn, and why.
fn ended_by(event: HookEvent, reason: &str) -> String {
    because(&format!("a {event} hook ended the turn"), reason)
}

/// `what`, with the reason a hook gave, when it gave one.
pub(crate) fn because(what: &str, reason: &str) -> String {
    match reason.trim() {
        "" => what.to_string(),
        reason => format!("{what}: {reason}"),
    }
}

/// A duration as the log and the hooks count it.
pub(crate) fn millis(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}
