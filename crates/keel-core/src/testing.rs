//! Test doubles shared by every crate. Compiled for this crate's own tests and
//! for others under the `testing` feature:
//! `keel-core = { workspace = true, features = ["testing"] }` in their
//! `[dev-dependencies]`. Nothing here sleeps, polls or reaches the network.

use crate::CancellationToken;
use crate::checkpoint::{CheckpointError, Checkpointer, RewindReport};
use crate::event::{Event, EventKind, TurnEnd};
use crate::ext::CommandInfo;
use crate::hooks::{HookCall, HookEvent, HookOutcome, HookRunner};
use crate::host::{
    EventSink, HostError, HostFactory, HostStatus, OpenFrom, OpenRequest, SessionHost, TurnReport,
    UserInput,
};
use crate::ids::{CheckpointId, Seq, SessionId};
use crate::inbox::Inbox;
use crate::message::{ContentBlock, Message};
use crate::money::Pricing;
use crate::permission::{Approval, Approver, PermissionMode, PermissionRequest};
use crate::provider::{
    ModelInfo, ModelRequest, ModelResponse, Provider, ProviderError, ResponseStream, StopReason,
    StreamEvent, Usage,
};
use crate::store::{SearchHit, SessionMeta, SessionStore, StoreError};
use crate::tool::{
    AccessKind, InMemoryFileTracker, ProgressSink, Tool, ToolContext, ToolError, ToolLimits,
    ToolOutput, ToolSpec,
};
use async_trait::async_trait;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

type Scripted = Mutex<VecDeque<Result<ModelResponse, ProviderError>>>;

/// A provider that answers each call from a queue, in order, and records every
/// request it was given. An empty queue is an error, so a test that makes one
/// call too many fails instead of hanging.
#[derive(Debug)]
pub struct ScriptedProvider {
    name: String,
    queue: Scripted,
    requests: Mutex<Vec<ModelRequest>>,
}

impl ScriptedProvider {
    /// Registered as `scripted`.
    pub fn new() -> Self {
        Self::named("scripted")
    }

    /// Registered under `name`, to stand in for a real provider in a registry.
    pub fn named(name: &str) -> Self {
        Self {
            name: name.to_string(),
            queue: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
        }
    }

    pub fn push(&self, response: ModelResponse) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(Ok(response));
    }

    /// Queue a plain text answer that ends the turn.
    pub fn push_text(&self, text: &str) {
        self.push(self.text_response(text));
    }

    /// Queue a failure for the next call.
    pub fn push_error(&self, error: ProviderError) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(Err(error));
    }

    /// A finished response with one text block and a little usage, as this
    /// provider would answer it.
    pub fn text_response(&self, text: &str) -> ModelResponse {
        ModelResponse {
            message: Message::assistant(text),
            stop: StopReason::EndTurn,
            usage: Usage {
                input_tokens: 10,
                output_tokens: u64::try_from(text.len() / 3 + 1).unwrap_or(1),
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
            model: "scripted-model".to_string(),
            provider: self.name.clone(),
            id: None,
        }
    }

    /// A finished response that calls `tool` with `input` (after optional
    /// text), as this provider would answer it; the call's id is `id`.
    pub fn tool_use_response(
        &self,
        text: Option<&str>,
        id: &str,
        tool: &str,
        input: serde_json::Value,
    ) -> ModelResponse {
        let mut content = Vec::new();
        if let Some(t) = text {
            content.push(ContentBlock::text(t));
        }
        content.push(ContentBlock::ToolUse {
            id: id.to_string(),
            name: tool.to_string(),
            input,
        });
        ModelResponse {
            message: Message::new(crate::message::Role::Assistant, content),
            stop: StopReason::ToolUse,
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
            model: "scripted-model".to_string(),
            provider: self.name.clone(),
            id: None,
        }
    }

    /// Queue a tool call for the next answer.
    pub fn push_tool_use(&self, id: &str, tool: &str, input: serde_json::Value) {
        self.push(self.tool_use_response(None, id, tool, input));
    }

    /// Every request made so far, oldest first.
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How many answers are still queued.
    pub fn remaining(&self) -> usize {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    fn info(&self, model: &str) -> ModelInfo {
        ModelInfo {
            id: model.to_string(),
            provider: self.name.clone(),
            display_name: model.to_string(),
            context_window: 200_000,
            max_output_tokens: 16_000,
            supports_tools: true,
            supports_images: true,
            supports_thinking: false,
            supports_effort: false,
            supports_caching: true,
            pricing: Some(Pricing::FREE),
        }
    }
}

impl Default for ScriptedProvider {
    fn default() -> Self {
        Self::new()
    }
}

/// The events a real provider would stream for `response`: a start, each
/// block's deltas and stop, the usage, then the completed message.
pub fn stream_events(response: &ModelResponse) -> Vec<StreamEvent> {
    let mut events = vec![StreamEvent::MessageStart {
        id: response.id.clone(),
        model: response.model.clone(),
    }];
    for (index, block) in response.message.content.iter().enumerate() {
        match block {
            ContentBlock::Text { text } => events.push(StreamEvent::TextDelta {
                index,
                text: text.clone(),
            }),
            ContentBlock::Thinking { thinking, .. } => events.push(StreamEvent::ThinkingDelta {
                index,
                text: thinking.clone(),
            }),
            ContentBlock::ToolUse { id, name, input } => {
                events.push(StreamEvent::ToolUseStart {
                    index,
                    id: id.clone(),
                    name: name.clone(),
                });
                events.push(StreamEvent::ToolInputDelta {
                    index,
                    partial_json: input.to_string(),
                });
            }
            _ => {}
        }
        events.push(StreamEvent::BlockStop { index });
    }
    events.push(StreamEvent::Usage(response.usage));
    events.push(StreamEvent::Completed(response.clone()));
    events
}

#[async_trait]
impl Provider for ScriptedProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model_info(&self, model: &str) -> Option<ModelInfo> {
        Some(self.info(model))
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(vec![self.info("scripted-model")])
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ResponseStream, ProviderError> {
        let checked = crate::message::check_transcript(&request.messages);
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        if let Err(why) = checked {
            return Err(ProviderError::InvalidRequest(format!(
                "scripted provider: the transcript breaks a rule: {why}"
            )));
        }
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let next = self
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .ok_or_else(|| {
                ProviderError::Other(
                    "scripted provider: no answer queued for this call".to_string(),
                )
            })?;
        let response = next?;
        let events = stream_events(&response).into_iter().map(Ok);
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

/// A session store in memory.
#[derive(Debug, Default)]
pub struct MemoryStore {
    sessions: Mutex<BTreeMap<SessionId, (SessionMeta, Vec<Event>)>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// The events of one session so far (empty for an unknown id).
    pub fn events(&self, id: &SessionId) -> Vec<Event> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .map(|(_, e)| e.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl SessionStore for MemoryStore {
    async fn create(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(meta.id.clone(), (meta.clone(), Vec::new()));
        Ok(())
    }

    async fn append(&self, id: &SessionId, events: &[Event]) -> Result<(), StoreError> {
        let mut all = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let (_, stored) = all
            .get_mut(id)
            .ok_or_else(|| StoreError::NotFound(id.as_str().to_string()))?;
        stored.extend(events.iter().filter(|e| !e.is_ephemeral()).cloned());
        Ok(())
    }

    async fn load(&self, id: &SessionId) -> Result<(SessionMeta, Vec<Event>), StoreError> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
            .ok_or_else(|| StoreError::NotFound(id.as_str().to_string()))
    }

    async fn list(&self) -> Result<Vec<SessionMeta>, StoreError> {
        let mut metas: Vec<SessionMeta> = self
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|(m, _)| m.clone())
            .collect();
        metas.sort_by_key(|m| std::cmp::Reverse(m.created_at));
        Ok(metas)
    }

    /// The events whose stored form holds every word of `query`, in order.
    async fn search(&self, query: &str, limit: usize) -> Result<Vec<SearchHit>, StoreError> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let all = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let mut hits = Vec::new();
        for (id, (meta, events)) in all.iter() {
            for e in events {
                let text = serde_json::to_string(&e.kind)
                    .unwrap_or_default()
                    .to_lowercase();
                if words.iter().all(|w| text.contains(w)) {
                    hits.push(SearchHit {
                        id: id.clone(),
                        seq: e.seq,
                        snippet: query.to_string(),
                        title: meta.title.clone(),
                    });
                }
            }
        }
        hits.truncate(limit);
        Ok(hits)
    }
}

/// Answers every permission request the same way, and records them.
#[derive(Debug)]
pub struct AutoApprover {
    answer: Approval,
    asked: Mutex<Vec<PermissionRequest>>,
}

impl AutoApprover {
    pub fn new(answer: Approval) -> Self {
        Self {
            answer,
            asked: Mutex::new(Vec::new()),
        }
    }

    /// Allows everything, once each.
    pub fn allow() -> Self {
        Self::new(Approval::AllowOnce)
    }

    /// Refuses everything with `feedback`.
    pub fn deny(feedback: &str) -> Self {
        Self::new(Approval::Deny {
            feedback: feedback.to_string(),
        })
    }

    /// Every request asked so far, oldest first.
    pub fn asked(&self) -> Vec<PermissionRequest> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Approver for AutoApprover {
    async fn ask(&self, request: &PermissionRequest) -> Approval {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.clone());
        self.answer.clone()
    }
}

/// A tool named `echo` that answers with its input's `text` (or the whole
/// input as JSON), as the access kind it was built with. `{"fail": "why"}`
/// makes it fail with `ToolError::Failed(why)`.
#[derive(Debug)]
pub struct EchoTool {
    access: AccessKind,
}

impl EchoTool {
    pub fn new(access: AccessKind) -> Self {
        Self { access }
    }

    pub fn spec_for(access: AccessKind) -> ToolSpec {
        ToolSpec::new(
            "echo",
            format!("Echoes its input back ({access:?} access)."),
            serde_json::json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
            }),
        )
    }
}

#[async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }

    fn spec(&self) -> ToolSpec {
        Self::spec_for(self.access)
    }

    fn access(&self, _input: &serde_json::Value) -> AccessKind {
        self.access
    }

    async fn call(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        if let Some(why) = input.get("fail").and_then(|v| v.as_str()) {
            return Err(ToolError::Failed(why.to_string()));
        }
        let text = match input.get("text").and_then(|v| v.as_str()) {
            Some(t) => t.to_string(),
            None => serde_json::to_string(&input).unwrap_or_default(),
        };
        Ok(ToolOutput::text(text))
    }
}

/// A tool context for tests, with `dir` as the working directory and a fresh
/// in-memory file tracker.
pub fn test_tool_context(dir: &std::path::Path) -> ToolContext {
    ToolContext {
        session_id: SessionId::new(),
        call_id: "toolu_test".to_string(),
        cwd: dir.to_path_buf(),
        cancel: CancellationToken::new(),
        files: Arc::new(InMemoryFileTracker::new()),
        limits: ToolLimits::default(),
        progress: ProgressSink::noop(),
        guard: Arc::new(crate::tool::OpenGuard),
        inbox: Inbox::new(),
        mode: PermissionMode::Default,
    }
}

/// A hook runner that answers each moment from a queue and records every
/// call. A moment with nothing queued says nothing.
#[derive(Debug, Default)]
pub struct FakeHooks {
    calls: Mutex<Vec<HookCall>>,
    answers: Mutex<BTreeMap<HookEvent, VecDeque<HookOutcome>>>,
}

impl FakeHooks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue what the next run of `event` answers.
    pub fn push(&self, event: HookEvent, outcome: HookOutcome) {
        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(event)
            .or_default()
            .push_back(outcome);
    }

    /// Queue a refusal for the next run of `event`.
    pub fn block(&self, event: HookEvent, reason: &str) {
        self.push(
            event,
            HookOutcome {
                blocked: true,
                reason: reason.to_string(),
                ..HookOutcome::default()
            },
        );
    }

    /// Every call so far, oldest first.
    pub fn calls(&self) -> Vec<HookCall> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The calls for one moment, oldest first.
    pub fn calls_of(&self, event: HookEvent) -> Vec<HookCall> {
        self.calls()
            .into_iter()
            .filter(|c| c.event == event)
            .collect()
    }

    /// The moments met so far, in order.
    pub fn events(&self) -> Vec<HookEvent> {
        self.calls().iter().map(|c| c.event).collect()
    }
}

#[async_trait]
impl HookRunner for FakeHooks {
    fn wants(&self, _event: HookEvent) -> bool {
        true
    }

    async fn run(&self, call: HookCall, _cancel: &CancellationToken) -> HookOutcome {
        let event = call.event;
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call);
        self.answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&event)
            .and_then(VecDeque::pop_front)
            .unwrap_or_default()
    }
}

/// A checkpointer that copies nothing: it hands out `cp-1`, `cp-2`, ... and
/// records what it was asked.
#[derive(Debug, Default)]
pub struct FakeCheckpoints {
    unavailable: bool,
    taken: Mutex<Vec<String>>,
    restored: Mutex<Vec<CheckpointId>>,
}

impl FakeCheckpoints {
    pub fn new() -> Self {
        Self::default()
    }

    /// One whose folder cannot be covered: `take` answers `Ok(None)`.
    pub fn unavailable() -> Self {
        Self {
            unavailable: true,
            ..Self::default()
        }
    }

    /// The label of every checkpoint taken, oldest first.
    pub fn taken(&self) -> Vec<String> {
        self.taken
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Every checkpoint put back, oldest first.
    pub fn restored(&self) -> Vec<CheckpointId> {
        self.restored
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Checkpointer for FakeCheckpoints {
    async fn take(&self, label: &str) -> Result<Option<CheckpointId>, CheckpointError> {
        if self.unavailable {
            return Ok(None);
        }
        let mut taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        taken.push(label.to_string());
        Ok(Some(CheckpointId(format!("cp-{}", taken.len()))))
    }

    async fn restore(&self, id: &CheckpointId) -> Result<RewindReport, CheckpointError> {
        let known = self
            .taken
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        let number =
            id.0.strip_prefix("cp-")
                .and_then(|n| n.parse::<usize>().ok());
        if !number.is_some_and(|n| (1..=known).contains(&n)) {
            return Err(CheckpointError::NotFound(id.to_string()));
        }
        self.restored
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(id.clone());
        Ok(RewindReport {
            restored: vec![PathBuf::from("restored.txt")],
            removed: Vec::new(),
            skipped: Vec::new(),
            undo: self.take("before rewind").await?,
        })
    }

    async fn diff(
        &self,
        from: &CheckpointId,
        to: Option<&CheckpointId>,
    ) -> Result<String, CheckpointError> {
        let to = to.map_or_else(|| "now".to_string(), ToString::to_string);
        Ok(format!("diff {from}..{to}\n"))
    }
}

/// One thing a scripted turn does before it ends.
#[derive(Clone, Debug)]
pub enum HostStep {
    /// Send this event to the session's sink. A persisted kind is kept in
    /// the host's history too.
    Emit(EventKind),
    /// Ask the session's approver; the answer is kept for
    /// [`ScriptedHost::answers`].
    Ask(PermissionRequest),
    /// Wait for the turn to be cancelled, then end it as interrupted.
    WaitCancel,
}

/// What a [`ScriptedHost`] does for one prompt.
#[derive(Clone, Debug)]
pub struct ScriptedTurn {
    pub steps: Vec<HostStep>,
    /// What the turn reports when no step ends it early.
    pub report: TurnReport,
}

impl ScriptedTurn {
    /// A turn that streams `text` and completes with it.
    pub fn text(text: &str) -> Self {
        Self::steps(
            vec![HostStep::Emit(EventKind::TextDelta {
                text: text.to_string(),
            })],
            text,
        )
    }

    /// A turn that runs `steps` and completes with `text`.
    pub fn steps(steps: Vec<HostStep>, text: &str) -> Self {
        Self {
            steps,
            report: TurnReport {
                reason: TurnEnd::Completed,
                text: text.to_string(),
                usage: Usage::default(),
                cost: None,
                model_calls: 1,
            },
        }
    }
}

type Turns = Arc<Mutex<VecDeque<ScriptedTurn>>>;

/// A [`HostFactory`] with no model behind it: each prompt, on whichever
/// session, plays the next queued [`ScriptedTurn`]. For testing what drives
/// sessions (an ACP agent, an MCP server, the Task tool) without an engine.
#[derive(Default)]
pub struct ScriptedHosts {
    turns: Turns,
    hosts: Mutex<Vec<Arc<ScriptedHost>>>,
    requests: Mutex<Vec<OpenRequest>>,
    refusal: Mutex<Option<HostError>>,
    commands: Mutex<Vec<CommandInfo>>,
}

impl ScriptedHosts {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue the turn the next prompt plays.
    pub fn push_turn(&self, turn: ScriptedTurn) {
        self.turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(turn);
    }

    /// Queue a turn that streams `text` and completes.
    pub fn push_text(&self, text: &str) {
        self.push_turn(ScriptedTurn::text(text));
    }

    /// Make the next `open` fail with `error`.
    pub fn refuse_next_open(&self, error: HostError) {
        *self.refusal.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
    }

    /// The slash commands every session opened from now on offers.
    pub fn set_commands(&self, commands: Vec<CommandInfo>) {
        *self.commands.lock().unwrap_or_else(PoisonError::into_inner) = commands;
    }

    /// Every request `open` was given, oldest first.
    pub fn requests(&self) -> Vec<OpenRequest> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Every session opened, oldest first.
    pub fn hosts(&self) -> Vec<Arc<ScriptedHost>> {
        self.hosts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The `index`th session opened, from 0.
    pub fn host(&self, index: usize) -> Option<Arc<ScriptedHost>> {
        self.hosts().get(index).cloned()
    }

    fn known(&self, id: &SessionId) -> Result<Arc<ScriptedHost>, HostError> {
        self.hosts()
            .into_iter()
            .rev()
            .find(|h| &h.meta.id == id)
            .ok_or_else(|| HostError::NotFound(id.as_str().to_string()))
    }
}

#[async_trait]
impl HostFactory for ScriptedHosts {
    async fn open(&self, request: OpenRequest) -> Result<Arc<dyn SessionHost>, HostError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.clone());
        let refusal = self
            .refusal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(error) = refusal {
            return Err(error);
        }
        let model = request
            .model
            .clone()
            .unwrap_or_else(|| "scripted/scripted-model".to_string());
        let mut meta = SessionMeta::new(request.cwd.clone(), model);
        let mut history = Vec::new();
        match &request.from {
            OpenFrom::New => {}
            OpenFrom::Resume(id) => {
                let old = self.known(id)?;
                meta = old.meta.clone();
                history = old.history_now();
            }
            OpenFrom::Fork { of, before } => {
                let old = self.known(of)?;
                meta.forked_from = Some(of.clone());
                history = old
                    .history_now()
                    .into_iter()
                    .filter(|e| before.is_none_or(|b| e.seq < b))
                    .collect();
            }
        }
        if let Some(child) = &request.child {
            meta.parent = Some(child.parent.clone());
            meta.agent = Some(child.def.name.clone());
            meta.project_root = Some(child.project_root.clone());
        }
        let commands = self
            .commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let host = Arc::new(ScriptedHost {
            meta,
            approver: request.approver.clone(),
            sink: request.sink.clone(),
            turns: self.turns.clone(),
            commands,
            busy: AtomicBool::new(false),
            state: Mutex::new(HostState {
                mode: request.mode.unwrap_or_default(),
                seq: history.last().map_or(0, |e| e.seq),
                history,
                ..HostState::default()
            }),
        });
        self.hosts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(host.clone());
        Ok(host)
    }

    async fn list(&self, cwd: Option<&Path>) -> Result<Vec<SessionMeta>, HostError> {
        let mut metas: Vec<SessionMeta> = Vec::new();
        for host in self.hosts().into_iter().rev() {
            let meta = &host.meta;
            let wanted = meta.parent.is_none() && cwd.is_none_or(|c| meta.cwd == c);
            if wanted && !metas.iter().any(|m| m.id == meta.id) {
                metas.push(meta.clone());
            }
        }
        Ok(metas)
    }
}

#[derive(Default)]
struct HostState {
    mode: PermissionMode,
    history: Vec<Event>,
    seq: Seq,
    prompts: Vec<UserInput>,
    steers: Vec<String>,
    modes: Vec<PermissionMode>,
    answers: Vec<Approval>,
    rewinds: Vec<(Seq, bool)>,
    compactions: Vec<Option<String>>,
    turns: u32,
    closed: bool,
}

/// A session of [`ScriptedHosts`]. It records what it was asked.
pub struct ScriptedHost {
    meta: SessionMeta,
    approver: Arc<dyn Approver>,
    sink: EventSink,
    turns: Turns,
    commands: Vec<CommandInfo>,
    busy: AtomicBool,
    state: Mutex<HostState>,
}

/// Clears a host's busy flag when its turn ends, however it ends.
struct Idle<'a>(&'a AtomicBool);

impl Drop for Idle<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl ScriptedHost {
    pub fn meta(&self) -> SessionMeta {
        self.meta.clone()
    }

    /// Every prompt so far, oldest first.
    pub fn prompts(&self) -> Vec<UserInput> {
        self.state().prompts.clone()
    }

    pub fn steers(&self) -> Vec<String> {
        self.state().steers.clone()
    }

    /// Every mode it was set to, oldest first.
    pub fn modes(&self) -> Vec<PermissionMode> {
        self.state().modes.clone()
    }

    /// What the approver answered to each [`HostStep::Ask`], oldest first.
    pub fn answers(&self) -> Vec<Approval> {
        self.state().answers.clone()
    }

    /// Every rewind asked for: the seq and whether files were included.
    pub fn rewinds(&self) -> Vec<(Seq, bool)> {
        self.state().rewinds.clone()
    }

    /// The instructions of every compaction asked for.
    pub fn compactions(&self) -> Vec<Option<String>> {
        self.state().compactions.clone()
    }

    pub fn is_closed(&self) -> bool {
        self.state().closed
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HostState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn history_now(&self) -> Vec<Event> {
        self.state().history.clone()
    }

    fn emit(&self, kind: EventKind) {
        let event = {
            let mut state = self.state();
            if kind.is_ephemeral() {
                Event::new(state.seq, kind)
            } else {
                state.seq += 1;
                let event = Event::new(state.seq, kind);
                state.history.push(event.clone());
                event
            }
        };
        (self.sink)(&event);
    }

    fn open(&self) -> Result<(), HostError> {
        if self.state().closed {
            Err(HostError::Closed)
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl SessionHost for ScriptedHost {
    fn id(&self) -> SessionId {
        self.meta.id.clone()
    }

    fn status(&self) -> HostStatus {
        let state = self.state();
        HostStatus {
            model: self.meta.model.clone(),
            mode: state.mode,
            busy: self.busy.load(Ordering::SeqCst),
            turns: state.turns,
            ..HostStatus::default()
        }
    }

    fn commands(&self) -> Vec<CommandInfo> {
        self.commands.clone()
    }

    async fn prompt(
        &self,
        input: UserInput,
        cancel: CancellationToken,
    ) -> Result<TurnReport, HostError> {
        self.open()?;
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(HostError::Busy);
        }
        let _idle = Idle(&self.busy);
        self.state().prompts.push(input.clone());
        self.emit(EventKind::UserMessage {
            message: Message::user(input.text),
            origin: input.origin,
        });
        let next = self
            .turns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        let Some(turn) = next else {
            return Err(HostError::Failed(
                "scripted host: no turn queued for this prompt".to_string(),
            ));
        };
        let interrupted = TurnReport {
            reason: TurnEnd::Interrupted,
            ..turn.report.clone()
        };
        for step in turn.steps {
            if cancel.is_cancelled() {
                return Ok(interrupted);
            }
            match step {
                HostStep::Emit(kind) => self.emit(kind),
                HostStep::Ask(request) => {
                    let answer = tokio::select! {
                        answer = self.approver.ask(&request) => answer,
                        () = cancel.cancelled() => return Ok(interrupted),
                    };
                    self.state().answers.push(answer);
                }
                HostStep::WaitCancel => {
                    cancel.cancelled().await;
                    return Ok(interrupted);
                }
            }
        }
        self.state().turns += 1;
        Ok(turn.report)
    }

    fn steer(&self, text: String) {
        self.state().steers.push(text);
    }

    async fn set_mode(&self, mode: PermissionMode) -> Result<(), HostError> {
        self.open()?;
        {
            let mut state = self.state();
            state.mode = mode;
            state.modes.push(mode);
        }
        self.emit(EventKind::ModeChanged { mode });
        Ok(())
    }

    async fn compact(
        &self,
        instructions: Option<String>,
        _cancel: CancellationToken,
    ) -> Result<(), HostError> {
        self.open()?;
        self.state().compactions.push(instructions);
        Ok(())
    }

    async fn rewind(&self, to: Seq, files: bool) -> Result<RewindReport, HostError> {
        self.open()?;
        self.state().rewinds.push((to, files));
        self.emit(EventKind::Rewound { to_seq: to, files });
        Ok(RewindReport::default())
    }

    async fn history(&self) -> Result<Vec<Event>, HostError> {
        Ok(self.history_now())
    }

    async fn close(&self) {
        self.state().closed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::complete;
    use serde_json::json;

    #[tokio::test]
    async fn answers_in_order_and_records_requests() {
        let p = ScriptedProvider::new();
        p.push_text("one");
        p.push_text("two");
        let r1 = complete(
            &p,
            ModelRequest::simple("m", vec![Message::user("a")]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let r2 = complete(
            &p,
            ModelRequest::simple("m", vec![Message::user("b")]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(r1.message.text(), "one");
        assert_eq!(r2.message.text(), "two");
        assert_eq!(r2.provider, "scripted");
        let reqs = p.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[1].messages[0].text(), "b");
        assert_eq!(p.remaining(), 0);
    }

    #[tokio::test]
    async fn an_empty_queue_is_an_error_not_a_hang() {
        let p = ScriptedProvider::new();
        let err = complete(
            &p,
            ModelRequest::simple("m", vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ProviderError::Other(_)), "{err}");
        p.push_error(ProviderError::Overloaded("busy".into()));
        let err = complete(
            &p,
            ModelRequest::simple("m", vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(err.is_retryable());
    }

    #[tokio::test]
    async fn a_cancelled_token_cancels() {
        let p = ScriptedProvider::new();
        p.push_text("never");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = p
            .stream(ModelRequest::simple("m", vec![]), cancel)
            .await
            .err();
        assert_eq!(err, Some(ProviderError::Cancelled));
    }

    #[test]
    fn stream_events_cover_every_block() {
        let p = ScriptedProvider::new();
        let mut response = p.text_response("hi");
        response.message.content.push(ContentBlock::ToolUse {
            id: "t1".into(),
            name: "Read".into(),
            input: json!({"file_path": "/a"}),
        });
        let events = stream_events(&response);
        assert!(matches!(events[0], StreamEvent::MessageStart { .. }));
        assert!(matches!(events[1], StreamEvent::TextDelta { index: 0, .. }));
        assert!(matches!(events[2], StreamEvent::BlockStop { index: 0 }));
        assert!(matches!(
            events[3],
            StreamEvent::ToolUseStart { index: 1, .. }
        ));
        assert!(matches!(
            events[4],
            StreamEvent::ToolInputDelta { index: 1, .. }
        ));
        assert!(matches!(events[5], StreamEvent::BlockStop { index: 1 }));
        assert!(matches!(events[6], StreamEvent::Usage(_)));
        assert!(matches!(events.last(), Some(StreamEvent::Completed(_))));
    }

    #[tokio::test]
    async fn fake_hooks_answer_from_their_queue_and_record() {
        let hooks = FakeHooks::new();
        hooks.block(HookEvent::PreToolUse, "not that one");
        let call = HookCall {
            event: HookEvent::PreToolUse,
            session_id: SessionId::new(),
            cwd: PathBuf::from("/home/alice/project"),
            mode: PermissionMode::Default,
            transcript_path: None,
            agent: None,
            subject: Some("Bash".into()),
            fields: serde_json::Map::new(),
        };
        let cancel = CancellationToken::new();
        let first = hooks.run(call.clone(), &cancel).await;
        assert!(first.blocked);
        assert_eq!(first.reason, "not that one");
        assert!(hooks.run(call, &cancel).await.is_empty());
        assert_eq!(hooks.calls_of(HookEvent::PreToolUse).len(), 2);
        assert!(hooks.calls_of(HookEvent::Stop).is_empty());
        assert_eq!(
            hooks.events(),
            [HookEvent::PreToolUse, HookEvent::PreToolUse]
        );
    }

    #[tokio::test]
    async fn fake_checkpoints_number_what_they_take() {
        let cps = FakeCheckpoints::new();
        let one = cps.take("turn 1").await.unwrap().unwrap();
        assert_eq!(one, CheckpointId("cp-1".into()));
        let report = cps.restore(&one).await.unwrap();
        assert_eq!(report.undo, Some(CheckpointId("cp-2".into())));
        assert_eq!(cps.taken(), ["turn 1", "before rewind"]);
        assert_eq!(cps.restored(), std::slice::from_ref(&one));
        assert!(cps.restore(&CheckpointId("cp-9".into())).await.is_err());
        assert_eq!(cps.diff(&one, None).await.unwrap(), "diff cp-1..now\n");
        assert_eq!(FakeCheckpoints::unavailable().take("x").await, Ok(None));
    }

    fn open_request(seen: &Arc<Mutex<Vec<Event>>>, approver: Arc<AutoApprover>) -> OpenRequest {
        let seen = seen.clone();
        OpenRequest::new(
            "/home/alice/project",
            approver,
            Arc::new(move |e: &Event| seen.lock().unwrap().push(e.clone())),
        )
    }

    #[tokio::test]
    async fn a_scripted_host_plays_its_turns() {
        let hosts = ScriptedHosts::new();
        hosts.push_turn(ScriptedTurn::steps(
            vec![
                HostStep::Ask(PermissionRequest::new(
                    "Bash",
                    "Bash ls",
                    AccessKind::Execute,
                    json!({"command": "ls"}),
                )),
                HostStep::Emit(EventKind::SystemNote {
                    text: "kept".into(),
                }),
                HostStep::Emit(EventKind::TextDelta {
                    text: "done".into(),
                }),
            ],
            "done",
        ));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let approver = Arc::new(AutoApprover::allow());
        let host = hosts
            .open(open_request(&seen, approver.clone()))
            .await
            .unwrap();
        let report = host
            .prompt(UserInput::text("list it"), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(report.reason, TurnEnd::Completed);
        assert_eq!(report.text, "done");
        assert_eq!(approver.asked().len(), 1);
        let scripted = hosts.host(0).unwrap();
        assert_eq!(scripted.answers(), [Approval::AllowOnce]);
        assert_eq!(scripted.prompts()[0].text, "list it");
        // The sink saw all three events; the history kept the persisted two.
        assert_eq!(seen.lock().unwrap().len(), 3);
        let history = host.history().await.unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].seq, 2);
        assert_eq!(host.status().turns, 1);
        assert!(!host.status().busy);

        // Nothing queued: the next prompt fails instead of hanging.
        let err = host
            .prompt(UserInput::text("again"), CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, HostError::Failed(_)), "{err}");
    }

    #[tokio::test]
    async fn a_scripted_turn_can_wait_for_its_cancel() {
        let hosts = Arc::new(ScriptedHosts::new());
        hosts.push_turn(ScriptedTurn::steps(vec![HostStep::WaitCancel], "never"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let host = hosts
            .open(open_request(&seen, Arc::new(AutoApprover::allow())))
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let running = tokio::spawn({
            let host = host.clone();
            let cancel = cancel.clone();
            async move { host.prompt(UserInput::text("wait"), cancel).await }
        });
        // The prompt is recorded before the turn waits, so this cannot race.
        while hosts.host(0).unwrap().prompts().is_empty() {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            host.prompt(UserInput::text("too soon"), CancellationToken::new())
                .await,
            Err(HostError::Busy)
        );
        host.steer("faster".into());
        cancel.cancel();
        let report = running.await.unwrap().unwrap();
        assert_eq!(report.reason, TurnEnd::Interrupted);
        assert_eq!(hosts.host(0).unwrap().steers(), ["faster"]);
        assert!(!host.status().busy);
    }

    #[tokio::test]
    async fn scripted_hosts_resume_fork_list_and_close() {
        let hosts = ScriptedHosts::new();
        hosts.push_text("one");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let approver = Arc::new(AutoApprover::allow());
        let first = hosts
            .open(open_request(&seen, approver.clone()))
            .await
            .unwrap();
        first
            .prompt(UserInput::text("hello"), CancellationToken::new())
            .await
            .unwrap();
        first.set_mode(PermissionMode::Plan).await.unwrap();
        assert_eq!(first.status().mode, PermissionMode::Plan);

        let mut resume = open_request(&seen, approver.clone());
        resume.from = OpenFrom::Resume(first.id());
        let resumed = hosts.open(resume).await.unwrap();
        assert_eq!(resumed.id(), first.id());
        assert_eq!(resumed.history().await.unwrap().len(), 2);

        let mut fork = open_request(&seen, approver.clone());
        fork.from = OpenFrom::Fork {
            of: first.id(),
            before: Some(2),
        };
        let forked = hosts.open(fork).await.unwrap();
        assert_ne!(forked.id(), first.id());
        assert_eq!(forked.history().await.unwrap().len(), 1);
        assert_eq!(hosts.host(2).unwrap().meta().forked_from, Some(first.id()));

        let mut missing = open_request(&seen, approver.clone());
        missing.from = OpenFrom::Resume(SessionId::new());
        assert!(matches!(
            hosts.open(missing).await.err(),
            Some(HostError::NotFound(_))
        ));
        hosts.refuse_next_open(HostError::Failed("no model".into()));
        assert!(
            hosts
                .open(open_request(&seen, approver.clone()))
                .await
                .is_err()
        );

        // Two sessions the user opened, the fork first; the resumed one once.
        let listed = hosts.list(None).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, forked.id());
        let elsewhere = hosts.list(Some(Path::new("/home/alice/other"))).await;
        assert_eq!(elsewhere.unwrap().len(), 0);
        assert_eq!(hosts.requests().len(), 5);

        first.close().await;
        assert_eq!(
            first.set_mode(PermissionMode::Default).await,
            Err(HostError::Closed)
        );
        assert!(hosts.host(0).unwrap().is_closed());
    }
}
