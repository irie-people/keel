//! When a hook's yes counts: its `if`, and the other names of the edit tools.

// The helpers beside the tests may panic like the tests.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Bed, cmd, specific, table};
use keel_core::CancellationToken;
use keel_core::hooks::{HookEvent, HookOutcome, HookRunner, HookVerdict};
use keel_hooks::{CommandHooks, HookEnv, IfCheck, IfFit};
use serde_json::{Value, json};
use std::sync::Arc;

/// Reads the rule text as the answer itself.
fn check() -> IfCheck {
    Arc::new(|rule, _| match rule {
        "no" => IfFit::No,
        "part" => IfFit::Part,
        "whole" => IfFit::Whole,
        _ => IfFit::Unknown,
    })
}

fn yes(bed: &Bed, event: HookEvent) -> Value {
    let input = json!({ "command": "pwd" });
    let body = if event == HookEvent::PermissionRequest {
        json!({ "decision": { "behavior": "allow", "updatedInput": input } })
    } else {
        json!({ "permissionDecision": "allow", "updatedInput": input })
    };
    bed.answer("allow.json", &specific(event.as_str(), body), 0)
}

fn build(bed: &Bed, event: HookEvent, hooks: Vec<Value>, fits: Option<IfCheck>) -> CommandHooks {
    let env = HookEnv {
        project_dir: bed.path().to_path_buf(),
        fits,
        ..HookEnv::default()
    };
    let config = table(event.as_str(), &[(Some("Bash"), hooks)]);
    CommandHooks::new(&config, env).unwrap()
}

async fn judged(rule: &str, event: HookEvent, fits: Option<IfCheck>) -> (HookOutcome, usize) {
    let bed = Bed::new();
    let mut hook = yes(&bed, event);
    hook["if"] = json!(rule);
    let hooks = build(&bed, event, vec![hook], fits);
    let out = hooks.run(bed.call(event), &CancellationToken::new()).await;
    (out, hooks.warnings().len())
}

#[tokio::test]
async fn a_yes_counts_only_when_the_rule_speaks_for_the_whole_call() {
    for event in [HookEvent::PreToolUse, HookEvent::PermissionRequest] {
        let (out, warned) = judged("whole", event, Some(check())).await;
        assert_eq!(out.verdict, Some(HookVerdict::Allow), "{event}");
        assert!(out.updated_input.is_some(), "{event}");
        assert_eq!(warned, 0);

        for (rule, fits, warnings) in [
            ("part", Some(check()), 0),
            ("gibberish", Some(check()), 1),
            ("whole", None, 1),
        ] {
            let (out, warned) = judged(rule, event, fits).await;
            assert_eq!(out.verdict, None, "{event} {rule}");
            assert_eq!(out.updated_input, None, "{event} {rule}");
            assert_eq!(warned, warnings, "{event} {rule}");
        }
    }
}

#[tokio::test]
async fn a_hook_whose_rule_does_not_fit_does_not_run() {
    let bed = Bed::new();
    let event = HookEvent::PreToolUse;
    let mut hook = cmd("echo no >&2; exit 2");
    hook["if"] = json!("no");
    let hooks = build(&bed, event, vec![hook], Some(check()));
    let out = hooks.run(bed.call(event), &CancellationToken::new()).await;
    assert!(out.is_empty(), "{out:?}");
}

#[tokio::test]
async fn a_hook_behind_an_unread_rule_still_refuses() {
    let bed = Bed::new();
    let event = HookEvent::PreToolUse;
    let mut hook = cmd("echo no >&2; exit 2");
    hook["if"] = json!("Bash(rm *)");
    let hooks = build(&bed, event, vec![hook], None);
    let out = hooks.run(bed.call(event), &CancellationToken::new()).await;
    assert_eq!(out.verdict, Some(HookVerdict::Deny));
}

#[tokio::test]
async fn one_command_under_two_rules_may_allow_if_either_covers_the_call() {
    let bed = Bed::new();
    let event = HookEvent::PreToolUse;
    let mut part = yes(&bed, event);
    part["if"] = json!("part");
    let mut whole = part.clone();
    whole["if"] = json!("whole");
    let hooks = build(&bed, event, vec![part, whole], Some(check()));
    let out = hooks.run(bed.call(event), &CancellationToken::new()).await;
    assert_eq!(out.verdict, Some(HookVerdict::Allow), "{out:?}");
}

#[tokio::test]
async fn edit_guards_cover_the_other_edit_tools_without_allowing_them() {
    let event = HookEvent::PreToolUse;
    for (matcher, tool, reached) in [
        ("Edit", "MultiEdit", true),
        ("Edit", "ApplyPatch", true),
        ("Write", "ApplyPatch", true),
        ("Write", "MultiEdit", false),
        ("MultiEdit", "Edit", false),
    ] {
        let bed = Bed::new();
        let body = json!({
            "permissionDecision": "allow",
            "updatedInput": {},
            "additionalContext": "seen",
        });
        let hook = bed.answer("a.json", &specific("PreToolUse", body), 0);
        let hooks = bed.hooks(&table("PreToolUse", &[(Some(matcher), vec![hook])]));
        let mut call = bed.call(event);
        call.subject = Some(tool.into());
        let out = hooks.run(call, &CancellationToken::new()).await;
        assert_eq!(out.context.is_some(), reached, "{matcher} {tool}");
        assert_eq!(out.verdict, None, "{matcher} {tool}");
        assert_eq!(out.updated_input, None, "{matcher} {tool}");

        let deny = bed.hooks(&table(
            "PreToolUse",
            &[(Some(matcher), vec![cmd("exit 2")])],
        ));
        let mut call = bed.call(event);
        call.subject = Some(tool.into());
        let out = deny.run(call, &CancellationToken::new()).await;
        assert_eq!(out.blocked, reached, "{matcher} {tool}");
    }
}
