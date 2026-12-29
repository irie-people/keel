//! keel-acp: keel as an Agent Client Protocol agent.
//!
//! [`serve`] speaks ACP (JSON-RPC 2.0, one message per line) with one client
//! and opens every session through a [`HostFactory`], the same door the
//! terminal uses, so a session behaves alike whoever drives it.
#![forbid(unsafe_code)]

use keel_core::host::HostFactory;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};

/// What the agent says about itself, and where its sessions start.
#[derive(Clone, Debug)]
pub struct AcpOptions {
    /// The agent's name, as `initialize` reports it.
    pub name: String,
    /// The agent's version.
    pub version: String,
    /// The folder a session starts in when the client names none.
    pub cwd: PathBuf,
}

/// Why serving a client ended badly.
#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    #[error("acp: {0}")]
    Io(#[from] std::io::Error),
    #[error("acp: {0}")]
    Protocol(String),
}

/// Serve one client until it closes `input`: `Ok` when the client left in
/// order, with every session it opened closed.
pub async fn serve<R, W>(
    hosts: Arc<dyn HostFactory>,
    opts: AcpOptions,
    input: R,
    output: W,
) -> Result<(), AcpError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let _ = (hosts, opts, input, output);
    Err(AcpError::Protocol(
        "this build of keel does not speak ACP yet".to_string(),
    ))
}
