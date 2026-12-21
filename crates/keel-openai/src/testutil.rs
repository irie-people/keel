//! A fake HTTP server for the provider tests: scripted replies per path, and a
//! record of every request it received. Binds 127.0.0.1:0; no network.

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use futures::StreamExt;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

/// One scripted reply.
#[derive(Clone)]
pub struct Reply {
    pub status: u16,
    pub body: String,
    /// Send the body, then never finish the response.
    pub hang: bool,
}

impl Reply {
    pub fn ok(body: &str) -> Self {
        Self {
            status: 200,
            body: body.to_string(),
            hang: false,
        }
    }
    pub fn status(status: u16, body: &str) -> Self {
        Self {
            status,
            body: body.to_string(),
            hang: false,
        }
    }
    pub fn hanging(body: &str) -> Self {
        Self {
            status: 200,
            body: body.to_string(),
            hang: true,
        }
    }
}

/// What the server saw of one request.
#[derive(Clone, Debug)]
pub struct Seen {
    pub path: String,
    pub authorization: Option<String>,
    pub body: Value,
}

#[derive(Default)]
pub struct Fake {
    replies: Mutex<HashMap<String, VecDeque<Reply>>>,
    seen: Mutex<Vec<Seen>>,
}

impl Fake {
    /// Script `replies` for `path`: each request takes the next one; the last
    /// one repeats. A path with no script answers 404.
    pub fn script(&self, path: &str, replies: Vec<Reply>) {
        self.replies
            .lock()
            .unwrap()
            .insert(path.to_string(), replies.into());
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    pub fn bodies(&self, path: &str) -> Vec<Value> {
        self.seen()
            .into_iter()
            .filter(|s| s.path == path)
            .map(|s| s.body)
            .collect()
    }
}

async fn handle(State(fake): State<Arc<Fake>>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    let authorization = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = axum::body::to_bytes(req.into_body(), 16 << 20)
        .await
        .unwrap_or_default();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    fake.seen.lock().unwrap().push(Seen {
        path: path.clone(),
        authorization,
        body,
    });
    let reply = {
        let mut all = fake.replies.lock().unwrap();
        match all.get_mut(&path) {
            Some(q) if q.len() > 1 => q.pop_front(),
            Some(q) => q.front().cloned(),
            None => None,
        }
    };
    let reply = reply.unwrap_or_else(|| Reply::status(404, r#"{"error":"no such route"}"#));
    let status = StatusCode::from_u16(reply.status).unwrap();
    let first =
        futures::stream::once(
            async move { Ok::<_, std::convert::Infallible>(Bytes::from(reply.body)) },
        );
    let body = if reply.hang {
        Body::from_stream(first.chain(futures::stream::pending()))
    } else {
        Body::from_stream(first)
    };
    Response::builder().status(status).body(body).unwrap()
}

/// Start the fake; returns it and its base URL (`http://127.0.0.1:PORT`).
pub async fn serve() -> (Arc<Fake>, String) {
    let fake = Arc::new(Fake::default());
    let app = Router::new().fallback(handle).with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (fake, base)
}
