//! The session: what it is built from, how it starts or resumes, its event
//! log and what it reports about itself.

use crate::hooks::Afterwards;
use crate::log::Log;
use keel_core::context::ContextBudget;
use keel_core::event::{self, Event, EventKind, TurnEnd};
use keel_core::hooks::EndReason;
use keel_core::ids::{Seq, SessionId};
use keel_core::message::Message;
use keel_core::money::Usd;
use keel_core::permission::{Approval, Approver, PermissionMode, PermissionPolicy};
use keel_core::provider::Usage;
use keel_core::provider::{Effort, ModelInfo, Provider, ProviderError, SystemBlock, ThinkingMode};
use keel_core::store::{SessionMeta, SessionStore, StoreError};
use keel_core::tool::{FileTracker, PathGuard, ToolRegistry, ToolSpec};
use keel_core::{
    CancellationToken, CheckpointError, Checkpointer, ContextEngine, HookEvent, HookRunner, Inbox,
};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

pub use keel_core::EventSink;

/// The permission mode of a session, which a host may change while a turn
/// runs. The loop looks at it before each model call and each tool call, and
/// records a change as `ModeChanged`. A clone is the same switch.
#[derive(Clone, Debug)]
pub struct ModeSwitch(Arc<Mutex<PermissionMode>>);

impl ModeSwitch {
    pub fn new(mode: PermissionMode) -> Self {
        Self(Arc::new(Mutex::new(mode)))
    }

    /// The mode wanted now.
    pub fn get(&self) -> PermissionMode {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ask for `mode` from the next call on.
    pub fn set(&self, mode: PermissionMode) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = mode;
    }
}

/// Everything a session talks to. keel-cli builds these.
#[derive(Clone)]
pub struct AgentDeps {
    /// The provider that serves `model`.
    pub provider: Arc<dyn Provider>,
    /// The model the session talks to; its window and prices drive budgets and costs.
    pub model: ModelInfo,
    /// The tools the model may call.
    pub tools: Arc<ToolRegistry>,
    /// Decides which calls run, which are refused and which are asked about.
    pub policy: Arc<dyn PermissionPolicy>,
    /// Files a search leaves out of what it finds.
    pub guard: Arc<dyn PathGuard>,
    /// Asks the user about calls the policy does not settle.
    pub approver: Arc<dyn Approver>,
    /// Estimates the context and compacts it.
    pub context: Arc<dyn ContextEngine>,
    /// Keeps the session's persisted events.
    pub store: Arc<dyn SessionStore>,
    /// The files the model read, so edits can refuse stale files.
    pub files: Arc<dyn FileTracker>,
    /// Receives every event as it happens.
    pub sink: EventSink,
    /// The user's hooks. `NoHooks` runs none.
    pub hooks: Arc<dyn HookRunner>,
    /// Keeps the files as they were before a turn changed them, for a rewind.
    /// `NoCheckpoints` keeps nothing.
    pub checkpoints: Arc<dyn Checkpointer>,
    /// What arrives while a turn runs: the user's steering and the news of
    /// background work. The loop empties it before each model call.
    pub inbox: Inbox,
}

/// How a session runs: what it starts from and its limits.
#[derive(Clone, Debug)]
pub struct SessionOptions {
    /// The session's id, working directory and model. Relative tool paths
    /// resolve against `meta.cwd`.
    pub meta: SessionMeta,
    /// The persisted events of a session to resume, oldest first. `None`
    /// starts a new session.
    pub resume: Option<Vec<Event>>,
    /// The system prompt, sent unchanged with every request (cache friendly).
    pub system: Vec<SystemBlock>,
    /// How hard the model should think, when the model supports it.
    pub effort: Option<Effort>,
    /// Whether and how the model reasons before answering.
    pub thinking: ThinkingMode,
    /// The output limit per reply; clamped to the model's own limit.
    pub max_tokens: u32,
    /// The permission mode the session starts in.
    pub mode: PermissionMode,
    /// The most model calls one prompt may make.
    pub max_turns: u32,
    /// How many times a reply cut by the output limit is continued.
    pub max_continuations: u32,
    /// Compact once the window is this full (a fraction).
    pub compact_at: f64,
    /// Where tool output too long for the model is kept in full; the model is
    /// told the file's path. `None` keeps only the shortened output.
    pub spill_dir: Option<PathBuf>,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            meta: SessionMeta::new(".", "scripted"),
            resume: None,
            system: Vec::new(),
            effort: None,
            thinking: ThinkingMode::Auto,
            max_tokens: 32_000,
            mode: PermissionMode::Default,
            max_turns: 200,
            max_continuations: 3,
            compact_at: 0.75,
            spill_dir: None,
        }
    }
}

/// How one prompt went.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnOutcome {
    /// Why the turn ended.
    pub reason: TurnEnd,
    /// The text of the last assistant message of the turn that had any.
    pub text: String,
    /// Every model call of the turn, summed (compaction calls not included).
    pub usage: Usage,
    /// What `usage` cost, when the model's prices are known.
    pub cost: Option<Usd>,
    /// How many model calls the turn made.
    pub model_calls: u32,
}

/// A snapshot of the session for a status line.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionStatus {
    /// The model id.
    pub model: String,
    /// The current permission mode.
    pub mode: PermissionMode,
    /// How full the context window is.
    pub budget: ContextBudget,
    /// Every model call of the session, summed.
    pub session_usage: Usage,
    /// What the session cost, when the model's prices are known.
    pub session_cost: Option<Usd>,
    /// Turns finished in this session (resumed ones included).
    pub turns: u32,
}

/// Why a session call failed. A model or tool failure inside a turn is not an
/// error here: it ends the turn, and the outcome says so.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// The store could not keep an event; the session cannot go on safely.
    #[error("session store: {0}")]
    Store(#[from] StoreError),
    /// A model call outside a turn failed (`compact`).
    #[error("{0}")]
    Provider(#[from] ProviderError),
    /// Another call is using the session. Calls take `&mut self`, so this
    /// session never returns it; hosts that share a session behind a lock
    /// report it with this variant.
    #[error("the session is busy with another turn")]
    Busy,
    /// The files could not be put back.
    #[error("checkpoint: {0}")]
    Checkpoint(#[from] CheckpointError),
    /// The session cannot go back to the point asked for.
    #[error("cannot rewind: {0}")]
    Rewind(String),
}

/// What the hooks of the session's start add for the model.
pub(crate) struct StartContext {
    pub(crate) text: String,
    /// The user message it went with, once it has.
    pub(crate) sent: Option<Seq>,
}

/// One conversation with the model.
pub struct AgentSession {
    pub(crate) deps: AgentDeps,
    pub(crate) opts: SessionOptions,
    pub(crate) log: Arc<Log>,
    pub(crate) messages: Vec<Message>,
    pub(crate) mode: PermissionMode,
    /// The mode a host asked for; `sync_mode` takes it up.
    pub(crate) switch: ModeSwitch,
    /// The tools the model is shown, the same for every request of the session
    /// so that the prompt cache holds.
    pub(crate) specs: Vec<ToolSpec>,
    /// The tools the rules close, left out of `specs`.
    pub(crate) hidden: BTreeSet<String>,
    pub(crate) start_context: Option<StartContext>,
    /// A hook at the session's start ended the turn that has not begun yet;
    /// the line that tells the user.
    pub(crate) stop_first: Option<String>,
    /// The user was told that files may not come back.
    pub(crate) checkpoint_warned: bool,
    pub(crate) closed: bool,
    /// The last prompt's turn was interrupted, and no prompt came since.
    pub(crate) cut_short: bool,
    /// The last turn's hooks, when they run past its end.
    pub(crate) afterwards: Option<Afterwards>,
    /// The context the last reply used (its input plus its output) and the
    /// number of messages once that reply was added.
    pub(crate) last_usage: Option<(u64, usize)>,
    pub(crate) session_usage: Usage,
    pub(crate) session_cost: Option<Usd>,
    pub(crate) turns: u32,
    /// Events waiting for the next async call to persist them.
    pub(crate) pending: Vec<EventKind>,
}

impl AgentSession {
    /// Start a session. A new one is created in the store and begins with
    /// `SessionStarted`. With `opts.resume`, the events are replayed instead
    /// (the store already holds them): the messages are rebuilt from the
    /// events since the last compaction, numbering continues after the last
    /// event, and tool calls the session ended in the middle of are answered
    /// with error results so the conversation stays valid.
    pub async fn start(deps: AgentDeps, mut opts: SessionOptions) -> Result<Self, AgentError> {
        let id = opts.meta.id.clone();
        let resume = opts.resume.take();
        let last_seq = resume
            .as_deref()
            .and_then(|events| events.iter().map(|e| e.seq).max())
            .unwrap_or(0);
        let log = Arc::new(Log::new(
            deps.store.clone(),
            id,
            deps.sink.clone(),
            last_seq,
        ));
        let (closed, specs): (Vec<ToolSpec>, Vec<ToolSpec>) = deps
            .tools
            .specs()
            .into_iter()
            .partition(|spec| deps.policy.hides(&spec.name));
        let hidden: BTreeSet<String> = closed.into_iter().map(|spec| spec.name).collect();
        let resumed = resume.is_some();
        let mut session = Self {
            session_cost: deps.model.pricing.map(|_| Usd::ZERO),
            mode: opts.mode,
            switch: ModeSwitch::new(opts.mode),
            deps,
            opts,
            log,
            messages: Vec::new(),
            specs,
            hidden,
            start_context: None,
            stop_first: None,
            checkpoint_warned: false,
            closed: false,
            cut_short: false,
            afterwards: None,
            last_usage: None,
            session_usage: Usage::default(),
            turns: 0,
            pending: Vec::new(),
        };
        match resume {
            None => {
                session.deps.store.create(&session.opts.meta).await?;
                session
                    .log
                    .persist(EventKind::SessionStarted {
                        meta: session.opts.meta.clone(),
                    })
                    .await?;
            }
            Some(events) => {
                session.replay(&events);
                session.answer_dangling(&events).await?;
            }
        }
        session.fire_start(resumed).await?;
        Ok(session)
    }

    /// Rebuild the state a resumed session needs from its events. What was
    /// spent counts whether or not it was rewound; the conversation and the
    /// rules the user added are those still in force.
    fn replay(&mut self, events: &[Event]) {
        for e in events {
            if let EventKind::TurnEnded { usage, cost, .. } = &e.kind {
                self.session_usage.add(usage);
                if let (Some(total), Some(c)) = (self.session_cost.as_mut(), cost) {
                    *total += *c;
                }
                self.turns += 1;
            }
        }
        let in_force = event::in_force(events);
        for e in &in_force {
            if let EventKind::PermissionAnswered {
                approval: Approval::AllowAlways { rule: Some(rule) },
                ..
            } = &e.kind
            {
                self.allow_rule(rule);
            }
        }
        self.rebuild(&in_force);
    }

    /// Persist an event, and add it to the conversation when it is a message.
    /// Returns the event's seq.
    pub(crate) async fn record(&mut self, kind: EventKind) -> Result<Seq, StoreError> {
        let message = match &kind {
            EventKind::UserMessage { message, .. } | EventKind::ToolResults { message } => {
                Some(message.clone())
            }
            EventKind::AssistantMessage { response } => Some(response.message.clone()),
            EventKind::SystemNote { text } => Some(Message::system(text.clone())),
            _ => None,
        };
        let seq = self.log.persist(kind).await?;
        if let Some(m) = message {
            self.messages.push(m);
        }
        Ok(seq)
    }

    /// The tokens the next request would fill: the last reply's real usage
    /// plus an estimate of what came after it, or an estimate of everything
    /// before any reply.
    pub(crate) fn used_tokens(&self) -> u64 {
        let context = &self.deps.context;
        match self.last_usage {
            Some((used, len)) if len <= self.messages.len() => {
                used.saturating_add(context.estimate(&[], &self.messages[len..], &[]))
            }
            _ => context.estimate(&self.opts.system, &self.messages, &self.specs),
        }
    }

    /// Change the permission mode for the calls that follow. The change is
    /// recorded as `ModeChanged`, persisted at the start of the next
    /// `run_input` or `compact` (the store is async; this is not), so the log
    /// shows it before the prompt it applies to.
    pub fn set_mode(&mut self, mode: PermissionMode) {
        self.switch.set(mode);
        self.sync_mode();
    }

    /// The handle a host changes the mode with while a turn runs.
    pub fn mode_switch(&self) -> ModeSwitch {
        self.switch.clone()
    }

    /// Take up a mode change made through the switch since the last look.
    pub(crate) fn sync_mode(&mut self) {
        let wanted = self.switch.get();
        if wanted != self.mode {
            self.mode = wanted;
            self.pending.push(EventKind::ModeChanged { mode: wanted });
        }
    }

    /// Where steering and the news of background work reach this session.
    pub fn inbox(&self) -> Inbox {
        self.deps.inbox.clone()
    }

    /// End the session for no reason that has a name; see
    /// [`AgentSession::close_for`].
    pub async fn close(&mut self) -> Result<(), AgentError> {
        self.close_for(EndReason::Other).await
    }

    /// End the session: persist what is queued and run the `SessionEnd`
    /// hooks, unless this is a subagent's (its end is `SubagentStop`). A second
    /// call does nothing. The session must not be used afterwards.
    pub async fn close_for(&mut self, reason: EndReason) -> Result<(), AgentError> {
        if std::mem::replace(&mut self.closed, true) {
            return Ok(());
        }
        let settled = self.settle().await;
        let flushed = self.flush_pending().await;
        if self.is_subagent() {
            return Ok(flushed?);
        }
        let reason = reason.as_str();
        self.fire(
            HookEvent::SessionEnd,
            Some(reason),
            || json!({"reason": reason}),
            &CancellationToken::new(),
        )
        .await?;
        flushed?;
        Ok(settled?)
    }

    /// Take up a mode change and persist the events that wait.
    pub(crate) async fn flush_pending(&mut self) -> Result<(), StoreError> {
        self.sync_mode();
        // Each leaves the queue once it is kept, so a store that fails, or a
        // turn that is dropped, loses none.
        while let Some(kind) = self.pending.first().cloned() {
            self.log.persist(kind).await?;
            self.pending.remove(0);
        }
        Ok(())
    }

    /// The model, mode, context budget, usage and cost of the session so far.
    pub fn status(&self) -> SessionStatus {
        SessionStatus {
            model: self.deps.model.id.clone(),
            mode: self.mode,
            budget: ContextBudget::new(self.used_tokens(), self.deps.model.context_window),
            session_usage: self.session_usage,
            session_cost: self.session_cost,
            turns: self.turns,
        }
    }

    /// The session's id.
    pub fn session_id(&self) -> &SessionId {
        self.log.session_id()
    }

    /// The conversation as the next request would send it.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// The permission mode now.
    pub fn mode(&self) -> PermissionMode {
        self.mode
    }
}
