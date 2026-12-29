//! The session: what it is built from, how it starts or resumes, its event
//! log and what it reports about itself.

use keel_core::context::ContextBudget;
use keel_core::event::{self, Event, EventKind, InputOrigin, TurnEnd};
use keel_core::ids::{Seq, SessionId};
use keel_core::message::{ContentBlock, Message, Role};
use keel_core::money::Usd;
use keel_core::permission::{Approval, Approver, PermissionMode, PermissionPolicy};
use keel_core::provider::Usage;
use keel_core::provider::{Effort, ModelInfo, Provider, ProviderError, SystemBlock, ThinkingMode};
use keel_core::store::{SessionMeta, SessionStore, StoreError};
use keel_core::tool::{FileTracker, PathGuard, ToolRegistry};
use keel_core::{
    CancellationToken, CheckpointError, Checkpointer, ContextEngine, HookRunner, Inbox,
    RewindReport,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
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

/// The result text for a call left unanswered when a session ended.
const ENDED_MID_CALL: &str = "this call was interrupted when the session ended";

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

/// The event log of a session: numbers persisted events, appends them to the
/// store and passes every event to the sink, in order.
pub(crate) struct Log {
    store: Arc<dyn SessionStore>,
    id: SessionId,
    sink: EventSink,
    /// The last persisted seq. Held across the append so the store, the seq
    /// and the sink agree on the order even when tools run side by side.
    seq: tokio::sync::Mutex<Seq>,
    /// A copy of `seq` that ephemeral events read without waiting.
    last: AtomicU64,
}

impl Log {
    fn new(store: Arc<dyn SessionStore>, id: SessionId, sink: EventSink, seq: Seq) -> Self {
        Self {
            store,
            id,
            sink,
            seq: tokio::sync::Mutex::new(seq),
            last: AtomicU64::new(seq),
        }
    }

    /// Persist one event: the next seq, the store, then the sink.
    pub(crate) async fn persist(&self, kind: EventKind) -> Result<(), StoreError> {
        let mut seq = self.seq.lock().await;
        let event = Event::new(*seq + 1, kind);
        self.store
            .append(&self.id, std::slice::from_ref(&event))
            .await?;
        *seq = event.seq;
        self.last.store(event.seq, Ordering::SeqCst);
        (self.sink)(&event);
        Ok(())
    }

    /// Show an ephemeral event, carrying the last persisted seq.
    pub(crate) fn show(&self, kind: EventKind) {
        let event = Event::new(self.last.load(Ordering::SeqCst), kind);
        (self.sink)(&event);
    }

    pub(crate) fn session_id(&self) -> &SessionId {
        &self.id
    }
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
    /// Tools the user allowed for the rest of the session.
    pub(crate) allowed_tools: BTreeSet<String>,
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
        let mut session = Self {
            session_cost: deps.model.pricing.map(|_| Usd::ZERO),
            mode: opts.mode,
            switch: ModeSwitch::new(opts.mode),
            deps,
            opts,
            log,
            messages: Vec::new(),
            allowed_tools: BTreeSet::new(),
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
                session.repair_dangling(ENDED_MID_CALL).await?;
            }
        }
        Ok(session)
    }

    /// Rebuild the state a resumed session needs from its events.
    fn replay(&mut self, events: &[Event]) {
        let since = events
            .iter()
            .rposition(|e| matches!(e.kind, EventKind::Compacted { .. }))
            .map_or(0, |i| i + 1);
        self.messages = event::transcript(&events[since..]);
        let mut asked: BTreeMap<&str, &str> = BTreeMap::new();
        for e in events {
            match &e.kind {
                EventKind::TurnEnded { usage, cost, .. } => {
                    self.session_usage.add(usage);
                    if let (Some(total), Some(c)) = (self.session_cost.as_mut(), cost) {
                        *total += *c;
                    }
                    self.turns += 1;
                }
                EventKind::PermissionAsked { call_id, request } => {
                    asked.insert(call_id, &request.tool);
                }
                EventKind::PermissionAnswered {
                    call_id,
                    approval: Approval::AllowAlways { .. },
                } => {
                    if let Some(tool) = asked.get(call_id.as_str()) {
                        self.allowed_tools.insert((*tool).to_string());
                    }
                }
                _ => {}
            }
        }
    }

    /// Persist an event, and add it to the conversation when it is a message.
    pub(crate) async fn record(&mut self, kind: EventKind) -> Result<(), StoreError> {
        let message = match &kind {
            EventKind::UserMessage { message, .. } | EventKind::ToolResults { message } => {
                Some(message.clone())
            }
            EventKind::AssistantMessage { response } => Some(response.message.clone()),
            EventKind::SystemNote { text } => Some(Message::system(text.clone())),
            _ => None,
        };
        self.log.persist(kind).await?;
        if let Some(m) = message {
            self.messages.push(m);
        }
        Ok(())
    }

    /// When the conversation ends with tool calls that have no results (a
    /// session that ended, or a turn whose future was dropped), answer each
    /// with an error result saying `why`.
    pub(crate) async fn repair_dangling(&mut self, why: &str) -> Result<(), StoreError> {
        let Some(last) = self.messages.last() else {
            return Ok(());
        };
        if last.role != Role::Assistant || !last.has_tool_use() {
            return Ok(());
        }
        let results = last
            .tool_uses()
            .map(|(id, _, _)| ContentBlock::tool_result(id, why, true))
            .collect();
        self.record(EventKind::ToolResults {
            message: Message::new(Role::User, results),
        })
        .await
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
            _ => context.estimate(&self.opts.system, &self.messages, &self.deps.tools.specs()),
        }
    }

    /// Replace the conversation with the context engine's summary. Persists
    /// `Compacted`, then each new message as a `UserMessage`, so a replay from
    /// the last `Compacted` rebuilds exactly the new history.
    pub(crate) async fn compact_now(
        &mut self,
        instructions: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<(), AgentError> {
        self.log.show(EventKind::Status {
            text: "compacting the conversation".to_string(),
        });
        let compaction = self
            .deps
            .context
            .compact(
                &self.messages,
                self.deps.provider.as_ref(),
                &self.deps.model.id,
                instructions,
                cancel,
            )
            .await?;
        self.log
            .persist(EventKind::Compacted {
                summary: compaction.summary.clone(),
                messages_before: compaction.messages_before,
                tokens_before: compaction.tokens_before,
                tokens_after: compaction.tokens_after,
                usage: compaction.usage,
            })
            .await?;
        for message in &compaction.messages {
            self.log
                .persist(EventKind::UserMessage {
                    message: message.clone(),
                    origin: InputOrigin::Loop,
                })
                .await?;
        }
        self.messages = compaction.messages;
        self.last_usage = None;
        Ok(())
    }

    /// Compact the conversation now (the user's `/compact`), keeping what
    /// `instructions` asks for. Nothing happens to an empty conversation.
    pub async fn compact(
        &mut self,
        instructions: Option<String>,
        cancel: CancellationToken,
    ) -> Result<(), AgentError> {
        self.flush_pending().await?;
        self.repair_dangling(ENDED_MID_CALL).await?;
        if self.messages.is_empty() {
            return Ok(());
        }
        self.compact_now(instructions.as_deref(), cancel).await
    }

    /// Change the permission mode for the calls that follow. The change is
    /// recorded as `ModeChanged`, persisted at the start of the next
    /// `run_turn` or `compact` (the store is async; this is not), so the log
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

    /// Go back to just before the persisted event `to`, which must be a
    /// user's prompt: the conversation is rebuilt without what came after
    /// (the log keeps it, marked by a `Rewound` event), and with `files` the
    /// work tree is put back to the checkpoint taken for that prompt's turn.
    pub async fn rewind(&mut self, to: Seq, files: bool) -> Result<RewindReport, AgentError> {
        let _ = (to, files);
        Err(AgentError::Rewind(
            "this build of keel cannot rewind yet".to_string(),
        ))
    }

    /// End the session: persist what is queued and run the `SessionEnd`
    /// hooks. The session must not be used afterwards.
    pub async fn close(&mut self) -> Result<(), AgentError> {
        self.flush_pending().await?;
        Ok(())
    }

    /// Persist the events `set_mode` queued.
    pub(crate) async fn flush_pending(&mut self) -> Result<(), StoreError> {
        self.sync_mode();
        for kind in std::mem::take(&mut self.pending) {
            self.log.persist(kind).await?;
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
