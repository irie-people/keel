//! The two transports behind one face.

use super::error::McpError;
use super::http::HttpWire;
use http::{HeaderName, HeaderValue};
use keel_core::rpc::{Frame, Incoming, Peer, RpcError};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// One request, with what only HTTP needs beside it.
pub(crate) struct Ask<'a> {
    pub method: &'a str,
    pub params: Value,
    /// The protocol version, once it is agreed.
    pub version: Option<&'a str>,
    /// Whether the request is of the revisions without a handshake.
    pub modern: bool,
    pub headers: Vec<(HeaderName, HeaderValue)>,
}

pub(crate) enum Wire {
    /// One message a line: stdio.
    Lines(Peer),
    Http(HttpWire),
}

/// What a server sends unasked, in order.
pub(crate) enum Inbox {
    Lines(mpsc::UnboundedReceiver<Incoming>),
    Http(mpsc::Receiver<Incoming>),
}

impl Inbox {
    pub(crate) async fn recv(&mut self) -> Option<Incoming> {
        match self {
            Inbox::Lines(incoming) => incoming.recv().await,
            Inbox::Http(incoming) => incoming.recv().await,
        }
    }
}

/// Tells a server on stdio that nobody waits for a request any more, when the
/// call is cancelled or runs out of time.
struct CancelLine<'a> {
    peer: &'a Peer,
    id: u64,
    armed: bool,
}

impl Drop for CancelLine<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.peer.notify(CANCELLED, cancelled(self.id));
        }
    }
}

pub(super) const CANCELLED: &str = "notifications/cancelled";

/// The params of [`CANCELLED`].
pub(super) fn cancelled(id: u64) -> Value {
    json!({"requestId": id, "reason": "the caller stopped waiting"})
}

impl Wire {
    pub(crate) async fn ask(&self, ask: Ask<'_>) -> Result<Value, McpError> {
        match self {
            Wire::Lines(peer) => {
                let failed = |e: RpcError| {
                    if e.code == RpcError::CLOSED && peer.is_ended() {
                        McpError::Closed
                    } else {
                        McpError::Answer(e)
                    }
                };
                let sent = peer.send_request(ask.method, ask.params).map_err(failed)?;
                // `initialize` must never be cancelled. `server/discover` is
                // dropped only once the server has shown it is an older one,
                // which knows nothing of the request.
                let opening = matches!(ask.method, "initialize" | "server/discover");
                let mut cancel = CancelLine {
                    peer,
                    id: sent.id,
                    armed: !opening,
                };
                let answer = sent.answer().await;
                cancel.armed = false;
                answer.map_err(failed)
            }
            Wire::Http(http) => http.ask(ask).await,
        }
    }

    pub(crate) async fn notify(
        &self,
        method: &str,
        params: Value,
        version: &str,
    ) -> Result<(), McpError> {
        match self {
            Wire::Lines(peer) => peer.notify(method, params).map_err(|_| McpError::Closed),
            Wire::Http(http) => {
                let frame = Frame::Notification {
                    method: method.to_string(),
                    params,
                };
                http.tell(&frame, Some(version)).await
            }
        }
    }

    pub(crate) async fn respond(
        &self,
        id: Value,
        result: Result<Value, RpcError>,
        version: Option<&str>,
    ) {
        match self {
            Wire::Lines(peer) => {
                let _ = peer.respond(id, result);
            }
            Wire::Http(http) => {
                let _ = http.tell(&Frame::Response { id, result }, version).await;
            }
        }
    }
}
