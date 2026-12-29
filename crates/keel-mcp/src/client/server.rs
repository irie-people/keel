//! One configured server: its state, its tools, and the tasks that keep both
//! true while the session lasts.

use super::connection::{Connection, ToolDef};
use super::error::{McpError, plain};
use super::http::HttpWire;
use super::negotiate::Session;
use super::notices::pump;
use super::plan::{Plan, StdioPlan};
use super::process::{self, EXIT_GRACE, Process};
use super::wire::Inbox;
use super::{ClientOptions, ServerState, ServerStatus};
use keel_core::config::McpServerConfig;
use keel_core::rpc::Peer;
use serde_json::Value;
use std::collections::BTreeMap;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use tokio_util::task::AbortOnDropHandle;

/// The least time between two listings the server's notices ask for: one that
/// says its tools changed each time it lists them would be asked without end.
pub(crate) const RELIST_GAP: Duration = Duration::from_secs(5);
/// The longest reason a server's status gives, in characters.
const MAX_REASON: usize = 300;

/// The tools of a server, by the names the model calls them by.
pub(crate) type Tools = BTreeMap<String, Arc<ToolDef>>;

/// How a server is doing now.
#[derive(Clone, Debug)]
pub(crate) struct State {
    pub state: ServerState,
    pub error: Option<String>,
    /// Kept when the server goes away, so that a call can say what happened.
    pub tools: Arc<Tools>,
}

pub(crate) struct Server {
    name: String,
    /// The tools the config shows the model up front, as the server names them.
    pub(crate) inline: Vec<String>,
    disabled: Vec<String>,
    pub(crate) opts: ClientOptions,
    pub(crate) state: watch::Sender<State>,
    link: OnceLock<Link>,
    /// Held while the tools are listed, so an older list never replaces a
    /// newer one.
    listing: tokio::sync::Mutex<()>,
    stopping: AtomicBool,
    tasks: Mutex<Vec<AbortOnDropHandle<()>>>,
}

/// An open connection and what runs it.
pub(crate) struct Link {
    connection: Arc<Connection>,
    process: Option<Process>,
    _pump: AbortOnDropHandle<()>,
}

impl Link {
    pub(crate) fn new(connection: Connection, inbox: Inbox, process: Option<Process>) -> Self {
        let connection = Arc::new(connection);
        let pump = pump(Arc::downgrade(&connection), inbox);
        Self {
            connection,
            process,
            _pump: AbortOnDropHandle::new(tokio::spawn(pump)),
        }
    }

    async fn open(&self, legacy_only: bool, by: Deadline) -> Result<(), McpError> {
        by.hold(self.connection.open(legacy_only)).await
    }

    async fn stop(&self, grace: Duration) -> Option<ExitStatus> {
        self.connection.close().await;
        match &self.process {
            Some(process) => process.stop(grace).await,
            None => None,
        }
    }
}

/// When a server must have started.
#[derive(Clone, Copy)]
struct Deadline {
    at: Instant,
    after: Duration,
}

impl Deadline {
    fn after(after: Duration) -> Self {
        Self {
            at: Instant::now() + after,
            after,
        }
    }

    async fn hold<T>(self, work: impl Future<Output = Result<T, McpError>>) -> Result<T, McpError> {
        timeout_at(self.at, work)
            .await
            .unwrap_or(Err(McpError::StartTimeout(self.after)))
    }
}

impl Server {
    /// Start a server as its config says. A failure is in its state.
    pub(crate) async fn start(
        name: &str,
        config: &McpServerConfig,
        opts: &ClientOptions,
    ) -> Arc<Self> {
        let server = Self::new(name, config, opts);
        if !config.enabled {
            server.set(ServerState::Disabled, None);
            return server;
        }
        if let Err(error) = server.bring_up(config).await {
            server.fail(error.to_string());
        }
        server
    }

    /// A server that is not started because `first` has its name.
    pub(crate) fn left_out(
        name: &str,
        config: &McpServerConfig,
        opts: &ClientOptions,
        first: &str,
    ) -> Arc<Self> {
        let server = Self::new(name, config, opts);
        server.fail(format!(
            "{name:?} is left out: its tools would have the same names as those of {first:?}. \
             Rename one of the two"
        ));
        server
    }

    pub(crate) fn new(name: &str, config: &McpServerConfig, opts: &ClientOptions) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_string(),
            inline: config.inline.clone(),
            disabled: config.disabled_tools.clone(),
            opts: opts.clone(),
            state: watch::Sender::new(State {
                state: ServerState::Failed,
                error: Some("the server has not started".into()),
                tools: Arc::default(),
            }),
            link: OnceLock::new(),
            listing: tokio::sync::Mutex::new(()),
            stopping: AtomicBool::new(false),
            tasks: Mutex::new(Vec::new()),
        })
    }

    async fn bring_up(self: &Arc<Self>, config: &McpServerConfig) -> Result<(), McpError> {
        let env = |name: &str| std::env::var(name).ok();
        let plan = Plan::read(config, &self.opts.cwd, &env)?;
        let by = Deadline::after(self.opts.startup_timeout);
        let link = match &plan {
            Plan::Http(plan) => {
                let (http, incoming) = HttpWire::new(plan)?;
                let connection = Connection::http(http, &self.opts.name, &self.opts.version);
                let link = Link::new(connection, incoming, None);
                link.open(false, by).await?;
                link
            }
            Plan::Stdio(plan) => self.open_stdio(plan, by).await?,
        };
        self.adopt(link, by).await
    }

    async fn open_stdio(&self, plan: &StdioPlan, by: Deadline) -> Result<Link, McpError> {
        let mut legacy_only = false;
        loop {
            let (process, stdout, stdin) =
                process::start(&self.name, plan, &self.opts.scrub_env_prefixes)?;
            let (peer, incoming) = Peer::start(stdout, stdin);
            let connection = Connection::lines(peer, &self.opts.name, &self.opts.version);
            let link = Link::new(connection, Inbox::Lines(incoming), Some(process));
            let error = match link.open(legacy_only, by).await {
                Ok(()) => return Ok(link),
                Err(error) => error,
            };
            if error != McpError::Closed {
                link.stop(Duration::ZERO).await;
                return Err(error);
            }
            let ended = link.stop(EXIT_GRACE).await;
            if legacy_only {
                return Err(McpError::Start(format!(
                    "{} before it answered",
                    gone(ended)
                )));
            }
            // Some older servers end when the first message is not
            // `initialize`. Start once more and open the older way.
            legacy_only = true;
        }
    }

    /// Take over an open connection: list its tools and keep them current.
    async fn adopt(self: &Arc<Self>, link: Link, by: Deadline) -> Result<(), McpError> {
        let link = self.link.get_or_init(|| link);
        let connection = link.connection.clone();
        let name = self.name.clone();
        // Listening starts first, so a change while the list is read is heard.
        self.spawn(async move { connection.listen(&name).await });
        if let Err(error) = by.hold(self.list(link)).await {
            self.tasks().clear();
            let ended = link.stop(Duration::ZERO).await;
            return Err(match error {
                McpError::Closed => McpError::Start(format!("{} before it answered", gone(ended))),
                error => error,
            });
        }
        self.set(ServerState::Ready, None);
        self.spawn(refresh(Arc::downgrade(self), link.connection.clone()));
        self.spawn(watch(Arc::downgrade(self), link.connection.clone()));
        Ok(())
    }

    /// Open `link` and adopt it, for tests that hold the server's end.
    #[cfg(test)]
    pub(crate) async fn attach(self: &Arc<Self>, link: Link) {
        let by = Deadline::after(self.opts.startup_timeout);
        let opened = match link.open(false, by).await {
            Ok(()) => self.adopt(link, by).await,
            Err(error) => Err(error),
        };
        if let Err(error) = opened {
            self.fail(error.to_string());
        }
    }

    async fn list(&self, link: &Link) -> Result<(), McpError> {
        let _one_at_a_time = self.listing.lock().await;
        let mut tools = Tools::new();
        for tool in link.connection.list_tools().await? {
            if self.disabled.contains(&tool.name) {
                continue;
            }
            let name = full_name(&self.name, &tool.name);
            if let Some(first) = tools.get(&name) {
                tracing::warn!(
                    server = self.name,
                    tool = tool.name,
                    kept = first.name,
                    "left out an MCP tool: another has the same name once cleaned"
                );
                continue;
            }
            tools.insert(name, Arc::new(tool));
        }
        self.state
            .send_modify(|state| state.tools = Arc::new(tools));
        Ok(())
    }

    /// Read the list again. The old one stays when that fails.
    async fn relist(&self) {
        let Some(link) = self.link.get() else { return };
        let by = Deadline::after(self.opts.startup_timeout);
        if let Err(error) = by.hold(self.list(link)).await {
            tracing::warn!(server = self.name, %error, "could not list an MCP server's tools again");
        }
    }

    pub(crate) async fn call(&self, tool: &ToolDef, input: &Value) -> Result<Value, McpError> {
        let link = self.link.get().ok_or(McpError::Closed)?;
        match link.connection.call_tool(tool, input).await {
            Err(error) if link.connection.headers_are_stale(&error) => {
                // The call did not run. The tool's schema asks for other
                // headers than it did: read it again and try once more.
                self.relist().await;
                let tools = self.state.borrow().tools.clone();
                match tools.values().find(|now| now.name == tool.name) {
                    Some(now) => link.connection.call_tool(now, input).await,
                    None => Err(error),
                }
            }
            other => other,
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        if let Some(link) = self.link.get() {
            link.stop(EXIT_GRACE).await;
            // A server that had failed keeps its reason.
            if self.failure().is_none() {
                self.fail("keel stopped the server".into());
            }
        }
        self.tasks().clear();
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// What was agreed with the server, once it is open.
    pub(crate) fn session(&self) -> Option<Session> {
        self.link.get()?.connection.session()
    }

    /// The tools on offer now: none from a server that is not running.
    pub(crate) fn tools(&self) -> Arc<Tools> {
        let state = self.state.borrow();
        match state.state {
            ServerState::Ready => state.tools.clone(),
            ServerState::Failed | ServerState::Disabled => Arc::default(),
        }
    }

    /// The tool of that name, also when the server is gone.
    pub(crate) fn tool(&self, name: &str) -> Option<Arc<ToolDef>> {
        self.state.borrow().tools.get(name).cloned()
    }

    /// Why the server takes no calls, if it takes none.
    pub(crate) fn failure(&self) -> Option<String> {
        let state = self.state.borrow();
        match state.state {
            ServerState::Ready => None,
            ServerState::Failed | ServerState::Disabled => {
                Some(state.error.clone().unwrap_or_default())
            }
        }
    }

    pub(crate) fn status(&self) -> ServerStatus {
        let tools = self.tools().len();
        let state = self.state.borrow();
        ServerStatus {
            name: self.name.clone(),
            state: state.state,
            tools,
            error: state.error.clone(),
        }
    }

    fn set(&self, to: ServerState, error: Option<String>) {
        self.state.send_modify(|state| {
            state.state = to;
            state.error = error;
        });
    }

    fn fail(&self, error: String) {
        // It may be the server's own words, and it is shown in the terminal.
        self.set(ServerState::Failed, Some(plain(&error, MAX_REASON)));
    }

    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        self.tasks()
            .push(AbortOnDropHandle::new(tokio::spawn(task)));
    }

    fn tasks(&self) -> std::sync::MutexGuard<'_, Vec<AbortOnDropHandle<()>>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// List the tools again whenever the server says they changed. Several notices
/// while a list is read, or in the gap after it, become one more.
async fn refresh(server: Weak<Server>, connection: Arc<Connection>) {
    loop {
        connection.changed.notified().await;
        let Some(server) = server.upgrade() else {
            return;
        };
        server.relist().await;
        drop(server);
        tokio::time::sleep(RELIST_GAP).await;
    }
}

/// Mark the server failed when its connection ends. Nothing starts it again.
async fn watch(server: Weak<Server>, connection: Arc<Connection>) {
    let why = connection.closed().await;
    let Some(server) = server.upgrade() else {
        return;
    };
    if server.stopping.load(Ordering::SeqCst) {
        return;
    }
    // Said at once, and again with how it ended once that is known.
    server.fail(why);
    if let Some(link) = server.link.get()
        && let Some(ended) = link.stop(EXIT_GRACE).await
    {
        server.fail(gone(Some(ended)));
    }
}

fn gone(ended: Option<ExitStatus>) -> String {
    match ended {
        Some(status) => format!("the server ended ({status})"),
        None => "the server closed its output".to_string(),
    }
}

/// The name the model calls a tool by. The server's part never holds `__` nor
/// ends with `_`, so the first `__` after it is where the tool's part begins:
/// no server can offer a name that reads as another server's tool.
pub(crate) fn full_name(server: &str, tool: &str) -> String {
    format!("mcp__{}__{}", server_part(server), clean(tool))
}

/// A server's name inside its tools' names: cleaned, with each run of `_`
/// folded to one. Two servers that share it cannot both be used.
pub(crate) fn server_part(name: &str) -> String {
    let mut part = String::with_capacity(name.len());
    for c in clean(name).chars() {
        if c != '_' || !part.ends_with('_') {
            part.push(c);
        }
    }
    let part = part.trim_end_matches('_');
    if part.is_empty() { "_" } else { part }.to_string()
}

/// `part` with every character a tool name may not have made `_`.
pub(crate) fn clean(part: &str) -> String {
    part.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => c,
            _ => '_',
        })
        .collect()
}
