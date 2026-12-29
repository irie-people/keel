//! `keel mcp`: keel as an MCP server.

use keel_core::host::HostFactory;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};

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
    let _ = (hosts, opts, input, output);
    Err(McpServeError::Protocol(
        "this build of keel cannot serve MCP yet".to_string(),
    ))
}
