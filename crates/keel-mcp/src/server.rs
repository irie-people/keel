//! `keel mcp`: keel as an MCP server.
//!
//! One JSON message a line in, one out. [`protocol`] reads both generations of
//! the protocol, [`tools`] is the five tools a caller sees, and [`sessions`]
//! holds the sessions they open and the turns those run.

mod protocol;
mod sessions;
mod tools;

use keel_core::CancellationToken;
use keel_core::host::HostFactory;
use keel_core::rpc::{Incoming, Peer, RpcError};
use protocol::{Protocol, Reply};
use serde_json::Value;
use sessions::Sessions;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task::{Id, JoinError, JoinSet};

/// What the server says about itself, and where its sessions start.
#[derive(Clone, Debug)]
pub struct ServeOptions {
    /// The server's name, as `initialize` reports it.
    pub name: String,
    /// The server's version.
    pub version: String,
    /// The folder a launched session starts in when the caller names none.
    pub cwd: PathBuf,
}

/// Why serving a client ended badly.
#[derive(Debug, thiserror::Error)]
pub enum McpServeError {
    #[error("mcp: {0}")]
    Io(#[from] std::io::Error),
    #[error("mcp: {0}")]
    Protocol(String),
}

/// Serve one client on `input` and `output` until it closes `input`. The
/// client launches keel sessions through `hosts` and follows them with the
/// server's tools: `launch`, `send`, `wait`, `read` and `stop`.
///
/// No session outlives the call: every turn is cancelled, the calls in flight
/// are answered and every session is closed before it returns. A failed read
/// or write ends it the same way.
pub async fn serve<R, W>(
    hosts: Arc<dyn HostFactory>,
    opts: ServeOptions,
    input: R,
    output: W,
) -> Result<(), McpServeError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    // `serve`, not `start`: what was read just before the input ended can
    // still be answered.
    let (peer, mut incoming) = Peer::serve(input, output);
    let mut protocol = Protocol::new(&opts.name, &opts.version);
    let sessions = Arc::new(Sessions::new(hosts, opts.cwd));
    // If this future is dropped, the turns end with it.
    let _guard = sessions.cancel_on_drop();
    let mut calls = JoinSet::new();
    let mut flights = Flights::new();

    loop {
        let message = tokio::select! {
            message = incoming.recv() => message,
            Some(done) = calls.join_next_with_id() => {
                land(&peer, &mut flights, done);
                continue;
            }
        };
        // An answer that cannot be written means the caller is gone, and the
        // next read says so: nothing to do about it here.
        match message {
            None => break,
            Some(Incoming::Request { id, method, params }) => {
                match protocol.handle(&id, &method, params) {
                    Reply::Now(result) => {
                        let _ = peer.respond(id, result);
                    }
                    Reply::Call(call) => {
                        let cancel = CancellationToken::new();
                        // Here, in the loop, so that calls take effect in the
                        // order they were sent.
                        let answer = call.start(&sessions, cancel.clone());
                        let (peer, to) = (peer.clone(), id.clone());
                        let task = calls.spawn(async move {
                            if let Some(result) = answer.await {
                                let _ = peer.respond(to, result);
                            }
                        });
                        flights.insert(task.id(), (id, cancel));
                    }
                }
            }
            Some(Incoming::Notification { method, params }) => {
                if method == "notifications/cancelled" {
                    let named = params.get("requestId");
                    for (_, cancel) in flights.values().filter(|(id, _)| Some(id) == named) {
                        cancel.cancel();
                    }
                }
            }
            Some(Incoming::Invalid { error, .. }) => {
                let _ = peer.respond(Value::Null, Err(error));
            }
        }
    }

    // The turns first: the caller has left, however long a launch in flight
    // still takes to open. Its turn then starts already cancelled, and its
    // session is closed with the rest.
    sessions.cancel_turns();
    while let Some(done) = calls.join_next_with_id().await {
        land(&peer, &mut flights, done);
    }
    sessions.shutdown().await;
    peer.close();
    peer.written().await;
    Ok(())
}

/// The calls in flight, by task: the request's id, and what a
/// `notifications/cancelled` for it sets off.
type Flights = HashMap<Id, (Value, CancellationToken)>;

/// Forget a call that has ended. One that panicked has answered nothing yet.
fn land(peer: &Peer, flights: &mut Flights, done: Result<(Id, ()), JoinError>) {
    let (task, failed) = match done {
        Ok((task, ())) => (task, false),
        Err(error) => (error.id(), true),
    };
    if let Some((id, _)) = flights.remove(&task)
        && failed
    {
        let _ = peer.respond(id, Err(RpcError::internal("the call failed")));
    }
}
