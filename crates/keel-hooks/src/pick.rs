//! Which commands a call reaches, and which of them may say yes to it.

use crate::table::{Group, Hook};
use crate::{HookEnv, IfFit};
use keel_core::hooks::{HookCall, HookEvent};
use std::collections::BTreeMap;

/// The moments about one tool call: they have a tool's name as subject and a
/// hook there may carry an `if`.
pub(crate) fn about_a_tool(event: HookEvent) -> bool {
    matches!(
        event,
        HookEvent::PreToolUse
            | HookEvent::PermissionRequest
            | HookEvent::PostToolUse
            | HookEvent::PostToolUseFailure
    )
}

/// Other names a matcher may know a file edit by, so that a guard written for
/// `Edit` or `Write` is not passed by.
fn also_known_as(tool: &str) -> &'static [&'static str] {
    match tool {
        "MultiEdit" => &["Edit"],
        "ApplyPatch" => &["Edit", "Write"],
        _ => &[],
    }
}

/// The hooks that fit `call`, in the table's order, each command once. A hook
/// is `narrow` when its yes does not count: reached only by another name, or
/// behind an `if` that does not speak for the whole call.
pub(crate) fn pick(
    table: &BTreeMap<HookEvent, Vec<Group>>,
    env: &HookEnv,
    call: &HookCall,
) -> Vec<Hook> {
    let subject = call.subject.as_deref();
    let others = match subject {
        Some(s) if about_a_tool(call.event) => also_known_as(s),
        _ => &[],
    };
    let mut picked: Vec<Hook> = Vec::new();
    for group in table.get(&call.event).into_iter().flatten() {
        let by_name = subject.is_none_or(|s| group.matcher.matches(s));
        if !by_name && !others.iter().any(|o| group.matcher.matches(o)) {
            continue;
        }
        for hook in &group.hooks {
            let fit = match (&hook.condition, &env.fits) {
                (None, _) => IfFit::Whole,
                (Some(Some(rule)), Some(check)) => check(rule, call),
                (Some(_), _) => IfFit::Unknown,
            };
            if fit == IfFit::No {
                continue;
            }
            let mut hook = hook.clone();
            hook.narrow = !by_name || fit != IfFit::Whole;
            match picked.iter_mut().find(|p| p.same_command(&hook)) {
                Some(first) => first.absorb(&hook, call.event),
                None => picked.push(hook),
            }
        }
    }
    picked
}
