//! `keel acp` and `keel mcp`: keel as a server on standard input and output.
//!
//! Standard output carries the protocol and nothing else; keel's log is a
//! file. Each ends when its client closes standard input.

use crate::factory::Factory;
use crate::repl::CLOSE_WAIT;
use keel_core::host::HostFactory;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

/// What keel calls itself to a client.
const NAME: &str = "keel";

/// `keel acp`: serve an editor over the Agent Client Protocol. The editor
/// opens sessions, sends prompts and answers the permission questions.
pub async fn acp(factory: &Arc<Factory>, cwd: PathBuf) -> ExitCode {
    let hosts: Arc<dyn HostFactory> = factory.clone();
    let opts = keel_acp::AcpOptions {
        name: NAME.to_string(),
        version: keel_core::VERSION.to_string(),
        cwd,
    };
    let result = keel_acp::serve(hosts, opts, tokio::io::stdin(), tokio::io::stdout()).await;
    ended(factory, result.map_err(|e| e.to_string())).await
}

/// `keel mcp`: serve keel's sessions as MCP tools, so that another agent can
/// start one, say more to it, wait for it, read it and stop it.
pub async fn mcp(factory: &Arc<Factory>, cwd: PathBuf) -> ExitCode {
    let hosts: Arc<dyn HostFactory> = factory.clone();
    let opts = keel_mcp::ServeOptions {
        name: NAME.to_string(),
        version: keel_core::VERSION.to_string(),
        cwd,
    };
    let result = keel_mcp::serve(hosts, opts, tokio::io::stdin(), tokio::io::stdout()).await;
    ended(factory, result.map_err(|e| e.to_string())).await
}

/// Both servers close the sessions they opened. This closes what is left,
/// such as a session one of those started and did not see end.
async fn ended(factory: &Arc<Factory>, result: Result<(), String>) -> ExitCode {
    if tokio::time::timeout(CLOSE_WAIT, factory.close_all())
        .await
        .is_err()
    {
        tracing::warn!("the sessions took too long to close");
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("keel: {e}");
            ExitCode::from(1)
        }
    }
}
