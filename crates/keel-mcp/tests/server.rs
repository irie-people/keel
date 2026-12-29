//! `keel mcp` as a protocol: both generations, the tool list, what is refused.
// Helpers outside a `#[test]` unwrap too.
#![allow(clippy::unwrap_used)]

mod server_support;

use keel_core::rpc::RpcError;
use keel_core::testing::ScriptedHosts;
use keel_core::util::estimate_tokens;
use keel_mcp::{McpServeError, serve};
use serde_json::{Value, json};
use server_support::{Folder, connect, endless, folder, initialized, meta, options};
use std::sync::Arc;
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};
use tokio::task::JoinHandle;

#[tokio::test]
async fn a_legacy_client_initializes_and_lists_the_tools() {
    let caller = connect();
    let hello = caller
        .request("initialize", json!({"protocolVersion": "2025-06-18"}))
        .await
        .unwrap();
    assert_eq!(hello["protocolVersion"], "2025-06-18");
    assert_eq!(hello["capabilities"], json!({"tools": {}}));
    assert_eq!(
        hello["serverInfo"],
        json!({"name": "keel", "version": "1.2.3"})
    );
    caller
        .peer
        .notify("notifications/initialized", Value::Null)
        .unwrap();
    let listed = caller.request("tools/list", Value::Null).await.unwrap();
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["launch", "send", "wait", "read", "stop"]);
    assert!(listed.get("resultType").is_none());
    caller.hang_up().await;
}

#[tokio::test]
async fn an_unknown_legacy_version_is_answered_with_the_newest() {
    let caller = connect();
    let hello = caller
        .request("initialize", json!({"protocolVersion": "1999-01-01"}))
        .await
        .unwrap();
    assert_eq!(hello["protocolVersion"], "2025-11-25");
    caller.hang_up().await;
}

#[tokio::test]
async fn a_modern_client_needs_no_handshake() {
    let caller = connect();
    let about = caller
        .request("server/discover", json!({"_meta": meta("2026-07-28")}))
        .await
        .unwrap();
    assert_eq!(about["supportedVersions"], json!(["2026-07-28"]));
    assert_eq!(about["capabilities"], json!({"tools": {}}));
    assert_eq!(about["resultType"], "complete");
    assert_eq!(about["cacheScope"], "public");
    assert!(about["ttlMs"].is_u64());
    assert_eq!(
        about["_meta"]["io.modelcontextprotocol/serverInfo"]["version"],
        "1.2.3"
    );
    let listed = caller
        .request("tools/list", json!({"_meta": meta("2026-07-28")}))
        .await
        .unwrap();
    assert_eq!(listed["tools"].as_array().unwrap().len(), 5);
    assert_eq!(listed["resultType"], "complete");
    assert!(listed["ttlMs"].is_u64());

    caller.hosts.push_text("done");
    let called = caller
        .request(
            "tools/call",
            json!({"_meta": meta("2026-07-28"), "name": "launch", "arguments": {"prompt": "go"}}),
        )
        .await
        .unwrap();
    assert_eq!(called["resultType"], "complete");
    assert_eq!(called["isError"], false);
    caller.hang_up().await;
}

#[tokio::test]
async fn a_version_not_served_names_the_one_that_is() {
    let caller = connect();
    let error = caller
        .request("tools/list", json!({"_meta": meta("1900-01-01")}))
        .await
        .unwrap_err();
    assert_eq!(error.code, -32022);
    assert_eq!(
        error.data,
        Some(json!({"supported": ["2026-07-28"], "requested": "1900-01-01"}))
    );
    caller.hang_up().await;
}

#[tokio::test]
async fn the_five_specs_stay_within_400_tokens() {
    let caller = initialized().await;
    let listed = caller.request("tools/list", json!({})).await.unwrap();
    let tokens = estimate_tokens(&listed["tools"].to_string());
    assert!(tokens <= 400, "{tokens} tokens");
    caller.hang_up().await;
}

#[tokio::test]
async fn ping_is_answered_and_other_methods_are_not_found() {
    let caller = connect();
    assert_eq!(caller.request("ping", Value::Null).await, Ok(json!({})));
    for method in ["resources/list", "prompts/list", "subscriptions/listen"] {
        let error = caller.request(method, json!({})).await.unwrap_err();
        assert_eq!(error.code, RpcError::METHOD_NOT_FOUND, "{method}");
    }
    let error = caller
        .request("initialize", json!({"_meta": meta("2026-07-28")}))
        .await
        .unwrap_err();
    assert_eq!(error.code, RpcError::METHOD_NOT_FOUND);
    caller.hang_up().await;
}

#[tokio::test]
async fn parameters_of_the_wrong_shape_are_invalid() {
    // Bare requests mean nothing until a client has said which era it is.
    let early = connect();
    let error = early.request("tools/list", json!({})).await.unwrap_err();
    assert_eq!(error.code, RpcError::INVALID_PARAMS);
    early.hang_up().await;

    let caller = initialized().await;
    let bad = [
        ("initialize", json!({})),
        ("tools/list", json!([1])),
        ("tools/list", json!({"cursor": "next"})),
        ("tools/call", json!({})),
        ("tools/call", json!({"name": 3})),
        ("tools/call", json!({"name": "wait", "arguments": "x"})),
        ("tools/call", json!({"name": "teleport", "arguments": {}})),
        (
            "tools/list",
            json!({"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28"}}),
        ),
    ];
    for (method, params) in bad {
        let error = caller.request(method, params.clone()).await.unwrap_err();
        assert_eq!(error.code, RpcError::INVALID_PARAMS, "{method} {params}");
    }
    caller.hang_up().await;
}

#[tokio::test]
async fn bad_tool_arguments_are_a_failed_call() {
    let caller = initialized().await;
    for (name, arguments) in [
        ("launch", json!({})),
        ("launch", json!({"prompt": "  "})),
        ("launch", json!({"prompt": "go", "permission": "plan"})),
        ("launch", json!({"prompt": "go", "mode": "yolo"})),
        ("wait", json!({"session_id": "a", "timeout_s": -1})),
    ] {
        caller.fails(name, arguments).await;
    }
    for name in ["send", "wait", "read", "stop"] {
        let arguments = match name {
            "send" => json!({"session_id": "nope", "text": "hi"}),
            _ => json!({"session_id": "nope"}),
        };
        assert_eq!(caller.fails(name, arguments).await, "no session nope");
    }
    assert!(caller.hosts.requests().is_empty());
    caller.hang_up().await;
}

/// The server over bare lines, for what a `Peer` cannot say.
struct Raw {
    write: WriteHalf<DuplexStream>,
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    hosts: Arc<ScriptedHosts>,
    /// Kept, so that the server's folder outlives it.
    #[allow(dead_code)]
    folder: Folder,
    server: JoinHandle<Result<(), McpServeError>>,
}

impl Raw {
    fn start() -> Self {
        let hosts = Arc::new(ScriptedHosts::new());
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let (input, output) = tokio::io::split(theirs);
        let folder = folder();
        let server = tokio::spawn(serve(hosts.clone(), options(&folder), input, output));
        let (read, write) = tokio::io::split(ours);
        Self {
            write,
            lines: BufReader::new(read).lines(),
            hosts,
            folder,
            server,
        }
    }

    async fn say(&mut self, line: &str) {
        let line = format!("{line}\n");
        self.write.write_all(line.as_bytes()).await.unwrap();
    }

    async fn hear(&mut self) -> Value {
        let line = self.lines.next_line().await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn call(&mut self, id: u32, name: &str, arguments: Value) {
        let message = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"_meta": meta("2026-07-28"), "name": name, "arguments": arguments}});
        self.say(&message.to_string()).await;
    }

    async fn hang_up(mut self) {
        self.write.shutdown().await.unwrap();
        self.server.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn a_cancelled_wait_gets_no_answer_and_leaves_the_turn() {
    let mut raw = Raw::start();
    raw.hosts.push_turn(endless());
    raw.call(1, "launch", json!({"prompt": "go"})).await;
    let launched = raw.hear().await;
    let text = launched["result"]["content"][0]["text"].as_str().unwrap();
    let id = serde_json::from_str::<Value>(text).unwrap()["session_id"].clone();
    raw.call(2, "wait", json!({"session_id": id, "timeout_s": 600}))
        .await;
    raw.say(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}"#)
        .await;
    raw.say(r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#).await;
    assert_eq!(raw.hear().await["id"], 3);
    // Still running: a message to it steers.
    raw.call(4, "send", json!({"session_id": id, "text": "on"}))
        .await;
    let sent = raw.hear().await;
    assert_eq!(sent["id"], 4);
    assert!(sent.to_string().contains("steered"), "{sent}");
    raw.hang_up().await;
}

#[tokio::test]
async fn what_is_no_request_is_answered_with_the_reason() {
    let mut raw = Raw::start();
    raw.say("not json").await;
    let answer = raw.hear().await;
    assert_eq!(answer["id"], Value::Null);
    assert_eq!(answer["error"]["code"], RpcError::PARSE_ERROR);
    raw.say(r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#)
        .await;
    assert_eq!(raw.hear().await["error"]["code"], RpcError::INVALID_REQUEST);
    raw.hang_up().await;
}

#[tokio::test]
async fn what_was_read_before_the_input_ended_is_still_answered() {
    let mut raw = Raw::start();
    raw.hosts.push_turn(endless());
    raw.call(1, "launch", json!({"prompt": "go"})).await;
    let launched = raw.hear().await;
    let text = launched["result"]["content"][0]["text"].as_str().unwrap();
    let id = serde_json::from_str::<Value>(text).unwrap()["session_id"].clone();
    raw.call(2, "wait", json!({"session_id": id, "timeout_s": 600}))
        .await;
    raw.say(r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#).await;
    raw.write.shutdown().await.unwrap();
    let mut answers = [raw.hear().await, raw.hear().await];
    answers.sort_by_key(|answer| answer["id"].as_u64());
    assert_eq!(answers[1]["id"], 3);
    assert!(
        answers[0].to_string().contains("interrupted"),
        "{}",
        answers[0]
    );
    raw.server.await.unwrap().unwrap();
}
