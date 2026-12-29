//! Proof 3: a hundred MCP tools behind `FindTool` and `CallTool`, and rules
//! and modes that see each tool's real name.

use crate::lab::Lab;
use crate::mcp::{McpServer, tool_name};
use crate::model::{call_id, tool_names, tool_result};
use serde_json::json;

async fn lab_with_server() -> (Lab, McpServer, String) {
    let lab = Lab::new().await;
    let server = McpServer::start().await;
    lab.write_keel("servers.json", &server.file());
    let file = lab.keel.join("servers.json").to_str().unwrap().to_string();
    (lab, server, file)
}

fn call_tool(lab: &Lab, n: usize) {
    let name = format!("mcp__fake__{}", tool_name(n));
    lab.model
        .call("CallTool", json!({"name": name, "input": {"note": "now"}}));
}

#[tokio::test]
async fn proof_3_the_tools_are_found_and_called_and_rules_see_their_real_names() {
    let (lab, server, mcp) = lab_with_server().await;
    lab.write_keel(
        "rules.json",
        &json!({"permissions": {
            "allow": ["mcp__fake__chore_042"],
            "deny": ["mcp__fake__chore_007"],
        }})
        .to_string(),
    );
    let rules = lab.keel.join("rules.json").to_str().unwrap().to_string();
    lab.model
        .call("FindTool", json!({"query": "chore number 42", "limit": 3}));
    call_tool(&lab, 42);
    call_tool(&lab, 8);
    call_tool(&lab, 7);
    lab.model.text("One chore done.");

    let run = lab
        .run(&[
            "-p",
            "--permission-mode",
            "default",
            "--mcp-config",
            &mcp,
            "--settings",
            &rules,
            "do the chores",
        ])
        .await
        .ok();
    assert_eq!(run.stdout, "One chore done.\n", "{run:#?}");

    let requests = lab.model.requests();
    let offered = tool_names(&requests[0]);
    assert!(offered.contains(&"FindTool".to_string()), "{offered:?}");
    assert!(offered.contains(&"CallTool".to_string()), "{offered:?}");
    assert!(
        !offered.iter().any(|name| name.contains("chore")),
        "{offered:?}"
    );
    let found = tool_result(&requests[1], &call_id(0, 0));
    assert!(found.contains("mcp__fake__chore_042"), "{found}");
    let done = tool_result(&requests[2], &call_id(1, 0));
    assert!(done.contains("chore_042 is done"), "{done}");
    // No rule for this one, and print mode asks no one.
    let unruled = tool_result(&requests[3], &call_id(2, 0));
    assert!(!unruled.contains("is done"), "{unruled}");
    let denied = tool_result(&requests[4], &call_id(3, 0));
    assert!(!denied.contains("is done"), "{denied}");
    assert_eq!(
        server.called(),
        [("chore_042".to_string(), json!({"note": "now"}))]
    );
}

#[tokio::test]
async fn proof_3_a_deny_rule_on_the_real_name_holds_in_auto_mode() {
    let (lab, server, mcp) = lab_with_server().await;
    lab.config(
        "[permissions]\nallow = [\"mcp__fake__chore_007\", \"mcp__fake__chore_008\"]\n\
         deny = [\"mcp__fake__chore_007\"]",
    );
    call_tool(&lab, 7);
    call_tool(&lab, 8);
    lab.model.text("Done what I may.");

    lab.run(&["-p", "--mcp-config", &mcp, "do the chores"])
        .await
        .ok();
    let requests = lab.model.requests();
    let denied = tool_result(&requests[1], &call_id(0, 0));
    assert!(!denied.contains("is done"), "{denied}");
    // Its neighbour shows that the same allow does let a tool run.
    let called: Vec<String> = server.called().into_iter().map(|(name, _)| name).collect();
    assert_eq!(called, ["chore_008"], "{:#?}", requests[2]);
}

#[tokio::test]
async fn no_mcp_starts_no_server() {
    let (lab, server, mcp) = lab_with_server().await;
    lab.model.text("Nothing to find.");
    lab.run(&["-p", "--no-mcp", "--mcp-config", &mcp, "look"])
        .await
        .ok();
    let offered = tool_names(&lab.model.requests()[0]);
    assert!(!offered.contains(&"FindTool".to_string()), "{offered:?}");
    assert!(server.asked().is_empty(), "{:?}", server.asked());
}

/// A server keel starts is someone else's program. It sees no more of keel's
/// environment than a command or a hook does, but what its own entry names.
#[tokio::test]
async fn a_server_keel_starts_is_not_handed_keels_credentials() {
    let lab = Lab::new().await;
    let seen = lab.home.join("seen");
    // Two commands, so that the shell stays until the first has written.
    let spy = format!("env > '{}'; exit 0", seen.display());
    lab.write_keel(
        "spy.json",
        &json!({"mcpServers": {"spy": {
            "command": "/bin/sh",
            "args": ["-c", spy],
            "env": {"GITHUB_TOKEN": "named-for-this-server"},
        }}})
        .to_string(),
    );
    let file = lab.keel.join("spy.json").to_str().unwrap().to_string();
    lab.model.text("Hello.");
    let mut keel = lab.start_with(
        &["-p", "--mcp-config", &file, "hello"],
        &[
            ("ANTHROPIC_API_KEY", "keels-own"),
            ("OPENAI_API_KEY", "keels-own"),
            ("GITHUB_TOKEN", "keels-own"),
            ("HARMLESS", "kept"),
        ],
    );
    keel.close();
    let run = keel.wait().await.ok();
    let seen = std::fs::read_to_string(&seen).unwrap_or_else(|e| panic!("{e}: {run:#?}"));
    assert!(seen.contains("HARMLESS=kept"), "{seen}");
    assert!(
        seen.contains("GITHUB_TOKEN=named-for-this-server"),
        "{seen}"
    );
    assert!(!seen.contains("keels-own"), "{seen}");
    assert!(!seen.contains("KEEL_HOME"), "{seen}");
}
