//! The one place sessions are made. The terminal, print mode, `keel acp`,
//! `keel mcp` and the Task tool all open a session through [`Factory`], so a
//! session is put together the same way whoever asks: its model, its rules and
//! sandbox, its tools, hooks, extensions, MCP servers and checkpoints.

mod parts;
#[cfg(test)]
mod tests;

use crate::access::{self, OwnCopy, Place};
use crate::lock::SessionLock;
use crate::providers::{Chosen, Providers};
use keel_agent::host::{Closer, HostParts, LiveHost, ModeHook};
use keel_agent::{AgentDeps, SessionOptions};
use keel_context::DefaultContextEngine;
use keel_core::config::ProviderConfig;
use keel_core::event::{Event, EventKind};
use keel_core::ext::{AgentDef, Catalog};
use keel_core::host::{HostError, HostFactory, OpenFrom, OpenRequest, SessionHost};
use keel_core::ids::{Seq, SessionId};
use keel_core::permission::PermissionMode;
use keel_core::provider::{Effort, SystemBlock, ThinkingDisplay, ThinkingMode};
use keel_core::store::{SessionMeta, SessionStore, StoreError};
use keel_core::tool::InMemoryFileTracker;
use keel_core::{Checkpointer, EventSink, Inbox, KeelConfig, NoCheckpoints, async_trait, util};
use keel_exec::Shells;
use keel_ext::ExtOptions;
use keel_mcp::McpClients;
use keel_policy::RulePolicy;
use keel_store::FileStore;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// The most characters of instruction files put into the prompt.
const INSTRUCTION_CHARS: usize = 40_000;
/// The answer's room when neither a flag nor the config names one.
const MAX_TOKENS: u32 = 16_000;
/// How many provider sets are kept: one per project with providers of its
/// own, and a server such as `keel acp` rarely sees more.
const PROVIDER_SETS: usize = 8;
/// The note of a session in auto mode where commands cannot be sandboxed. A
/// front end that says so in its own words leaves this one out.
pub const NO_SANDBOX: &str = "no sandbox here, so auto mode asks before each command";

/// What the command line asks of every session it opens.
#[derive(Clone, Debug, Default)]
pub struct Flags {
    pub model: Option<String>,
    pub mode: Option<PermissionMode>,
    pub effort: Option<Effort>,
    pub max_tokens: Option<u32>,
    pub show_thinking: bool,
    /// More settings files, in Claude Code's dialect.
    pub settings: Vec<PathBuf>,
    /// More MCP server files.
    pub mcp_configs: Vec<PathBuf>,
    pub no_sandbox: bool,
    pub no_hooks: bool,
    pub no_checkpoints: bool,
    /// Start no MCP server, whoever names one.
    pub no_mcp: bool,
    /// Run the session as this agent: its prompt, its tools, its model.
    pub agent: Option<String>,
}

/// Where keel keeps its things. Tests give a config and providers of their
/// own; the binary reads both for each project.
pub struct Env {
    pub home: PathBuf,
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub fixed: Option<(KeelConfig, Arc<Providers>)>,
}

impl Env {
    /// The real places.
    pub fn real() -> Self {
        Self {
            home: dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")),
            data_dir: util::keel_data_dir(),
            config_dir: util::keel_config_dir(),
            fixed: None,
        }
    }
}

/// What a front end may want to know about a session beside its status: the
/// REPL's `/mcp`, `/hooks`, `/skills` and `/rewind` read it.
pub struct Extras {
    /// `provider/model`.
    pub model_spec: String,
    /// The folder trust and the project's files were judged from.
    pub project: PathBuf,
    pub sandboxed: bool,
    pub catalog: Arc<dyn Catalog>,
    pub mcp: Option<Arc<McpClients>>,
    /// One line for each hook: its moment, its matcher, its command.
    pub hooks: Vec<String>,
    pub checkpoints: Arc<dyn Checkpointer>,
    /// The commands the session left running.
    pub shells: Shells,
    pub rules: Arc<RulePolicy>,
    /// What the user was told as the session opened.
    pub notes: Vec<String>,
    /// How deep under the user's own session this one is.
    pub depth: u8,
}

/// A session that is open now.
struct Open {
    host: Weak<LiveHost>,
    parent: Option<SessionId>,
    extras: Arc<Extras>,
}

type ProviderKey = (BTreeMap<String, ProviderConfig>, BTreeMap<String, String>);

/// Opens sessions and knows the open ones.
pub struct Factory {
    this: Weak<Factory>,
    flags: Flags,
    env: Env,
    store: Arc<FileStore>,
    open: Mutex<BTreeMap<SessionId, Open>>,
    providers: Mutex<Vec<(ProviderKey, Arc<Providers>)>>,
    sandbox_here: tokio::sync::OnceCell<bool>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failed(error: impl std::fmt::Display) -> HostError {
    HostError::Failed(error.to_string())
}

fn store_error(error: StoreError) -> HostError {
    match error {
        StoreError::NotFound(what) => HostError::NotFound(what),
        other => failed(other),
    }
}

/// The day, as the prompt names it.
fn today() -> String {
    jiff::ZonedDateTime::now().strftime("%Y-%m-%d").to_string()
}

impl Factory {
    /// A factory over the sessions kept under `env.data_dir`.
    pub fn new(flags: Flags, env: Env) -> Result<Arc<Self>, StoreError> {
        let store = Arc::new(FileStore::open(env.data_dir.join("sessions"))?);
        Ok(Arc::new_cyclic(|this| Self {
            this: this.clone(),
            flags,
            env,
            store,
            open: Mutex::new(BTreeMap::new()),
            providers: Mutex::new(Vec::new()),
            sandbox_here: tokio::sync::OnceCell::new(),
        }))
    }

    pub fn store(&self) -> &Arc<FileStore> {
        &self.store
    }

    /// Take commands for sandboxed without trying the sandbox: for a test
    /// that reads what a model is sent and runs no command.
    #[cfg(test)]
    pub(crate) fn assume_sandbox(&self) {
        let _ = self.sandbox_here.set(true);
    }

    pub fn env(&self) -> &Env {
        &self.env
    }

    /// What is known of an open session.
    pub fn extras(&self, id: &SessionId) -> Option<Arc<Extras>> {
        lock(&self.open).get(id).map(|open| open.extras.clone())
    }

    /// The skills, commands and agents a session started in `cwd` would
    /// have, and what there is to say about how they were found.
    pub fn catalog(&self, cwd: &Path) -> Result<(Arc<dyn Catalog>, Vec<String>), HostError> {
        let cwd = util::real(cwd);
        let (config, _) = self.settings(&cwd)?;
        let place = Place {
            home: &self.env.home,
            cwd: &cwd,
            project: &cwd,
            copy: None,
        };
        let mut notes = Vec::new();
        let catalog = self.discover(&config, &place, &mut notes);
        Ok((catalog, notes))
    }

    fn discover(
        &self,
        config: &KeelConfig,
        place: &Place<'_>,
        notes: &mut Vec<String>,
    ) -> Arc<dyn Catalog> {
        let dirs = parts::extension_dirs(config, &self.env, place, notes);
        let (catalog, more) = keel_ext::discover(&dirs);
        notes.extend(more);
        catalog
    }

    /// Close every open session, the user's own before the ones a task
    /// started under them: each runs its last hooks and stops what it began.
    pub async fn close_all(&self) {
        let mut open: Vec<(u8, Arc<LiveHost>)> = lock(&self.open)
            .values()
            .filter_map(|open| Some((open.extras.depth, open.host.upgrade()?)))
            .collect();
        open.sort_by_key(|(depth, _)| *depth);
        for (_, host) in open {
            host.close().await;
        }
    }

    /// The config for a session started in `project` and the providers it
    /// names. Providers are kept, so sessions share their connections.
    pub fn settings(&self, project: &Path) -> Result<(KeelConfig, Arc<Providers>), HostError> {
        if let Some((config, providers)) = &self.env.fixed {
            return Ok((config.clone(), providers.clone()));
        }
        let config = KeelConfig::load(project).map_err(failed)?;
        let key = (config.providers.clone(), config.aliases.clone());
        let mut kept = lock(&self.providers);
        if let Some((_, providers)) = kept.iter().find(|(k, _)| *k == key) {
            return Ok((config, providers.clone()));
        }
        let providers = crate::providers::providers(&config, &self.env.data_dir)
            .map_err(|e| failed(format!("{e:#}")))?;
        let providers = Arc::new(providers);
        if kept.len() >= PROVIDER_SETS {
            kept.remove(0);
        }
        kept.push((key, providers.clone()));
        Ok((config, providers))
    }

    /// Take a stored session to write to it: its lock first, then its log, so
    /// that nothing is read that another keel is still adding to.
    async fn take(
        &self,
        id: &SessionId,
    ) -> Result<(SessionLock, SessionMeta, Vec<Event>), HostError> {
        if !self.store.path_of(id).is_file() {
            return Err(HostError::NotFound(id.as_str().to_string()));
        }
        let lock = SessionLock::take(self.store.dir(), id).map_err(|e| {
            let short = id.short();
            failed(format!(
                "session {short}: {e}; --fork {short} starts a session of your own from it"
            ))
        })?;
        let (meta, events) = self.store.load(id).await.map_err(store_error)?;
        Ok((lock, meta, events))
    }

    /// Tell every session opened under `parent` the mode it was set to. Each
    /// of them tells its own in turn.
    async fn pass_mode(&self, parent: &SessionId, mode: PermissionMode) {
        let children: Vec<Arc<LiveHost>> = lock(&self.open)
            .values()
            .filter(|open| open.parent.as_ref() == Some(parent))
            .filter_map(|open| open.host.upgrade())
            .collect();
        for child in children {
            if let Err(e) = child.set_mode(mode).await {
                tracing::warn!("cannot pass the mode on to {}: {e}", child.id().short());
            }
        }
    }

    /// The model for a session: who serves it and what it can do. A subagent
    /// whose own model cannot be reached runs on its parent's.
    async fn choose(
        &self,
        providers: &Providers,
        spec: &str,
        parent: Option<&Extras>,
        notes: &mut Vec<String>,
    ) -> Result<Chosen, HostError> {
        let as_error = |e: anyhow::Error| failed(format!("{e:#}"));
        let Some(parent) = parent.filter(|p| p.model_spec != spec) else {
            return providers.choose(spec).await.map_err(as_error);
        };
        let why = match providers.resolve(spec) {
            Ok((_, model))
                if model.provider == "anthropic" && !providers.has_claude_credentials() =>
            {
                "there are no Claude credentials".to_string()
            }
            Ok(_) => return providers.choose(spec).await.map_err(as_error),
            Err(e) => format!("{e:#}"),
        };
        notes.push(format!(
            "the subagent's model {spec} cannot be used ({why}); it runs on {}",
            parent.model_spec
        ));
        providers.choose(&parent.model_spec).await.map_err(as_error)
    }

    async fn open_session(&self, request: OpenRequest) -> Result<Arc<LiveHost>, HostError> {
        let OpenRequest {
            cwd,
            from,
            model,
            mode,
            approver,
            sink,
            mcp_servers,
            child,
        } = request;
        lock(&self.open).retain(|_, open| open.host.strong_count() > 0);

        // The session and its log. A stored one is locked before it is read.
        let (resumed, held) = match from {
            OpenFrom::New => (None, None),
            OpenFrom::Resume(id) => {
                let (lock, meta, events) = self.take(&id).await?;
                (Some((meta, events)), Some(lock))
            }
            OpenFrom::Fork { of, before } => {
                let copy = self.store.fork(&of, before).await.map_err(store_error)?;
                let (lock, meta, events) = self.take(&copy.id).await?;
                (Some((meta, events)), Some(lock))
            }
        };

        // Where it works, and the folder its project is judged from.
        let cwd = match &resumed {
            Some((meta, _)) => meta.cwd.clone(),
            None => util::real(&cwd),
        };
        if !cwd.is_dir() {
            return Err(failed(format!("there is no folder {}", cwd.display())));
        }
        let project = match (&child, &resumed) {
            (Some(child), _) => child.project_root.clone(),
            (None, Some((meta, _))) => meta.project_root.clone().unwrap_or_else(|| cwd.clone()),
            (None, None) => cwd.clone(),
        };
        let parent = child.as_ref().and_then(|c| self.extras(&c.parent));
        let depth = child.as_ref().map_or(0, |c| c.depth);
        let (config, providers) = self.settings(&project)?;
        let mut notes: Vec<String> = Vec::new();

        let copy = child
            .as_ref()
            .and_then(|_| OwnCopy::find(&cwd, &self.env.data_dir));
        let place = Place {
            home: &self.env.home,
            cwd: &cwd,
            project: &project,
            copy: copy.as_ref(),
        };

        // Skills, commands and agents: a subagent has its parent's.
        let catalog = match &parent {
            Some(parent) => parent.catalog.clone(),
            None => self.discover(&config, &place, &mut notes),
        };

        // The agent the session runs as: the one a Task call names, the one
        // the flag names, or the one the session was started as.
        let stored_agent = resumed
            .as_ref()
            .filter(|(meta, _)| meta.parent.is_none())
            .and_then(|(meta, _)| meta.agent.clone());
        let def: Option<AgentDef> = match (&child, &self.flags.agent, stored_agent) {
            (Some(child), _, _) => Some(child.def.clone()),
            (None, Some(name), _) => Some(catalog.agent(name).cloned().ok_or_else(|| {
                failed(format!(
                    "there is no agent named {name}; `keel agents` lists them"
                ))
            })?),
            (None, None, Some(name)) => {
                let def = catalog.agent(&name).cloned();
                if def.is_none() {
                    notes.push(format!(
                        "the agent {name} this session ran as is gone; it goes on without"
                    ));
                }
                def
            }
            (None, None, None) => None,
        };

        // The model: what the opener names, a subagent's parent's, the flag,
        // the session's own from before, the agent's, the config's, then
        // what is there.
        let stored = resumed.as_ref().map(|(meta, _)| meta.model.clone());
        let inherited = parent.as_ref().map(|p| p.model_spec.clone());
        let named = model
            .or(inherited)
            .or_else(|| self.flags.model.clone())
            .or(stored)
            .or_else(|| def.as_ref().and_then(|d| d.model.clone()))
            .or_else(|| config.model.clone());
        let spec = match named {
            Some(spec) => spec,
            None => providers
                .default_model()
                .await
                .map_err(|e| failed(format!("{e:#}")))?,
        };
        let chosen = self
            .choose(&providers, &spec, parent.as_deref(), &mut notes)
            .await?;
        let model_spec = chosen.spec();

        let mode = mode
            .or(self.flags.mode)
            .or(config.permission_mode)
            .unwrap_or(PermissionMode::Auto);
        let effort = self
            .flags
            .effort
            .or(config.effort)
            .or(chosen.info.supports_effort.then_some(Effort::High));
        let show_thinking = self.flags.show_thinking || config.show_thinking.unwrap_or(false);
        let thinking = if show_thinking
            && chosen.info.supports_thinking
            && chosen.model.provider == "anthropic"
        {
            ThinkingMode::Adaptive {
                display: ThinkingDisplay::Summarized,
            }
        } else {
            ThinkingMode::Auto
        };
        let max_tokens = self
            .flags
            .max_tokens
            .or(config.max_tokens)
            .unwrap_or(MAX_TOKENS);

        // MCP servers first: the files that name them are closed to edits.
        let mut servers =
            parts::mcp_servers(&config, &self.flags, &place, mcp_servers, &mut notes)?;
        if self.flags.no_mcp {
            servers.table.clear();
        }
        let mut closed = self.flags.settings.clone();
        closed.extend(servers.files.iter().cloned());
        let sandbox_here = *self
            .sandbox_here
            .get_or_init(keel_exec::sandbox_available)
            .await;
        let mut access = access::build(&place, &config, &self.flags, closed, sandbox_here)
            .map_err(HostError::Failed)?;
        if let Some(sandbox) = &mut access.sandbox {
            // Sessions, checkpoints and the config are keel's to write.
            sandbox.closed = vec![self.env.data_dir.clone(), self.env.config_dir.clone()];
        }
        notes.extend(access.notes.iter().cloned());
        let sandboxed = access.sandbox.is_some();
        if !sandboxed && mode == PermissionMode::Auto {
            notes.push(NO_SANDBOX.to_string());
        }

        // The session's own record.
        let (meta, events) = match resumed {
            Some((meta, events)) => (meta, Some(events)),
            None => {
                let mut meta = SessionMeta::new(cwd.clone(), model_spec.clone());
                meta.agent = def.as_ref().map(|d| d.name.clone());
                if let Some(child) = &child {
                    meta.parent = Some(child.parent.clone());
                    meta.project_root = Some(child.project_root.clone());
                }
                (meta, None)
            }
        };
        let id = meta.id.clone();
        let held = match held {
            Some(lock) => lock,
            None => SessionLock::take(self.store.dir(), &id).map_err(failed)?,
        };
        let last: Seq = events
            .as_ref()
            .and_then(|events| events.last())
            .map_or(0, |event| event.seq);

        // MCP servers: a subagent uses the ones its parent started.
        let (mcp, owns_mcp) = match &parent {
            Some(parent) => (parent.mcp.clone(), false),
            None if servers.table.is_empty() => (None, false),
            None => {
                let options = parts::client_options(&project);
                (
                    Some(McpClients::connect(&servers.table, options).await),
                    true,
                )
            }
        };
        if let Some(clients) = mcp.as_ref().filter(|_| owns_mcp) {
            notes.extend(parts::server_notes(clients));
        }

        // Tools, then the prompt that names them.
        let spill_dir = self.env.data_dir.join("spill");
        let built = parts::tools(parts::ToolParts {
            config: &config,
            store: self.store.clone(),
            sandbox: access.sandbox.clone(),
            spill_dir: spill_dir.clone(),
            catalog: catalog.clone(),
            mcp: mcp.clone(),
            child: child.as_ref(),
            def: def.as_ref(),
            task: keel_swarm::TaskDeps {
                hosts: self.this.clone(),
                catalog: catalog.clone(),
                config: parts::subagents(&config, providers.is_local(&chosen.model)),
                approver: approver.clone(),
                parent: id.clone(),
                parent_tools: Vec::new(),
                project_root: project.clone(),
                state_dir: self.env.data_dir.clone(),
                depth,
            },
        });
        notes.extend(built.notes);
        let shells = built.shells;
        let tools = Arc::new(built.registry);

        let mut system = vec![SystemBlock::cached(keel_agent::base_system_prompt())];
        let instructions = keel_ext::load_instructions(
            &cwd,
            &ExtOptions {
                home: self.env.home.clone(),
                keel_config_dir: self.env.config_dir.clone(),
                max_chars: INSTRUCTION_CHARS,
            },
        );
        if !instructions.is_empty() {
            system.push(SystemBlock::cached(keel_ext::render(&instructions)));
        }
        if tools.get(parts::SKILL_TOOL).is_some()
            && let Some(listing) = keel_ext::listing(&*catalog, config.extensions.listing_tokens)
        {
            system.push(SystemBlock::cached(listing));
        }
        if let Some(prompt) = def
            .as_ref()
            .map(|d| d.prompt.trim())
            .filter(|p| !p.is_empty())
        {
            system.push(SystemBlock::cached(prompt));
        }
        system.push(SystemBlock::new(keel_agent::environment_block(
            &cwd,
            &model_spec,
            mode,
            sandboxed,
            &today(),
        )));

        // Hooks and checkpoints.
        let hooks = match parts::hooks(&config, &self.flags, &place, tools.clone()) {
            Ok(hooks) => hooks,
            Err(e) => {
                parts::stop(&shells, mcp.as_ref().filter(|_| owns_mcp)).await;
                return Err(HostError::Failed(e));
            }
        };
        notes.extend(hooks.notes);
        let wants_checkpoints =
            child.is_none() && !self.flags.no_checkpoints && config.checkpoints.enabled;
        let checkpoints: Arc<dyn Checkpointer> = if wants_checkpoints {
            Arc::new(keel_checkpoint::GitCheckpoints::new(
                &self.env.data_dir,
                &cwd,
                &config.checkpoints,
            ))
        } else {
            Arc::new(NoCheckpoints)
        };

        // What a subagent's parent already said is not said again.
        if let Some(parent) = &parent {
            notes.retain(|note| !parent.notes.contains(note));
        }
        let extras = Arc::new(Extras {
            model_spec: model_spec.clone(),
            project: project.clone(),
            sandboxed,
            catalog: catalog.clone(),
            mcp: mcp.clone(),
            hooks: hooks.lines,
            checkpoints: checkpoints.clone(),
            shells: shells.clone(),
            rules: access.rules.clone(),
            notes: notes.clone(),
            depth,
        });

        let deps = AgentDeps {
            provider: chosen.provider,
            model: chosen.info,
            tools,
            policy: access.policy,
            guard: access.rules,
            approver,
            context: Arc::new(DefaultContextEngine::new(config.context.clone())),
            store: self.store.clone(),
            files: Arc::new(InMemoryFileTracker::new()),
            sink: sink.clone(),
            hooks: hooks.runner,
            checkpoints,
            inbox: Inbox::new(),
        };
        let mut opts = SessionOptions {
            meta,
            resume: events,
            system,
            effort,
            thinking,
            max_tokens,
            mode,
            compact_at: config.context.compact_at,
            spill_dir: Some(spill_dir),
            ..SessionOptions::default()
        };
        if let Some(turns) = def.as_ref().and_then(|d| d.max_turns) {
            opts.max_turns = turns;
        }

        // What ends with the session, in order: the commands it left running,
        // the servers it started, then its place here and its lock.
        let mut closers: Vec<Closer> = Vec::new();
        let running = shells.clone();
        closers.push(Box::new(move || {
            Box::pin(async move { running.kill_all().await })
        }));
        if let Some(clients) = mcp.clone().filter(|_| owns_mcp) {
            closers.push(Box::new(move || {
                Box::pin(async move { clients.shutdown().await })
            }));
        }
        let (this, gone) = (self.this.clone(), id.clone());
        closers.push(Box::new(move || {
            Box::pin(async move {
                if let Some(factory) = this.upgrade() {
                    lock(&factory.open).remove(&gone);
                }
                drop(held);
            })
        }));
        let (this, of) = (self.this.clone(), id.clone());
        let on_mode: ModeHook = Arc::new(move |mode| {
            let (this, of) = (this.clone(), of.clone());
            Box::pin(async move {
                if let Some(factory) = this.upgrade() {
                    factory.pass_mode(&of, mode).await;
                }
            })
        });
        let parts = HostParts {
            model_spec,
            catalog,
            closers,
            on_mode: Some(on_mode),
        };

        let host = match LiveHost::start(deps, opts, parts).await {
            Ok(host) => host,
            Err(e) => {
                parts::stop(&shells, mcp.as_ref().filter(|_| owns_mcp)).await;
                return Err(failed(e));
            }
        };
        lock(&self.open).insert(
            id,
            Open {
                host: Arc::downgrade(&host),
                parent: child.map(|c| c.parent),
                extras,
            },
        );
        say(&sink, last, &notes);
        Ok(host)
    }
}

/// Show the user what they should know as the session opens.
fn say(sink: &EventSink, last: Seq, notes: &[String]) {
    for note in notes {
        tracing::warn!("{note}");
        sink(&Event::new(last, EventKind::Warning { text: note.clone() }));
    }
}

#[async_trait]
impl HostFactory for Factory {
    async fn open(&self, request: OpenRequest) -> Result<Arc<dyn SessionHost>, HostError> {
        let host: Arc<dyn SessionHost> = self.open_session(request).await?;
        Ok(host)
    }

    async fn list(&self, cwd: Option<&Path>) -> Result<Vec<SessionMeta>, HostError> {
        let all = self.store.list().await.map_err(store_error)?;
        let wanted = cwd.map(|cwd| (cwd.to_path_buf(), util::real(cwd)));
        Ok(all
            .into_iter()
            .filter(|meta| meta.parent.is_none())
            .filter(|meta| match &wanted {
                Some((given, real)) => meta.cwd == *given || util::real(&meta.cwd) == *real,
                None => true,
            })
            .collect())
    }
}
