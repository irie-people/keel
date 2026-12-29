//! What one command said: its exit code and its output, read as the event
//! it ran at allows.

use crate::run::Ran;
use crate::table::Hook;
use keel_core::hooks::{HookEvent, HookOutcome, HookVerdict};
use keel_core::util::truncate_middle;
use serde::Deserialize;
use serde_json::{Map, Value};

/// The most bytes one command may put into a single piece of text: past this
/// a hook would fill a small model's window.
const TEXT_LIMIT: usize = 10_000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reply {
    #[serde(rename = "continue")]
    go_on: Option<bool>,
    stop_reason: Option<String>,
    system_message: Option<String>,
    decision: Option<Decision>,
    reason: Option<String>,
    hook_specific_output: Option<Map<String, Value>>,
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Decision {
    Block,
    /// The old word for `allow`, at `PreToolUse` only.
    Approve,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Specific {
    hook_event_name: String,
    permission_decision: Option<Permission>,
    permission_decision_reason: Option<String>,
    updated_input: Option<Map<String, Value>>,
    additional_context: Option<String>,
    updated_tool_output: Option<Value>,
    #[serde(rename = "updatedMCPToolOutput")]
    updated_mcp_tool_output: Option<Value>,
    decision: Option<Grant>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Permission {
    Allow,
    Ask,
    Deny,
    Defer,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Grant {
    behavior: Behavior,
    updated_input: Option<Map<String, Value>>,
    updated_permissions: Option<Value>,
    message: Option<String>,
    #[serde(default)]
    interrupt: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Behavior {
    Allow,
    Deny,
}

fn short(text: &str) -> String {
    truncate_middle(text.trim(), TEXT_LIMIT)
}

fn note(out: &mut HookOutcome, line: String) {
    out.messages.push(short(&line));
}

fn add_context(out: &mut HookOutcome, text: &str) {
    let text = short(text);
    if text.is_empty() {
        return;
    }
    match &mut out.context {
        Some(context) => {
            context.push_str("\n\n");
            context.push_str(&text);
        }
        None => out.context = Some(text),
    }
}

/// Refuse in the way `event` can: block, or else tell whoever the event tells.
fn refuse(out: &mut HookOutcome, event: HookEvent, hook: &Hook, why: &str) {
    let silent = why.trim().is_empty();
    let why = if silent {
        format!("{} refused and gave no reason", hook.label())
    } else {
        short(why)
    };
    match event {
        HookEvent::PreToolUse => {
            out.verdict = Some(HookVerdict::Deny);
            out.blocked = true;
            out.reason = why;
        }
        HookEvent::UserPromptSubmit
        | HookEvent::Stop
        | HookEvent::SubagentStop
        | HookEvent::PreCompact => {
            out.blocked = true;
            out.reason = why;
        }
        HookEvent::PostToolUse | HookEvent::PostToolUseFailure => add_context(out, &why),
        HookEvent::PermissionRequest
        | HookEvent::Notification
        | HookEvent::SessionStart
        | HookEvent::SubagentStart
        | HookEvent::StopFailure
        | HookEvent::Interrupt
        | HookEvent::SessionEnd
            if silent =>
        {
            note(out, why)
        }
        HookEvent::PermissionRequest
        | HookEvent::Notification
        | HookEvent::SessionStart
        | HookEvent::SubagentStart
        | HookEvent::StopFailure
        | HookEvent::Interrupt
        | HookEvent::SessionEnd => note(out, format!("{}: {why}", hook.label())),
    }
}

/// A hook that broke: a line for the user, or a refusal when it says so.
fn broke(out: &mut HookOutcome, event: HookEvent, hook: &Hook, how: &str) {
    note(out, format!("{} {how}", hook.label()));
    // A model sent back to work cannot repair a hook, so a Stop never blocks
    // for this.
    let exempt = matches!(event, HookEvent::Stop | HookEvent::SubagentStop);
    if !hook.block_on_failure || hook.background || exempt {
        return;
    }
    let why = format!("{} {how}; it is set to block on failure", hook.label());
    if event == HookEvent::PermissionRequest {
        out.verdict = Some(HookVerdict::Deny);
        out.blocked = true;
        out.reason = short(&why);
    } else {
        refuse(out, event, hook, &why);
    }
}

/// Take back a yes. At `PermissionRequest` the new input is part of it.
fn withdraw_allow(out: &mut HookOutcome, event: HookEvent) {
    if out.verdict == Some(HookVerdict::Allow) {
        out.verdict = None;
        if event == HookEvent::PermissionRequest {
            out.updated_input = None;
        }
    }
}

/// Standard output, told apart.
enum Said {
    Nothing,
    Text(String),
    Json(Box<(Reply, Option<Specific>)>),
    Bad(String),
}

fn classify(event: HookEvent, stdout: &str, cut: bool, held: bool) -> Said {
    let text = stdout.trim();
    // An answer whose end is missing must not read as words or as nothing.
    // Words that never opened a brace can carry no decision.
    let opens = text.starts_with('{');
    if cut && (opens || text.is_empty()) {
        return Said::Bad("output past the 1 MiB limit".into());
    }
    if held && opens && !text.ends_with('}') {
        return Said::Bad("output still held open and unfinished".into());
    }
    if text.is_empty() {
        return Said::Nothing;
    }
    if !(text.starts_with('{') && text.ends_with('}')) {
        return Said::Text(text.into());
    }
    let object = match serde_json::from_str::<Map<String, Value>>(text) {
        Ok(object) => object,
        // Lines that are each JSON of the command's own, such as a log, are
        // text; anything else in braces is a broken answer.
        Err(e) => {
            let fields = [
                "continue",
                "decision",
                "systemMessage",
                "hookSpecificOutput",
            ];
            let log = text.lines().filter(|l| !l.trim().is_empty()).all(|line| {
                serde_json::from_str::<Value>(line)
                    .is_ok_and(|v| fields.iter().all(|f| v.get(f).is_none()))
            });
            return if log {
                Said::Text(text.into())
            } else {
                Said::Bad(e.to_string())
            };
        }
    };
    let reply: Reply = match serde_json::from_value(Value::Object(object)) {
        Ok(reply) => reply,
        Err(e) => return Said::Bad(e.to_string()),
    };
    if reply.decision == Some(Decision::Approve) && event != HookEvent::PreToolUse {
        return Said::Bad("unknown decision \"approve\"".into());
    }
    let specific = match &reply.hook_specific_output {
        None => None,
        Some(map) => match serde_json::from_value::<Specific>(Value::Object(map.clone())) {
            Ok(s) if s.hook_event_name == event.as_str() => Some(s),
            Ok(s) => {
                let name = s.hook_event_name;
                return Said::Bad(format!("hookEventName {name:?} is not {event}"));
            }
            Err(e) => return Said::Bad(e.to_string()),
        },
    };
    Said::Json(Box::new((reply, specific)))
}

/// A replaced tool result as the model will read it.
fn output_text(value: Value) -> String {
    let blocks = value.as_array().and_then(|blocks| {
        let texts = blocks.iter().map(|b| b.get("text").and_then(Value::as_str));
        texts.collect::<Option<Vec<_>>>().map(|t| t.join("\n"))
    });
    match (blocks, value) {
        (Some(joined), _) => joined,
        (None, Value::String(text)) => text,
        (None, other) => other.to_string(),
    }
}

fn apply(
    out: &mut HookOutcome,
    event: HookEvent,
    mcp: bool,
    hook: &Hook,
    reply: Reply,
    specific: Option<Specific>,
) {
    // Claude Code drops every field of an answer to what is over already, and
    // the stop and message of the two below.
    if matches!(
        event,
        HookEvent::StopFailure | HookEvent::Interrupt | HookEvent::SessionEnd
    ) {
        return;
    }
    if !matches!(event, HookEvent::Notification | HookEvent::PreCompact) {
        if let Some(message) = &reply.system_message {
            note(out, message.clone());
        }
        if reply.go_on == Some(false) {
            let why = reply.stop_reason.as_deref().map(short);
            out.stop = Some(why.unwrap_or_else(|| format!("{} asked to stop", hook.label())));
        }
    }
    let specific = specific.unwrap_or_default();
    let reason = reply.reason.unwrap_or_default();

    match event {
        HookEvent::PreToolUse => {
            let (permission, why) = match (specific.permission_decision, reply.decision) {
                (Some(p), _) => (Some(p), specific.permission_decision_reason),
                (None, Some(Decision::Approve)) => (Some(Permission::Allow), Some(reason)),
                (None, Some(Decision::Block)) => (Some(Permission::Deny), Some(reason)),
                (None, None) => (None, None),
            };
            let why = why.unwrap_or_default();
            match permission {
                Some(Permission::Allow) => out.verdict = Some(HookVerdict::Allow),
                Some(Permission::Ask) => {
                    out.verdict = Some(HookVerdict::Ask);
                    if !why.is_empty() {
                        note(out, format!("{}: {why}", hook.label()));
                    }
                }
                Some(Permission::Deny) => refuse(out, event, hook, &why),
                Some(Permission::Defer) => {
                    out.verdict = Some(HookVerdict::Ask);
                    let label = hook.label();
                    note(out, format!("{label}: keel cannot defer a call; asking"));
                }
                None => {}
            }
            if !matches!(permission, Some(Permission::Defer)) {
                out.updated_input = specific.updated_input.map(Value::Object);
            }
        }
        HookEvent::PermissionRequest => {
            let Some(grant) = specific.decision else {
                return;
            };
            match grant.behavior {
                Behavior::Allow => {
                    out.verdict = Some(HookVerdict::Allow);
                    out.updated_input = grant.updated_input.map(Value::Object);
                    if grant.updated_permissions.is_some() {
                        let label = hook.label();
                        note(out, format!("{label}: keel ignores updatedPermissions"));
                    }
                }
                Behavior::Deny => {
                    let why = grant.message.unwrap_or_default();
                    out.verdict = Some(HookVerdict::Deny);
                    out.blocked = true;
                    out.reason = short(&why);
                    if grant.interrupt {
                        out.stop = Some(format!("{} denied and interrupted", hook.label()));
                    }
                }
            }
        }
        HookEvent::UserPromptSubmit | HookEvent::PreCompact => {
            if reply.decision == Some(Decision::Block) {
                refuse(out, event, hook, &reason);
            }
        }
        // To stop wins over to go on.
        HookEvent::Stop | HookEvent::SubagentStop => {
            if out.stop.is_none() {
                if reply.decision == Some(Decision::Block) {
                    refuse(out, event, hook, &reason);
                }
                // Feedback at a Stop keeps the turn going, as a refusal does.
                if let Some(feedback) = &specific.additional_context {
                    let mut why = std::mem::take(&mut out.reason);
                    if !why.is_empty() {
                        why.push_str("\n\n");
                    }
                    why.push_str(feedback);
                    refuse(out, event, hook, &why);
                }
            }
            return;
        }
        HookEvent::PostToolUse => {
            if reply.decision == Some(Decision::Block) {
                add_context(out, &reason);
            }
            let replaced = specific
                .updated_tool_output
                .or(specific.updated_mcp_tool_output.filter(|_| mcp));
            out.updated_output = replaced.map(output_text);
        }
        HookEvent::PostToolUseFailure => {
            if reply.decision == Some(Decision::Block) {
                add_context(out, &reason);
            }
        }
        HookEvent::Notification
        | HookEvent::SessionStart
        | HookEvent::SubagentStart
        | HookEvent::StopFailure
        | HookEvent::Interrupt
        | HookEvent::SessionEnd => {}
    }
    if !matches!(event, HookEvent::Notification | HookEvent::PreCompact)
        && let Some(context) = &specific.additional_context
    {
        add_context(out, context);
    }
}

fn exited(
    out: &mut HookOutcome,
    event: HookEvent,
    mcp: bool,
    hook: &Hook,
    code: Option<i32>,
    said: Said,
    stderr: &str,
) {
    let how = match code {
        Some(code) => format!("failed with exit code {code}"),
        None => "was ended by a signal".to_string(),
    };
    let how = match stderr.trim() {
        "" => how,
        err => format!("{how}: {err}"),
    };
    match (code, said) {
        (Some(0), Said::Json(json)) => apply(out, event, mcp, hook, json.0, json.1),
        // Only these events take plain words as text for the model.
        (Some(0), Said::Text(text))
            if matches!(
                event,
                HookEvent::SessionStart | HookEvent::UserPromptSubmit | HookEvent::PreCompact
            ) =>
        {
            add_context(out, &text);
        }
        (Some(0), Said::Bad(why)) => {
            broke(out, event, hook, &format!("printed a bad answer: {why}"));
        }
        (Some(0), _) => {}
        (Some(2), said) => {
            // A shell that could not find the script also exits 2; sending the
            // model back to work for that would never end.
            let lower = stderr.to_lowercase();
            let lost = matches!(said, Said::Nothing)
                && matches!(event, HookEvent::Stop | HookEvent::SubagentStop)
                && (lower.contains("no such file") || lower.contains("can't open"));
            if lost {
                broke(out, event, hook, &how);
                return;
            }
            // After a tool ran, a block is only words, so `blocked` does not
            // show that the answer already gave its reason.
            let mut told = false;
            if let Said::Json(json) = said {
                told = matches!(
                    event,
                    HookEvent::PostToolUse | HookEvent::PostToolUseFailure
                ) && json.0.decision == Some(Decision::Block)
                    && json
                        .0
                        .reason
                        .as_deref()
                        .is_some_and(|r| !r.trim().is_empty());
                apply(out, event, mcp, hook, json.0, json.1);
                withdraw_allow(out, event);
            }
            let ends =
                out.stop.is_some() && matches!(event, HookEvent::Stop | HookEvent::SubagentStop);
            if !out.blocked && !ends && !told {
                refuse(out, event, hook, stderr);
            }
        }
        // A sound answer counts whatever the code, unless failure blocks.
        (_, Said::Json(json)) if !hook.block_on_failure => {
            apply(out, event, mcp, hook, json.0, json.1);
        }
        _ => broke(out, event, hook, &how),
    }
}

pub(crate) fn read(event: HookEvent, mcp: bool, hook: &Hook, ran: Ran) -> HookOutcome {
    let mut out = HookOutcome::default();
    match ran {
        Ran::Exited {
            code,
            stdout,
            stderr,
            cut,
            held,
        } => {
            let said = classify(event, &stdout, cut, held);
            exited(&mut out, event, mcp, hook, code, said, &stderr);
            if held && out.verdict == Some(HookVerdict::Allow) {
                withdraw_allow(&mut out, event);
                let label = hook.label();
                note(
                    &mut out,
                    format!("{label}: allow ignored, its output was still held open"),
                );
            }
        }
        Ran::NotStarted(e) => broke(&mut out, event, hook, &format!("could not start: {e}")),
        Ran::Failed(e) => broke(&mut out, event, hook, &format!("failed: {e}")),
        Ran::TimedOut(limit) => {
            let how = format!("timed out after {} s and was stopped", limit.as_secs_f64());
            broke(&mut out, event, hook, &how);
        }
        Ran::Cancelled => note(&mut out, format!("{} was cancelled", hook.label())),
    }
    if hook.narrow {
        withdraw_allow(&mut out, event);
        out.updated_input = None;
    }
    if hook.background {
        out = HookOutcome {
            context: out.context,
            messages: out.messages,
            ..HookOutcome::default()
        };
    }
    out
}
