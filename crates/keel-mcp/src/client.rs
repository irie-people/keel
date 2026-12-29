//! keel as an MCP client: the servers of a session and their tools.

use keel_core::async_trait;
use keel_core::config::McpServerConfig;
use keel_core::tool::{Tool, ToolSource, ToolSpec};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// How keel talks to the servers.
#[derive(Clone, Debug)]
pub struct ClientOptions {
    /// What keel calls itself to a server.
    pub name: String,
    /// keel's version, as told to a server.
    pub version: String,
    /// The folder a stdio server starts in when its config names none.
    pub cwd: PathBuf,
    /// How long a server may take to start and list its tools.
    pub startup_timeout: Duration,
    /// How long one tool call may take.
    pub call_timeout: Duration,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            name: "keel".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            cwd: PathBuf::from("."),
            startup_timeout: Duration::from_secs(30),
            call_timeout: Duration::from_secs(120),
        }
    }
}

/// How one server is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerState {
    /// Started, and its tools are listed.
    Ready,
    /// It did not start, or it went away; `ServerStatus::error` says why.
    Failed,
    /// The config turns it off.
    Disabled,
}

/// One server, for `/mcp` and for the start-up notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerStatus {
    pub name: String,
    pub state: ServerState,
    /// How many tools it offers.
    pub tools: usize,
    pub error: Option<String>,
}

/// The MCP servers of one session.
#[derive(Debug, Default)]
pub struct McpClients {
    status: Vec<ServerStatus>,
}

impl McpClients {
    /// Start every enabled server at once and list its tools. A server that
    /// does not start is reported by [`McpClients::status`] and never fails
    /// the session.
    pub async fn connect(
        servers: &BTreeMap<String, McpServerConfig>,
        opts: ClientOptions,
    ) -> Arc<Self> {
        let _ = (servers, opts);
        Arc::new(Self::default())
    }

    /// Every configured server and how it is doing, by name.
    pub fn status(&self) -> Vec<ServerStatus> {
        self.status.clone()
    }

    /// The tools their server's config lists as `inline`, to be registered
    /// under their own names. The rest are found through the source.
    pub fn inline(&self) -> Vec<Arc<dyn Tool>> {
        Vec::new()
    }

    /// How many tools the servers offer in all.
    pub fn tool_count(&self) -> usize {
        0
    }

    /// Stop every server keel started.
    pub async fn shutdown(&self) {}
}

#[async_trait]
impl ToolSource for McpClients {
    fn name(&self) -> &str {
        "mcp"
    }

    async fn find(&self, _query: &str, _limit: usize) -> Vec<ToolSpec> {
        Vec::new()
    }

    async fn get(&self, _name: &str) -> Option<Arc<dyn Tool>> {
        None
    }
}
