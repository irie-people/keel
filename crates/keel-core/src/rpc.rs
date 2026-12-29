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
    /// Cancelled once nothing more will be read from the other side.
    ended: CancellationToken,
    /// Cancelled once the writer has written what was queued and let go.
    written: CancellationToken,
    /// Stay open for answers and notifications after the reader ends.
    linger: bool,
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

    /// The other side will send nothing more, so no answer can come: every
    /// request still waiting fails as closed, and so does each new one.
    fn end(&self) {
        self.ended.cancel();
        let waiting: Vec<_> = self.waiting().drain().collect();
        for (_, answer) in waiting {
            let _ = answer.send(Err(RpcError::closed()));
        }
    }

    /// End the connection: nothing more is read, and every request still
    /// waiting fails as closed.
    fn shut(&self) {
        self.closed.cancel();
        self.end();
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
struct Forget {
    inner: Arc<Inner>,
    id: u64,
}

impl Drop for Forget {
    fn drop(&mut self) {
        self.inner.waiting().remove(&self.id);
    }
}

/// A request that went out and whose answer has not been taken yet, from
/// [`Peer::send_request`]. Dropping it stops waiting; the other side is not
/// told. Holding one does not keep the connection open.
pub struct Sent {
    /// The id the request went out with: what a protocol's own cancel
    /// notification names.
    pub id: u64,
    answered: oneshot::Receiver<Result<Value, RpcError>>,
    _forget: Forget,
}

impl Sent {
    /// Wait for the answer. A connection that closes, or whose other side
    /// stops sending, answers with [`RpcError::CLOSED`].
    pub async fn answer(self) -> Result<Value, RpcError> {
        let Sent {
            answered, _forget, ..
        } = self;
        answered.await.unwrap_or_else(|_| Err(RpcError::closed()))
    }
}

impl std::fmt::Debug for Sent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sent")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// One end of a JSON-RPC connection. Cloning gives another handle to the same
/// connection; it closes when the last handle is dropped, on [`Peer::close`],
/// or when the reader ends (a peer from [`Peer::serve`] stays open then, to
/// write the answers it still owes).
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
        Self::open(reader, writer, false)
    }

    /// Like [`Peer::start`], for the side that answers: when the reader ends
    /// the receiver ends too, but the connection stays open, so the answers
    /// to what was read just before can still be written, and notifications
    /// with them. Nothing more can be asked of the other side from then on:
    /// a request fails as closed. End with [`Peer::close`], then wait for
    /// [`Peer::written`] before the process exits.
    pub fn serve<R, W>(reader: R, writer: W) -> (Peer, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::open(reader, writer, true)
    }

    fn open<R, W>(reader: R, writer: W, linger: bool) -> (Peer, mpsc::UnboundedReceiver<Incoming>)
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
            ended: CancellationToken::new(),
            written: CancellationToken::new(),
            linger,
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
        self.send_request(method, params)?.answer().await
    }

    /// Send a request without waiting for its answer: [`Sent::answer`] waits,
    /// and [`Sent::id`] is the id it went out with, for a caller that may
    /// have to tell the other side to stop working on it.
    pub fn send_request(&self, method: &str, params: Value) -> Result<Sent, RpcError> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        // Waiting first, the checks after: an end or a close that comes
        // before a check fails the request here, and one that comes after
        // drains the map and answers "closed".
        self.inner.waiting().insert(id, answer);
        let forget = Forget {
            inner: self.inner.clone(),
            id,
        };
        if self.inner.ended.is_cancelled() {
            return Err(RpcError::closed());
        }
        self.inner.send(&Frame::Request {
            id: json!(id),
            method: method.to_string(),
            params,
        })?;
        Ok(Sent {
            id,
            answered,
            _forget: forget,
        })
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

    /// Whether nothing more will be read: the reader ended, or the
    /// connection closed.
    pub fn is_ended(&self) -> bool {
        self.inner.ended.is_cancelled()
    }

    /// Resolves once nothing more will be read. For a peer from
    /// [`Peer::serve`] this comes before the close.
    pub async fn ended(&self) {
        self.inner.ended.cancelled().await;
    }

    /// Resolves once the connection is closed and what was queued before the
    /// close has been written, or the writer failed.
    pub async fn written(&self) {
        self.inner.written.cancelled().await;
    }
}

impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("closed", &self.is_closed())
            .field("ended", &self.is_ended())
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
    inner.written.cancel();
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
    // The receiver ends before anyone can see `ended`, so whoever waits for
    // the end finds nothing left to read.
    drop(incoming);
    if inner.linger {
        inner.end();
    } else {
        inner.shut();
    }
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
        assert!(right.is_ended());
    }

    #[tokio::test]
    async fn a_sent_request_names_its_id_and_takes_its_answer() {
        let (left, _left_in, right, mut right_in) = pair();
        let first = left.send_request("slow", json!(1)).unwrap();
        let second = left.send_request("slow", json!(2)).unwrap();
        assert_ne!(first.id, second.id);
        for sent in [&first, &second] {
            match right_in.recv().await {
                Some(Incoming::Request { id, .. }) => assert_eq!(id, json!(sent.id)),
                other => panic!("unexpected: {other:?}"),
            }
        }
        // The id is enough to tell the other side to stop, and the answer
        // still finds its request.
        left.notify("cancel", json!({"id": second.id})).unwrap();
        assert_eq!(
            right_in.recv().await,
            Some(Incoming::Notification {
                method: "cancel".into(),
                params: json!({"id": second.id})
            })
        );
        right
            .respond(json!(second.id), Err(RpcError::internal("stopped")))
            .unwrap();
        right.respond(json!(first.id), Ok(json!("done"))).unwrap();
        assert_eq!(first.answer().await, Ok(json!("done")));
        assert_eq!(second.answer().await.unwrap_err().message, "stopped");
    }

    #[tokio::test]
    async fn a_sent_request_that_is_dropped_is_forgotten() {
        let (left, _left_in, _right, _right_in) = pair();
        let sent = left.send_request("slow", Value::Null).unwrap();
        assert_eq!(left.inner.waiting().len(), 1);
        drop(sent);
        assert!(left.inner.waiting().is_empty());
        // It does not keep the connection open either.
        let held = left.send_request("slow", Value::Null).unwrap();
        let inner = left.inner.clone();
        drop(left);
        assert!(inner.closed.is_cancelled());
        assert_eq!(held.answer().await, Err(RpcError::closed()));
    }

    type ClientLines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;
    type ClientWrite = tokio::io::WriteHalf<tokio::io::DuplexStream>;

    /// A serving peer on one end, and the bare stream of the other.
    struct Served {
        peer: Peer,
        incoming: mpsc::UnboundedReceiver<Incoming>,
        lines: ClientLines,
        client: ClientWrite,
    }

    fn served() -> Served {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let (a_read, a_write) = tokio::io::split(a);
        let (b_read, b_write) = tokio::io::split(b);
        let (peer, incoming) = Peer::serve(a_read, a_write);
        Served {
            peer,
            incoming,
            lines: BufReader::new(b_read).lines(),
            client: b_write,
        }
    }

    #[tokio::test]
    async fn a_serving_peer_answers_what_it_read_before_the_end() {
        let Served {
            peer,
            mut incoming,
            mut lines,
            mut client,
        } = served();
        client
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"work\"}\n")
            .await
            .unwrap();
        // The client has said all it will say; it still reads.
        client.shutdown().await.unwrap();
        let id = match incoming.recv().await {
            Some(Incoming::Request { id, .. }) => id,
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(incoming.recv().await, None);
        peer.ended().await;
        assert!(peer.is_ended());
        assert!(!peer.is_closed());

        // Nothing can be asked of a side that has stopped sending.
        assert_eq!(
            peer.request("ask", Value::Null).await,
            Err(RpcError::closed())
        );
        assert!(peer.inner.waiting().is_empty());
        // What is owed can still be written.
        peer.notify("progress", json!({"n": 1})).unwrap();
        peer.respond(id, Ok(json!("done"))).unwrap();
        peer.close();
        peer.written().await;
        assert_eq!(peer.notify("late", Value::Null), Err(RpcError::closed()));

        let mut seen = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            seen.push(Frame::parse(&line).unwrap());
        }
        assert_eq!(
            seen,
            vec![
                Frame::Notification {
                    method: "progress".into(),
                    params: json!({"n": 1})
                },
                Frame::Response {
                    id: json!(5),
                    result: Ok(json!("done"))
                },
            ]
        );
    }

    #[tokio::test]
    async fn a_request_waiting_at_the_readers_end_fails_while_serving() {
        let Served {
            peer,
            mut incoming,
            mut lines,
            mut client,
        } = served();
        let sent = peer.send_request("ask", Value::Null).unwrap();
        // The request went out, so it is waiting; then the client stops.
        assert!(lines.next_line().await.unwrap().is_some());
        client.shutdown().await.unwrap();
        assert_eq!(sent.answer().await, Err(RpcError::closed()));
        assert_eq!(incoming.recv().await, None);
        assert!(!peer.is_closed());
        peer.notify("still here", Value::Null).unwrap();
    }

    #[tokio::test]
    async fn a_close_is_an_end_and_writes_what_was_queued() {
        let (left, _left_in, _right, mut right_in) = pair();
        left.notify("last", Value::Null).unwrap();
        left.close();
        assert!(left.is_ended());
        left.ended().await;
        left.written().await;
        assert_eq!(
            right_in.recv().await,
            Some(Incoming::Notification {
                method: "last".into(),
                params: Value::Null
            })
        );
        assert_eq!(
            left.send_request("ask", Value::Null).unwrap_err(),
            RpcError::closed()
        );
    }
}
