//! A session behind the front-end contract: [`keel_core::SessionHost`] over
//! one [`crate::AgentSession`], so the terminal, ACP, `keel mcp` and the Task
//! tool all drive a session the same way.
//!
//! One call at a time holds the session: a second `prompt` while a turn runs
//! answers `Busy` at once and is never queued. What may happen during a turn
//! goes around the session: `steer` posts to its inbox, `set_mode` turns its
//! mode switch, and `status` reads a copy that the passing events keep
//! current.
//!
//! A prompt that starts with a slash and the name of one of the user's
//! skills or commands is replaced by that file's text before the turn starts,
//! so every front end gets the user's commands without knowing of them.

use crate::session::{AgentDeps, AgentError, AgentSession, ModeSwitch, SessionOptions};
use futures::future::BoxFuture;
use keel_core::event::{Event, EventKind, InputOrigin};
use keel_core::ext::{Catalog, CommandInfo, EmptyCatalog, ExtError};
use keel_core::hooks::EndReason;
use keel_core::host::{HostError, HostStatus, SessionHost, TurnReport, UserInput};
use keel_core::ids::{Seq, SessionId};
use keel_core::money::Usd;
use keel_core::permission::PermissionMode;
use keel_core::provider::Usage;
use keel_core::store::SessionStore;
use keel_core::{CancellationToken, EventSink, Inbox, InboxItem, RewindReport, async_trait};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[cfg(test)]
mod tests;

/// Something to stop when the session closes: the commands it left running,
/// the MCP servers it started.
pub type Closer = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

/// Told each time the session's permission mode is set, so that whoever
/// opened sessions under this one can pass the mode on to them.
pub type ModeHook = Arc<dyn Fn(PermissionMode) -> BoxFuture<'static, ()> + Send + Sync>;

/// What a host needs beside the session's own parts.
pub struct HostParts {
    /// `provider/model`, as the status shows it.
    pub model_spec: String,
    /// The skills and commands a prompt may name after a slash.
    pub catalog: Arc<dyn Catalog>,
    /// Run in order when the session closes, after its last hooks.
    pub closers: Vec<Closer>,
    /// Called after every `set_mode`.
    pub on_mode: Option<ModeHook>,
}

impl HostParts {
    /// No skills, no commands, nothing to stop.
    pub fn new(model_spec: impl Into<String>) -> Self {
        Self {
            model_spec: model_spec.into(),
            catalog: Arc::new(EmptyCatalog),
            closers: Vec::new(),
            on_mode: None,
        }
    }
}

/// The numbers of a status, copied out of the session so that reading them
/// never waits for a turn.
#[derive(Clone, Copy, Debug, Default)]
struct Glance {
    used_tokens: u64,
    usage: Usage,
    cost: Option<Usd>,
    turns: u32,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The session's sink with the host looking on: the context a reply used
/// and the totals of a turn reach the status as they pass, not when the turn
/// is over.
fn watching(inner: EventSink, glance: Arc<Mutex<Glance>>) -> EventSink {
    Arc::new(move |event: &Event| {
        match &event.kind {
            EventKind::AssistantMessage { response } => {
                lock(&glance).used_tokens = response
                    .usage
                    .context_tokens()
                    .saturating_add(response.usage.output_tokens);
            }
            EventKind::Compacted { tokens_after, .. } => {
                lock(&glance).used_tokens = *tokens_after;
            }
            EventKind::TurnEnded { usage, cost, .. } => {
                let mut glance = lock(&glance);
                glance.usage.add(usage);
                if let (Some(total), Some(cost)) = (glance.cost.as_mut(), cost) {
                    *total += *cost;
                }
                glance.turns += 1;
            }
            _ => {}
        }
        inner(event);
    })
}

/// Copy the session's own count into the status. The session's numbers win
/// over what the events added up to.
fn copy_status(glance: &Mutex<Glance>, session: &AgentSession) {
    let status = session.status();
    *lock(glance) = Glance {
        used_tokens: status.budget.used,
        usage: status.session_usage,
        cost: status.session_cost,
        turns: status.turns,
    };
}

fn failed(e: AgentError) -> HostError {
    match e {
        AgentError::Busy => HostError::Busy,
        other => HostError::Failed(other.to_string()),
    }
}

fn unusable(e: ExtError) -> HostError {
    HostError::Failed(e.to_string())
}

/// One live session behind [`SessionHost`].
pub struct LiveHost {
    id: SessionId,
    model_spec: String,
    window: u64,
    session: tokio::sync::Mutex<AgentSession>,
    switch: ModeSwitch,
    inbox: Inbox,
    store: Arc<dyn SessionStore>,
    catalog: Arc<dyn Catalog>,
    glance: Arc<Mutex<Glance>>,
    busy: AtomicBool,
    closed: AtomicBool,
    /// The cancel token of the call that holds the session, for `close`.
    running: Mutex<Option<CancellationToken>>,
    closers: Mutex<Vec<Closer>>,
    on_mode: Option<ModeHook>,
}

/// The session, held by one call. Letting go brings the status up to date
/// and marks the host idle, also when the call's future is dropped half way.
struct Held<'a> {
    host: &'a LiveHost,
    session: tokio::sync::MutexGuard<'a, AgentSession>,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        copy_status(&self.host.glance, &self.session);
        *lock(&self.host.running) = None;
        self.host.busy.store(false, Ordering::SeqCst);
    }
}

impl LiveHost {
    /// Start or resume the session and put it behind the contract. Its
    /// events go to `deps.sink` as before; the host looks at each on the way.
    pub async fn start(
        mut deps: AgentDeps,
        opts: SessionOptions,
        parts: HostParts,
    ) -> Result<Arc<Self>, AgentError> {
        let glance: Arc<Mutex<Glance>> = Arc::default();
        deps.sink = watching(deps.sink.clone(), glance.clone());
        let id = opts.meta.id.clone();
        let window = deps.model.context_window;
        let store = deps.store.clone();
        let inbox = deps.inbox.clone();
        let session = AgentSession::start(deps, opts).await?;
        copy_status(&glance, &session);
        Ok(Arc::new(Self {
            id,
            model_spec: parts.model_spec,
            window,
            switch: session.mode_switch(),
            session: tokio::sync::Mutex::new(session),
            inbox,
            store,
            catalog: parts.catalog,
            glance,
            busy: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            running: Mutex::new(None),
            closers: Mutex::new(parts.closers),
            on_mode: parts.on_mode,
        }))
    }

    /// Take the session for one call, or say why not. `cancel` is the token
    /// that ends the call, kept where `close` finds it.
    fn hold(&self, cancel: &CancellationToken) -> Result<Held<'_>, HostError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(HostError::Closed);
        }
        let session = self.session.try_lock().map_err(|_| HostError::Busy)?;
        *lock(&self.running) = Some(cancel.clone());
        self.busy.store(true, Ordering::SeqCst);
        let held = Held {
            host: self,
            session,
        };
        // `close` may have begun since the first look. It marks the host
        // closed before it reads `running`, and this call wrote `running`
        // before this second look, so one of the two always sees the other:
        // the call stops here, or `close` cancels it.
        if self.closed.load(Ordering::SeqCst) {
            return Err(HostError::Closed);
        }
        Ok(held)
    }

    /// Replace `/name words` by the text of the user's skill or command of
    /// that name. Everything else stays as it is, a path that starts with a
    /// slash included; so does what the user did not type.
    fn expand(&self, mut input: UserInput) -> Result<UserInput, HostError> {
        let typed = matches!(
            input.origin,
            InputOrigin::Terminal | InputOrigin::Argument | InputOrigin::Host
        );
        let Some(rest) = input.text.strip_prefix('/').filter(|_| typed) else {
            return Ok(input);
        };
        let (name, args) = match rest.split_once(char::is_whitespace) {
            Some((name, args)) => (name, args.trim()),
            None => (rest, ""),
        };
        let catalog = &self.catalog;
        let is_skill = catalog
            .skills()
            .iter()
            .any(|s| s.name == name && s.user_may_run);
        let text = if is_skill {
            // A skill and a command may share a name; the skill is run.
            let body = catalog.skill(name).map_err(unusable)?;
            if body.contains("$ARGUMENTS") {
                body.replace("$ARGUMENTS", args)
            } else if args.is_empty() {
                body
            } else {
                format!("{body}\n\nArguments: {args}")
            }
        } else if catalog.commands().iter().any(|c| c.name == name) {
            catalog.command(name, args).map_err(unusable)?
        } else {
            return Ok(input);
        };
        input.text = text;
        Ok(input)
    }
}

#[async_trait]
impl SessionHost for LiveHost {
    fn id(&self) -> SessionId {
        self.id.clone()
    }

    fn status(&self) -> HostStatus {
        let glance = *lock(&self.glance);
        HostStatus {
            model: self.model_spec.clone(),
            mode: self.switch.get(),
            busy: self.busy.load(Ordering::SeqCst),
            used_tokens: glance.used_tokens,
            window: self.window,
            usage: glance.usage,
            cost: glance.cost,
            turns: glance.turns,
        }
    }

    fn commands(&self) -> Vec<CommandInfo> {
        let mut all: Vec<CommandInfo> = self
            .catalog
            .skills()
            .iter()
            .filter(|s| s.user_may_run)
            .map(|s| CommandInfo {
                name: s.name.clone(),
                description: s.description.clone(),
                argument_hint: None,
            })
            .collect();
        let skills = all.len();
        for command in self.catalog.commands() {
            if !all[..skills].iter().any(|s| s.name == command.name) {
                all.push(command.clone());
            }
        }
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all
    }

    async fn prompt(
        &self,
        input: UserInput,
        cancel: CancellationToken,
    ) -> Result<TurnReport, HostError> {
        let mut held = self.hold(&cancel)?;
        let input = self.expand(input)?;
        let outcome = held
            .session
            .run_input(input, cancel)
            .await
            .map_err(failed)?;
        Ok(TurnReport {
            reason: outcome.reason,
            text: outcome.text,
            usage: outcome.usage,
            cost: outcome.cost,
            model_calls: outcome.model_calls,
        })
    }

    fn steer(&self, text: String) {
        self.inbox.post(InboxItem::User(text));
    }

    fn take_steers(&self) -> Vec<String> {
        // A running turn reads its own inbox; taking from under it would
        // turn words meant for this turn into the start of the next.
        if self.busy.load(Ordering::SeqCst) {
            return Vec::new();
        }
        let mut steers = Vec::new();
        for item in self.inbox.drain() {
            match item {
                InboxItem::User(text) => steers.push(text),
                // News of background work is the next turn's to read.
                note @ InboxItem::Note(_) => self.inbox.post(note),
            }
        }
        steers
    }

    async fn set_mode(&self, mode: PermissionMode) -> Result<(), HostError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(HostError::Closed);
        }
        self.switch.set(mode);
        if let Some(pass_on) = &self.on_mode {
            pass_on(mode).await;
        }
        Ok(())
    }

    async fn compact(
        &self,
        instructions: Option<String>,
        cancel: CancellationToken,
    ) -> Result<(), HostError> {
        let mut held = self.hold(&cancel)?;
        held.session
            .compact(instructions, cancel)
            .await
            .map_err(failed)
    }

    async fn rewind(&self, to: Seq, files: bool) -> Result<RewindReport, HostError> {
        let mut held = self.hold(&CancellationToken::new())?;
        held.session.rewind(to, files).await.map_err(failed)
    }

    async fn history(&self) -> Result<Vec<Event>, HostError> {
        let (_, events) = self
            .store
            .load(&self.id)
            .await
            .map_err(|e| HostError::Failed(e.to_string()))?;
        Ok(events)
    }

    async fn close(&self) {
        self.close_for(EndReason::Other).await;
    }

    async fn close_for(&self, reason: EndReason) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = lock(&self.running).clone();
        if let Some(cancel) = running {
            cancel.cancel();
        }
        {
            let mut session = self.session.lock().await;
            if let Err(e) = session.close_for(reason).await {
                tracing::warn!("closing session {}: {e}", self.id);
            }
            copy_status(&self.glance, &session);
        }
        let closers = std::mem::take(&mut *lock(&self.closers));
        for stop in closers {
            stop().await;
        }
    }
}
