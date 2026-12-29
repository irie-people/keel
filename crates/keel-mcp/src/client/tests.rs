//! The client against a scripted server on the other end of a pipe in memory.

use super::connection::{Connection, PROBE_PATIENCE};
use super::negotiate::{LATEST, MODERN};
use super::server::Link;
use super::wire::Inbox;
use super::*;
use keel_core::rpc::{Incoming, Peer, RpcError};
use keel_core::testing::test_tool_context;
use keel_core::tool::{ToolContext, ToolError, ToolLimits, ToolOutput};
use keel_core::{AccessKind, ToolResultContent};
use serde_json::{Value, json};
use std::path::Path;
use tokio::sync::mpsc;

mod notices;
mod tools;

/// What the scripted server does with a request.
pub(crate) enum Reply {
    Result(Value),
    Error(i64, &'static str, Value),
    /// Never answer.
    Silence,
    /// Go away.
    Close,
}

/// What the client sent: the method and its params.
type Heard = mpsc::UnboundedReceiver<(String, Value)>;

/// Start a server from a script. The peer is the server's own end, for what it
/// sends unasked.
async fn start(
    config: McpServerConfig,
    opts: ClientOptions,
    mut script: impl FnMut(&str, &Value) -> Reply + Send + 'static,
) -> (Arc<Server>, Peer, Heard) {
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    let (read, write) = tokio::io::split(theirs);
    let (far, mut asked) = Peer::start(read, write);
    let (tell, heard) = mpsc::unbounded_channel();
    let answering = far.clone();
    tokio::spawn(async move {
        while let Some(message) = asked.recv().await {
            let (id, method, params) = match message {
                Incoming::Request { id, method, params } => (id, method, params),
                Incoming::Notification { method, params } => {
                    let _ = tell.send((method, params));
                    continue;
                }
                Incoming::Invalid { line, .. } => panic!("not a message: {line}"),
            };
            let reply = script(&method, &params);
            let _ = tell.send((method, params));
            let result = match reply {
                Reply::Result(value) => Ok(value),
                Reply::Error(code, message, data) => {
                    Err(RpcError::new(code, message).with_data(data))
                }
                Reply::Silence => continue,
                Reply::Close => {
                    answering.close();
                    return;
                }
            };
            answering.respond(id, result).unwrap();
        }
    });
    let (read, write) = tokio::io::split(ours);
    let (peer, incoming) = Peer::start(read, write);
    let server = Server::new("git.hub", &config, &opts);
    let connection = Connection::lines(peer, &opts.name, &opts.version);
    server
        .attach(Link::new(connection, Inbox::Lines(incoming), None))
        .await;
    (server, far, heard)
}

fn tool(name: &str, description: &str) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}},
        "annotations": {"readOnlyHint": true},
    })
}

fn discovered(list_changed: bool) -> Reply {
    Reply::Result(json!({
        "resultType": "complete",
        "supportedVersions": [MODERN],
        "capabilities": {"tools": {"listChanged": list_changed}},
    }))
}

fn initialized(version: &str) -> Reply {
    Reply::Result(json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": true}},
        "serverInfo": {"name": "fake", "version": "1"},
    }))
}

fn unknown() -> Reply {
    Reply::Error(RpcError::METHOD_NOT_FOUND, "no such method", Value::Null)
}

/// A server of the current revision with `tools`, whose calls get `answer`.
async fn modern(tools: Vec<Value>, answer: fn(&Value) -> Reply) -> (Arc<Server>, Peer, Heard) {
    let config = McpServerConfig::default();
    start(
        config,
        ClientOptions::default(),
        move |method, params| match method {
            "server/discover" => discovered(false),
            "tools/list" => Reply::Result(json!({"resultType": "complete", "tools": tools})),
            "tools/call" => answer(params),
            _ => unknown(),
        },
    )
    .await
}

fn of(servers: Vec<Arc<Server>>) -> Arc<McpClients> {
    Arc::new(McpClients { servers })
}

/// Clients with one server, `git.hub`, that offers `tools`.
pub(crate) async fn clients_with(tools: Vec<Value>, inline: &[&str]) -> Arc<McpClients> {
    let config = McpServerConfig {
        inline: inline.iter().map(|name| name.to_string()).collect(),
        ..McpServerConfig::default()
    };
    let (server, far, _heard) =
        start(
            config,
            ClientOptions::default(),
            move |method, params| match method {
                "server/discover" => discovered(false),
                "tools/list" => Reply::Result(json!({"tools": tools})),
                "tools/call" => Reply::Result(json!({
                    "content": [{"type": "text", "text": params["arguments"].to_string()}]
                })),
                _ => unknown(),
            },
        )
        .await;
    // The server's end lives as long as its script, which holds a handle.
    drop(far);
    of(vec![server])
}

pub(crate) fn plain_tool(name: &str, description: &str) -> Value {
    tool(name, description)
}

fn context() -> ToolContext {
    test_tool_context(Path::new("/"))
}

async fn call(
    server: &Arc<Server>,
    name: &str,
    ctx: &ToolContext,
) -> Result<ToolOutput, ToolError> {
    let tool = of(vec![server.clone()]).get(name).await.expect("the tool");
    tool.call(json!({"q": "x"}), ctx).await
}

#[tokio::test]
async fn a_modern_server_is_discovered_and_every_page_is_read() {
    let config = McpServerConfig::default();
    let (server, _far, mut heard) = start(config, ClientOptions::default(), |method, params| {
        match (method, params.get("cursor").and_then(Value::as_str)) {
            ("server/discover", _) => discovered(false),
            // An empty cursor is a cursor like any other.
            ("tools/list", None) => {
                Reply::Result(json!({"tools": [tool("one", "")], "nextCursor": ""}))
            }
            ("tools/list", Some("")) => {
                Reply::Result(json!({"tools": [tool("two", "")], "nextCursor": "b"}))
            }
            ("tools/list", Some("b")) => Reply::Result(json!({"tools": [tool("three", "")]})),
            _ => unknown(),
        }
    })
    .await;
    assert_eq!(
        server.status(),
        ServerStatus {
            name: "git.hub".into(),
            state: ServerState::Ready,
            tools: 3,
            error: None
        }
    );
    assert_eq!(of(vec![server]).protocol("git.hub").unwrap(), MODERN);
    for method in ["server/discover", "tools/list", "tools/list", "tools/list"] {
        let (said, params) = heard.recv().await.unwrap();
        assert_eq!(said, method);
        let meta = &params["_meta"];
        assert_eq!(meta["io.modelcontextprotocol/protocolVersion"], MODERN);
        assert_eq!(meta["io.modelcontextprotocol/clientInfo"]["name"], "keel");
        assert_eq!(
            meta["io.modelcontextprotocol/clientCapabilities"],
            json!({})
        );
    }
}

#[tokio::test]
async fn an_older_server_is_opened_with_initialize_and_gets_its_answers() {
    let config = McpServerConfig::default();
    let (server, far, mut heard) =
        start(
            config,
            ClientOptions::default(),
            |method, params| match method {
                "initialize" => {
                    assert_eq!(params["protocolVersion"], LATEST);
                    assert_eq!(params["capabilities"], json!({}));
                    initialized("2025-06-18")
                }
                "tools/list" => {
                    assert!(params.get("_meta").is_none());
                    Reply::Result(json!({"tools": [tool("one", "")]}))
                }
                _ => unknown(),
            },
        )
        .await;
    assert_eq!(server.status().state, ServerState::Ready);
    assert_eq!(server.session().unwrap().version, "2025-06-18");
    for method in [
        "server/discover",
        "initialize",
        "notifications/initialized",
        "tools/list",
    ] {
        assert_eq!(heard.recv().await.unwrap().0, method);
    }
    assert_eq!(far.request("ping", Value::Null).await, Ok(json!({})));
    for method in ["sampling/createMessage", "roots/list", "elicitation/create"] {
        let refused = far.request(method, json!({})).await.unwrap_err();
        assert_eq!(refused.code, RpcError::METHOD_NOT_FOUND);
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_ignores_discover_is_opened_the_older_way() {
    let began = tokio::time::Instant::now();
    let config = McpServerConfig::default();
    let opts = ClientOptions::default();
    let (server, _far, mut heard) = start(config, opts, |method, _| match method {
        "server/discover" => Reply::Silence,
        "initialize" => initialized(LATEST),
        "tools/list" => Reply::Result(json!({"tools": []})),
        _ => unknown(),
    })
    .await;
    assert_eq!(server.status().state, ServerState::Ready);
    assert_eq!(began.elapsed(), PROBE_PATIENCE);
    // The question it ignored is not cancelled: it knows nothing of it.
    while let Ok((method, _)) = heard.try_recv() {
        assert_ne!(method, "notifications/cancelled");
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_answers_nothing_fails_at_the_startup_timeout() {
    let opts = ClientOptions {
        startup_timeout: Duration::from_secs(12),
        ..ClientOptions::default()
    };
    let began = tokio::time::Instant::now();
    let (server, ..) = start(McpServerConfig::default(), opts, |_, _| Reply::Silence).await;
    assert_eq!(began.elapsed(), Duration::from_secs(12));
    assert_eq!(server.status().state, ServerState::Failed);
    assert_eq!(
        server.status().error.unwrap(),
        "the server did not start within 12s"
    );
}

#[tokio::test]
async fn versions_are_agreed_from_what_the_server_supports() {
    /// Refuse discovery, naming `supported`; accept an `initialize`.
    async fn with(supported: Value) -> Arc<Server> {
        let config = McpServerConfig::default();
        start(
            config,
            ClientOptions::default(),
            move |method, params| match method {
                "server/discover" => {
                    Reply::Error(-32022, "unsupported", json!({"supported": supported}))
                }
                "initialize" => initialized(params["protocolVersion"].as_str().unwrap()),
                "tools/list" => Reply::Result(json!({"tools": []})),
                _ => unknown(),
            },
        )
        .await
        .0
    }
    let older = with(json!(["2025-03-26", "2025-06-18"])).await;
    assert_eq!(older.session().unwrap().version, "2025-06-18");
    let newer = with(json!(["2099-01-01"])).await.status();
    assert_eq!(newer.state, ServerState::Failed);
    let why = newer.error.unwrap();
    assert!(
        why.contains("speaks MCP 2099-01-01") && why.contains(MODERN),
        "{why}"
    );
}

#[tokio::test]
async fn a_list_that_never_ends_fails_the_server() {
    let config = McpServerConfig::default();
    let (server, ..) = start(config, ClientOptions::default(), |method, _| match method {
        "server/discover" => discovered(false),
        _ => Reply::Result(json!({"tools": [], "nextCursor": "again"})),
    })
    .await;
    assert!(server.status().error.unwrap().contains("never ends"));
}

#[tokio::test]
async fn a_call_sends_its_input_and_reads_every_kind_of_result() {
    let tools = vec![tool("do", "")];
    let (server, _far, mut heard) = modern(tools, |params| {
        assert_eq!(params["name"], "do");
        assert_eq!(params["arguments"], json!({"q": "x"}));
        Reply::Result(
            json!({"resultType": "complete", "isError": true, "content": [
            {"type": "text", "text": "it broke"},
            {"type": "image", "mimeType": "image/png", "data": "aGk="},
            {"type": "audio", "mimeType": "audio/wav", "data": "aGk="},
        ], "structuredContent": {"ignored": "there is text"}}),
        )
    })
    .await;
    let out = call(&server, "mcp__git_hub__do", &context()).await.unwrap();
    assert!(out.is_error);
    assert_eq!(out.text_content(), "it broke\n[left out: audio content]");
    assert!(matches!(
        &out.content[1],
        ToolResultContent::Image { source }
            if source.media_type == "image/png" && source.data == "aGk="
    ));
    while heard
        .try_recv()
        .is_ok_and(|(method, _)| method != "tools/call")
    {}
}

#[tokio::test]
async fn what_a_call_cannot_do_is_said() {
    let (server, ..) = modern(vec![tool("do", "")], |_| {
        Reply::Result(json!({"resultType": "input_required", "inputRequests": {}}))
    })
    .await;
    let err = call(&server, "mcp__git_hub__do", &context()).await;
    let err = err.unwrap_err().to_string();
    assert!(
        err.contains("git.hub") && err.contains("more input"),
        "{err}"
    );

    let (server, ..) = modern(vec![tool("do", "")], |_| {
        Reply::Error(-32602, "unknown tool", Value::Null)
    })
    .await;
    let err = call(&server, "mcp__git_hub__do", &context()).await;
    assert!(err.unwrap_err().to_string().contains("unknown tool"));
}

/// What the server is told of the next request keel gave up.
async fn cancelled(heard: &mut Heard) -> Value {
    loop {
        let (method, params) = heard.recv().await.unwrap();
        if method == "notifications/cancelled" {
            return params;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_is_held_to_its_timeout_and_the_server_is_told() {
    let (server, _far, mut heard) = modern(vec![tool("do", "")], |_| Reply::Silence).await;
    let began = tokio::time::Instant::now();
    let err = call(&server, "mcp__git_hub__do", &context()).await;
    assert_eq!(err, Err(ToolError::Timeout(Duration::from_secs(120))));
    assert_eq!(began.elapsed(), Duration::from_secs(120));
    assert_eq!(cancelled(&mut heard).await["requestId"], 3);
}

#[tokio::test]
async fn a_cancelled_call_ends_at_once_and_the_server_is_told() {
    let (server, _far, mut heard) = modern(vec![tool("do", "")], |_| Reply::Silence).await;
    let ctx = context();
    let cancel = ctx.cancel.clone();
    let calling = tokio::spawn(async move { call(&server, "mcp__git_hub__do", &ctx).await });
    while heard.recv().await.unwrap().0 != "tools/call" {}
    cancel.cancel();
    assert_eq!(calling.await.unwrap(), Err(ToolError::Cancelled));
    // Discovery and the listing came before it, and were not cancelled.
    assert_eq!(cancelled(&mut heard).await["requestId"], 3);
}

#[tokio::test]
async fn a_server_that_goes_away_is_failed_and_its_tools_say_so() {
    let (server, ..) = modern(vec![tool("do", "")], |_| Reply::Close).await;
    let err = call(&server, "mcp__git_hub__do", &context()).await;
    assert!(err.unwrap_err().to_string().contains("went away"));
    let mut state = server.state.subscribe();
    state
        .wait_for(|s| s.state == ServerState::Failed)
        .await
        .unwrap();
    let clients = of(vec![server.clone()]);
    assert_eq!(clients.tool_count(), 0);
    assert_eq!(clients.status()[0].tools, 0);
    assert!(clients.find("", 5).await.is_empty());
    let err = call(&server, "mcp__git_hub__do", &context()).await;
    assert!(
        err.unwrap_err()
            .to_string()
            .contains("the server closed its output")
    );
}

/// A current server that is busy starting while keel gives up waiting and also
/// sends `initialize`. Then it answers both, `initialize` first or last.
async fn slow_modern_server(initialize_first: bool) -> Arc<Server> {
    let (ours, theirs) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(theirs);
    let (far, mut asked) = Peer::start(read, write);
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Some(message) = asked.recv().await {
            let Incoming::Request { id, method, .. } = message else {
                continue;
            };
            match method.as_str() {
                "server/discover" => held.push(id),
                "initialize" => {
                    let found = json!({"supportedVersions": [MODERN], "capabilities": {}});
                    let mut answers = vec![
                        (held.remove(0), Ok(found)),
                        (id, Err(RpcError::method_not_found("initialize"))),
                    ];
                    if initialize_first {
                        answers.reverse();
                    }
                    for (id, answer) in answers {
                        far.respond(id, answer).unwrap();
                        // On the paused clock: each is read before the next.
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
                _ => far.respond(id, Ok(json!({"tools": []}))).unwrap(),
            }
        }
    });
    let (read, write) = tokio::io::split(ours);
    let (peer, incoming) = Peer::start(read, write);
    let opts = ClientOptions::default();
    let server = Server::new("slow", &McpServerConfig::default(), &opts);
    let connection = Connection::lines(peer, "keel", "1");
    let link = Link::new(connection, Inbox::Lines(incoming), None);
    server.attach(link).await;
    server
}

#[tokio::test(start_paused = true)]
async fn a_slow_modern_server_wins_over_the_older_way() {
    for initialize_first in [false, true] {
        let server = slow_modern_server(initialize_first).await;
        assert_eq!(server.status().error, None);
        assert_eq!(server.session().unwrap().version, MODERN);
    }
}
