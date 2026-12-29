//! Why talking to a server failed, classified once.

use keel_core::rpc::RpcError;
use keel_core::util;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub(crate) enum McpError {
    /// The config entry cannot be used as it is.
    #[error("{0}")]
    Config(String),
    /// The program did not start.
    #[error("{0}")]
    Start(String),
    #[error("this server needs a sign-in, which keel does not do yet")]
    NeedsSignIn,
    /// The server answered with a JSON-RPC error.
    #[error("{0}")]
    Answer(RpcError),
    /// An HTTP status that is not success, with the JSON-RPC error its body
    /// held, if any.
    #[error("{}", status_line(*.status, .error.as_ref()))]
    Status {
        status: u16,
        error: Option<RpcError>,
    },
    /// What came back is not the protocol.
    #[error("{0}")]
    Protocol(String),
    #[error("cannot reach the server: {0}")]
    Network(String),
    /// The connection ended before an answer came.
    #[error("the server went away")]
    Closed,
    #[error("the server did not start within {}s", .0.as_secs_f32())]
    StartTimeout(Duration),
    #[error("the tool asked for more input, which keel cannot give to an MCP server yet")]
    NeedsInput,
}

fn status_line(status: u16, error: Option<&RpcError>) -> String {
    match error {
        Some(error) => format!("the server answered HTTP {status}: {error}"),
        None => format!("the server answered HTTP {status}"),
    }
}

/// Text of a server's own, safe to print on a line of the terminal: without
/// control characters, which could move the cursor or set the title, and at
/// most `max` characters.
pub(crate) fn plain(text: &str, max: usize) -> String {
    let words = text.split(|c: char| c.is_control() || c.is_whitespace());
    let line: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    util::truncate_middle(&line.join(" "), max)
}

impl McpError {
    /// The JSON-RPC error the server gave, whichever way it came.
    pub(crate) fn rpc(&self) -> Option<&RpcError> {
        match self {
            McpError::Answer(error) => Some(error),
            McpError::Status { error, .. } => error.as_ref(),
            _ => None,
        }
    }
}
