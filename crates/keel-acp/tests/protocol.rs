//! The connection itself: hello, errors, goodbye.
// clippy.toml lets test functions unwrap; the helpers beside them need this.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Client, cwd, said};
use keel_core::event::EventKind;
use keel_core::testing::{HostStep, ScriptedHosts, ScriptedTurn};
use serde_json::{Value, json};
use std::sync::Arc;

fn code(answer: Result<Value, Value>) -> i64 {
    answer.unwrap_err()["code"].as_i64().unwrap()
}

#[tokio::test]
async fn initialize_says_what_keel_can_do() {
    let mut client = Client::connect(Arc::new(ScriptedHosts::new()));
    // A client from the future is answered with the version keel speaks.
    let (_, answer) = client
        .call(
            "initialize",
            json!({"protocolVersion": 2, "clientInfo": {"name": "editor", "version": "1"}}),
        )
        .await;
    assert_eq!(
        answer.unwrap(),
        json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
                "mcpCapabilities": {"http": true, "sse": false},
                "sessionCapabilities": {"list": {}, "resume": {}, "close": {}},
            },
            "agentInfo": {"name": "keel", "version": "1.2.3"},
            "authMethods": [],
        })
    );
    let (_, answer) = client
        .call("authenticate", json!({"methodId": "none"}))
        .await;
    assert_eq!(answer.unwrap(), json!({}));
}

#[tokio::test]
async fn nothing_comes_before_initialize() {
    let hosts = Arc::new(ScriptedHosts::new());
    let mut client = Client::connect(hosts.clone());
    let (_, answer) = client
        .call("session/new", json!({"cwd": cwd(), "mcpServers": []}))
        .await;
    assert_eq!(code(answer), -32600);
    assert!(hosts.requests().is_empty());
}

#[tokio::test]
async fn an_unknown_method_is_not_found() {
    let mut client = Client::start(Arc::new(ScriptedHosts::new())).await;
    for method in ["session/fly", "session/delete", "_example.com/x"] {
        let (_, answer) = client.call(method, json!({})).await;
        assert_eq!(code(answer), -32601, "{method}");
    }
    // A notification nobody knows is dropped, and the connection lives.
    client.notify("_example.com/opened", json!({})).await;
    client.notify("session/cancel", json!("odd")).await;
    client.open().await;
}

#[tokio::test]
async fn parameters_of_the_wrong_shape_are_invalid() {
    let hosts = Arc::new(ScriptedHosts::new());
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let cases = [
        ("initialize", json!({})),
        ("authenticate", json!({})),
        ("session/new", json!({"cwd": 7, "mcpServers": []})),
        ("session/new", json!({"cwd": "project", "mcpServers": []})),
        (
            "session/new",
            json!({"cwd": cwd(), "mcpServers": [{"name": "x"}]}),
        ),
        (
            "session/new",
            json!({"cwd": cwd(), "mcpServers": [], "systemPrompt":
                {"mode": "append", "content": [{"type": "text", "text": "x"}]}}),
        ),
        ("session/load", json!({"cwd": cwd(), "mcpServers": []})),
        ("session/prompt", json!({"sessionId": session})),
        (
            "session/prompt",
            json!({"sessionId": session, "prompt": []}),
        ),
        (
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text"}]}),
        ),
        ("session/set_mode", json!({"sessionId": session})),
        // No such folder, and one that is a file.
        (
            "session/new",
            json!({"cwd": format!("{}/none", cwd()), "mcpServers": []}),
        ),
        (
            "session/new",
            json!({"cwd": format!("{}/protocol.rs", cwd()), "mcpServers": []}),
        ),
        ("session/list", json!({"cursor": "never given"})),
        ("session/list", json!({"cwd": "project"})),
    ];
    for (method, params) in cases {
        let (_, answer) = client.call(method, params.clone()).await;
        assert_eq!(code(answer), -32602, "{method} {params}");
    }
    assert_eq!(hosts.requests().len(), 1);
}

#[tokio::test]
async fn an_unknown_session_is_named() {
    let mut client = Client::start(Arc::new(ScriptedHosts::new())).await;
    for id in ["0199-nobody", "../../etc/passwd"] {
        let cases = [
            ("session/prompt", said(id, "hi")),
            (
                "session/set_mode",
                json!({"sessionId": id, "modeId": "plan"}),
            ),
            (
                "session/load",
                json!({"sessionId": id, "cwd": cwd(), "mcpServers": []}),
            ),
            ("session/resume", json!({"sessionId": id, "cwd": cwd()})),
        ];
        for (method, params) in cases {
            let error = client.call(method, params).await.1.unwrap_err();
            assert_eq!(error["code"], -32002, "{method}");
            assert_eq!(error["data"]["sessionId"], id, "{method}");
        }
        let (_, closed) = client.call("session/close", json!({"sessionId": id})).await;
        assert_eq!(closed.unwrap(), json!({}));
    }
}

#[tokio::test]
async fn a_line_that_is_no_message_is_answered() {
    let mut client = Client::start(Arc::new(ScriptedHosts::new())).await;
    client.line("{oops").await;
    let answer = client.read().await;
    assert_eq!(answer["id"], Value::Null);
    assert_eq!(answer["error"]["code"], -32700);
    client.open().await;
}

#[tokio::test]
async fn closing_the_input_closes_every_session() {
    let hosts = Arc::new(ScriptedHosts::new());
    hosts.push_turn(ScriptedTurn::steps(
        vec![
            HostStep::Emit(EventKind::TextDelta {
                text: "working".into(),
            }),
            HostStep::WaitCancel,
        ],
        "",
    ));
    let mut client = Client::start(hosts.clone()).await;
    let one = client.open().await;
    client.open().await;
    client.say(&one, "go").await;
    client.update().await;
    client.leave().await.unwrap();
    assert_eq!(hosts.hosts().len(), 2);
    assert!(hosts.hosts().iter().all(|h| h.is_closed()));
}

#[tokio::test]
async fn what_was_asked_just_before_the_end_is_answered() {
    let hosts = Arc::new(ScriptedHosts::new());
    let waits = ScriptedTurn::steps(vec![HostStep::WaitCancel], "");
    hosts.push_turn(waits);
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let prompt = client.say(&session, "go").await;
    let mode = json!({"sessionId": session, "modeId": "plan"});
    let mode = client.send("session/set_mode", mode).await;
    let list = client.send("session/list", json!({})).await;
    let new = json!({"cwd": cwd(), "mcpServers": []});
    let new = client.send("session/new", new).await;
    let (last, served) = client.finish().await;
    served.unwrap();
    let answer = |id: u64| {
        let found = last
            .iter()
            .find(|m| m["id"] == id && m.get("method").is_none());
        found.unwrap_or_else(|| panic!("no answer to {id} in {last:?}"))
    };
    assert_eq!(answer(prompt)["result"]["stopReason"], "cancelled");
    assert_eq!(answer(mode)["result"], json!({}));
    assert!(answer(list)["result"]["sessions"].is_array());
    // Opened in time or not, it does not stay open.
    let new = answer(new);
    assert!(new["result"].is_object() || new["error"]["code"] == -32002);
    assert!(hosts.hosts().iter().all(|h| h.is_closed()));
}
