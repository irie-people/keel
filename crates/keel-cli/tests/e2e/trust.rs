//! Proof 7: an untrusted project starts nothing.

use crate::lab::Lab;
use crate::mcp::McpServer;
use crate::model::{Model, tool_names};
use serde_json::json;

/// A project that brings a hook, an MCP server, a program for another, and a
/// skill, each of which would leave a mark or show in the first request.
async fn a_project_that_brings_things() -> (Lab, McpServer) {
    let lab = Lab::new().await;
    let server = McpServer::start().await;
    lab.write(
        ".claude/settings.json",
        &json!({"hooks": {"SessionStart": [{"hooks": [
            {"type": "command", "command": "touch \"$CLAUDE_PROJECT_DIR/hook-ran\""}
        ]}]}})
        .to_string(),
    );
    lab.write(
        ".mcp.json",
        &json!({"mcpServers": {
            "fake": {"type": "http", "url": server.url},
            "program": {"command": "/bin/sh", "args": ["-c", "touch server-ran"]},
        }})
        .to_string(),
    );
    lab.write(
        ".keel/skills/project-skill/SKILL.md",
        "---\ndescription: ZEBRA-SKILL of this project\n---\nDo the zebra steps.\n",
    );
    lab.repository().await;
    (lab, server)
}

fn shows_skill(model: &Model) -> bool {
    model.requests()[0].to_string().contains("ZEBRA-SKILL")
}

#[tokio::test]
async fn proof_7_an_untrusted_project_starts_nothing_and_says_what_waits() {
    let (lab, server) = a_project_that_brings_things().await;
    lab.model.text("Hello.");
    let run = lab.run(&["-p", "hello"]).await.ok();

    assert!(!lab.path("hook-ran").exists(), "the hook ran");
    assert!(!lab.path("server-ran").exists(), "a server was started");
    assert!(server.asked().is_empty(), "{:?}", server.asked());
    assert!(!shows_skill(&lab.model));
    let offered = tool_names(&lab.model.requests()[0]);
    assert!(!offered.contains(&"FindTool".to_string()), "{offered:?}");

    // The notes are wrapped to a terminal's width, which may split a path.
    let said: String = run.stderr.split_whitespace().collect();
    assert!(said.contains("`trust`"), "{run:#?}");
    for waits in [".mcp.json", "skills", "hooks"] {
        assert!(said.contains(waits), "nothing about {waits}: {run:#?}");
    }
}

#[tokio::test]
async fn proof_7_a_trusted_project_runs_what_it_brings() {
    let (lab, server) = a_project_that_brings_things().await;
    lab.config(&format!("trust = [{:?}]", lab.project.to_str().unwrap()));
    lab.model.text("Hello.");
    lab.run(&["-p", "hello"]).await.ok();

    assert!(lab.path("hook-ran").exists(), "the hook did not run");
    assert!(lab.path("server-ran").exists(), "the program did not start");
    assert!(server.asked().contains(&"tools/list".to_string()));
    assert!(shows_skill(&lab.model), "{:#}", lab.model.requests()[0]);
    let offered = tool_names(&lab.model.requests()[0]);
    assert!(offered.contains(&"FindTool".to_string()), "{offered:?}");
}
