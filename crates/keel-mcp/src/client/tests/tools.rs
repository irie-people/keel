//! Names, search and results.

use super::*;

#[test]
fn results_are_laid_out_and_held_to_the_limits() {
    let limits = ToolLimits {
        max_lines: 3,
        ..ToolLimits::default()
    };
    let text = |result: Value| tool::output(&result, &limits).text_content();
    assert_eq!(text(json!({"structuredContent": {"a": 1}})), r#"{"a":1}"#);
    assert_eq!(text(json!({"content": []})), "(no output)");
    assert!(
        text(json!({"content": [{"type": "text", "text": "1\n2\n3\n4\n5"}]})).contains("left out")
    );
    assert_eq!(
        text(json!({"content": [
            {"type": "resource_link", "name": "a.rs", "uri": "file:///a.rs"},
            {"type": "resource", "resource": {"uri": "x:y", "blob": "aGk="}},
        ]})),
        "[link: a.rs, file:///a.rs]\n[left out: x:y, which is not text]"
    );
    let odd = json!({"content": [{"type": "image", "mimeType": "image/tiff", "data": "aGk="}]});
    assert_eq!(text(odd), "[left out: an image of type \"image/tiff\"]");
    let pictures = |all: &[&str]| -> Value {
        let block = |data| json!({"type": "image", "mimeType": "image/png", "data": data});
        json!({"content": all.iter().map(block).collect::<Vec<_>>()})
    };
    for wrong in ["aGk", "a===", "====", "aG k", "aGk\n", "a-_=", "=Gk="] {
        assert_eq!(
            text(pictures(&[wrong])),
            "[left out: an image that is not valid base64]",
            "{wrong:?}"
        );
    }
    let many = tool::output(&pictures(&["aGk="; 9]), &limits);
    assert_eq!(many.content.len(), 6);
    assert_eq!(
        many.text_content(),
        "[left out: 4 more images; 5 are taken from one result]"
    );
}

#[test]
fn no_two_servers_share_a_tools_name() {
    let names = ["a", "a_", "a__", "_a", "é", "a__b", "a_b", "a.b", "b"];
    let tools = ["x", "_x", "__x", "b__x", "_b__x", "x_"];
    let mut offered: BTreeMap<String, (String, &str)> = BTreeMap::new();
    for name in names {
        let part = server::server_part(name);
        for tool in tools {
            // Servers whose part is one are never both used.
            let full = server::full_name(name, tool);
            let first = offered.entry(full).or_insert((part.clone(), tool));
            assert_eq!(*first, (part.clone(), tool), "{name} {tool}");
        }
    }
    assert_eq!(server::full_name("a__b", "c__d"), "mcp__a_b__c__d");
    assert_eq!(server::full_name("git.hub", "x"), "mcp__git_hub__x");
}

#[tokio::test]
async fn names_are_cleaned_and_disabled_tools_are_gone() {
    let config = McpServerConfig {
        disabled_tools: vec!["secret.dump".into()],
        inline: vec!["read file".into(), "secret.dump".into()],
        ..McpServerConfig::default()
    };
    let (server, ..) = start(config, ClientOptions::default(), |method, _| match method {
        "server/discover" => discovered(false),
        _ => Reply::Result(json!({"tools": [
            tool("read file", ""), tool("secret.dump", ""), tool("a-b_C9", ""), tool("a/é", ""),
            {"description": "a tool without a name"},
        ]})),
    })
    .await;
    let clients = of(vec![server]);
    let names: Vec<String> = clients
        .find("", 9)
        .await
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert_eq!(
        names,
        [
            "mcp__git_hub__a-b_C9",
            "mcp__git_hub__a__",
            "mcp__git_hub__read_file"
        ]
    );
    let inline: Vec<String> = clients.inline().iter().map(|t| t.name().into()).collect();
    assert_eq!(inline, ["mcp__git_hub__read_file"]);
    assert!(clients.get("mcp__git_hub__secret_dump").await.is_none());
    assert!(clients.get("mcp__git_hub__read").await.is_none());
    assert!(clients.get("read file").await.is_none());
    let tool = clients.get("mcp__git_hub__read_file").await.unwrap();
    // The server says it only reads; that is its claim.
    assert_eq!(tool.access(&json!({})), AccessKind::Execute);
    assert_eq!(
        tool.describe(&json!({"q": "x"})),
        r#"git_hub read_file {"q":"x"}"#
    );
}

#[tokio::test]
async fn find_puts_the_best_match_first() {
    let long = "word ".repeat(200);
    let tools = vec![
        tool("add_label", "Adds a label to an issue."),
        tool("create_issue", "Opens a new issue in a repository."),
        tool("createPull", "Opens a pull request."),
        tool("weather", &long),
    ];
    let (server, ..) = modern(tools, |_| unknown()).await;
    let clients = of(vec![server]);
    let find = async |query: &str, limit| -> Vec<String> {
        let found = clients.find(query, limit).await;
        found
            .into_iter()
            .map(|spec| spec.name["mcp__git_hub__".len()..].to_string())
            .collect()
    };
    assert_eq!(find("create an issue", 9).await[0], "create_issue");
    assert_eq!(find("issue", 9).await, ["create_issue", "add_label"]);
    assert_eq!(find("PULL", 9).await, ["createPull"]);
    assert_eq!(find("mcp__git_hub__weather", 1).await, ["weather"]);
    assert_eq!(find("", 2).await, ["add_label", "createPull"]);
    assert!(find("submarine", 9).await.is_empty());
    let weather = clients.find("weather", 1).await.remove(0);
    assert_eq!(weather.description.chars().count(), 300);
    assert_eq!(weather.input_schema["properties"]["q"]["type"], "string");
}

#[tokio::test]
async fn servers_that_are_off_or_misconfigured_never_fail_the_session() {
    let entry = |json: Value| -> McpServerConfig { serde_json::from_value(json).unwrap() };
    let servers = BTreeMap::from([
        (
            "off".to_string(),
            entry(json!({"command": "x", "enabled": false})),
        ),
        (
            "old".to_string(),
            entry(json!({"type": "sse", "url": "http://127.0.0.1:1/sse"})),
        ),
        (
            "unset".to_string(),
            entry(json!({"command": "x", "env": {"K": "${KEEL_TEST_NEVER_SET}"}})),
        ),
        (
            "nowhere".to_string(),
            entry(json!({"command": "keel-no-such-program"})),
        ),
    ]);
    let clients = McpClients::connect(&servers, ClientOptions::default()).await;
    let said: Vec<(String, ServerState, String)> = clients
        .status()
        .into_iter()
        .map(|s| (s.name, s.state, s.error.unwrap_or_default()))
        .collect();
    assert_eq!(said[0].1, ServerState::Failed);
    assert!(said[0].2.contains("could not start keel-no-such-program"));
    assert_eq!(
        said[1],
        ("off".into(), ServerState::Disabled, String::new())
    );
    assert!(said[2].2.contains("old SSE transport"));
    assert_eq!(
        said[3].2,
        "the environment variable KEEL_TEST_NEVER_SET is not set"
    );
    assert_eq!(clients.tool_count(), 0);
    clients.shutdown().await;
}
