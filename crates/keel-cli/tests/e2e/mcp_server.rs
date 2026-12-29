//! `keel mcp` as a child process: its tools, and a task launched and waited for.

use crate::lab::{Lab, Running};
use serde_json::{Value, json};

async fn request(keel: &mut Running, id: u64, method: &str, params: Value) -> Value {
    let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    keel.send(&format!("{message}\n")).await;
    loop {
        let line = keel.line().await;
        let answer: Value = serde_json::from_str(&line).unwrap();
        if answer["id"] == id {
            assert!(answer.get("error").is_none(), "{answer}");
            return answer["result"].clone();
        }
    }
}

/// Call a tool that must succeed, and read its answer.
async fn tool(keel: &mut Running, id: u64, name: &str, arguments: Value) -> Value {
    let params = json!({"name": name, "arguments": arguments});
    let result = request(keel, id, "tools/call", params).await;
    assert_eq!(result["isError"], false, "{result}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn mcp_lists_its_tools_and_launch_then_wait_gives_the_answer() {
    let lab = Lab::new().await;
    lab.model.text("LAUNCHED-ANSWER");
    let mut keel = lab.start(&["mcp"]);
    let hello = json!({"protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "test", "version": "1"}});
    let hello = request(&mut keel, 1, "initialize", hello).await;
    assert_eq!(hello["serverInfo"]["name"], "keel", "{hello}");
    keel.send("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await;

    let listed = request(&mut keel, 2, "tools/list", json!({})).await;
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["launch", "send", "wait", "read", "stop"]);

    let launched = tool(&mut keel, 3, "launch", json!({"prompt": "LAUNCH-TASK"})).await;
    let session = &launched["session_id"];
    let waited = tool(
        &mut keel,
        4,
        "wait",
        json!({"session_id": session, "timeout_s": 60}),
    )
    .await;
    assert!(waited.to_string().contains("LAUNCHED-ANSWER"), "{waited}");
    assert!(lab.model.requests()[0].to_string().contains("LAUNCH-TASK"));

    keel.close();
    keel.wait().await.ok();
}
