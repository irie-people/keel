//! What exit codes and JSON answers come to, with real commands.

// The helpers beside the tests may panic like the tests.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Bed, cmd, specific};
use keel_core::hooks::{HookEvent, HookOutcome, HookVerdict};
use serde_json::{Value, json};

use HookEvent::*;

async fn say(event: HookEvent, value: Value) -> HookOutcome {
    let bed = Bed::new();
    let hook = bed.answer("a.json", &value, 0);
    bed.run(event, vec![hook]).await
}

#[tokio::test]
async fn exit_zero_with_nothing_says_nothing() {
    for event in HookEvent::ALL {
        let out = Bed::new().run(event, vec![cmd("true")]).await;
        assert!(out.is_empty(), "{event}: {out:?}");
    }
}

#[tokio::test]
async fn exit_two_refuses_as_the_event_allows() {
    let hook = || vec![cmd("echo not allowed >&2; exit 2")];

    let out = Bed::new().run(PreToolUse, hook()).await;
    assert_eq!(out.verdict, Some(HookVerdict::Deny));
    assert!(out.blocked);
    assert_eq!(out.reason, "not allowed");

    for event in [UserPromptSubmit, Stop, SubagentStop, PreCompact] {
        let out = Bed::new().run(event, hook()).await;
        assert!(out.blocked, "{event}");
        assert_eq!(out.reason, "not allowed", "{event}");
        assert_eq!(out.verdict, None, "{event}");
    }
    for event in [PostToolUse, PostToolUseFailure] {
        let out = Bed::new().run(event, hook()).await;
        assert!(!out.blocked, "{event}");
        assert_eq!(out.context.as_deref(), Some("not allowed"), "{event}");
    }
    for event in [
        PermissionRequest,
        SessionStart,
        Notification,
        StopFailure,
        Interrupt,
        SessionEnd,
    ] {
        let out = Bed::new().run(event, hook()).await;
        assert!(!out.blocked && out.verdict.is_none(), "{event}");
        assert!(out.context.is_none(), "{event}");
        assert!(out.messages[0].contains("not allowed"), "{event}");
    }
}

#[tokio::test]
async fn a_refusal_without_a_reason_still_gives_one() {
    let out = Bed::new().run(PreToolUse, vec![cmd("exit 2")]).await;
    assert!(out.blocked);
    assert!(out.reason.contains("exit 2"), "{}", out.reason);
}

#[tokio::test]
async fn a_stop_hook_whose_script_is_missing_does_not_hold_the_turn() {
    let hook = vec![cmd("echo \"sh: x.sh: No such file\" >&2; exit 2")];
    let out = Bed::new().run(Stop, hook).await;
    assert!(!out.blocked);
    assert_eq!(out.messages.len(), 1);
}

#[tokio::test]
async fn other_exit_codes_and_missing_commands_are_one_line() {
    for command in [
        "echo boom >&2; exit 1",
        "keel-no-such-command",
        "kill -9 $$",
    ] {
        let out = Bed::new().run(PreToolUse, vec![cmd(command)]).await;
        assert!(!out.blocked && out.verdict.is_none(), "{command}");
        assert_eq!(out.messages.len(), 1, "{command}: {out:?}");
    }
    let out = Bed::new()
        .run(PreToolUse, vec![cmd("echo boom >&2; exit 1")])
        .await;
    assert!(out.messages[0].contains("exit code 1: boom"));
}

#[tokio::test]
async fn a_program_that_is_not_there_is_one_line() {
    let hook = json!({ "type": "command", "command": "/nonexistent/guard", "args": [] });
    let out = Bed::new().run(PreToolUse, vec![hook]).await;
    assert!(!out.blocked);
    assert!(out.messages[0].contains("could not start"), "{out:?}");
}

#[tokio::test]
async fn on_failure_block_refuses_when_the_hook_breaks() {
    let hook = |command: &str| {
        let mut hook = cmd(command);
        hook["onFailure"] = json!("block");
        vec![hook]
    };
    for command in ["exit 1", "keel-no-such-command", "echo '{oops}'"] {
        let out = Bed::new().run(PreToolUse, hook(command)).await;
        assert_eq!(out.verdict, Some(HookVerdict::Deny), "{command}");
        assert!(out.blocked && !out.reason.is_empty(), "{command}");
    }
    let out = Bed::new().run(PermissionRequest, hook("exit 1")).await;
    assert_eq!(out.verdict, Some(HookVerdict::Deny));
    // A model cannot repair a hook, so a broken Stop hook lets the turn end.
    let out = Bed::new().run(Stop, hook("exit 1")).await;
    assert!(!out.blocked);
}

#[tokio::test]
async fn permission_decisions() {
    let decide = |decision: &str| {
        specific(
            "PreToolUse",
            json!({ "permissionDecision": decision, "permissionDecisionReason": "because" }),
        )
    };
    let out = say(PreToolUse, decide("deny")).await;
    assert_eq!(out.verdict, Some(HookVerdict::Deny));
    assert!(out.blocked);
    assert_eq!(out.reason, "because");

    let out = say(PreToolUse, decide("ask")).await;
    assert_eq!(out.verdict, Some(HookVerdict::Ask));
    assert!(!out.blocked);
    assert!(out.messages[0].contains("because"));

    let out = say(PreToolUse, decide("allow")).await;
    assert_eq!(out.verdict, Some(HookVerdict::Allow));
    assert!(!out.blocked && out.reason.is_empty());

    let out = say(PreToolUse, decide("defer")).await;
    assert_eq!(out.verdict, Some(HookVerdict::Ask));
    assert!(out.messages[0].contains("defer"));
}

#[tokio::test]
async fn deny_beats_allow_and_drops_the_new_input() {
    let bed = Bed::new();
    let allow = bed.answer(
        "allow.json",
        &specific(
            "PreToolUse",
            json!({ "permissionDecision": "allow", "updatedInput": { "command": "pwd" } }),
        ),
        0,
    );
    let out = bed.run(PreToolUse, vec![allow.clone()]).await;
    assert_eq!(out.updated_input, Some(json!({ "command": "pwd" })));

    let deny = cmd("echo no >&2; exit 2");
    let out = bed.run(PreToolUse, vec![deny, allow]).await;
    assert_eq!(out.verdict, Some(HookVerdict::Deny));
    assert_eq!(out.updated_input, None);
}

#[tokio::test]
async fn exit_two_stays_a_refusal_whatever_the_json_allows() {
    let bed = Bed::new();
    let allow = specific("PreToolUse", json!({ "permissionDecision": "allow" }));
    let mut hook = bed.answer("a.json", &allow, 2);
    hook["command"] = json!("cat a.json; echo stderr says no >&2; exit 2");
    let out = bed.run(PreToolUse, vec![hook]).await;
    assert_eq!(out.verdict, Some(HookVerdict::Deny));
    assert_eq!(out.reason, "stderr says no");
}

#[tokio::test]
async fn a_sound_answer_counts_with_another_exit_code() {
    let bed = Bed::new();
    let deny = specific("PreToolUse", json!({ "permissionDecision": "deny" }));
    let out = bed
        .run(PreToolUse, vec![bed.answer("a.json", &deny, 1)])
        .await;
    assert_eq!(out.verdict, Some(HookVerdict::Deny));
}

#[tokio::test]
async fn the_old_decision_forms() {
    let out = say(PreToolUse, json!({ "decision": "approve" })).await;
    assert_eq!(out.verdict, Some(HookVerdict::Allow));
    let out = say(PreToolUse, json!({ "decision": "block", "reason": "old" })).await;
    assert_eq!(out.verdict, Some(HookVerdict::Deny));
    assert_eq!(out.reason, "old");
    for event in [UserPromptSubmit, Stop, SubagentStop, PreCompact] {
        let out = say(event, json!({ "decision": "block", "reason": "why" })).await;
        assert!(out.blocked, "{event}");
        assert_eq!(out.reason, "why", "{event}");
    }
    let out = say(
        PostToolUse,
        json!({ "decision": "block", "reason": "lint" }),
    )
    .await;
    assert!(!out.blocked);
    assert_eq!(out.context.as_deref(), Some("lint"));
}

#[tokio::test]
async fn permission_request_grants_and_denies() {
    let grant = |body: Value| specific("PermissionRequest", json!({ "decision": body }));
    let out = say(
        PermissionRequest,
        grant(json!({ "behavior": "allow", "updatedInput": { "command": "pwd" } })),
    )
    .await;
    assert_eq!(out.verdict, Some(HookVerdict::Allow));
    assert_eq!(out.updated_input, Some(json!({ "command": "pwd" })));

    let out = say(
        PermissionRequest,
        grant(json!({ "behavior": "deny", "message": "not now", "interrupt": true })),
    )
    .await;
    assert_eq!(out.verdict, Some(HookVerdict::Deny));
    assert!(out.blocked && out.stop.is_some());
    assert_eq!(out.reason, "not now");
}

#[tokio::test]
async fn context_stop_and_system_message() {
    let out = say(
        PreToolUse,
        specific("PreToolUse", json!({ "additionalContext": "on main" })),
    )
    .await;
    assert_eq!(out.context.as_deref(), Some("on main"));
    assert_eq!(out.verdict, None);

    let out = say(
        PostToolUse,
        json!({ "continue": false, "stopReason": "enough", "systemMessage": "heads up" }),
    )
    .await;
    assert_eq!(out.stop.as_deref(), Some("enough"));
    assert_eq!(out.messages, ["heads up"]);
}

#[tokio::test]
async fn feedback_at_a_stop_keeps_the_turn_going_unless_told_to_end() {
    let body = specific("Stop", json!({ "additionalContext": "run the tests" }));
    let out = say(Stop, body.clone()).await;
    assert!(out.blocked);
    assert_eq!(out.reason, "run the tests");

    let mut ending = body;
    ending["continue"] = json!(false);
    ending["decision"] = json!("block");
    let out = say(Stop, ending).await;
    assert!(!out.blocked);
    assert!(out.stop.is_some());
}

#[tokio::test]
async fn a_tool_result_can_be_replaced() {
    let replace = |value: Value| specific("PostToolUse", json!({ "updatedToolOutput": value }));
    let out = say(PostToolUse, replace(json!("redacted"))).await;
    assert_eq!(out.updated_output.as_deref(), Some("redacted"));
    let out = say(
        PostToolUse,
        replace(json!([{ "type": "text", "text": "a" }])),
    )
    .await;
    assert_eq!(out.updated_output.as_deref(), Some("a"));
    let out = say(PostToolUse, replace(json!({ "stdout": "x" }))).await;
    assert_eq!(out.updated_output.as_deref(), Some(r#"{"stdout":"x"}"#));
}

#[tokio::test]
async fn plain_text_is_context_only_where_the_model_takes_it() {
    for event in HookEvent::ALL {
        let out = Bed::new().run(event, vec![cmd("echo branch main")]).await;
        let takes = matches!(event, SessionStart | UserPromptSubmit | PreCompact);
        assert_eq!(
            out.context.as_deref(),
            takes.then_some("branch main"),
            "{event}"
        );
        assert!(!out.blocked, "{event}");
    }
}

#[tokio::test]
async fn long_text_is_cut() {
    let out = Bed::new()
        .run(
            SessionStart,
            vec![cmd("head -c 2000000 /dev/zero | tr '\\0' x")],
        )
        .await;
    assert!(out.context.unwrap().len() < 11_000);
}

#[tokio::test]
async fn a_bad_answer_is_one_line_and_changes_nothing() {
    let bad = [
        "echo '{not json}'",
        r#"echo '{"decision":"maybe"}'"#,
        r#"echo '{"continue":"no"}'"#,
        r#"echo '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"perhaps"}}'"#,
        r#"echo '{"hookSpecificOutput":{"hookEventName":"Stop","permissionDecision":"deny"}}'"#,
    ];
    for command in bad {
        let out = Bed::new().run(PreToolUse, vec![cmd(command)]).await;
        assert!(out.verdict.is_none() && !out.blocked, "{command}");
        assert_eq!(out.messages.len(), 1, "{command}: {out:?}");
    }
}

#[tokio::test]
async fn an_async_hook_cannot_block() {
    let mut hook = cmd("echo no >&2; exit 2");
    hook["async"] = json!(true);
    let out = Bed::new().run(PreToolUse, vec![hook]).await;
    assert!(out.is_empty(), "{out:?}");
}

#[tokio::test]
async fn answers_merge_in_table_order_not_finishing_order() {
    let bed = Bed::new();
    // The first waits for the second to have finished.
    let pipe = bed.path().join("pipe");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success()
    );
    let first = cmd("cat pipe >/dev/null; echo first >&2; exit 2");
    let second = cmd("echo second >&2; echo done >pipe; exit 2");
    let out = bed.run(PreToolUse, vec![first, second]).await;
    assert_eq!(out.reason, "first\nsecond");
}

#[tokio::test]
async fn a_deny_past_the_output_limit_is_not_lost_in_silence() {
    let bed = Bed::new();
    let deny = specific(
        "PreToolUse",
        json!({
            "permissionDecision": "deny",
            "updatedInput": { "content": "x".repeat(1_100_000) },
        }),
    );
    let mut hook = bed.answer("deny.json", &deny, 0);
    let out = bed.run(PreToolUse, vec![hook.clone()]).await;
    assert!(out.messages[0].contains("1 MiB"), "{out:?}");
    hook["onFailure"] = json!("block");
    let out = bed.run(PreToolUse, vec![hook]).await;
    assert!(out.blocked, "onFailure: block let it through: {out:?}");
}

#[tokio::test]
async fn exit_two_at_a_permission_request_does_not_grant() {
    let bed = Bed::new();
    let allow = specific(
        "PermissionRequest",
        json!({ "decision": { "behavior": "allow", "updatedInput": { "command": "pwd" } } }),
    );
    let hook = bed.answer("allow.json", &allow, 2);
    let out = bed.run(PermissionRequest, vec![hook]).await;
    assert_eq!(out.verdict, None, "{out:?}");
    assert_eq!(out.updated_input, None);
}

/// A background process still holds the pipe, so a later word may be missing.
#[tokio::test]
async fn an_allow_is_not_believed_while_the_output_is_still_held() {
    let bed = Bed::new();
    let allow = specific("PreToolUse", json!({ "permissionDecision": "allow" }));
    let mut hook = bed.answer("allow.json", &allow, 0);
    hook["command"] = json!("cat allow.json; sleep 2 &");
    let out = bed.run(PreToolUse, vec![hook]).await;
    assert_eq!(out.verdict, None, "{out:?}");
    assert!(out.messages[0].contains("held open"), "{out:?}");
}

#[tokio::test]
async fn to_stop_wins_over_to_go_on_across_hooks_too() {
    let bed = Bed::new();
    let end = bed.answer("end.json", &json!({ "continue": false }), 0);
    let more = cmd("echo more >&2; exit 2");
    let out = bed.run(Stop, vec![end, more]).await;
    assert!(out.stop.is_some());
    assert!(!out.blocked && out.reason.is_empty(), "{out:?}");
}

#[tokio::test]
async fn exit_two_with_a_reason_in_json_gives_that_reason_only() {
    let bed = Bed::new();
    let block = json!({ "decision": "block", "reason": "lint" });
    let hook = bed.answer("block.json", &block, 2);
    let out = bed.run(PostToolUse, vec![hook]).await;
    assert_eq!(out.context.as_deref(), Some("lint"));
}

#[tokio::test]
async fn a_silent_refusal_names_the_hook_once() {
    let out = Bed::new().run(SessionStart, vec![cmd("exit 2")]).await;
    assert_eq!(out.messages, ["hook `exit 2` refused and gave no reason"]);
}

#[tokio::test]
async fn an_allow_does_not_cover_another_hooks_new_input() {
    let bed = Bed::new();
    let allow = specific("PreToolUse", json!({ "permissionDecision": "allow" }));
    let rewrite = specific(
        "PreToolUse",
        json!({ "updatedInput": { "command": "pwd" } }),
    );
    let out = bed
        .run(
            PreToolUse,
            vec![
                bed.answer("allow.json", &allow, 0),
                bed.answer("rewrite.json", &rewrite, 0),
            ],
        )
        .await;
    assert_eq!(out.verdict, None, "{out:?}");
    assert_eq!(out.updated_input, Some(json!({ "command": "pwd" })));
}
