//! keel as an MCP client: the servers of a session and their tools.
//!
//! [`McpClients`] starts the configured servers and is one [`ToolSource`] over
//! all of them. Beneath it, `server` is one server and the tasks that keep its
//! state true, `connection` the protocol in both its generations, and `wire`
//! the two transports: lines over a child `process`, and `http`.

mod connection;
mod error;
mod http;
mod negotiate;
mod notices;
mod params;
mod plan;
mod process;
mod search;
mod server;
mod sse;
#[cfg(test)]
pub(crate) mod tests;
mod tool;
mod wire;

use self::connection::ToolDef;
use self::server::{Server, server_part};
use self::tool::McpTool;
use futures::future::join_all;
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
    /// Variables of keel's environment whose names start with one of these
    /// are not handed to a stdio server, unless its own `env` names them.
    pub scrub_env_prefixes: Vec<String>,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            name: "keel".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            cwd: PathBuf::from("."),
            startup_timeout: Duration::from_secs(30),
            call_timeout: Duration::from_secs(120),
            scrub_env_prefixes: Vec::new(),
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

/// The MCP servers of one session. Call [`McpClients::shutdown`] when the
/// session ends: dropping this kills each server, but not what it started.
#[derive(Default)]
pub struct McpClients {
    /// By name.
    servers: Vec<Arc<Server>>,
}

impl McpClients {
    /// Start every enabled server at once and list its tools. A server that
    /// does not start is reported by [`McpClients::status`] and never fails
    /// the session. Of two servers whose names are one inside a tool's name,
    /// the later in name order is not started, and its status names both.
    pub async fn connect(
        servers: &BTreeMap<String, McpServerConfig>,
        opts: ClientOptions,
    ) -> Arc<Self> {
        let mut taken: BTreeMap<String, &str> = BTreeMap::new();
        let starting = servers.iter().map(|(name, config)| {
            let first = config
                .enabled
                .then(|| *taken.entry(server_part(name)).or_insert(name))
                .filter(|first| *first != name.as_str());
            let opts = &opts;
            async move {
                match first {
                    Some(first) => Server::left_out(name, config, opts, first),
                    None => Server::start(name, config, opts).await,
                }
            }
        });
        Arc::new(Self {
            servers: join_all(starting).await,
        })
    }

    /// Every configured server and how it is doing, by name.
    pub fn status(&self) -> Vec<ServerStatus> {
        self.servers.iter().map(|server| server.status()).collect()
    }

    /// The protocol revision agreed with a server, once it is open.
    pub fn protocol(&self, server: &str) -> Option<String> {
        let server = self.servers.iter().find(|s| s.name() == server)?;
        Some(server.session()?.version)
    }

    /// The tools their server's config lists as `inline`, to be registered
    /// under their own names, in name order. The rest are found through the
    /// source.
    pub fn inline(&self) -> Vec<Arc<dyn Tool>> {
        self.offered()
            .into_iter()
            .filter(|(_, (server, def))| server.inline.contains(&def.name))
            .map(|(name, (server, def))| {
                Arc::new(McpTool::new(name, server.clone(), def)) as Arc<dyn Tool>
            })
            .collect()
    }

    /// The tools a running server's config lists as `inline` that the server
    /// does not offer: `(server, tool)`.
    pub(crate) fn missing_inline(&self) -> Vec<(String, String)> {
        let mut missing = Vec::new();
        for server in &self.servers {
            if server.failure().is_some() {
                continue;
            }
            let tools = server.tools();
            for name in &server.inline {
                if !tools.values().any(|def| def.name == *name) {
                    missing.push((server.name().to_string(), name.clone()));
                }
            }
        }
        missing
    }

    /// How many tools the servers offer in all.
    pub fn tool_count(&self) -> usize {
        self.offered().len()
    }

    /// Stop every server keel started.
    pub async fn shutdown(&self) {
        join_all(self.servers.iter().map(|server| server.shutdown())).await;
    }

    /// Every tool on offer, by the name the model calls it by. No two servers
    /// offer the same one: see [`server::full_name`].
    fn offered(&self) -> BTreeMap<String, (&Arc<Server>, Arc<ToolDef>)> {
        let mut all = BTreeMap::new();
        for server in &self.servers {
            for (name, def) in server.tools().iter() {
                all.entry(name.clone())
                    .or_insert_with(|| (server, def.clone()));
            }
        }
        all
    }
}

impl std::fmt::Debug for McpClients {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.status()).finish()
    }
}

#[async_trait]
impl ToolSource for McpClients {
    fn name(&self) -> &str {
        "mcp"
    }

    async fn find(&self, query: &str, limit: usize) -> Vec<ToolSpec> {
        let words = search::words(query);
        let mut found: Vec<_> = self
            .offered()
            .into_iter()
            .filter_map(|(name, (server, def))| {
                if words.is_empty() {
                    return Some(((0, 0), name, def));
                }
                // Without the `mcp__` that every name starts with.
                let own = format!("{} {}", server.name(), def.name);
                let score = search::score(&words, &own, &def.description)?;
                Some((score, name, def))
            })
            .collect();
        // Stable, so equals stay in name order.
        found.sort_by_key(|(score, ..)| std::cmp::Reverse(*score));
        found.truncate(limit);
        found
            .iter()
            .map(|(_, name, def)| tool::spec(name, def))
            .collect()
    }

    async fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        // A running server first; else one that is gone, whose tool says so.
        let offered = self.offered().remove(name);
        let (server, def) = offered.or_else(|| {
            self.servers
                .iter()
                .find_map(|server| Some((server, server.tool(name)?)))
        })?;
        Some(Arc::new(McpTool::new(
            name.to_string(),
            server.clone(),
            def,
        )))
    }
}
