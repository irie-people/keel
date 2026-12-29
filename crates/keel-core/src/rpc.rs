//! JSON-RPC 2.0, one message a line: the framing MCP's stdio transport and
//! the Agent Client Protocol share.
//!
//! A [`Peer`] sits on a reader and a writer. It numbers the requests it sends
//! and pairs each with its response; what the other side sends arrives as
//! [`Incoming`]. Which methods exist is the caller's business. [`Frame`] is
//! the message alone, for a transport that is not lines (MCP over HTTP).

use crate::CancellationToken;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

/// A JSON-RPC error object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{message} (code {code})")]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    /// keel's own: the connection ended before an answer came.
    pub const CLOSED: i64 = -32000;

    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn method_not_found(method: &str) -> Self {
        Self::new(
            Self::METHOD_NOT_FOUND,
            format!("method not found: {method}"),
        )
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(Self::INVALID_PARAMS, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(Self::INTERNAL_ERROR, message)
    }

    pub fn closed() -> Self {
        Self::new(Self::CLOSED, "the connection is closed")
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// One JSON-RPC message.
#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: Value,
        result: Result<Value, RpcError>,
    },
}

impl Frame {
    /// Read one message. `params` is `Null` when the message has none.
    /// Batches (a JSON array) are refused: neither protocol uses them.
    pub fn parse(text: &str) -> Result<Frame, RpcError> {
        let value: Value = serde_json::from_str(text)
            .map_err(|e| RpcError::new(RpcError::PARSE_ERROR, format!("parse error: {e}")))?;
        let Value::Object(mut fields) = value else {
            return Err(RpcError::new(
                RpcError::INVALID_REQUEST,
                "a message must be one JSON object",
            ));
        };
        let id = fields.remove("id");
        if let Some(method) = fields.remove("method") {
            let Value::String(method) = method else {
                return Err(RpcError::new(
                    RpcError::INVALID_REQUEST,
                    "method must be a string",
                ));
            };
            let params = fields.remove("params").unwrap_or(Value::Null);
            return Ok(match id {
                Some(id) => Frame::Request { id, method, params },
                None => Frame::Notification { method, params },
            });
        }
        let Some(id) = id else {
            return Err(RpcError::new(
                RpcError::INVALID_REQUEST,
                "a message needs a method or an id",
            ));
        };
        if let Some(error) = fields.remove("error") {
            let error = serde_json::from_value(error).map_err(|e| {
                RpcError::new(RpcError::INVALID_REQUEST, format!("bad error object: {e}"))
            })?;
            return Ok(Frame::Response {
                id,
                result: Err(error),
            });
        }
        match fields.remove("result") {
            Some(result) => Ok(Frame::Response {
                id,
                result: Ok(result),
            }),
            None => Err(RpcError::new(
                RpcError::INVALID_REQUEST,
                "a response needs a result or an error",
            )),
        }
    }

    /// The message as JSON, with `"jsonrpc": "2.0"`. `Null` params are left out.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("jsonrpc".to_string(), json!("2.0"));
        match self {
            Frame::Request { id, method, params } => {
                out.insert("id".to_string(), id.clone());
                out.insert("method".to_string(), json!(method));
                if !params.is_null() {
                    out.insert("params".to_string(), params.clone());
                }
            }
            Frame::Notification { method, params } => {
                out.insert("method".to_string(), json!(method));
                if !params.is_null() {
                    out.insert("params".to_string(), params.clone());
                }
            }
            Frame::Response { id, result } => {
                out.insert("id".to_string(), id.clone());
                match result {
                    Ok(value) => out.insert("result".to_string(), value.clone()),
                    Err(error) => out.insert("error".to_string(), json!(error)),
                };
            }
        }
        Value::Object(out)
    }

    /// The message as one line, without the line break.
    pub fn to_line(&self) -> String {
        self.to_json().to_string()
    }
}

/// What the other side sent that is not an answer to one of our requests.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    /// Answer it with [`Peer::respond`], passing the same `id`.
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// A line that is not a message. A server answers it with
    /// `respond(Value::Null, Err(error))`; a client may ignore it (a server
    /// that prints a log line to its output).
    Invalid {
        line: String,
        error: RpcError,
    },
}

type Waiting = Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>;

struct Inner {
    out: mpsc::UnboundedSender<String>,
    waiting: Waiting,
    next_id: AtomicU64,
    closed: CancellationToken,
}

impl Inner {
    fn send(&self, frame: &Frame) -> Result<(), RpcError> {
        if self.closed.is_cancelled() {
            return Err(RpcError::closed());
        }
        self.out
            .send(frame.to_line())
            .map_err(|_| RpcError::closed())
    }

    fn waiting(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// End the connection: nothing more is read, and every request still
    /// waiting fails as closed.
    fn shut(&self) {
        self.closed.cancel();
        let waiting: Vec<_> = self.waiting().drain().collect();
        for (_, answer) in waiting {
            let _ = answer.send(Err(RpcError::closed()));
        }
    }
}

/// Closes the connection when the last handle to a peer is dropped.
struct Alive(Arc<Inner>);

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.shut();
    }
}

/// Forgets a request whose caller stopped waiting.
struct Forget<'a> {
    inner: &'a Inner,
    id: u64,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.inner.waiting().remove(&self.id);
    }
}

/// One end of a JSON-RPC connection. Cloning gives another handle to the same
/// connection; it closes when the last handle is dropped, when the reader
/// ends, or on [`Peer::close`].
#[derive(Clone)]
pub struct Peer {
    inner: Arc<Inner>,
    _alive: Arc<Alive>,
}

impl Peer {
    /// Start reading `reader` and writing `writer`, one message a line. The
    /// receiver gets what the other side sends; once it is dropped, every
    /// request from the other side is answered "method not found". Needs a
    /// tokio runtime. Messages queue without limit in both directions, so
    /// [`Peer::notify`] and [`Peer::respond`] never wait.
    pub fn start<R, W>(reader: R, writer: W) -> (Peer, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out, lines) = mpsc::unbounded_channel::<String>();
        let (incoming, received) = mpsc::unbounded_channel();
        let inner = Arc::new(Inner {
            out,
            waiting: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            closed: CancellationToken::new(),
        });
        tokio::spawn(write_lines(inner.clone(), lines, writer));
        tokio::spawn(read_lines(inner.clone(), reader, incoming));
        let peer = Peer {
            _alive: Arc::new(Alive(inner.clone())),
            inner,
        };
        (peer, received)
    }

    /// Send a request and wait for its answer. Dropping the future stops
    /// waiting; the other side is not told (send the protocol's own cancel
    /// notification for that).
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        self.inner.waiting().insert(id, answer);
        let _forget = Forget {
            inner: &self.inner,
            id,
        };
        self.inner.send(&Frame::Request {
            id: json!(id),
            method: method.to_string(),
            params,
        })?;
        // A close after this point drains the map and answers "closed".
        answered.await.unwrap_or_else(|_| Err(RpcError::closed()))
    }

    /// Send a notification.
    pub fn notify(&self, method: &str, params: Value) -> Result<(), RpcError> {
        self.inner.send(&Frame::Notification {
            method: method.to_string(),
            params,
        })
    }

    /// Answer a request from the other side.
    pub fn respond(&self, id: Value, result: Result<Value, RpcError>) -> Result<(), RpcError> {
        self.inner.send(&Frame::Response { id, result })
    }

    /// Close the connection. What was already queued is still written.
    pub fn close(&self) {
        self.inner.shut();
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.is_cancelled()
    }

    /// Resolves once the connection is closed.
    pub async fn closed(&self) {
        self.inner.closed.cancelled().await;
    }
}

impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

async fn write_lines<W>(
    inner: Arc<Inner>,
    mut lines: mpsc::UnboundedReceiver<String>,
    mut writer: W,
) where
    W: AsyncWrite + Unpin + Send + 'static,
{
    loop {
        let line = tokio::select! {
            biased;
            line = lines.recv() => line,
            () = inner.closed.cancelled() => None,
        };
        let Some(line) = line else { break };
        if write_line(&mut writer, &line).await.is_err() {
            break;
        }
    }
    // Closed: write what was queued before the close, then let go.
    lines.close();
    while let Ok(line) = lines.try_recv() {
        if write_line(&mut writer, &line).await.is_err() {
            break;
        }
    }
    let _ = writer.shutdown().await;
    inner.shut();
}

async fn write_line<W>(writer: &mut W, line: &str) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

async fn read_lines<R>(inner: Arc<Inner>, reader: R, incoming: mpsc::UnboundedSender<Incoming>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let mut lines = BufReader::new(reader).lines();
    loop {
        let line = tokio::select! {
            () = inner.closed.cancelled() => break,
            line = lines.next_line() => line,
        };
        let Ok(Some(line)) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        match Frame::parse(&line) {
            Ok(Frame::Response { id, result }) => {
                let waiting = id.as_u64().and_then(|id| inner.waiting().remove(&id));
                if let Some(answer) = waiting {
                    let _ = answer.send(result);
                }
            }
            Ok(Frame::Request { id, method, params }) => {
                let request = Incoming::Request {
                    id: id.clone(),
                    method: method.clone(),
                    params,
                };
                if incoming.send(request).is_err() {
                    let _ = inner.send(&Frame::Response {
                        id,
                        result: Err(RpcError::method_not_found(&method)),
                    });
                }
            }
            Ok(Frame::Notification { method, params }) => {
                let _ = incoming.send(Incoming::Notification { method, params });
            }
            Err(error) => {
                let _ = incoming.send(Incoming::Invalid { line, error });
            }
        }
    }
    inner.shut();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two peers joined back to back.
    fn pair() -> (
        Peer,
        mpsc::UnboundedReceiver<Incoming>,
        Peer,
        mpsc::UnboundedReceiver<Incoming>,
    ) {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let (a_read, a_write) = tokio::io::split(a);
        let (b_read, b_write) = tokio::io::split(b);
        let (left, left_in) = Peer::start(a_read, a_write);
        let (right, right_in) = Peer::start(b_read, b_write);
        (left, left_in, right, right_in)
    }

    #[test]
    fn frames_round_trip() {
        let request = Frame::parse(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#).unwrap();
        assert_eq!(
            request,
            Frame::Request {
                id: json!(7),
                method: "ping".into(),
                params: Value::Null
            }
        );
        assert_eq!(
            request.to_json(),
            json!({"jsonrpc": "2.0", "id": 7, "method": "ping"})
        );
        assert!(!request.to_line().contains('\n'));
        let note = Frame::parse(r#"{"jsonrpc":"2.0","method":"n","params":{"a":1}}"#).unwrap();
        assert_eq!(
            note,
            Frame::Notification {
                method: "n".into(),
                params: json!({"a": 1})
            }
        );
        let failed =
            Frame::parse(r#"{"jsonrpc":"2.0","id":"x","error":{"code":-32601,"message":"no"}}"#)
                .unwrap();
        assert_eq!(
            failed,
            Frame::Response {
                id: json!("x"),
                result: Err(RpcError::new(RpcError::METHOD_NOT_FOUND, "no"))
            }
        );
        assert_eq!(Frame::parse(&failed.to_line()).unwrap(), failed);
    }

    #[test]
    fn bad_frames_say_why() {
        assert_eq!(
            Frame::parse("not json").unwrap_err().code,
            RpcError::PARSE_ERROR
        );
        assert_eq!(
            Frame::parse("[]").unwrap_err().code,
            RpcError::INVALID_REQUEST
        );
        assert_eq!(
            Frame::parse(r#"{"jsonrpc":"2.0"}"#).unwrap_err().code,
            RpcError::INVALID_REQUEST
        );
        assert_eq!(
            Frame::parse(r#"{"jsonrpc":"2.0","id":1}"#)
                .unwrap_err()
                .code,
            RpcError::INVALID_REQUEST
        );
    }

    #[tokio::test]
    async fn a_request_gets_its_own_answer() {
        let (left, _left_in, right, mut right_in) = pair();
        let server = tokio::spawn(async move {
            // Answer the two requests in the opposite order.
            let mut held = Vec::new();
            while held.len() < 2 {
                match right_in.recv().await {
                    Some(Incoming::Request { id, params, .. }) => held.push((id, params)),
                    other => panic!("unexpected: {other:?}"),
                }
            }
            for (id, params) in held.into_iter().rev() {
                right.respond(id, Ok(json!({"echo": params}))).unwrap();
            }
            right
        });
        let (one, two) = tokio::join!(
            left.request("echo", json!(1)),
            left.request("echo", json!(2))
        );
        assert_eq!(one.unwrap(), json!({"echo": 1}));
        assert_eq!(two.unwrap(), json!({"echo": 2}));
        drop(server.await.unwrap());
    }

    #[tokio::test]
    async fn notifications_and_errors_arrive() {
        let (left, _left_in, right, mut right_in) = pair();
        left.notify("progress", json!({"n": 1})).unwrap();
        assert_eq!(
            right_in.recv().await,
            Some(Incoming::Notification {
                method: "progress".into(),
                params: json!({"n": 1})
            })
        );
        let asked = tokio::spawn({
            let left = left.clone();
            async move { left.request("nope", Value::Null).await }
        });
        let Some(Incoming::Request { id, method, .. }) = right_in.recv().await else {
            panic!("expected a request");
        };
        right
            .respond(id, Err(RpcError::method_not_found(&method)))
            .unwrap();
        let err = asked.await.unwrap().unwrap_err();
        assert_eq!(err.code, RpcError::METHOD_NOT_FOUND);
        assert_eq!(err.to_string(), "method not found: nope (code -32601)");
    }

    #[tokio::test]
    async fn with_no_receiver_every_request_is_refused() {
        let (left, _left_in, _right, right_in) = pair();
        drop(right_in);
        let err = left.request("anything", Value::Null).await.unwrap_err();
        assert_eq!(err.code, RpcError::METHOD_NOT_FOUND);
    }

    #[tokio::test]
    async fn closing_fails_what_was_waiting() {
        let (left, _left_in, right, mut right_in) = pair();
        let asked = tokio::spawn({
            let left = left.clone();
            async move { left.request("slow", Value::Null).await }
        });
        // The request arrived, so it is waiting; then the other side goes away.
        assert!(matches!(
            right_in.recv().await,
            Some(Incoming::Request { .. })
        ));
        right.close();
        drop(right);
        let err = asked.await.unwrap().unwrap_err();
        assert_eq!(err.code, RpcError::CLOSED);
        left.closed().await;
        assert!(left.is_closed());
        assert_eq!(left.notify("late", Value::Null), Err(RpcError::closed()));
    }

    #[tokio::test]
    async fn a_line_that_is_no_message_is_handed_over() {
        let (a, b) = tokio::io::duplex(1024);
        let (a_read, a_write) = tokio::io::split(a);
        let (_peer, mut incoming) = Peer::start(a_read, a_write);
        let (_b_read, mut b_write) = tokio::io::split(b);
        b_write
            .write_all(b"starting up...\n\n{\"jsonrpc\":\"2.0\",\"method\":\"ready\"}\n")
            .await
            .unwrap();
        match incoming.recv().await {
            Some(Incoming::Invalid { line, error }) => {
                assert_eq!(line, "starting up...");
                assert_eq!(error.code, RpcError::PARSE_ERROR);
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert_eq!(
            incoming.recv().await,
            Some(Incoming::Notification {
                method: "ready".into(),
                params: Value::Null
            })
        );
    }

    #[tokio::test]
    async fn dropping_the_last_handle_closes_the_connection() {
        let (left, _left_in, right, mut right_in) = pair();
        let again = left.clone();
        drop(left);
        assert!(!again.is_closed());
        drop(again);
        // The other side reads the end of the stream and closes too.
        assert_eq!(right_in.recv().await, None);
        right.closed().await;
    }
}
