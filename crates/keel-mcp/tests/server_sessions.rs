//! `keel mcp`'s five tools, against scripted sessions.
// Helpers outside a `#[test]` unwrap too.
#![allow(clippy::unwrap_used)]

mod server_support;

use keel_core::event::{EventKind, InputOrigin};
use keel_core::money::Usd;
use keel_core::permission::{Approval, PermissionMode, PermissionRequest};
use keel_core::testing::{HostStep, ScriptedTurn};
use keel_core::tool::AccessKind;
use serde_json::{Value, json};
use server_support::{endless, initialized};

#[tokio::test]
async fn launch_then_wait_gives_the_answer() {
    let caller = initialized().await;
    let mut turn = ScriptedTurn::text("all done");
    turn.report.usage.output_tokens = 7;
    turn.report.cost = Some(Usd::from_cents(125));
    caller.hosts.push_turn(turn);
    let id = caller.launch("fix it").await;
    let waited = caller.ok("wait", json!({"session_id": id})).await;
    assert_eq!(waited["running"], false);
    assert_eq!(waited["end"], "completed");
    assert_eq!(waited["answer"], "all done");
    assert_eq!(waited["usage"]["output_tokens"], 7);
    assert_eq!(waited["cost"], "$1.25");
    assert_eq!(waited["model_calls"], 1);
    let host = caller.hosts.host(0).unwrap();
    assert_eq!(host.prompts()[0].text, "fix it");
    assert_eq!(host.prompts()[0].origin, InputOrigin::Host);
    caller.hang_up().await;
}

#[tokio::test]
async fn launch_passes_the_folder_model_and_mode_on() {
    let caller = initialized().await;
    let project = caller.folder.project.clone();
    std::fs::create_dir(project.join("sub")).unwrap();
    caller.hosts.push_text("one");
    caller.hosts.push_text("two");
    caller.hosts.push_text("three");
    caller.launch("plain").await;
    let sub = project.join("sub");
    caller
        .ok(
            "launch",
            json!({"prompt": "go", "cwd": sub, "model": "m/x", "mode": "plan"}),
        )
        .await;
    caller
        .ok("launch", json!({"prompt": "go", "cwd": "sub/.."}))
        .await;
    let requests = caller.hosts.requests();
    assert_eq!(requests[0].cwd, project);
    assert_eq!(requests[0].model, None);
    assert_eq!(requests[1].cwd, sub);
    assert_eq!(requests[1].model.as_deref(), Some("m/x"));
    // Each opens in the configured mode and is narrowed from there.
    assert!(requests.iter().all(|request| request.mode.is_none()));
    assert!(caller.hosts.host(0).unwrap().modes().is_empty());
    assert_eq!(
        caller.hosts.host(1).unwrap().modes(),
        [PermissionMode::Plan]
    );
    assert_eq!(requests[2].cwd, project);
    caller.hang_up().await;
}

#[tokio::test]
async fn a_caller_cannot_switch_the_checks_off() {
    let caller = initialized().await;
    for mode in ["bypassPermissions", "bypass", "Bypass-Permissions"] {
        let said = caller
            .fails("launch", json!({"prompt": "go", "mode": mode}))
            .await;
        assert!(said.contains("bypassPermissions"), "{said}");
    }
    assert!(caller.hosts.requests().is_empty());
    caller.hang_up().await;
}

#[tokio::test]
async fn a_factory_that_refuses_is_a_failed_call() {
    let caller = initialized().await;
    caller
        .hosts
        .refuse_next_open(keel_core::host::HostError::Failed("no model".into()));
    let said = caller.fails("launch", json!({"prompt": "go"})).await;
    assert_eq!(said, "no model");
    caller.hang_up().await;
}

#[tokio::test]
async fn a_failed_turn_says_why() {
    let caller = initialized().await;
    // Nothing queued: the scripted host's prompt fails.
    let id = caller.launch("go").await;
    let said = caller.fails("wait", json!({"session_id": id})).await;
    assert!(said.starts_with("the turn failed: "), "{said}");
    caller.hang_up().await;
}

#[tokio::test]
async fn send_starts_a_turn_on_an_idle_session() {
    let caller = initialized().await;
    caller.hosts.push_text("one");
    caller.hosts.push_text("two");
    let id = caller.launch("first").await;
    caller.ok("wait", json!({"session_id": id})).await;
    let sent = caller
        .ok("send", json!({"session_id": id, "text": "second"}))
        .await;
    assert_eq!(sent["did"], "started");
    let waited = caller.ok("wait", json!({"session_id": id})).await;
    assert_eq!(waited["answer"], "two");
    let host = caller.hosts.host(0).unwrap();
    assert_eq!(host.prompts()[1].text, "second");
    assert!(host.steers().is_empty());
    caller.hang_up().await;
}

#[tokio::test]
async fn send_steers_a_busy_session() {
    let caller = initialized().await;
    caller.hosts.push_turn(endless());
    let id = caller.launch("first").await;
    let sent = caller
        .ok("send", json!({"session_id": id, "text": "also this"}))
        .await;
    assert_eq!(sent["did"], "steered");
    assert_eq!(caller.hosts.host(0).unwrap().steers(), ["also this"]);
    caller.hang_up().await;
}

#[tokio::test(start_paused = true)]
async fn wait_gives_up_after_its_time_and_says_it_still_runs() {
    let caller = initialized().await;
    caller.hosts.push_turn(endless());
    let id = caller.launch("go").await;
    for (arguments, seconds) in [
        (json!({"session_id": id}), 60),
        (json!({"session_id": id, "timeout_s": 5}), 5),
        (json!({"session_id": id, "timeout_s": 9999}), 600),
    ] {
        let before = tokio::time::Instant::now();
        let waited = caller.ok("wait", arguments).await;
        assert_eq!(waited, json!({"session_id": id, "running": true}));
        assert_eq!(before.elapsed().as_secs(), seconds);
    }
    caller.hang_up().await;
}

#[tokio::test]
async fn read_pages_through_the_log() {
    let caller = initialized().await;
    let note = |text: &str| HostStep::Emit(EventKind::SystemNote { text: text.into() });
    caller.hosts.push_turn(ScriptedTurn::steps(
        vec![note("a"), note(&"x".repeat(10_000)), note("c")],
        "done",
    ));
    let id = caller.launch("go").await;
    caller.ok("wait", json!({"session_id": id})).await;

    let all = caller.ok("read", json!({"session_id": id})).await;
    let events = all["events"].as_array().unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["kind"], "user_message");
    assert_eq!(events[1]["text"], "a");
    let long = events[2]["text"].as_str().unwrap();
    assert!(long.chars().count() <= 2048 && long.contains('…'));
    assert_eq!((&all["last_seq"], &all["more"]), (&json!(4), &json!(false)));

    let first = caller
        .ok("read", json!({"session_id": id, "limit": 2}))
        .await;
    assert_eq!(first["events"].as_array().unwrap().len(), 2);
    assert_eq!(
        (&first["last_seq"], &first["more"]),
        (&json!(2), &json!(true))
    );
    let next = caller
        .ok(
            "read",
            json!({"session_id": id, "after_seq": 2, "limit": 1}),
        )
        .await;
    assert_eq!(next["events"][0]["seq"], 3);
    let none = caller
        .ok("read", json!({"session_id": id, "after_seq": 4}))
        .await;
    assert_eq!(none, json!({"events": [], "last_seq": 4, "more": false}));
    caller.hang_up().await;
}

#[tokio::test]
async fn read_stops_at_fifty_events_unless_told() {
    let caller = initialized().await;
    let steps = (0..60)
        .map(|_| HostStep::Emit(EventKind::SystemNote { text: "n".into() }))
        .collect();
    caller.hosts.push_turn(ScriptedTurn::steps(steps, "done"));
    let id = caller.launch("go").await;
    caller.ok("wait", json!({"session_id": id})).await;
    let page = caller.ok("read", json!({"session_id": id})).await;
    assert_eq!(page["last_seq"], 50);
    assert_eq!(page["more"], true);
    caller.hang_up().await;
}

#[tokio::test]
async fn stop_cancels_the_turn_and_keeps_the_session() {
    let caller = initialized().await;
    caller.hosts.push_turn(endless());
    caller.hosts.push_text("again");
    let id = caller.launch("go").await;
    let stopped = caller.ok("stop", json!({"session_id": id})).await;
    assert_eq!(stopped["cancelled"], true);
    assert_eq!(stopped["closed"], false);
    assert!(!caller.hosts.host(0).unwrap().is_closed());
    let waited = caller.ok("wait", json!({"session_id": id})).await;
    assert_eq!(waited["end"], "interrupted");
    let sent = caller
        .ok("send", json!({"session_id": id, "text": "once more"}))
        .await;
    assert_eq!(sent["did"], "started");
    caller.hang_up().await;
}

#[tokio::test]
async fn stop_with_close_closes_and_forgets() {
    let caller = initialized().await;
    caller.hosts.push_turn(endless());
    let id = caller.launch("go").await;
    let stopped = caller
        .ok("stop", json!({"session_id": id, "close": true}))
        .await;
    assert_eq!(stopped["cancelled"], true);
    assert!(caller.hosts.host(0).unwrap().is_closed());
    let said = caller.fails("wait", json!({"session_id": id})).await;
    assert_eq!(said, format!("no session {id}"));
    caller.hang_up().await;
}

#[tokio::test]
async fn a_wait_and_a_stop_on_one_session_both_answer() {
    let caller = initialized().await;
    caller.hosts.push_turn(endless());
    let id = caller.launch("go").await;
    let (waited, stopped) = tokio::join!(
        caller.ok("wait", json!({"session_id": id, "timeout_s": 600})),
        caller.ok("stop", json!({"session_id": id})),
    );
    assert_eq!(waited["end"], "interrupted");
    assert_eq!(stopped["cancelled"], true);
    caller.hang_up().await;
}

#[tokio::test]
async fn what_would_ask_is_refused_and_the_model_told_why() {
    let caller = initialized().await;
    let ask = HostStep::Ask(PermissionRequest::new(
        "Bash",
        "Bash ls",
        AccessKind::Execute,
        json!({"command": "ls"}),
    ));
    caller
        .hosts
        .push_turn(ScriptedTurn::steps(vec![ask], "went round"));
    let id = caller.launch("go").await;
    caller.ok("wait", json!({"session_id": id})).await;
    let answers = caller.hosts.host(0).unwrap().answers();
    let [Approval::Deny { feedback }] = answers.as_slice() else {
        panic!("not refused: {answers:?}");
    };
    assert!(feedback.contains("no one"), "{feedback}");
    caller.hang_up().await;
}

#[tokio::test]
async fn closing_the_input_cancels_and_closes_every_session() {
    let caller = initialized().await;
    caller.hosts.push_turn(endless());
    caller.hosts.push_turn(endless());
    let one = caller.launch("one").await;
    caller.launch("two").await;
    // Both turns are under way, and a call is still waiting on one.
    let waiting = caller.peer.clone();
    let wait: Value = json!({"name": "wait", "arguments": {"session_id": one, "timeout_s": 600}});
    let pending = tokio::spawn(async move { waiting.request("tools/call", wait).await });
    // Let it send first; the ping's answer then shows the server has read it.
    tokio::task::yield_now().await;
    caller.request("ping", Value::Null).await.unwrap();
    let hosts = caller.hang_up().await;
    assert!(pending.await.unwrap().is_err());
    for index in [0, 1] {
        let host = hosts.host(index).unwrap();
        assert!(host.is_closed(), "session {index}");
        assert!(!keel_core::host::SessionHost::status(&*host).busy);
    }
}
