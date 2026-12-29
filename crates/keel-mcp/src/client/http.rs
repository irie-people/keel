//! Streamable HTTP: every message is its own POST to one address, and the
//! answer is JSON or an event stream.

use super::error::McpError;
use super::notices::TOOLS_CHANGED;
use super::plan::HttpPlan;
use super::sse::SseParser;
use super::wire::{Ask, CANCELLED, Inbox, cancelled};
use futures::StreamExt;
use http::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use keel_core::rpc::{Frame, Incoming, RpcError};
use reqwest::{RequestBuilder, Response, StatusCode, redirect};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use url::Url;

const VERSION: HeaderName = HeaderName::from_static("mcp-protocol-version");
const SESSION: HeaderName = HeaderName::from_static("mcp-session-id");
const METHOD: HeaderName = HeaderName::from_static("mcp-method");
const JSON: HeaderValue = HeaderValue::from_static("application/json");
const EVENTS: HeaderValue = HeaderValue::from_static("text/event-stream");
const EITHER: HeaderValue = HeaderValue::from_static("application/json, text/event-stream");

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// For a message that has no answer to wait for.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// For ending a session, which the user waits for.
const GOODBYE_TIMEOUT: Duration = Duration::from_secs(2);
/// The largest message read; a server that sends more is refused rather than
/// held in memory.
const MAX_MESSAGE: usize = 32 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
/// How many requests and notices of a server may wait for keel. Each answer is
/// a POST that may take [`SEND_TIMEOUT`], so a server that sends faster than it
/// takes answers would pile them up; past this keel gives it up.
const MAX_WAITING: usize = 256;

/// The connection to one HTTP server. Cloning gives another handle to it.
#[derive(Clone)]
pub(crate) struct HttpWire(Arc<Inner>);

struct Inner {
    client: reqwest::Client,
    url: Url,
    /// The config's own headers.
    headers: HeaderMap,
    next_id: AtomicU64,
    /// The session a legacy server gave at `initialize`.
    session: Mutex<Option<HeaderValue>>,
    /// What the server sends that answers no request.
    incoming: mpsc::Sender<Incoming>,
    /// Cancelled when more than [`MAX_WAITING`] waited there.
    flooded: CancellationToken,
}

impl HttpWire {
    pub(crate) fn new(plan: &HttpPlan) -> Result<(Self, Inbox), McpError> {
        // An error means a provider is installed already, which is as good.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(redirect::Policy::custom(same_origin))
            .build()
            .map_err(|e| McpError::Network(causes(e)))?;
        let mut headers = HeaderMap::new();
        for (name, value) in &plan.headers {
            let key = HeaderName::try_from(name.as_str())
                .map_err(|_| McpError::Config(format!("{name:?} is not a header name")))?;
            // The value may be a secret: name the header, never show it.
            let mut value = HeaderValue::try_from(value.as_str()).map_err(|_| {
                McpError::Config(format!("the value of header {name:?} cannot be sent"))
            })?;
            value.set_sensitive(true);
            headers.insert(key, value);
        }
        let (incoming, received) = mpsc::channel(MAX_WAITING);
        let wire = Self(Arc::new(Inner {
            client,
            url: plan.url.clone(),
            headers,
            next_id: AtomicU64::new(1),
            session: Mutex::new(None),
            incoming,
            flooded: CancellationToken::new(),
        }));
        Ok((wire, Inbox::Http(received)))
    }

    /// Send a request and wait for its answer. Dropping the future cancels the
    /// request: a modern server sees its stream close, a legacy one is told.
    pub(crate) async fn ask(&self, ask: Ask<'_>) -> Result<Value, McpError> {
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let mut cancel = CancelOnDrop {
            wire: self,
            id,
            version: ask.version.filter(|_| !ask.modern),
            armed: true,
        };
        let result = self.exchange(id, &ask).await;
        cancel.armed = false;
        result
    }

    async fn exchange(&self, id: u64, ask: &Ask<'_>) -> Result<Value, McpError> {
        if self.0.flooded.is_cancelled() {
            return Err(flood());
        }
        let opening = ask.method == "initialize";
        let mut request = self.post(
            &Frame::Request {
                id: json!(id),
                method: ask.method.to_string(),
                params: ask.params.clone(),
            },
            ask.version,
        );
        if ask.modern {
            let mut headers = HeaderMap::new();
            if let Ok(method) = HeaderValue::from_str(ask.method) {
                headers.insert(METHOD, method);
            }
            headers.extend(ask.headers.iter().cloned());
            request = request.headers(headers);
        }
        let response = send(request).await?;
        let session = response.headers().get(&SESSION).cloned();
        let answer = self.read_answer(response, id).await?;
        // Only now: until the new session is there, the old one stays known.
        if opening {
            *self.session() = session;
        }
        Ok(answer)
    }

    async fn read_answer(&self, response: Response, id: u64) -> Result<Value, McpError> {
        if is_event_stream(&response) {
            return self.events(response, Some(id)).await?.ok_or_else(|| {
                McpError::Protocol("the server's reply ended before its answer".into())
            });
        }
        let body = read(response, MAX_MESSAGE).await?;
        match Frame::parse(&String::from_utf8_lossy(&body)) {
            Ok(Frame::Response { id: of, result }) if of == json!(id) || result.is_err() => {
                result.map_err(McpError::Answer)
            }
            _ => Err(McpError::Protocol(
                "the server's reply is not an MCP message".into(),
            )),
        }
    }

    /// Send a message that has no answer: a notification or a response.
    pub(crate) async fn tell(&self, frame: &Frame, version: Option<&str>) -> Result<(), McpError> {
        send(self.post(frame, version).timeout(SEND_TIMEOUT))
            .await
            .map(drop)
    }

    /// Hold open the stream on which a legacy server sends what answers no
    /// request. Returns when the server ends it.
    pub(crate) async fn listen(&self, version: &str) -> Result<(), McpError> {
        let request = self
            .request(self.0.client.get(self.0.url.clone()), Some(version))
            .header(ACCEPT, EVENTS);
        let response = send(request).await?;
        if !is_event_stream(&response) {
            return Err(McpError::Protocol(
                "the server's stream is not an event stream".into(),
            ));
        }
        self.events(response, None).await.map(drop)
    }

    pub(crate) fn session_id(&self) -> Option<HeaderValue> {
        self.session().clone()
    }

    /// Tell a legacy server its session is over.
    pub(crate) async fn end_session(&self, version: &str) {
        if self.session_id().is_none() {
            return;
        }
        let request = self
            .request(self.0.client.delete(self.0.url.clone()), Some(version))
            .timeout(GOODBYE_TIMEOUT);
        *self.session() = None;
        // A server may not allow it, which changes nothing here.
        let _ = send(request).await;
    }

    /// Resolves, to why, once keel has given up the server for sending more
    /// than it takes answers for.
    pub(crate) async fn flooded(&self) -> McpError {
        self.0.flooded.cancelled().await;
        flood()
    }

    fn session(&self) -> std::sync::MutexGuard<'_, Option<HeaderValue>> {
        self.0
            .session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn post(&self, frame: &Frame, version: Option<&str>) -> RequestBuilder {
        self.request(self.0.client.post(self.0.url.clone()), version)
            .header(CONTENT_TYPE, JSON)
            .header(ACCEPT, EITHER)
            .body(frame.to_line())
    }

    /// The headers every request carries, the protocol's over the config's.
    fn request(&self, request: RequestBuilder, version: Option<&str>) -> RequestBuilder {
        let mut headers = self.0.headers.clone();
        for name in [&CONTENT_TYPE, &ACCEPT, &VERSION, &SESSION, &METHOD] {
            headers.remove(name);
        }
        if let Some(version) = version.and_then(|v| HeaderValue::from_str(v).ok()) {
            headers.insert(VERSION, version);
        }
        // Only `initialize` names no version, and it opens a session of its own
        // while the last one may still be known here.
        if version.is_some()
            && let Some(session) = self.session_id()
        {
            headers.insert(SESSION, session);
        }
        request.headers(headers)
    }

    /// Read an event stream up to the answer to request `want`, or to its end
    /// when there is none. Everything else on it goes to `incoming`.
    async fn events(
        &self,
        response: Response,
        want: Option<u64>,
    ) -> Result<Option<Value>, McpError> {
        let mut parser = SseParser::default();
        let mut chunks = response.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|e| McpError::Network(causes(e)))?;
            for event in parser.push(&chunk) {
                let message = match Frame::parse(&event) {
                    Ok(Frame::Response { id, result }) => {
                        // An error without an id is about the one request that
                        // was sent: the server could not read it.
                        let unnamed = id.is_null() && result.is_err();
                        if want.is_some_and(|want| unnamed || id == json!(want)) {
                            return result.map(Some).map_err(McpError::Answer);
                        }
                        continue;
                    }
                    Ok(Frame::Request { id, method, params }) => {
                        Incoming::Request { id, method, params }
                    }
                    Ok(Frame::Notification { method, params }) if method == TOOLS_CHANGED => {
                        Incoming::Notification { method, params }
                    }
                    // Progress and the like, which may come in any number.
                    Ok(Frame::Notification { .. }) => continue,
                    Err(error) => {
                        tracing::debug!(%error, "an MCP server sent an event that is no message");
                        continue;
                    }
                };
                if let Err(mpsc::error::TrySendError::Full(_)) = self.0.incoming.try_send(message) {
                    self.0.flooded.cancel();
                    return Err(flood());
                }
            }
            if parser.held() > MAX_MESSAGE {
                return Err(too_large());
            }
        }
        Ok(None)
    }
}

/// Tells a legacy server that nobody waits for a request any more; there, a
/// closed connection means nothing.
struct CancelOnDrop<'a> {
    wire: &'a HttpWire,
    id: u64,
    /// None for a modern server, and for `initialize`, which is never cancelled.
    version: Option<&'a str>,
    armed: bool,
}

impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        let (true, Some(version)) = (self.armed, self.version) else {
            return;
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (wire, version) = (self.wire.clone(), version.to_string());
        let frame = Frame::Notification {
            method: CANCELLED.to_string(),
            params: cancelled(self.id),
        };
        runtime.spawn(async move {
            let _ = wire.tell(&frame, Some(&version)).await;
        });
    }
}

/// Follow a redirect only within the server's own origin: the config's headers
/// go along, and they may hold a secret. And only 307 and 308, which keep the
/// method: after the others a POST would go on as a GET without its message.
fn same_origin(attempt: redirect::Attempt<'_>) -> redirect::Action {
    let first = attempt.previous().first().map(Url::origin);
    let keeps_method = matches!(attempt.status().as_u16(), 307 | 308);
    if keeps_method
        && first == Some(attempt.url().origin())
        && attempt.previous().len() <= MAX_REDIRECTS
    {
        attempt.follow()
    } else {
        attempt.stop()
    }
}

async fn send(request: RequestBuilder) -> Result<Response, McpError> {
    let response = request
        .send()
        .await
        .map_err(|e| McpError::Network(causes(e)))?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status == StatusCode::UNAUTHORIZED {
        return Err(McpError::NeedsSignIn);
    }
    // The error may have no id, which is no whole message: read it alone.
    let error = read(response, 64 * 1024)
        .await
        .ok()
        .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
        .and_then(|body| serde_json::from_value::<RpcError>(body.get("error")?.clone()).ok());
    Err(McpError::Status {
        status: status.as_u16(),
        error,
    })
}

async fn read(response: Response, limit: usize) -> Result<Vec<u8>, McpError> {
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|e| McpError::Network(causes(e)))?;
        if body.len() + chunk.len() > limit {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn flood() -> McpError {
    McpError::Protocol("the server sends more than it takes answers for".into())
}

fn too_large() -> McpError {
    McpError::Protocol("the server's reply is too large".into())
}

fn is_event_stream(response: &Response) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok())
        .is_some_and(|kind| {
            kind.trim_start()
                .to_ascii_lowercase()
                .starts_with("text/event-stream")
        })
}

/// A reqwest error with its causes, which carry the useful part, and without
/// the address, which may hold a secret.
fn causes(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut cause = std::error::Error::source(&error);
    while let Some(inner) = cause {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        cause = inner.source();
    }
    text
}
