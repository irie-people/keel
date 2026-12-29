//! Bringing a stored session back: the folder it may open in, and what the
//! client is told while it opens.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::odd::Odd;
use common::{Client, cwd, elsewhere, said, started_in};
use keel_core::event::{Event, EventKind, TurnEnd};
use keel_core::message::{ContentBlock, Message, Role};
use keel_core::permission::PermissionRequest;
use keel_core::provider::{ModelResponse, StopReason, Usage};
use keel_core::testing::{HostStep, ScriptedHosts, ScriptedTurn};
use keel_core::tool::AccessKind;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Notify;

fn calls(ids: &[&str]) -> ScriptedTurn {
    let content = ids
        .iter()
        .map(|id| ContentBlock::ToolUse {
            id: (*id).into(),
            name: "Bash".into(),
            input: json!({"command": "ls"}),
        })
        .collect();
    let reply = EventKind::AssistantMessage {
        response: ModelResponse {
            message: Message::new(Role::Assistant, content),
            stop: StopReason::ToolUse,
            usage: Usage::default(),
            model: "scripted-model".into(),
            provider: "scripted".into(),
            id: None,
        },
    };
    let ended = EventKind::TurnEnded {
        reason: TurnEnd::Completed,
        usage: Usage::default(),
        cost: None,
        model_calls: 1,
    };
    ScriptedTurn::steps(vec![HostStep::Emit(reply), HostStep::Emit(ended)], "")
}

fn announced(updates: &[Value]) -> Vec<String> {
    updates
        .iter()
        .filter(|u| u["sessionUpdate"] == "tool_call")
        .map(|u| u["toolCallId"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn a_resumed_session_does_not_use_a_call_id_again() {
    let hosts = Arc::new(ScriptedHosts::new());
    hosts.push_turn(calls(&["call_0"]));
    hosts.push_turn(calls(&["call_0"]));
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let (before, _) = client.call("session/prompt", said(&session, "one")).await;
    let setup = Client::setup_of(&session);
    client.call("session/resume", setup).await.1.unwrap();
    let (after, _) = client.call("session/prompt", said(&session, "two")).await;
    let (before, after) = (announced(&before), announced(&after));
    assert_eq!((before.len(), after.len()), (1, 1));
    assert_ne!(before, after);
}

#[tokio::test]
async fn a_folder_is_opened_by_its_true_path() {
    let hosts = Arc::new(ScriptedHosts::new());
    let mut client = Client::start(hosts.clone()).await;
    let setup = json!({"cwd": format!("{}/../src/.", cwd()), "mcpServers": []});
    client.call("session/new", setup).await.1.unwrap();
    client.update().await;
    assert_eq!(hosts.requests()[0].cwd, Path::new(&elsewhere()));

    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(elsewhere(), &link).unwrap();
    let setup = json!({"cwd": link, "mcpServers": []});
    client.call("session/new", setup).await.1.unwrap();
    client.update().await;
    assert_eq!(hosts.requests()[1].cwd, Path::new(&elsewhere()));
    // As the system reads it: the parent of what the link points at.
    let setup = json!({"cwd": link.join(".."), "mcpServers": []});
    client.call("session/new", setup).await.1.unwrap();
    client.update().await;
    assert_eq!(hosts.requests()[2].cwd, Path::new(&started_in()));
    let listed = client.call("session/list", json!({"cwd": link})).await.1;
    assert_eq!(listed.unwrap()["sessions"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_session_opens_again_only_in_its_own_folder() {
    let hosts = Arc::new(ScriptedHosts::new());
    hosts.push_text("still here");
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    for method in ["session/load", "session/resume"] {
        let setup = json!({"sessionId": session, "cwd": elsewhere(), "mcpServers": []});
        let (_, answer) = client.call(method, setup).await;
        assert_eq!(answer.unwrap_err()["code"], -32602, "{method}");
    }
    // Nothing was opened, and the session is as open as it was.
    assert_eq!(hosts.requests().len(), 1);
    assert!(!hosts.host(0).unwrap().is_closed());
    let (_, answer) = client.call("session/prompt", said(&session, "hi")).await;
    assert_eq!(answer.unwrap()["stopReason"], "end_turn");
}

/// Hosts whose logs wait to be read, and a session with one turn in its log.
async fn slow_log() -> (Arc<Odd>, Arc<Notify>, Client, String) {
    let gate = Arc::new(Notify::new());
    let hosts = Arc::new(Odd {
        history: Some(gate.clone()),
        ..Odd::default()
    });
    hosts.inner.push_text("one");
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let (_, answer) = client.call("session/prompt", said(&session, "go")).await;
    answer.unwrap();
    (hosts, gate, client, session)
}

#[tokio::test]
async fn what_happens_after_the_log_was_read_is_told() {
    let (hosts, gate, mut client, session) = slow_log().await;
    let setup = Client::setup_of(&session);
    let resume = client.send("session/resume", setup).await;
    hosts.entered.notified().await;
    let sink = hosts.inner.requests()[1].sink.clone();
    let reply = |text: &str| EventKind::AssistantMessage {
        response: ModelResponse {
            message: Message::new(Role::Assistant, vec![ContentBlock::text(text)]),
            stop: StopReason::EndTurn,
            usage: Usage::default(),
            model: "scripted-model".into(),
            provider: "scripted".into(),
            id: None,
        },
    };
    sink(&Event::new(1, reply("in the log")));
    sink(&Event::new(1000, reply("after it")));
    gate.notify_one();
    let (before, answer) = client.answer(resume).await;
    assert!(before.is_empty(), "{before:?}");
    answer.unwrap();
    assert_eq!(client.update().await.1["content"]["text"], "after it");
    let (_, next) = client.update().await;
    assert_eq!(next["sessionUpdate"], "available_commands_update");
}

#[tokio::test]
async fn a_question_waits_until_the_client_knows_the_session() {
    let (hosts, gate, mut client, session) = slow_log().await;
    let setup = Client::setup_of(&session);
    let resume = client.send("session/resume", setup).await;
    hosts.entered.notified().await;
    let approver = hosts.inner.requests()[1].approver.clone();
    let input = json!({"command": "ls"});
    let request = PermissionRequest::new("Bash", "Bash ls", AccessKind::Execute, input);
    let asked = async { approver.ask(&request).await };
    let answers = async {
        // The question is already waiting when the log is let go.
        gate.notify_one();
        let (_, answer) = client.answer(resume).await;
        answer.unwrap();
        loop {
            let message = client.read().await;
            if message["method"] == "session/request_permission" {
                assert_eq!(message["params"]["sessionId"], session.as_str());
                let yes = json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}});
                client.reply(&message["id"], yes).await;
                break;
            }
        }
    };
    let (answer, ()) = tokio::join!(biased; asked, answers);
    assert!(answer.allowed());
}
