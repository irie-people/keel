//! A fake MCP server over HTTP with a hundred tools. It keeps the calls made.

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub const TOOLS: usize = 100;

#[derive(Clone, Default)]
pub struct McpServer {
    pub url: String,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl McpServer {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Self {
            url: format!("http://{}/mcp", listener.local_addr().unwrap()),
            ..Self::default()
        };
        let app = Router::new()
            .route("/mcp", post(handle))
            .with_state(server.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        server
    }

    /// The text of an `.mcp.json` naming this server `fake`.
    pub fn file(&self) -> String {
        json!({"mcpServers": {"fake": {"type": "http", "url": self.url}}}).to_string()
    }

    /// The tools that were called, by the server's own names.
    pub fn called(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }

    /// The methods that reached the server at all.
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

pub fn tool_name(n: usize) -> String {
    format!("chore_{n:03}")
}

async fn handle(State(server): State<McpServer>, body: String) -> Response {
    let request: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let method = request["method"].as_str().unwrap_or_default();
    server.asked.lock().unwrap().push(method.to_string());
    let result = match method {
        "server/discover" => json!({"resultType": "complete",
            "supportedVersions": ["2026-07-28"], "capabilities": {"tools": {}}}),
        "tools/list" => json!({"resultType": "complete", "tools": (0..TOOLS).map(|n| json!({
            "name": tool_name(n),
            "description": format!("Does chore number {n} of the household, and says so."),
            "inputSchema": {"type": "object", "properties": {"note": {"type": "string"}}},
        })).collect::<Vec<_>>()}),
        "tools/call" => {
            let name = request["params"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            server
                .calls
                .lock()
                .unwrap()
                .push((name.clone(), request["params"]["arguments"].clone()));
            json!({"resultType": "complete",
                "content": [{"type": "text", "text": format!("{name} is done")}]})
        }
        _ => return StatusCode::ACCEPTED.into_response(),
    };
    axum::Json(json!({"jsonrpc": "2.0", "id": request["id"], "result": result})).into_response()
}
