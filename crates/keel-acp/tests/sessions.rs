//! Opening, loading, listing and closing sessions, their modes, and several
//! at once.
// clippy.toml lets test functions unwrap; the helpers beside them need this.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::odd::Odd;
use common::{Client, cwd, elsewhere, kinds, said, started_in};
use keel_core::event::EventKind;
use keel_core::ext::CommandInfo;
use keel_core::host::{HostError, OpenFrom, SessionHost};
use keel_core::message::{ContentBlock, Message, Role};
use keel_core::permission::PermissionMode;
use keel_core::provider::{ModelResponse, StopReason, Usage};
use keel_core::testing::{HostStep, ScriptedHosts, ScriptedTurn};
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Notify;

#[tokio::test]
async fn a_new_session_gets_the_clients_folder_and_servers() {
    let hosts = Arc::new(ScriptedHosts::new());
    hosts.set_commands(vec![
        CommandInfo {
            name: "review".into(),
            description: "Look over the changes".into(),
            argument_hint: Some("<file>".into()),
        },
        CommandInfo {
            name: "docs:fix".into(),
            description: "Fix the docs".into(),
            argument_hint: None,
        },
    ]);
    let mut client = Client::start(hosts.clone()).await;
    let (before, answer) = client
        .call(
            "session/new",
            json!({"cwd": cwd(), "mcpServers": [
                {"name": "files", "command": "/bin/files", "args": ["--stdio"],
                 "env": [{"name": "TOKEN", "value": "abc"}]},
                {"type": "http", "name": "api", "url": "https://api.example.com/mcp",
                 "headers": []},
            ]}),
        )
        .await;
    // Nothing about a session the client does not know yet.
    assert!(before.is_empty());
    let answer = answer.unwrap();
    let host = hosts.host(0).unwrap();
    assert_eq!(answer["sessionId"], host.id().as_str());
    assert_eq!(answer["modes"]["currentModeId"], "default");
    assert_eq!(answer["modes"]["availableModes"][1]["id"], "acceptEdits");

    let (session, update) = client.update().await;
    assert_eq!(session, host.id().as_str());
    assert_eq!(
        update,
        json!({"sessionUpdate": "available_commands_update", "availableCommands": [
            {"name": "review", "description": "Look over the changes", "input": {"hint": "<file>"}},
            {"name": "docs:fix", "description": "Fix the docs"},
        ]})
    );

    let request = &hosts.requests()[0];
    assert_eq!(request.cwd, Path::new(&cwd()));
    assert_eq!(request.from, OpenFrom::New);
    assert_eq!(request.mcp_servers["files"].env["TOKEN"], "abc");
    assert_eq!(request.mcp_servers["api"].kind.as_deref(), Some("http"));
    // `${NAME}` in what a client sends is text.
    assert!(request.mcp_servers.values().all(|server| server.literal));
}

#[tokio::test]
async fn a_factory_that_refuses_is_an_error() {
    let hosts = Arc::new(ScriptedHosts::new());
    hosts.refuse_next_open(HostError::Failed("no such model".into()));
    let mut client = Client::start(hosts.clone()).await;
    // No folder named: the one keel was started with.
    let (_, answer) = client.call("session/new", json!({})).await;
    let error = answer.unwrap_err();
    assert_eq!(error["code"], -32603);
    assert_eq!(error["message"], "no such model");
    assert_eq!(hosts.requests()[0].cwd, Path::new(&started_in()));
    client.open().await;
}

/// A turn that thinks, runs a command and answers, as a log holds it.
fn logged_turn() -> ScriptedTurn {
    let reply = |content: Vec<ContentBlock>, stop| EventKind::AssistantMessage {
        response: ModelResponse {
            message: Message::new(Role::Assistant, content),
            stop,
            usage: Usage::default(),
            model: "scripted-model".into(),
            provider: "scripted".into(),
            id: None,
        },
    };
    let events = vec![
        EventKind::TextDelta {
            text: "Look".into(),
        },
        reply(
            vec![
                ContentBlock::Thinking {
                    thinking: "a listing".into(),
                    signature: None,
                },
                ContentBlock::text("Looking"),
                ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "Bash".into(),
                    input: json!({"command": "ls"}),
                },
            ],
            StopReason::ToolUse,
        ),
        EventKind::ToolStarted {
            call_id: "t1".into(),
            name: "Bash".into(),
            input: json!({"command": "ls"}),
            description: "Bash ls".into(),
        },
        EventKind::ToolFinished {
            call_id: "t1".into(),
            name: "Bash".into(),
            is_error: false,
            duration_ms: 2,
            display: None,
        },
        EventKind::ToolResults {
            message: Message::new(
                Role::User,
                vec![ContentBlock::tool_result("t1", "a.rs", false)],
            ),
        },
        reply(vec![ContentBlock::text("One file")], StopReason::EndTurn),
    ];
    ScriptedTurn::steps(events.into_iter().map(HostStep::Emit).collect(), "One file")
}

#[tokio::test]
async fn load_replays_the_history_before_it_answers() {
    let hosts = Arc::new(ScriptedHosts::new());
    hosts.push_turn(logged_turn());
    let mut first = Client::start(hosts.clone()).await;
    let session = first.open().await;
    first
        .call("session/prompt", said(&session, "what is here"))
        .await
        .1
        .unwrap();
    first.leave().await.unwrap();

    let mut client = Client::start(hosts.clone()).await;
    let setup = json!({"sessionId": session, "cwd": cwd(), "mcpServers": []});
    let (updates, answer) = client.call("session/load", setup.clone()).await;
    let answer = answer.unwrap();
    assert!(answer.get("sessionId").is_none());
    assert_eq!(answer["modes"]["currentModeId"], "default");
    assert_eq!(
        kinds(&updates),
        [
            "user_message_chunk",
            "agent_thought_chunk",
            "agent_message_chunk",
            "tool_call",
            "tool_call_update",
            "tool_call_update",
            "tool_call_update",
            "agent_message_chunk"
        ]
    );
    assert_eq!(updates[0]["content"]["text"], "what is here");
    assert_eq!(updates[2]["content"]["text"], "Looking");
    assert_eq!(updates[4]["title"], "Bash ls");
    assert_eq!(updates[6]["status"], "completed");
    assert!(updates[6]["content"].to_string().contains("a.rs"));
    assert_eq!(updates[7]["content"]["text"], "One file");
    assert_ne!(updates[2]["messageId"], updates[7]["messageId"]);
    let (_, commands) = client.update().await;
    assert_eq!(commands["sessionUpdate"], "available_commands_update");

    // It goes on from there, and a resume brings it back without the replay.
    hosts.push_text("more");
    let (updates, _) = client.call("session/prompt", said(&session, "go on")).await;
    assert_eq!(updates[0]["content"]["text"], "more");
    let (updates, answer) = client.call("session/resume", setup).await;
    assert!(updates.is_empty());
    assert!(answer.unwrap()["modes"].is_object());
    // The engine it replaced was closed first.
    assert!(hosts.host(1).unwrap().is_closed());
    assert!(!hosts.host(2).unwrap().is_closed());
}

#[tokio::test]
async fn a_replay_leaves_out_what_was_rewound() {
    let hosts = Arc::new(ScriptedHosts::new());
    hosts.push_text("one");
    hosts.push_text("two");
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    for text in ["first", "second"] {
        client
            .call("session/prompt", said(&session, text))
            .await
            .1
            .unwrap();
    }
    hosts.host(0).unwrap().rewind(2, false).await.unwrap();
    let setup = json!({"sessionId": session, "cwd": cwd(), "mcpServers": []});
    let (updates, _) = client.call("session/load", setup).await;
    assert_eq!(kinds(&updates), ["user_message_chunk"]);
    assert_eq!(updates[0]["content"]["text"], "first");
}

#[tokio::test]
async fn set_mode_changes_it_but_never_to_bypass() {
    let hosts = Arc::new(ScriptedHosts::new());
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let mode = |mode: &str| json!({"sessionId": session, "modeId": mode});
    let (updates, answer) = client.call("session/set_mode", mode("plan")).await;
    assert_eq!(answer.unwrap(), json!({}));
    assert_eq!(
        updates,
        [json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"})]
    );
    for refused in ["bypassPermissions", "bypass", "yolo"] {
        let (_, answer) = client.call("session/set_mode", mode(refused)).await;
        assert_eq!(answer.unwrap_err()["code"], -32602);
    }
    assert_eq!(hosts.host(0).unwrap().modes(), [PermissionMode::Plan]);
}

#[tokio::test]
async fn two_sessions_run_side_by_side_and_each_takes_one_prompt() {
    let hosts = Arc::new(ScriptedHosts::new());
    let waits = |text: &str| {
        let started = HostStep::Emit(EventKind::TextDelta { text: text.into() });
        ScriptedTurn::steps(vec![started, HostStep::WaitCancel], "")
    };
    hosts.push_turn(waits("one"));
    hosts.push_turn(waits("two"));
    let mut client = Client::start(hosts).await;
    let (a, b) = (client.open().await, client.open().await);
    assert_ne!(a, b);

    let on_a = client.say(&a, "go").await;
    let (session, update) = client.update().await;
    assert_eq!(
        (session.as_str(), &update["content"]["text"]),
        (&*a, &json!("one"))
    );
    let on_b = client.say(&b, "go").await;
    let (session, update) = client.update().await;
    assert_eq!(
        (session.as_str(), &update["content"]["text"]),
        (&*b, &json!("two"))
    );

    let (_, answer) = client.call("session/prompt", said(&a, "and?")).await;
    let error = answer.unwrap_err();
    assert_eq!(error["code"], 409);
    assert!(error["message"].as_str().unwrap().contains("busy"));
    // Loading it now would put a second engine on its log.
    let setup = json!({"sessionId": a, "cwd": cwd(), "mcpServers": []});
    let (_, answer) = client.call("session/load", setup).await;
    assert_eq!(answer.unwrap_err()["code"], 409);

    client
        .notify("session/cancel", json!({"sessionId": a}))
        .await;
    assert_eq!(
        client.answer(on_a).await.1.unwrap()["stopReason"],
        "cancelled"
    );
    client
        .notify("session/cancel", json!({"sessionId": b}))
        .await;
    assert_eq!(
        client.answer(on_b).await.1.unwrap()["stopReason"],
        "cancelled"
    );
}

#[tokio::test]
async fn close_ends_the_turn_and_then_the_session() {
    let hosts = Arc::new(ScriptedHosts::new());
    hosts.push_turn(ScriptedTurn::steps(
        vec![
            HostStep::Emit(EventKind::TextDelta { text: "…".into() }),
            HostStep::WaitCancel,
        ],
        "",
    ));
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let prompt = client.say(&session, "go").await;
    client.update().await;
    let close = client
        .send("session/close", json!({"sessionId": session}))
        .await;
    assert_eq!(
        client.answer(prompt).await.1.unwrap()["stopReason"],
        "cancelled"
    );
    assert_eq!(client.answer(close).await.1.unwrap(), json!({}));
    assert!(hosts.host(0).unwrap().is_closed());
    let (_, answer) = client.call("session/prompt", said(&session, "go")).await;
    assert_eq!(answer.unwrap_err()["code"], -32002);
}

#[tokio::test]
async fn list_gives_the_stored_sessions_in_pages() {
    let hosts = Arc::new(ScriptedHosts::new());
    let mut client = Client::start(hosts).await;
    let mut opened = Vec::new();
    for _ in 0..101 {
        opened.push(client.open().await);
    }
    let elsewhere = json!({"cwd": elsewhere(), "mcpServers": []});
    client.call("session/new", elsewhere).await.1.unwrap();
    client.update().await;

    let first = client
        .call("session/list", json!({"cwd": cwd()}))
        .await
        .1
        .unwrap();
    let sessions = first["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 100);
    assert_eq!(sessions[0], json!({"sessionId": opened[100], "cwd": cwd()}));
    let next = json!({"cwd": cwd(), "cursor": first["nextCursor"]});
    let second = client.call("session/list", next).await.1.unwrap();
    assert_eq!(
        second,
        json!({"sessions": [{"sessionId": opened[0], "cwd": cwd()}]})
    );

    let none = client
        .call("session/list", json!({"cwd": "/nowhere"}))
        .await
        .1
        .unwrap();
    assert_eq!(none, json!({"sessions": []}));
}

#[tokio::test]
async fn usage_and_words_from_the_opening_follow_the_answer() {
    let hosts = Arc::new(Odd {
        window: 32_768,
        warning: Some("the folder is too big to checkpoint"),
        ..Odd::default()
    });
    let mut client = Client::start(hosts).await;
    let setup = json!({"cwd": cwd(), "mcpServers": []});
    let (before, answer) = client.call("session/new", setup).await;
    assert!(before.is_empty());
    answer.unwrap();
    assert!(client.update().await.1.to_string().contains("too big"));
    let (_, commands) = client.update().await;
    assert_eq!(commands["sessionUpdate"], "available_commands_update");
    assert_eq!(
        client.update().await.1,
        json!({"sessionUpdate": "usage_update", "used": 1200, "size": 32768,
               "cost": {"amount": 0.045, "currency": "USD"}})
    );
}

#[tokio::test]
async fn bypass_is_offered_only_to_a_session_that_opened_in_it() {
    let hosts = Arc::new(Odd {
        bypass: true,
        ..Odd::default()
    });
    let mut client = Client::start(hosts).await;
    let setup = json!({"cwd": cwd(), "mcpServers": []});
    let answer = client.call("session/new", setup).await.1.unwrap();
    let modes = &answer["modes"];
    assert_eq!(modes["currentModeId"], "bypassPermissions");
    assert_eq!(modes["availableModes"][4]["id"], "bypassPermissions");
    // Out of it, and back to where the user had it.
    for mode in ["plan", "bypassPermissions"] {
        let change = json!({"sessionId": answer["sessionId"], "modeId": mode});
        client.call("session/set_mode", change).await.1.unwrap();
    }
}

#[tokio::test]
async fn a_prompt_waits_for_the_mode_asked_for_before_it() {
    let gate = Arc::new(Notify::new());
    let hosts = Arc::new(Odd {
        mode: Some(gate.clone()),
        ..Odd::default()
    });
    hosts.inner.push_text("planned");
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let mode = json!({"sessionId": session, "modeId": "plan"});
    let mode = client.send("session/set_mode", mode).await;
    let prompt = client.say(&session, "plan it").await;
    // Both requests were taken up by the time a third is answered.
    let third = client.call("authenticate", json!({"methodId": "x"})).await;
    third.1.unwrap();
    assert!(hosts.order.lock().unwrap().is_empty());
    gate.notify_one();
    client.answer(mode).await.1.unwrap();
    client.answer(prompt).await.1.unwrap();
    assert_eq!(*hosts.order.lock().unwrap(), ["mode", "prompt"]);
}

#[tokio::test]
async fn a_session_that_opens_after_the_client_left_is_closed() {
    let gate = Arc::new(Notify::new());
    let hosts = Arc::new(Odd {
        opening: Some(gate.clone()),
        ..Odd::default()
    });
    let mut client = Client::start(hosts.clone()).await;
    client
        .send("session/new", json!({"cwd": cwd(), "mcpServers": []}))
        .await;
    hosts.entered.notified().await;
    let left = tokio::spawn(client.leave());
    gate.notify_one();
    left.await.unwrap().unwrap();
    assert!(hosts.inner.host(0).unwrap().is_closed());
}
