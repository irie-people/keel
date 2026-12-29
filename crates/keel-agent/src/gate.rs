//! The gate: what one tool call passes before it may run. In order: the tool
//! it really means, its input, the user's `PreToolUse` hooks, the rules, and
//! the user.

use crate::hooks::{because, context_note};
use crate::session::AgentSession;
use crate::tools::{add_text, interrupted};
use keel_core::CancellationToken;
use keel_core::event::EventKind;
use keel_core::hooks::{HookEvent, HookOutcome, HookVerdict};
use keel_core::permission::{Approval, Decision, PermissionPolicy, PermissionRequest, PolicyCall};
use keel_core::store::StoreError;
use keel_core::tool::{AccessKind, CALL_TOOL, Tool, ToolError, ToolOutput, validate_input};
use serde_json::{Value, json};
use std::sync::Arc;

/// The result for a call that did not run because a hook ended the turn.
pub(crate) const TURN_ENDED: &str = "not run: a hook ended the turn";

/// One tool call of a reply. The gate makes `name` and `input` those of the
/// call that is meant (a `CallTool` unwrapped, an input a hook changed).
pub(crate) struct Call {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) input: Value,
}

/// A call that may run.
pub(crate) struct Ready {
    pub(crate) tool: Arc<dyn Tool>,
    pub(crate) access: AccessKind,
    pub(crate) description: String,
    /// What the hooks add for the model, to go beside the result.
    pub(crate) notes: Vec<String>,
}

/// What becomes of a call at the gate.
pub(crate) enum Gated {
    /// It may run.
    Ready(Ready),
    /// It is answered without running.
    Answered(ToolOutput),
    /// The same, and a hook ended the turn.
    Halted(ToolOutput),
}

/// What a hook's refusal, or its end to the turn, makes of a call. `None`
/// when the hook did neither.
fn turned_away(hook: &HookOutcome) -> Option<Gated> {
    let refused = hook.blocked || hook.verdict == Some(HookVerdict::Deny);
    if !refused && hook.stop.is_none() {
        return None;
    }
    let mut text = if refused {
        because("A hook refused this call", &hook.reason)
    } else {
        TURN_ENDED.to_string()
    };
    if let Some(context) = &hook.context {
        text.push('\n');
        text.push_str(&context_note(context));
    }
    let output = ToolOutput::error(text);
    Some(if hook.stop.is_some() {
        Gated::Halted(output)
    } else {
        Gated::Answered(output)
    })
}

/// The answer to a call the policy refuses.
fn not_allowed(reason: &str) -> Gated {
    Gated::Answered(ToolOutput::error(format!("not allowed: {reason}")))
}

/// Put the input a hook wrote in place of the call's own, if it fits the tool.
fn replace_input(tool: &dyn Tool, call: &mut Call, input: Value) -> Result<(), Gated> {
    if let Err(why) = validate_input(&tool.spec().input_schema, &input) {
        return Err(Gated::Answered(ToolOutput::error(format!(
            "a hook changed this call's input to one that does not fit the tool: {why}"
        ))));
    }
    call.input = input;
    Ok(())
}

/// An answer with what the hooks added beside it.
fn with_notes(mut answer: Gated, notes: &[String]) -> Gated {
    if let Gated::Answered(output) | Gated::Halted(output) = &mut answer {
        for note in notes {
            add_text(output, note);
        }
    }
    answer
}

impl AgentSession {
    /// Decide whether a call may run.
    pub(crate) async fn gate(
        &mut self,
        call: &mut Call,
        cancel: &CancellationToken,
    ) -> Result<Gated, StoreError> {
        // The mode this call is judged in is the one wanted now.
        self.flush_pending().await?;

        // 1. The tool the call means. From here on nobody sees a wrapper.
        let tool = match self.resolve(call, cancel).await {
            Ok(tool) => tool,
            Err(answer) => return Ok(Gated::Answered(answer)),
        };

        // 2. The input.
        if let Err(why) = validate_input(&tool.spec().input_schema, &call.input) {
            return Ok(Gated::Answered(ToolOutput::error(why)));
        }

        // 3. The hooks see it before the rules do.
        let fields =
            || json!({"tool_name": call.name, "tool_input": call.input, "tool_use_id": call.id});
        let hook = self
            .fire(HookEvent::PreToolUse, Some(&call.name), fields, cancel)
            .await?;
        if cancel.is_cancelled() {
            // A hook that was cut short may not have said its no.
            return Ok(Gated::Answered(interrupted()));
        }
        if let Some(answer) = turned_away(&hook) {
            return Ok(answer);
        }
        let mut notes: Vec<String> = hook
            .context
            .as_deref()
            .map(context_note)
            .into_iter()
            .collect();
        if let Some(input) = hook.updated_input
            && let Err(answer) = replace_input(tool.as_ref(), call, input)
        {
            return Ok(with_notes(answer, &notes));
        }

        // 4. The rules. Their no is final; a hook can only answer their
        // question or raise one.
        let ask = match self.with_policy(tool.as_ref(), call, |p, c| p.evaluate(c)) {
            Decision::Deny { reason } => return Ok(with_notes(not_allowed(&reason), &notes)),
            Decision::Allow => hook.verdict == Some(HookVerdict::Ask),
            Decision::Ask => hook.verdict != Some(HookVerdict::Allow),
        };

        // 5 and 6. The question.
        if ask
            && let Some(answer) = self
                .question(tool.as_ref(), call, &mut notes, cancel)
                .await?
        {
            return Ok(with_notes(answer, &notes));
        }

        Ok(Gated::Ready(Ready {
            access: tool.access(&call.input),
            description: tool.describe(&call.input),
            tool,
            notes,
        }))
    }

    /// Find the tool a call means and make the call that tool's. The error is
    /// the call's answer.
    async fn resolve(
        &self,
        call: &mut Call,
        cancel: &CancellationToken,
    ) -> Result<Arc<dyn Tool>, ToolOutput> {
        let hidden = |name: &str| ToolOutput::error(format!("not allowed: {name} is turned off"));
        if self.is_hidden(&call.name) {
            return Err(hidden(&call.name));
        }
        // A source may ask a server for the tool, so this can take a while.
        let resolved = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(interrupted()),
            r = self.deps.tools.resolve(&call.name, call.input.clone()) => r,
        };
        let (tool, input) = resolved.map_err(|e| match e {
            ToolError::NotFound(_) if call.name != CALL_TOOL => self.unknown_tool(&call.name),
            e => e.into_output(),
        })?;
        call.name = tool.name().to_string();
        call.input = input;
        if self.is_hidden(&call.name) {
            return Err(hidden(&call.name));
        }
        Ok(tool)
    }

    /// Whether the rules close a tool: one left out of the list at the start,
    /// or one from a source, which was never in it.
    fn is_hidden(&self, name: &str) -> bool {
        self.hidden.contains(name) || self.deps.policy.hides(name)
    }

    fn unknown_tool(&self, name: &str) -> ToolOutput {
        let names: Vec<&str> = self.specs.iter().map(|s| s.name.as_str()).collect();
        let known = if names.is_empty() {
            "there are no tools in this session".to_string()
        } else {
            format!("the tools are: {}", names.join(", "))
        };
        ToolOutput::error(format!("unknown tool {name}; {known}"))
    }

    /// Show the policy a call as it is now.
    fn with_policy<T>(
        &self,
        tool: &dyn Tool,
        call: &Call,
        ask: impl FnOnce(&dyn PermissionPolicy, &PolicyCall<'_>) -> T,
    ) -> T {
        let cwd = &self.opts.meta.cwd;
        let judged = PolicyCall {
            tool: &call.name,
            input: &call.input,
            access: tool.access(&call.input),
            paths: &tool.paths(&call.input, cwd),
            cwd,
            mode: self.mode,
            contained: tool.contained(&call.input),
        };
        ask(self.deps.policy.as_ref(), &judged)
    }

    /// Get a yes or a no for a call: from a `PermissionRequest` hook, else
    /// from the user. `None` is a yes.
    async fn question(
        &self,
        tool: &dyn Tool,
        call: &mut Call,
        notes: &mut Vec<String>,
        cancel: &CancellationToken,
    ) -> Result<Option<Gated>, StoreError> {
        let fields = || json!({"tool_name": call.name, "tool_input": call.input});
        let hook = self
            .fire(
                HookEvent::PermissionRequest,
                Some(&call.name),
                fields,
                cancel,
            )
            .await?;
        if cancel.is_cancelled() {
            return Ok(Some(Gated::Answered(interrupted())));
        }
        if let Some(answer) = turned_away(&hook) {
            return Ok(Some(answer));
        }
        notes.extend(hook.context.as_deref().map(context_note));
        if hook.verdict == Some(HookVerdict::Allow) {
            let Some(input) = hook.updated_input else {
                return Ok(None);
            };
            if let Err(answer) = replace_input(tool, call, input) {
                return Ok(Some(answer));
            }
            // The hook's yes is for the new input; a rule's no still wins.
            return Ok(match self.with_policy(tool, call, |p, c| p.evaluate(c)) {
                Decision::Deny { reason } => Some(not_allowed(&reason)),
                Decision::Allow | Decision::Ask => None,
            });
        }

        let kind = "permission_prompt";
        let message = format!("keel needs your permission to use {}", call.name);
        let hook = self
            .fire(
                HookEvent::Notification,
                Some(kind),
                || json!({"message": message, "notification_type": kind}),
                cancel,
            )
            .await?;
        if hook.stop.is_some() {
            return Ok(Some(Gated::Halted(ToolOutput::error(TURN_ENDED))));
        }
        self.ask_user(tool, call, cancel).await
    }

    /// Ask the user. `None` is a yes.
    async fn ask_user(
        &self,
        tool: &dyn Tool,
        call: &Call,
        cancel: &CancellationToken,
    ) -> Result<Option<Gated>, StoreError> {
        let request = PermissionRequest {
            call_id: Some(call.id.clone()),
            always: self.with_policy(tool, call, |p, c| p.suggest(c)),
            ..PermissionRequest::new(
                call.name.clone(),
                tool.describe(&call.input),
                tool.access(&call.input),
                call.input.clone(),
            )
        };
        self.log
            .persist(EventKind::PermissionAsked {
                call_id: call.id.clone(),
                request: request.clone(),
            })
            .await?;
        let approval = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(Some(Gated::Answered(interrupted()))),
            a = self.deps.approver.ask(&request) => a,
        };
        self.log
            .persist(EventKind::PermissionAnswered {
                call_id: call.id.clone(),
                approval: approval.clone(),
            })
            .await?;
        Ok(match approval {
            Approval::AllowOnce | Approval::AllowAlways { rule: None } => None,
            Approval::AllowAlways { rule: Some(rule) } => {
                self.allow_rule(&rule);
                None
            }
            Approval::Deny { feedback } => {
                let text = match feedback.trim() {
                    "" => "The user declined this call.".to_string(),
                    feedback => format!("The user declined this call: {feedback}"),
                };
                Some(Gated::Answered(ToolOutput::error(text)))
            }
        })
    }

    /// Allow what `rule` matches for the rest of the session. A rule the
    /// policy will not take is a warning: the call it came with was allowed
    /// all the same.
    pub(crate) fn allow_rule(&self, rule: &str) {
        if let Err(why) = self.deps.policy.allow_for_session(rule) {
            self.log
                .warn(format!("\"always\" did not take for {rule}: {why}"));
        }
    }
}
