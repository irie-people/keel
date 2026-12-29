//! The client against HTTP servers on this machine: the protocol as it should
//! go. `client_faults.rs` has the servers that misbehave.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod client_fake;

use axum::body::Body;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use client_fake::{Request, asked, discovered, events, next, opened, serve, silence};
use keel_core::McpServerConfig;
use keel_core::testing::test_tool_context;
use keel_core::tool::{ToolError, ToolSource};
use keel_mcp::{ClientOptions, McpClients, ServerState};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

async fn connect(url: &str) -> Arc<McpClients> {
    let config = McpServerConfig {
        url: Some(url.to_string()),
        headers: BTreeMap::from([
            ("Authorization".to_string(), "Bearer abc".to_string()),
            // The protocol's own headers are not the config's to set.
            ("mcp-protocol-version".to_string(), "1".to_string()),
        ]),
        ..McpServerConfig::default()
    };
    let servers = BTreeMap::from([("web".to_string(), config)]);
    McpClients::connect(&servers, ClientOptions::default()).await
}

fn listed(request: &Request) -> Response {
    request.json(json!({"tools": [
        {"name": "søk", "inputSchema": {"type": "object", "properties": {
            "region": {"type": "string", "x-mcp-header": "Region"}}}},
        {"name": "bad", "inputSchema": {"type": "object", "properties": {
            "n": {"type": "number", "x-mcp-header": "N"}}}},
    ]}))
}

#[tokio::test]
async fn a_modern_server_gets_its_headers_and_may_answer_with_events() {
    let (url, mut heard) = serve(|request| match request.rpc() {
        "server/discover" => discovered(request),
        "tools/list" => listed(request),
        "tools/call" => events(format!(
            ": hello\r\n\r\ndata: {}\r\n\r\ndata: {}\r\n\r\n",
            json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {}}),
            json!({"jsonrpc": "2.0", "id": request.body["id"],
                   "result": {"content": [{"type": "text", "text": "found"}]}}),
        )),
        other => panic!("unexpected {other:?}"),
    })
    .await;
    let clients = connect(&url).await;
    assert_eq!(clients.status()[0].error, None);
    // The tool with a wrong header mark is left out.
    assert_eq!(clients.tool_count(), 1);
    assert_eq!(clients.protocol("web").unwrap(), "2026-07-28");

    let tool = clients.get("mcp__web__s_k").await.unwrap();
    let ctx = test_tool_context(Path::new("/"));
    let out = tool.call(json!({"region": "eu"}), &ctx).await.unwrap();
    assert_eq!(out.text_content(), "found");

    let first = asked(&mut heard, "server/discover").await;
    assert_eq!(first.header("mcp-method"), "server/discover");
    let call = asked(&mut heard, "tools/call").await;
    for (name, value) in [
        ("content-type", "application/json"),
        ("accept", "application/json, text/event-stream"),
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", "tools/call"),
        ("mcp-name", "=?base64?c8O4aw==?="),
        ("mcp-param-region", "eu"),
        ("authorization", "Bearer abc"),
        ("mcp-session-id", ""),
    ] {
        assert_eq!(call.header(name), value, "{name}");
    }
    clients.shutdown().await;
}

#[tokio::test]
async fn a_sign_in_is_said_plainly() {
    let (url, _heard) = serve(|_| StatusCode::UNAUTHORIZED.into_response()).await;
    let status = connect(&url).await.status().remove(0);
    assert_eq!(status.state, ServerState::Failed);
    assert_eq!(
        status.error.unwrap(),
        "this server needs a sign-in, which keel does not do yet"
    );
}

/// An older server with sessions. It forgets session `one` once it is asked to
/// call a tool, and never answers the tool `slow`.
fn older(request: &Request) -> Response {
    if request.method == Method::GET {
        return events(Body::from_stream(futures::stream::iter([Ok::<_, String>(
            "data: {\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"roots/list\"}\n\n",
        )])));
    }
    let session = request.header("mcp-session-id");
    match request.rpc() {
        "server/discover" => (StatusCode::BAD_REQUEST, "no session").into_response(),
        "initialize" => {
            let again = request.body["id"].as_u64() > Some(2);
            opened(request, if again { "two" } else { "one" })
        }
        "tools/list" => request.json(json!({"tools": [{"name": "do"}, {"name": "slow"}]})),
        "tools/call" if session == "one" => StatusCode::NOT_FOUND.into_response(),
        "tools/call" if request.body["params"]["name"] == "slow" => silence(),
        "tools/call" => request.json(json!({"content": [{"type": "text", "text": "done"}]})),
        _ => StatusCode::ACCEPTED.into_response(),
    }
}

#[tokio::test]
async fn an_older_server_keeps_a_session() {
    let (url, mut heard) = serve(older).await;
    let clients = connect(&url).await;
    assert_eq!(clients.status()[0].error, None);
    assert_eq!(clients.protocol("web").unwrap(), "2025-11-25");

    let opening = asked(&mut heard, "initialize").await;
    assert_eq!(opening.header("mcp-protocol-version"), "");
    assert_eq!(opening.header("mcp-method"), "");
    let ready = asked(&mut heard, "notifications/initialized").await;
    assert_eq!(ready.header("mcp-protocol-version"), "2025-11-25");
    assert_eq!(ready.header("mcp-session-id"), "one");

    // What the server asks on its own stream is refused by a POST.
    let refused = next(&mut heard, |r| r.body["id"] == 9).await.unwrap();
    assert_eq!(refused.body["error"]["code"], -32601);

    // The session is lost, opened again, and the call made once more.
    let ctx = test_tool_context(Path::new("/"));
    let tool = clients.get("mcp__web__do").await.unwrap();
    let out = tool.call(json!({}), &ctx).await.unwrap();
    assert_eq!(out.text_content(), "done");

    // A cancelled call is cancelled by name.
    let slow = clients.get("mcp__web__slow").await.unwrap();
    let cancel = ctx.cancel.clone();
    let calling = tokio::spawn(async move { slow.call(json!({}), &ctx).await });
    let slow = |r: &Request| r.body["params"]["name"] == "slow";
    let request = next(&mut heard, slow).await.unwrap();
    cancel.cancel();
    assert_eq!(calling.await.unwrap(), Err(ToolError::Cancelled));
    let told = asked(&mut heard, "notifications/cancelled").await;
    assert_eq!(told.body["params"]["requestId"], request.body["id"]);
    assert_eq!(told.header("mcp-session-id"), "two");

    clients.shutdown().await;
    let ended = next(&mut heard, |r| r.method == Method::DELETE).await;
    let ended = ended.unwrap();
    assert_eq!(ended.header("mcp-session-id"), "two");
}

#[tokio::test]
async fn a_redirect_is_followed_only_when_the_message_goes_along_to_the_same_server() {
    let (elsewhere, mut heard) = serve(discovered).await;
    for (status, to, error) in [
        (
            307,
            elsewhere.as_str(),
            Some("the server answered HTTP 307"),
        ),
        // These would turn the POST into a GET without its message.
        (301, "/mcp?moved", Some("the server answered HTTP 301")),
        (302, "/mcp?moved", Some("the server answered HTTP 302")),
        (303, "/mcp?moved", Some("the server answered HTTP 303")),
        (308, "/mcp?moved", None),
        (307, "/mcp?moved", None),
    ] {
        let to = to.to_string();
        let (url, _heard) = serve(move |request| {
            let status = StatusCode::from_u16(status).unwrap();
            match (request.moved, request.rpc()) {
                (false, _) => (status, [("location", to.clone())]).into_response(),
                (true, "server/discover") => discovered(request),
                (true, _) => request.json(json!({"tools": []})),
            }
        })
        .await;
        let said = connect(&url).await.status().remove(0).error;
        assert_eq!(said.as_deref(), error, "{status}");
    }
    assert!(heard.try_recv().is_err());
}

#[tokio::test]
async fn a_tool_whose_headers_changed_is_read_again_and_called_once_more() {
    let (url, mut heard) = serve(|request| match request.rpc() {
        "server/discover" => discovered(request),
        // The schema asks for the header only once a call was refused.
        "tools/list" => {
            let mark = if request.body["id"].as_u64() > Some(2) {
                "New"
            } else {
                "Old"
            };
            request.json(
                json!({"tools": [{"name": "do", "inputSchema": {"type": "object",
                "properties": {"q": {"type": "string", "x-mcp-header": mark}}}}]}),
            )
        }
        "tools/call" if request.header("mcp-param-new") == "x" => {
            request.json(json!({"structuredContent": [1]}))
        }
        _ => (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"jsonrpc": "2.0", "error": {"code": -32020, "message": "no"}})),
        )
            .into_response(),
    })
    .await;
    let clients = connect(&url).await;
    let tool = clients.get("mcp__web__do").await.unwrap();
    let ctx = test_tool_context(Path::new("/"));
    let out = tool.call(json!({"q": "x"}), &ctx).await.unwrap();
    assert_eq!(out.text_content(), "[1]");
    let first = asked(&mut heard, "tools/call").await;
    assert_eq!(first.header("mcp-param-old"), "x");
}
