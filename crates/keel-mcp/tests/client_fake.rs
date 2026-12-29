//! A scripted HTTP server for the tests of the client. The tests take it in
//! with `mod client_fake;`; it has no tests of its own.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use keel_core::McpServerConfig;
use keel_mcp::{ClientOptions, McpClients};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

pub struct Request {
    pub method: Method,
    /// Whether the address has a query, as one it was sent on to has here.
    pub moved: bool,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Request {
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }

    pub fn session(&self) -> &str {
        self.header("mcp-session-id")
    }

    pub fn rpc(&self) -> &str {
        self.body["method"].as_str().unwrap_or("")
    }

    /// A JSON answer to this request.
    pub fn json(&self, result: Value) -> Response {
        axum::Json(json!({"jsonrpc": "2.0", "id": self.body["id"], "result": result}))
            .into_response()
    }

    pub fn error(&self, code: i64, message: &str) -> Response {
        axum::Json(json!({"jsonrpc": "2.0", "id": self.body["id"],
            "error": {"code": code, "message": message}}))
        .into_response()
    }
}

type Script = Arc<dyn Fn(&Request) -> Response + Send + Sync>;
pub type Heard = mpsc::UnboundedReceiver<Request>;

/// Serve `script`; every request is also handed to the test.
pub async fn serve(
    script: impl Fn(&Request) -> Response + Send + Sync + 'static,
) -> (String, Heard) {
    let (tell, heard) = mpsc::unbounded_channel();
    let state: (Script, mpsc::UnboundedSender<Request>) = (Arc::new(script), tell);
    let app = Router::new()
        .route(
            "/mcp",
            any(
                |State((script, tell)): State<(Script, mpsc::UnboundedSender<Request>)>,
                 method: Method,
                 uri: Uri,
                 headers: HeaderMap,
                 body: String| async move {
                    let request = Request {
                        method,
                        moved: uri.query().is_some(),
                        headers,
                        body: serde_json::from_str(&body).unwrap_or(Value::Null),
                    };
                    let response = script(&request);
                    let _ = tell.send(request);
                    response
                },
            ),
        )
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, heard)
}

pub fn at(url: &str) -> McpServerConfig {
    McpServerConfig {
        url: Some(url.to_string()),
        ..McpServerConfig::default()
    }
}

pub async fn connect(servers: Vec<(&str, McpServerConfig)>) -> Arc<McpClients> {
    let servers: BTreeMap<_, _> = servers
        .into_iter()
        .map(|(name, config)| (name.to_string(), config))
        .collect();
    McpClients::connect(&servers, ClientOptions::default()).await
}

pub fn events(body: impl Into<Body>) -> Response {
    ([("content-type", "text/event-stream")], body.into()).into_response()
}

/// A stream that stays open and says nothing.
pub fn silence() -> Response {
    events(Body::from_stream(futures::stream::pending::<
        Result<String, String>,
    >()))
}

pub fn discovered(request: &Request) -> Response {
    request.json(json!({
        "resultType": "complete",
        "supportedVersions": ["2026-07-28"],
        "capabilities": {"tools": {}},
    }))
}

/// A current server with `tools`, whose calls `call` answers.
pub async fn modern(
    tools: Value,
    call: impl Fn(&Request) -> Response + Send + Sync + 'static,
) -> (String, Heard) {
    serve(move |request| match request.rpc() {
        "server/discover" => discovered(request),
        "tools/list" => request.json(json!({"tools": tools})),
        "tools/call" => call(request),
        _ => StatusCode::BAD_REQUEST.into_response(),
    })
    .await
}

/// The answer of an older server to `initialize`, which opens `session`.
pub fn opened(request: &Request, session: &str) -> Response {
    let mut response = request.json(json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {"tools": {"listChanged": true}},
    }));
    let headers = response.headers_mut();
    headers.insert("mcp-session-id", session.parse().unwrap());
    response
}

/// The next request that `wanted` picks; None when none comes in five seconds.
pub async fn next(heard: &mut Heard, wanted: impl Fn(&Request) -> bool) -> Option<Request> {
    let waiting = async {
        loop {
            let request = heard.recv().await?;
            if wanted(&request) {
                return Some(request);
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .ok()
        .flatten()
}

/// The next request that calls `rpc`.
pub async fn asked(heard: &mut Heard, rpc: &str) -> Request {
    next(heard, |request| request.rpc() == rpc)
        .await
        .unwrap_or_else(|| panic!("no {rpc}"))
}
