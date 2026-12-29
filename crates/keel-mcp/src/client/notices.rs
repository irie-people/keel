//! What a server sends unasked: hearing it, and answering it.

use super::connection::Connection;
use super::error::McpError;
use super::wire::{Inbox, Wire};
use keel_core::rpc::{Incoming, RpcError};
use keel_core::util;
use serde_json::{Value, json};
use std::sync::Weak;
use std::time::Duration;
use tokio::time::Instant;

pub(super) const TOOLS_CHANGED: &str = "notifications/tools/list_changed";

/// A stream of notices that lasted this long was a good one.
const GOOD: Duration = Duration::from_secs(60);
/// How many short streams in a row before keel stops asking for another.
const TRIES: u32 = 8;

impl Connection {
    /// Hear about changed tools for as long as the server says; the notices
    /// arrive like any other message. Returns when there will be nothing to
    /// hear. `server` is its name, for the log.
    pub(crate) async fn listen(&self, server: &str) {
        let mut failed = 0;
        while let Some(session) = self.session() {
            // Only an older HTTP server has sessions, and a new one may have
            // notices where the last had none.
            let sessions = match &self.wire {
                Wire::Http(http) if !session.modern => Some(http),
                // On stdio an older server just sends its notices.
                Wire::Lines(_) if !session.modern => return,
                _ => None,
            };
            if !session.list_changed {
                if sessions.is_none() {
                    return;
                }
                self.reopened.notified().await;
                continue;
            }
            let since = Instant::now();
            let ended = match sessions {
                Some(http) => tokio::select! {
                    biased;
                    // The stream belongs to the session before this one.
                    () = self.reopened.notified() => {
                        failed = 0;
                        continue;
                    }
                    ended = http.listen(&session.version) => ended,
                },
                None => {
                    let params = json!({"notifications": {"toolsListChanged": true}});
                    self.request("subscriptions/listen", params, &[])
                        .await
                        .map(drop)
                }
            };
            if since.elapsed() >= GOOD {
                failed = 0;
            }
            failed += 1;
            let refused = is_refusal(&ended) || matches!(self.wire, Wire::Lines(_));
            if refused || failed > TRIES {
                if !refused {
                    tracing::warn!(
                        server,
                        "an MCP server keeps closing its stream of notices: \
                         keel no longer hears when its tools change"
                    );
                }
                if sessions.is_none() {
                    return;
                }
                self.reopened.notified().await;
                failed = 0;
                continue;
            }
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(1 << (failed - 1))) => {
                    // A notice may have been missed meanwhile.
                    self.changed.notify_one();
                }
                () = self.reopened.notified() => failed = 0,
            }
        }
    }

    /// Answer what the server asks. keel declares no capability, so only
    /// `ping` has an answer.
    async fn answer(&self, id: Value, method: &str) {
        let session = self.session();
        if session.as_ref().is_some_and(|s| s.modern) {
            // Since 2026-07-28 a server sends no requests and a client must
            // write no responses.
            tracing::debug!(method, "ignored a request from an MCP server");
            return;
        }
        let result = match method {
            "ping" => Ok(json!({})),
            _ => Err(RpcError::method_not_found(method)),
        };
        let version = session.as_ref().map(|s| s.version.as_str());
        self.wire.respond(id, result, version).await;
    }
}

/// Whether the server has no such stream, rather than having lost one.
fn is_refusal(ended: &Result<(), McpError>) -> bool {
    match ended {
        // Too slow or too often: it may work later.
        Err(McpError::Status {
            status: 408 | 429, ..
        }) => false,
        Err(McpError::Status { status, .. }) => *status < 500,
        Err(McpError::Answer(_) | McpError::NeedsSignIn | McpError::Protocol(_)) => true,
        _ => false,
    }
}

/// Handle what a server sends unasked, until the connection ends.
pub(crate) async fn pump(connection: Weak<Connection>, mut inbox: Inbox) {
    while let Some(message) = inbox.recv().await {
        let Some(connection) = connection.upgrade() else {
            return;
        };
        match message {
            Incoming::Notification { method, .. } => {
                if method == TOOLS_CHANGED {
                    connection.changed.notify_one();
                }
            }
            Incoming::Request { id, method, .. } => connection.answer(id, &method).await,
            // A server that prints a log line where only messages belong.
            Incoming::Invalid { line, .. } => {
                let line = util::truncate_middle(&line, 200);
                tracing::debug!(line, "an MCP server sent something that is no message");
            }
        }
    }
}
