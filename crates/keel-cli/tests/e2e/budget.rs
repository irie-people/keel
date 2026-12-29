//! Proof 9: the first request stays small.

use crate::lab::Lab;
use crate::mcp::McpServer;
use crate::model::tool_names;
use keel_core::tool::ToolSpec;
use keel_core::util::estimate_tokens;

#[tokio::test]
async fn proof_9_the_first_request_stays_under_4000_tokens() {
    let lab = Lab::new().await;
    let server = McpServer::start().await;
    lab.write_keel("servers.json", &server.file());
    let mcp = lab.keel.join("servers.json").to_str().unwrap().to_string();
    for n in 0..300 {
        lab.write_keel(
            &format!("config/skills/skill-{n:03}/SKILL.md"),
            &format!(
                "---\ndescription: Does job number {n} for the project, with care and in order\n\
                 ---\nThe steps of job {n}, one a line.\n"
            ),
        );
    }
    lab.model.text("Hello.");
    lab.run(&["-p", "--mcp-config", &mcp, "hello"]).await.ok();

    let request = &lab.model.requests()[0];
    // Everything that was to be there was, or the count proves nothing.
    let names = tool_names(request);
    for name in ["Bash", "Skill", "FindTool", "CallTool", "Task"] {
        assert!(names.iter().any(|n| n == name), "no {name}: {names:?}");
    }

    let mut parts: Vec<(u64, String)> = Vec::new();
    for message in request["messages"].as_array().unwrap() {
        if message["role"] == "system" {
            let text = message["content"].as_str().unwrap();
            parts.push((estimate_tokens(text), "the system text".to_string()));
        }
    }
    for tool in request["tools"].as_array().unwrap() {
        let function = &tool["function"];
        let spec = ToolSpec::new(
            function["name"].as_str().unwrap(),
            function["description"].as_str().unwrap(),
            function["parameters"].clone(),
        );
        let json = serde_json::to_string(&spec).unwrap();
        parts.push((estimate_tokens(&json), spec.name));
    }
    let total: u64 = parts.iter().map(|(tokens, _)| tokens).sum();
    for (tokens, part) in &parts {
        eprintln!("{tokens:>5}  {part}");
    }
    eprintln!("{total:>5}  in all");
    eprintln!("the whole body: {} bytes", request.to_string().len());
    assert!(total < 4_000, "{total} tokens: {parts:?}");
}
