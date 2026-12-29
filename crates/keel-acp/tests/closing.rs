//! What a session may still say and ask once it is closed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Client;
use keel_core::event::{Event, EventKind};
use keel_core::permission::PermissionRequest;
use keel_core::testing::ScriptedHosts;
use keel_core::tool::AccessKind;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

fn question() -> PermissionRequest {
    let input = json!({"command": "ls"});
    PermissionRequest::new("Bash", "Bash ls", AccessKind::Execute, input)
}

#[tokio::test]
async fn nothing_is_said_about_a_closed_session() {
    let hosts = Arc::new(ScriptedHosts::new());
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let (_, closed) = client
        .call("session/close", json!({"sessionId": session}))
        .await;
    closed.unwrap();
    // What the engine started in the background may outlive the close.
    let late = EventKind::Warning {
        text: "late".into(),
    };
    (hosts.requests()[0].sink)(&Event::new(1, late));
    let (updates, _) = client.call("session/list", json!({})).await;
    assert!(updates.is_empty(), "{updates:?}");
}

#[tokio::test]
async fn a_closed_session_asks_the_user_nothing() {
    let hosts = Arc::new(ScriptedHosts::new());
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let (_, closed) = client
        .call("session/close", json!({"sessionId": session}))
        .await;
    closed.unwrap();
    let approver = hosts.requests()[0].approver.clone();
    let request = question();
    tokio::select! {
        answer = approver.ask(&request) => assert!(!answer.allowed()),
        message = client.read() => panic!("the client was asked: {message}"),
    }
}

#[tokio::test]
async fn closing_settles_a_question_asked_outside_a_turn() {
    let hosts = Arc::new(ScriptedHosts::new());
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let approver = hosts.requests()[0].approver.clone();
    let asked = tokio::spawn(async move { approver.ask(&question()).await });
    let (question, _) = client.question().await;
    let close = client
        .send("session/close", json!({"sessionId": session}))
        .await;
    // The client is told, so that it takes the question off the screen.
    let over = client.read().await;
    assert_eq!(over["method"], "$/cancel_request");
    assert_eq!(over["params"]["requestId"], question);
    let (_, closed) = client.answer(close).await;
    closed.unwrap();
    // The limit only ends a test that would hang.
    let answer = tokio::time::timeout(Duration::from_secs(5), asked).await;
    let answer = answer.expect("the question is settled with its session");
    assert!(!answer.unwrap().allowed());
}

#[tokio::test]
async fn an_engine_that_was_replaced_is_silent() {
    let hosts = Arc::new(ScriptedHosts::new());
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let setup = Client::setup_of(&session);
    client.call("session/resume", setup).await.1.unwrap();
    client.update().await;
    let old = &hosts.requests()[0];
    let late = EventKind::Warning {
        text: "late".into(),
    };
    (old.sink)(&Event::new(1, late));
    assert!(!old.approver.ask(&question()).await.allowed());
    let (updates, _) = client.call("session/list", json!({})).await;
    assert!(updates.is_empty(), "{updates:?}");
}
