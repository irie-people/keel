//! Several answers to one moment, merged in the table's order.

use keel_core::hooks::{HookEvent, HookOutcome, HookVerdict};

fn join(into: &mut String, more: &str, between: &str) {
    if more.is_empty() {
        return;
    }
    if !into.is_empty() {
        into.push_str(between);
    }
    into.push_str(more);
}

pub(crate) fn merge(event: HookEvent, answers: Vec<HookOutcome>) -> HookOutcome {
    let mut all = HookOutcome::default();
    let mut context = String::new();
    // Whether the hook whose new input is kept also allowed it.
    let mut input_allowed = true;
    for one in answers {
        all.verdict = all.verdict.max(one.verdict);
        if one.blocked {
            all.blocked = true;
            join(&mut all.reason, &one.reason, "\n");
        }
        if one.updated_input.is_some() {
            input_allowed = one.verdict == Some(HookVerdict::Allow);
            all.updated_input = one.updated_input;
        }
        all.updated_output = one.updated_output.or(all.updated_output);
        join(&mut context, one.context.as_deref().unwrap_or(""), "\n\n");
        all.messages.extend(one.messages);
        all.stop = all.stop.or(one.stop);
    }
    if !context.is_empty() {
        all.context = Some(context);
    }
    // Another hook's yes was for an input it saw, not for this one.
    if all.verdict == Some(HookVerdict::Allow) && !input_allowed {
        all.verdict = None;
    }
    // To stop wins over to go on, across hooks as within one.
    if all.stop.is_some() && matches!(event, HookEvent::Stop | HookEvent::SubagentStop) {
        all.blocked = false;
        all.reason.clear();
    }
    if all.verdict == Some(HookVerdict::Deny) {
        all.updated_input = None;
    }
    all
}
