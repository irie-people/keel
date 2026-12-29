//! Proof 4: `keel acp` as a child process.

use crate::lab::{Lab, Running};
use serde_json::{Value, json};

/// An editor on the other end of a `keel acp`.
struct Editor {
    keel: Running,
    next: u64,
}

impl Editor {
    async fn start(lab: &Lab) -> Self {
        let mut editor = Self {
            keel: lab.start(&["acp", "--permission-mode", "default"]),
            next: 0,
        };
        let id = editor
            .send(
                "initialize",
                json!({"protocolVersion": 1, "clientCapabilities": {}}),
            )
            .await;
        let (_, hello) = editor.answer(id).await;
        assert_eq!(hello["protocolVersion"], 1, "{hello}");
        assert_eq!(hello["agentCapabilities"]["loadSession"], true);
        editor
    }

    async fn write(&mut self, message: Value) {
        self.keel.send(&format!("{message}\n")).await;
    }

    async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    async fn read(&mut self) -> Value {
        let line = self.keel.line().await;
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line}"))
    }

    /// The updates that came before the answer to `id`, and its result.
    async fn answer(&mut self, id: u64) -> (Vec<Value>, Value) {
        let mut updates = Vec::new();
        loop {
            let message = self.read().await;
            if message["method"] == "session/update" {
                updates.push(message["params"]["update"].clone());
                continue;
            }
            assert_eq!(message["id"], id, "{message}");
            assert!(message.get("error").is_none(), "{message}");
            return (updates, message["result"].clone());
        }
    }

    /// The next permission question: its id and what it asks.
    async fn question(&mut self) -> (Value, Value) {
        loop {
            let message = self.read().await;
            if message["method"] == "session/request_permission" {
                return (message["id"].clone(), message["params"].clone());
            }
            assert_eq!(message["method"], "session/update", "{message}");
        }
    }

    async fn leave(mut self) {
        self.keel.close();
        self.keel.wait().await.ok();
    }
}

fn said(updates: &[Value], kind: &str) -> String {
    updates
        .iter()
        .filter(|u| u["sessionUpdate"] == kind)
        .filter_map(|u| u["content"]["text"].as_str())
        .collect()
}

fn prompt(session: &str, text: &str) -> Value {
    json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]})
}

#[tokio::test]
async fn proof_4_acp_asks_cancels_and_loads_again() {
    let lab = Lab::new().await;
    let cwd = lab.project.to_str().unwrap();
    let mut editor = Editor::start(&lab).await;
    let id = editor
        .send("session/new", json!({"cwd": cwd, "mcpServers": []}))
        .await;
    let (_, opened) = editor.answer(id).await;
    let session = opened["sessionId"].as_str().unwrap().to_string();

    lab.model.call(
        "Write",
        json!({"file_path": "asked.txt", "content": "granted\n"}),
    );
    lab.model.text("ACP-WRITTEN");
    let turn = editor
        .send("session/prompt", prompt(&session, "ACP-WRITE-IT"))
        .await;
    let (question, asked) = editor.question().await;
    assert!(!lab.path("asked.txt").exists(), "written before the yes");
    let option = asked["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["kind"] == "allow_once")
        .unwrap_or_else(|| panic!("no allow_once in {asked}"))["optionId"]
        .clone();
    editor
        .write(json!({"jsonrpc": "2.0", "id": question,
            "result": {"outcome": {"outcome": "selected", "optionId": option}}}))
        .await;
    let (updates, ended) = editor.answer(turn).await;
    assert_eq!(ended["stopReason"], "end_turn", "{ended}");
    assert_eq!(lab.read("asked.txt"), "granted\n");
    assert!(said(&updates, "agent_message_chunk").contains("ACP-WRITTEN"));

    // A turn cancelled while the model's answer is on its way.
    let held = lab.model.held("NEVER-SEEN");
    let turn = editor
        .send("session/prompt", prompt(&session, "ACP-WAIT"))
        .await;
    lab.model.asked(3).await;
    editor
        .write(json!({"jsonrpc": "2.0", "method": "session/cancel",
            "params": {"sessionId": session}}))
        .await;
    let (updates, ended) = editor.answer(turn).await;
    assert_eq!(ended["stopReason"], "cancelled", "{ended}");
    assert!(!said(&updates, "agent_message_chunk").contains("NEVER-SEEN"));
    drop(held);
    editor.leave().await;

    let mut editor = Editor::start(&lab).await;
    let id = editor
        .send(
            "session/load",
            json!({"sessionId": session, "cwd": cwd, "mcpServers": []}),
        )
        .await;
    let (history, _) = editor.answer(id).await;
    let users = said(&history, "user_message_chunk");
    assert!(
        users.contains("ACP-WRITE-IT") && users.contains("ACP-WAIT"),
        "{history:#?}"
    );
    assert!(said(&history, "agent_message_chunk").contains("ACP-WRITTEN"));
    assert!(
        history.iter().any(|u| u["sessionUpdate"] == "tool_call"),
        "{history:#?}"
    );
    editor.leave().await;
}
