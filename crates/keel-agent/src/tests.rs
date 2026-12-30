//! The loop's tests: keel-core's doubles, a paused clock, no sleeps. This file
//! has the harness and the plain turns; the modules have the rest.

mod cut_short;
mod endings;
mod gate;
mod hooks;
mod mid_turn;
mod rewind;

use crate::*;
use keel_core::event::{Event, EventKind, InputOrigin, TurnEnd, transcript};
use keel_core::message::{ContentBlock, Message, Role, check_transcript, tool_result_text};
use keel_core::money::{Pricing, Usd};
use keel_core::permission::{Approval, PermissionMode};
use keel_core::provider::{
    ModelInfo, ModelResponse, ProviderError, RequestPurpose, StopReason, Usage,
};
use keel_core::provider::{ModelRequest, SystemBlock};
use keel_core::store::{SessionMeta, SessionStore};
use keel_core::testing::{
    AutoApprover, EchoTool, MemoryStore, ScriptedProvider, test_tool_context,
};
use keel_core::tool::{
    AccessKind, InMemoryFileTracker, TodoStatus, Tool, ToolContext, ToolError, ToolOutput,
    ToolRegistry, ToolSpec,
};
use keel_core::{
    CancellationToken, Checkpointer, Compaction, ContextEngine, HookRunner, PermissionPolicy,
    Provider, ToolSource, util,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Barrier, Notify};

// ---- doubles of our own ----

/// A read-only tool that waits at a shared barrier: two calls finish only if
/// they run at the same time.
struct WaitTool {
    name: &'static str,
    barrier: Arc<Barrier>,
}

#[keel_core::async_trait]
impl Tool for WaitTool {
    fn name(&self) -> &str {
        self.name
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(self.name, "Waits.", json!({"type": "object"}))
    }
    fn access(&self, _: &Value) -> AccessKind {
        AccessKind::Read
    }
    async fn call(&self, _: Value, _: &ToolContext) -> Result<ToolOutput, ToolError> {
        self.barrier.wait().await;
        Ok(ToolOutput::text(self.name))
    }
}

/// A write tool that records the order its calls ran in.
struct OrderTool {
    ran: Arc<Mutex<Vec<String>>>,
}

#[keel_core::async_trait]
impl Tool for OrderTool {
    fn name(&self) -> &str {
        "write"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "write",
            "Records.",
            json!({"type": "object", "properties": {"text": {"type": "string"}}}),
        )
    }
    fn access(&self, _: &Value) -> AccessKind {
        AccessKind::Write
    }
    async fn call(&self, input: Value, _: &ToolContext) -> Result<ToolOutput, ToolError> {
        tokio::task::yield_now().await;
        let text = input["text"].as_str().unwrap_or_default().to_string();
        self.ran.lock().unwrap().push(text.clone());
        tokio::task::yield_now().await;
        Ok(ToolOutput::text(text))
    }
}

/// A write tool that names the file in its input, for `acceptEdits`.
struct PutTool;

#[keel_core::async_trait]
impl Tool for PutTool {
    fn name(&self) -> &str {
        "put"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "put",
            "Writes a file.",
            json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
        )
    }
    fn access(&self, _: &Value) -> AccessKind {
        AccessKind::Write
    }
    fn paths(&self, input: &Value, cwd: &Path) -> Vec<PathBuf> {
        vec![util::absolute(
            cwd,
            input["path"].as_str().unwrap_or_default(),
        )]
    }
    async fn call(&self, _: Value, _: &ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::text("written"))
    }
}

/// A read tool that says it started, then waits for the interrupt.
struct BlockTool {
    started: Arc<Notify>,
}

#[keel_core::async_trait]
impl Tool for BlockTool {
    fn name(&self) -> &str {
        "block"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("block", "Blocks.", json!({"type": "object"}))
    }
    fn access(&self, _: &Value) -> AccessKind {
        AccessKind::Read
    }
    async fn call(&self, _: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        self.started.notify_one();
        ctx.cancel.cancelled().await;
        Err(ToolError::Cancelled)
    }
}

/// A context engine for these tests (keel-agent may not depend on
/// keel-context): a byte-count estimate, and a summary asked of the provider
/// with the conversation plus one request, kept as one user message.
struct TestContext;

#[keel_core::async_trait]
impl ContextEngine for TestContext {
    fn estimate(&self, system: &[SystemBlock], messages: &[Message], tools: &[ToolSpec]) -> u64 {
        let bytes = system.iter().map(|b| b.text.len()).sum::<usize>()
            + tools
                .iter()
                .map(|t| serde_json::to_string(t).unwrap().len())
                .sum::<usize>()
            + messages
                .iter()
                .map(|m| serde_json::to_string(m).unwrap().len())
                .sum::<usize>();
        (bytes as u64).div_ceil(3)
    }

    async fn compact(
        &self,
        messages: &[Message],
        provider: &dyn Provider,
        model: &str,
        instructions: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<Compaction, ProviderError> {
        let mut sent = messages.to_vec();
        sent.push(Message::user("summarise"));
        let mut request = ModelRequest::simple(model, sent);
        request.purpose = RequestPurpose::Compaction;
        let reply = keel_core::provider::complete(provider, request, cancel).await?;
        let summary = reply.message.text();
        let mut text = format!("Summary: {summary}");
        if let Some(words) = instructions {
            text.push_str(&format!("\n\nWhen compacting, the user said: {words}"));
        }
        let fresh = vec![Message::user(text)];
        Ok(Compaction {
            tokens_before: self.estimate(&[], messages, &[]),
            tokens_after: self.estimate(&[], &fresh, &[]),
            summary,
            messages: fresh,
            messages_before: messages.len(),
            usage: Usage::default(),
        })
    }

    async fn compact_live(
        &self,
        log: &[Event],
        next: ModelRequest,
        provider: &dyn Provider,
        instructions: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<Compaction, ProviderError> {
        // The whole log, and the request a turn would send.
        assert!(matches!(log[0].kind, EventKind::SessionStarted { .. }));
        assert_eq!(next.purpose, RequestPurpose::Turn);
        let compacted = |e: &Event| matches!(e.kind, EventKind::Compacted { .. });
        let since = log.iter().rposition(compacted).map_or(0, |at| at + 1);
        assert_eq!(next.messages, transcript(&log[since..]));
        self.compact(&next.messages, provider, &next.model, instructions, cancel)
            .await
    }
}

// ---- the harness ----

struct Setup {
    tools: Vec<Arc<dyn Tool>>,
    approval: Approval,
    mode: PermissionMode,
    model: ModelInfo,
    max_turns: u32,
    store: Arc<MemoryStore>,
    /// What the session writes to in place of `store`, a double around it.
    around: Option<Arc<dyn SessionStore>>,
    provider: Arc<ScriptedProvider>,
    meta: Option<SessionMeta>,
    resume: Option<Vec<Event>>,
    policy: Arc<dyn PermissionPolicy>,
    hooks: Arc<dyn HookRunner>,
    checkpoints: Arc<dyn Checkpointer>,
    sources: Vec<Arc<dyn ToolSource>>,
    dir: tempfile::TempDir,
}

type OnEvent = Box<dyn FnMut(&Event) + Send>;

struct H {
    s: AgentSession,
    p: Arc<ScriptedProvider>,
    store: Arc<MemoryStore>,
    approver: Arc<AutoApprover>,
    seen: Arc<Mutex<Vec<Event>>>,
    cancel_on_text: Arc<Mutex<Option<CancellationToken>>>,
    /// Called with every event, as the sink gets it.
    on_event: Arc<Mutex<Option<OnEvent>>>,
    dir: tempfile::TempDir,
}

fn model() -> ModelInfo {
    ModelInfo::unknown("scripted", "scripted-model")
}

fn setup() -> Setup {
    Setup {
        tools: Vec::new(),
        approval: Approval::AllowOnce,
        mode: PermissionMode::Default,
        model: model(),
        max_turns: 200,
        store: Arc::new(MemoryStore::new()),
        around: None,
        provider: Arc::new(ScriptedProvider::new()),
        meta: None,
        resume: None,
        policy: Arc::new(keel_core::ModePolicy),
        hooks: Arc::new(keel_core::NoHooks),
        checkpoints: Arc::new(keel_core::NoCheckpoints),
        sources: Vec::new(),
        dir: tempfile::tempdir().unwrap(),
    }
}

impl Setup {
    fn tool(mut self, tool: impl Tool + 'static) -> Self {
        self.tools.push(Arc::new(tool));
        self
    }

    async fn start(self) -> H {
        let mut registry = ToolRegistry::new();
        for t in self.tools {
            registry.register(t);
        }
        for source in self.sources {
            registry.add_source(source);
        }
        let approver = Arc::new(AutoApprover::new(self.approval));
        let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
        let cancel_on_text: Arc<Mutex<Option<CancellationToken>>> = Arc::default();
        let on_event: Arc<Mutex<Option<OnEvent>>> = Arc::default();
        let sink: EventSink = {
            let on_event = on_event.clone();
            let seen = seen.clone();
            let cancel_on_text = cancel_on_text.clone();
            Arc::new(move |e: &Event| {
                if matches!(e.kind, EventKind::TextDelta { .. })
                    && let Some(token) = cancel_on_text.lock().unwrap().as_ref()
                {
                    token.cancel();
                }
                if let Some(f) = on_event.lock().unwrap().as_mut() {
                    f(e);
                }
                seen.lock().unwrap().push(e.clone());
            })
        };
        let deps = AgentDeps {
            provider: self.provider.clone(),
            model: self.model,
            tools: Arc::new(registry),
            policy: self.policy,
            guard: Arc::new(keel_core::OpenGuard),
            approver: approver.clone(),
            context: Arc::new(TestContext),
            store: self.around.unwrap_or_else(|| self.store.clone()),
            files: Arc::new(InMemoryFileTracker::new()),
            sink,
            hooks: self.hooks,
            checkpoints: self.checkpoints,
            inbox: keel_core::Inbox::new(),
        };
        let opts = SessionOptions {
            meta: self
                .meta
                .unwrap_or_else(|| SessionMeta::new(self.dir.path(), "scripted/scripted-model")),
            resume: self.resume,
            mode: self.mode,
            max_turns: self.max_turns,
            ..SessionOptions::default()
        };
        let s = AgentSession::start(deps, opts).await.unwrap();
        H {
            s,
            p: self.provider,
            store: self.store,
            approver,
            seen,
            cancel_on_text,
            on_event,
            dir: self.dir,
        }
    }
}

impl H {
    async fn turn(&mut self, text: &str) -> TurnOutcome {
        self.s
            .run_turn(
                text.to_string(),
                InputOrigin::Terminal,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    }

    fn events(&self) -> Vec<Event> {
        self.store.events(self.s.session_id())
    }

    fn kinds(&self) -> Vec<&'static str> {
        self.events().iter().map(|e| kind_name(&e.kind)).collect()
    }

    /// The warnings the user saw, in order.
    fn warnings(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter_map(|e| match &e.kind {
                EventKind::Warning { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// The user messages of the log: their seq, origin and text.
    fn said(&self) -> Vec<(u64, InputOrigin, String)> {
        self.events()
            .into_iter()
            .filter_map(|e| match e.kind {
                EventKind::UserMessage { message, origin } => Some((e.seq, origin, message.text())),
                _ => None,
            })
            .collect()
    }

    /// Open the session again from its log, with what `setup` says.
    async fn resume_with(&self, mut setup: Setup) -> H {
        let (meta, events) = self.store.load(self.s.session_id()).await.unwrap();
        setup.store = self.store.clone();
        setup.meta = Some(meta);
        setup.resume = Some(events);
        setup.start().await
    }

    /// The tool results of the last ToolResults event: (id, text, is_error).
    fn last_results(&self) -> Vec<(String, String, bool)> {
        let message = self
            .events()
            .into_iter()
            .rev()
            .find_map(|e| match e.kind {
                EventKind::ToolResults { message } => Some(message),
                _ => None,
            })
            .expect("a ToolResults event");
        assert_eq!(message.role, Role::User);
        message
            .tool_results()
            .map(|(id, content, is_error)| (id.to_string(), tool_result_text(content), is_error))
            .collect()
    }
}

fn kind_name(kind: &EventKind) -> &'static str {
    match kind {
        EventKind::SessionStarted { .. } => "session_started",
        EventKind::UserMessage { .. } => "user_message",
        EventKind::SystemNote { .. } => "system_note",
        EventKind::AssistantMessage { .. } => "assistant_message",
        EventKind::ToolResults { .. } => "tool_results",
        EventKind::ToolStarted { .. } => "tool_started",
        EventKind::ToolFinished { .. } => "tool_finished",
        EventKind::PermissionAsked { .. } => "permission_asked",
        EventKind::PermissionAnswered { .. } => "permission_answered",
        EventKind::Compacted { .. } => "compacted",
        EventKind::TurnStarted => "turn_started",
        EventKind::TurnEnded { .. } => "turn_ended",
        EventKind::ModelChanged { .. } => "model_changed",
        EventKind::ModeChanged { .. } => "mode_changed",
        EventKind::Error { .. } => "error",
        EventKind::Title { .. } => "title",
        EventKind::TextDelta { .. } => "text_delta",
        EventKind::ThinkingDelta { .. } => "thinking_delta",
        EventKind::ToolInputDelta { .. } => "tool_input_delta",
        EventKind::ToolProgress { .. } => "tool_progress",
        EventKind::Status { .. } => "status",
        EventKind::HookRan { .. } => "hook_ran",
        EventKind::CheckpointTaken { .. } => "checkpoint_taken",
        EventKind::Rewound { .. } => "rewound",
        EventKind::Warning { .. } => "warning",
        EventKind::Unknown => "unknown",
    }
}

fn tool_use(id: &str, name: &str, input: Value) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.to_string(),
        name: name.to_string(),
        input,
    }
}

/// A reply with these blocks that stopped for `stop`.
fn reply(p: &ScriptedProvider, content: Vec<ContentBlock>, stop: StopReason) -> ModelResponse {
    let mut r = p.text_response("x");
    r.message = Message::new(Role::Assistant, content);
    r.stop = stop;
    r
}

// ---- the tests ----

#[tokio::test(start_paused = true)]
async fn text_only_turn_ends_completed_and_persists_events() {
    let mut h = setup().start().await;
    h.p.push_text("hello there");
    let out = h.turn("hi").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    assert_eq!(out.text, "hello there");
    assert_eq!(out.model_calls, 1);
    assert_eq!(
        h.kinds(),
        [
            "session_started",
            "user_message",
            "turn_started",
            "assistant_message",
            "turn_ended"
        ]
    );
    let seqs: Vec<u64> = h.events().iter().map(|e| e.seq).collect();
    assert_eq!(seqs, [1, 2, 3, 4, 5]);
    assert!(h.events().iter().all(|e| !e.is_ephemeral()));
    let seen = h.seen.lock().unwrap().clone();
    let delta = seen
        .iter()
        .find(|e| matches!(e.kind, EventKind::TextDelta { .. }))
        .expect("the sink saw the streamed text");
    assert_eq!(delta.seq, 3, "an ephemeral event carries the last seq");
    assert_eq!(seen.iter().filter(|e| !e.is_ephemeral()).count(), 5);
    let req = &h.p.requests()[0];
    assert_eq!(req.purpose, RequestPurpose::Turn);
    assert_eq!(req.session_id.as_ref(), Some(h.s.session_id()));
    assert_eq!(h.s.messages().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn tool_use_then_text_sends_results_in_one_user_message() {
    let mut h = setup().tool(EchoTool::new(AccessKind::Read)).start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "ping"}));
    h.p.push_text("done");
    let out = h.turn("echo ping").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    assert_eq!(out.text, "done");
    assert_eq!(out.model_calls, 2);
    let reqs = h.p.requests();
    assert_eq!(reqs.len(), 2);
    let sent = &reqs[1].messages;
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2].role, Role::User);
    assert_eq!(sent[2].content.len(), 1);
    assert_eq!(h.last_results(), [("t1".into(), "ping".into(), false)]);
    assert_eq!(
        h.kinds()[3..],
        [
            "assistant_message",
            "tool_started",
            "tool_finished",
            "tool_results",
            "assistant_message",
            "turn_ended"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn three_tools_one_results_message_in_order() {
    let mut h = setup().tool(EchoTool::new(AccessKind::Read)).start().await;
    let r = reply(
        &h.p,
        vec![
            ContentBlock::text("three at once"),
            tool_use("a", "echo", json!({"text": "1"})),
            tool_use("b", "echo", json!({"text": "2"})),
            tool_use("c", "echo", json!({"text": "3"})),
        ],
        StopReason::ToolUse,
    );
    h.p.push(r);
    h.p.push_text("ok");
    h.turn("go").await;
    assert_eq!(
        h.last_results(),
        [
            ("a".into(), "1".into(), false),
            ("b".into(), "2".into(), false),
            ("c".into(), "3".into(), false)
        ]
    );
    let results_events = h.kinds().iter().filter(|k| **k == "tool_results").count();
    assert_eq!(results_events, 1);
}

#[tokio::test(start_paused = true)]
async fn read_only_calls_run_concurrently() {
    let barrier = Arc::new(Barrier::new(2));
    let mut h = setup()
        .tool(WaitTool {
            name: "wait_a",
            barrier: barrier.clone(),
        })
        .tool(WaitTool {
            name: "wait_b",
            barrier,
        })
        .start()
        .await;
    let r = reply(
        &h.p,
        vec![
            tool_use("a", "wait_a", json!({})),
            tool_use("b", "wait_b", json!({})),
        ],
        StopReason::ToolUse,
    );
    h.p.push(r);
    h.p.push_text("both done");
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        h.s.run_turn("go".into(), InputOrigin::Terminal, CancellationToken::new()),
    )
    .await
    .expect("the calls ran one after the other and the barrier never opened")
    .unwrap();
    assert_eq!(out.reason, TurnEnd::Completed);
    assert_eq!(
        h.last_results(),
        [
            ("a".into(), "wait_a".into(), false),
            ("b".into(), "wait_b".into(), false)
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn write_calls_run_in_order() {
    let ran: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut s = setup().tool(OrderTool { ran: ran.clone() });
    s.mode = PermissionMode::BypassPermissions;
    let mut h = s.start().await;
    let r = reply(
        &h.p,
        vec![
            tool_use("a", "write", json!({"text": "1"})),
            tool_use("b", "write", json!({"text": "2"})),
            tool_use("c", "write", json!({"text": "3"})),
        ],
        StopReason::ToolUse,
    );
    h.p.push(r);
    h.p.push_text("ok");
    h.turn("go").await;
    assert_eq!(*ran.lock().unwrap(), ["1", "2", "3"]);
    let tool_events: Vec<&str> = h
        .kinds()
        .into_iter()
        .filter(|k| k.starts_with("tool_") && *k != "tool_results")
        .collect();
    assert_eq!(
        tool_events,
        [
            "tool_started",
            "tool_finished",
            "tool_started",
            "tool_finished",
            "tool_started",
            "tool_finished"
        ]
    );
    assert!(h.approver.asked().is_empty());
}

#[tokio::test(start_paused = true)]
async fn unknown_tool_and_bad_input_are_error_results_not_failures() {
    let mut h = setup().tool(EchoTool::new(AccessKind::Read)).start().await;
    let r = reply(
        &h.p,
        vec![
            tool_use("a", "nope", json!({})),
            tool_use("b", "echo", json!({"text": 5})),
            tool_use("c", "echo", json!({"fail": "disk full"})),
        ],
        StopReason::ToolUse,
    );
    h.p.push(r);
    h.p.push_text("sorry");
    let out = h.turn("go").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    let results = h.last_results();
    assert_eq!(results[0].1, "unknown tool nope; the tools are: echo");
    assert!(results[0].2);
    assert_eq!(
        results[1].1,
        "field \"text\" should be string, not a number"
    );
    assert!(results[1].2);
    assert_eq!(results[2].1, "disk full");
    assert!(results[2].2);
}

#[tokio::test(start_paused = true)]
async fn invalid_json_marker_becomes_error_result() {
    let mut h = setup().tool(EchoTool::new(AccessKind::Read)).start().await;
    h.p.push_tool_use(
        "t1",
        "echo",
        json!({ keel_core::tool::INVALID_INPUT_KEY: "{\"te" }),
    );
    h.p.push_text("retrying");
    h.turn("go").await;
    let results = h.last_results();
    assert!(results[0].2);
    assert!(
        results[0]
            .1
            .starts_with("the tool input was not valid JSON"),
        "{}",
        results[0].1
    );
    assert!(!h.kinds().contains(&"tool_started"));
}

#[tokio::test(start_paused = true)]
async fn denied_by_mode_is_error_result() {
    let mut s = setup().tool(EchoTool::new(AccessKind::Write));
    s.mode = PermissionMode::Plan;
    let mut h = s.start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "change"}));
    h.p.push_text("here is the plan");
    h.turn("go").await;
    let results = h.last_results();
    assert!(results[0].2);
    assert!(
        results[0].1.starts_with("not allowed: plan mode"),
        "{}",
        results[0].1
    );
    assert!(h.approver.asked().is_empty());
    assert!(!h.kinds().contains(&"tool_started"));
}

#[tokio::test(start_paused = true)]
async fn ask_then_deny_gives_feedback_result() {
    let mut s = setup().tool(EchoTool::new(AccessKind::Write));
    s.approval = Approval::Deny {
        feedback: "edit the other file".into(),
    };
    let mut h = s.start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "change"}));
    h.p.push_text("ok");
    h.turn("go").await;
    assert_eq!(
        h.last_results(),
        [(
            "t1".into(),
            "The user declined this call: edit the other file".into(),
            true
        )]
    );
    let kinds = h.kinds();
    assert!(kinds.contains(&"permission_asked"));
    assert!(kinds.contains(&"permission_answered"));
    assert!(!kinds.contains(&"tool_started"));
    let asked = h.approver.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].tool, "echo");
    assert_eq!(asked[0].access, AccessKind::Write);
}

#[tokio::test(start_paused = true)]
async fn always_without_a_rule_allows_once() {
    let mut s = setup().tool(EchoTool::new(AccessKind::Execute));
    s.approval = Approval::AllowAlways { rule: None };
    let mut h = s.start().await;
    let r = reply(
        &h.p,
        vec![
            tool_use("a", "echo", json!({"text": "1"})),
            tool_use("b", "echo", json!({"text": "2"})),
        ],
        StopReason::ToolUse,
    );
    h.p.push(r);
    h.p.push_text("ok");
    h.turn("go").await;
    assert_eq!(h.approver.asked().len(), 2);
    assert!(h.last_results().iter().all(|r| !r.2));
    assert!(h.warnings().iter().all(|w| !w.contains("always")));
}

#[tokio::test(start_paused = true)]
async fn accept_edits_asks_for_a_write_outside_cwd() {
    let mut s = setup().tool(PutTool);
    s.mode = PermissionMode::AcceptEdits;
    let mut h = s.start().await;
    let r = reply(
        &h.p,
        vec![
            tool_use("a", "put", json!({"path": "inside.txt"})),
            tool_use("b", "put", json!({"path": "/home/alice/outside.txt"})),
        ],
        StopReason::ToolUse,
    );
    h.p.push(r);
    h.p.push_text("ok");
    h.turn("go").await;
    let asked = h.approver.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].input["path"], "/home/alice/outside.txt");
    assert!(h.last_results().iter().all(|r| !r.2));
    assert!(h.dir.path().is_dir());
}

#[tokio::test(start_paused = true)]
async fn max_tokens_text_sends_continue_message_up_to_three_times() {
    let mut h = setup().start().await;
    for i in 0..4 {
        let r = reply(
            &h.p,
            vec![ContentBlock::text(format!("part {i}"))],
            StopReason::MaxTokens,
        );
        h.p.push(r);
    }
    let out = h.turn("write a lot").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    assert_eq!(out.model_calls, 4);
    assert_eq!(out.text, "part 3");
    assert_eq!(h.p.remaining(), 0);
    let loop_messages = h
        .events()
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                EventKind::UserMessage {
                    origin: InputOrigin::Loop,
                    ..
                }
            )
        })
        .count();
    assert_eq!(loop_messages, 3);
    let last = h.p.requests().pop().unwrap();
    assert!(
        last.messages
            .last()
            .unwrap()
            .text()
            .starts_with("Your last reply was cut off")
    );
}

#[tokio::test(start_paused = true)]
async fn max_tokens_with_cut_tool_use_errors_only_the_last_call() {
    let mut h = setup().tool(EchoTool::new(AccessKind::Read)).start().await;
    let r = reply(
        &h.p,
        vec![
            tool_use("a", "echo", json!({"text": "whole"})),
            tool_use("b", "echo", json!({"text": "cu"})),
        ],
        StopReason::MaxTokens,
    );
    h.p.push(r);
    h.p.push_text("resent");
    let out = h.turn("go").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    let results = h.last_results();
    assert_eq!(results[0], ("a".into(), "whole".into(), false));
    assert!(results[1].2);
    assert!(results[1].1.contains("output limit"), "{}", results[1].1);
    let started = h.kinds().iter().filter(|k| **k == "tool_started").count();
    assert_eq!(started, 1);
}

#[tokio::test(start_paused = true)]
async fn pause_turn_resends_without_new_message() {
    let mut h = setup().start().await;
    let r = reply(
        &h.p,
        vec![ContentBlock::text("working")],
        StopReason::PauseTurn,
    );
    h.p.push(r);
    h.p.push_text("done");
    let out = h.turn("go").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    assert_eq!(out.text, "done");
    let reqs = h.p.requests();
    assert_eq!(reqs[1].messages.len(), reqs[0].messages.len() + 1);
    assert_eq!(reqs[1].messages.last().unwrap().role, Role::Assistant);
}

#[tokio::test(start_paused = true)]
async fn refusal_ends_refusal() {
    let mut h = setup().start().await;
    let r = reply(
        &h.p,
        vec![ContentBlock::text("I can't help with that.")],
        StopReason::Refusal {
            category: Some("cyber".into()),
            explanation: None,
        },
    );
    h.p.push(r);
    let out = h.turn("go").await;
    assert_eq!(out.reason, TurnEnd::Refusal);
    let seen = h.seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|e| matches!(&e.kind, EventKind::Status { text } if text.contains("cyber")))
    );
}

#[tokio::test(start_paused = true)]
async fn other_stop_reason_ends_error() {
    let mut h = setup().start().await;
    let r = reply(
        &h.p,
        vec![ContentBlock::text("hm")],
        StopReason::Other {
            reason: "model_context_drift".into(),
        },
    );
    h.p.push(r);
    let out = h.turn("go").await;
    assert_eq!(out.reason, TurnEnd::Error);
    assert!(h.events().iter().any(|e| matches!(
        &e.kind,
        EventKind::Error { message, fatal: false } if message.contains("model_context_drift")
    )));
}

#[tokio::test(start_paused = true)]
async fn interrupt_during_stream_drops_partial_and_next_turn_passes_the_check() {
    let mut h = setup().start().await;
    h.p.push_text("a partial reply");
    h.p.push_text("fresh answer");
    let cancel = CancellationToken::new();
    *h.cancel_on_text.lock().unwrap() = Some(cancel.clone());
    let out =
        h.s.run_turn("one".into(), InputOrigin::Terminal, cancel)
            .await
            .unwrap();
    assert_eq!(out.reason, TurnEnd::Interrupted);
    assert_eq!(out.text, "");
    assert!(!h.kinds().contains(&"assistant_message"));
    *h.cancel_on_text.lock().unwrap() = None;

    // Cancelled before the call: no request at all.
    let cancel = CancellationToken::new();
    cancel.cancel();
    let out =
        h.s.run_turn("two".into(), InputOrigin::Terminal, cancel)
            .await
            .unwrap();
    assert_eq!(out.reason, TurnEnd::Interrupted);
    assert_eq!(out.model_calls, 0);
    assert_eq!(h.p.requests().len(), 1);

    let out = h.turn("three").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    assert_eq!(out.text, "fresh answer");
    let last = h.p.requests().pop().unwrap();
    let texts: Vec<String> = last.messages.iter().map(Message::text).collect();
    // Between two prompts it says that the first was stopped.
    let stopped = &texts[1];
    assert!(stopped.starts_with("[keel] The turn was stopped here"));
    assert_eq!(texts, ["one", stopped, "two", stopped, "three"]);
}

#[tokio::test(start_paused = true)]
async fn only_the_prompt_after_a_stopped_turn_says_so() {
    let mut h = setup().start().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    h.s.run_turn("one".into(), InputOrigin::Terminal, cancel)
        .await
        .unwrap();
    // Also when the session is opened again before the next prompt.
    let mut h = h.resume_with(setup()).await;
    h.p.push_text("ok");
    h.p.push_text("ok");
    h.turn("two").await;
    h.turn("three").await;
    let texts = |h: &H| -> Vec<String> {
        let sent = h.p.requests().pop().unwrap().messages;
        sent.iter().map(Message::text).collect()
    };
    let said = texts(&h);
    assert!(said[1].contains("stopped here"), "{said:?}");
    assert_eq!(said[2..], ["two", "ok", "three"]);

    // Going back to before the stopped prompt takes the word on it along.
    h.s.rewind(h.said()[0].0, false).await.unwrap();
    h.p.push_text("ok");
    h.turn("four").await;
    assert_eq!(texts(&h), ["four"]);
}

#[tokio::test(start_paused = true)]
async fn interrupt_during_tools_persists_interrupted_results() {
    let started = Arc::new(Notify::new());
    let mut h = setup()
        .tool(EchoTool::new(AccessKind::Read))
        .tool(BlockTool {
            started: started.clone(),
        })
        .start()
        .await;
    let r = reply(
        &h.p,
        vec![
            tool_use("a", "echo", json!({"text": "finished"})),
            tool_use("b", "block", json!({})),
        ],
        StopReason::ToolUse,
    );
    h.p.push(r);
    let cancel = CancellationToken::new();
    let (out, ()) = tokio::join!(
        h.s.run_turn("go".into(), InputOrigin::Terminal, cancel.clone()),
        async {
            started.notified().await;
            cancel.cancel();
        }
    );
    let out = out.unwrap();
    assert_eq!(out.reason, TurnEnd::Interrupted);
    assert_eq!(out.model_calls, 1);
    assert_eq!(
        h.last_results(),
        [
            ("a".into(), "finished".into(), false),
            ("b".into(), "interrupted by the user".into(), true)
        ]
    );
    assert_eq!(check_transcript(h.s.messages()), Ok(()));

    h.p.push_text("what next?");
    let out = h.turn("stop that").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    let last = h.p.requests().pop().unwrap();
    assert_eq!(check_transcript(&last.messages), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn context_too_long_compacts_once_then_retries() {
    let mut h = setup().start().await;
    h.p.push_error(ProviderError::ContextTooLong("prompt is too long".into()));
    h.p.push_text("SUMMARY: the user said go");
    h.p.push_text("done");
    let out = h.turn("go").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    assert_eq!(out.text, "done");
    let reqs = h.p.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[1].purpose, RequestPurpose::Compaction);
    assert_eq!(reqs[2].purpose, RequestPurpose::Turn);
    assert_eq!(reqs[2].messages.len(), 1);
    assert!(
        reqs[2].messages[0]
            .text()
            .contains("SUMMARY: the user said go")
    );
    assert!(h.kinds().contains(&"compacted"));
    assert_eq!(h.s.messages().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn context_too_long_after_two_compactions_ends_error() {
    let mut h = setup().start().await;
    for _ in 0..2 {
        h.p.push_error(ProviderError::ContextTooLong("prompt is too long".into()));
        h.p.push_text("summary");
    }
    h.p.push_error(ProviderError::ContextTooLong("prompt is too long".into()));
    let out = h.turn("go").await;
    assert_eq!(out.reason, TurnEnd::Error);
    assert_eq!(out.model_calls, 3);
    assert_eq!(h.p.remaining(), 0);
    assert_eq!(h.kinds().iter().filter(|k| **k == "compacted").count(), 2);
}

#[tokio::test(start_paused = true)]
async fn budget_over_threshold_compacts_before_the_call() {
    let mut s = setup();
    s.model.context_window = 200;
    let mut h = s.start().await;
    h.p.push_text("S");
    h.p.push_text("done");
    let long = "a".repeat(600);
    let out = h.turn(&long).await;
    assert_eq!(out.reason, TurnEnd::Completed);
    let reqs = h.p.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].purpose, RequestPurpose::Compaction);
    assert_eq!(reqs[1].purpose, RequestPurpose::Turn);
    assert_eq!(reqs[1].messages.len(), 1);
    assert_eq!(out.model_calls, 1);
    let status = h.s.status();
    assert_eq!(status.budget.window, 200);
    assert!(status.budget.used > 0);
}

#[tokio::test(start_paused = true)]
async fn compaction_persists_summary_and_fresh_history() {
    let mut h = setup().start().await;
    h.p.push_text("hi");
    h.turn("hello").await;
    h.p.push_text("The user greeted; nothing else happened.");
    h.s.compact(Some("keep the greeting".into()), CancellationToken::new())
        .await
        .unwrap();
    let events = h.events();
    let at = events
        .iter()
        .position(|e| matches!(e.kind, EventKind::Compacted { .. }))
        .unwrap();
    match &events[at].kind {
        EventKind::Compacted {
            summary,
            messages_before,
            tokens_before,
            tokens_after,
            ..
        } => {
            assert_eq!(summary, "The user greeted; nothing else happened.");
            assert_eq!(*messages_before, 2);
            assert!(*tokens_before > 0 && *tokens_after > 0);
        }
        _ => unreachable!(),
    }
    assert_eq!(events.len(), at + 2, "one summary message follows");
    let EventKind::UserMessage { message, origin } = &events[at + 1].kind else {
        panic!("a user message after Compacted");
    };
    assert_eq!(*origin, InputOrigin::Loop);
    assert!(
        message
            .text()
            .ends_with("When compacting, the user said: keep the greeting")
    );
    assert_eq!(h.s.messages(), std::slice::from_ref(message));
    assert_eq!(h.p.requests()[1].purpose, RequestPurpose::Compaction);

    // A resume rebuilds exactly the compacted history.
    let meta = h.store.load(h.s.session_id()).await.unwrap().0;
    let mut s = setup();
    s.store = h.store.clone();
    s.meta = Some(meta);
    s.resume = Some(events);
    let resumed = s.start().await;
    assert_eq!(resumed.s.messages(), h.s.messages());
}

#[tokio::test(start_paused = true)]
async fn max_turns_stops() {
    let mut s = setup().tool(EchoTool::new(AccessKind::Read));
    s.max_turns = 2;
    let mut h = s.start().await;
    h.p.push_tool_use("a", "echo", json!({"text": "1"}));
    h.p.push_tool_use("b", "echo", json!({"text": "2"}));
    let out = h.turn("loop forever").await;
    assert_eq!(out.reason, TurnEnd::MaxTurns);
    assert_eq!(out.model_calls, 2);
    assert_eq!(check_transcript(h.s.messages()), Ok(()));
    assert_eq!(h.s.messages().last().unwrap().role, Role::User);
}

#[tokio::test(start_paused = true)]
async fn retryable_stream_error_retries_twice_then_ends_error() {
    let mut h = setup().start().await;
    for _ in 0..3 {
        h.p.push_error(ProviderError::Overloaded("busy".into()));
    }
    let out = h.turn("go").await;
    assert_eq!(out.reason, TurnEnd::Error);
    assert_eq!(out.model_calls, 3);
    let retries = h
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(&e.kind, EventKind::Status { text } if text.starts_with("retrying after: ")))
        .count();
    assert_eq!(retries, 2);
    assert!(h.events().iter().any(|e| matches!(
        &e.kind,
        EventKind::Error { message, fatal: false } if message.contains("busy")
    )));

    // One failure, then an answer.
    h.p.push_error(ProviderError::Stream("connection reset".into()));
    h.p.push_text("fine now");
    let out = h.turn("again").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    assert_eq!(out.model_calls, 2);
}

#[tokio::test(start_paused = true)]
async fn fatal_error_ends_turn_and_next_turn_works() {
    let mut h = setup().start().await;
    h.p.push_error(ProviderError::InvalidRequest("bad field".into()));
    let out = h.turn("one").await;
    assert_eq!(out.reason, TurnEnd::Error);
    assert_eq!(out.model_calls, 1);
    h.p.push_text("ok");
    let out = h.turn("two").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    let last = h.p.requests().pop().unwrap();
    let texts: Vec<String> = last.messages.iter().map(Message::text).collect();
    assert_eq!(texts, ["one", "two"]);
}

#[tokio::test(start_paused = true)]
async fn resume_replays_events_and_repairs_dangling_tool_use() {
    let store = Arc::new(MemoryStore::new());
    let p = ScriptedProvider::new();
    let dir = tempfile::tempdir().unwrap();
    let meta = SessionMeta::new(dir.path(), "scripted/scripted-model");
    store.create(&meta).await.unwrap();
    let old = vec![
        Event::new(1, EventKind::SessionStarted { meta: meta.clone() }),
        Event::new(
            2,
            EventKind::UserMessage {
                message: Message::user("read it"),
                origin: InputOrigin::Terminal,
            },
        ),
        Event::new(3, EventKind::TurnStarted),
        Event::new(
            4,
            EventKind::AssistantMessage {
                response: p.tool_use_response(Some("reading"), "t1", "echo", json!({})),
            },
        ),
    ];
    store.append(&meta.id, &old).await.unwrap();

    let mut s = setup().tool(EchoTool::new(AccessKind::Read));
    s.store = store.clone();
    s.meta = Some(meta);
    s.resume = Some(old);
    let mut h = s.start().await;
    let events = h.events();
    assert_eq!(events.len(), 5);
    assert_eq!(events[4].seq, 5);
    assert_eq!(
        h.last_results(),
        [(
            "t1".into(),
            "this call was interrupted before it ran".into(),
            true
        )]
    );
    assert_eq!(h.s.messages().len(), 3);
    assert_eq!(
        h.kinds()
            .iter()
            .filter(|k| **k == "session_started")
            .count(),
        1
    );

    h.p.push_text("back again");
    let out = h.turn("carry on").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    assert_eq!(h.events()[5].seq, 6);
    assert_eq!(h.p.requests()[0].messages.len(), 4);
}

#[tokio::test(start_paused = true)]
async fn usage_and_cost_are_summed_per_turn_and_session() {
    let mut s = setup().tool(EchoTool::new(AccessKind::Read));
    // $1 in and $2 out per million tokens: 1 and 2 micro-dollars a token.
    s.model.pricing = Some(Pricing::new(1_000_000, 2_000_000, 0, 0));
    let mut h = s.start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "x"})); // 10 in, 5 out
    h.p.push_text("done"); // 10 in, 2 out
    let out = h.turn("go").await;
    assert_eq!(
        out.usage,
        Usage {
            input_tokens: 20,
            output_tokens: 7,
            ..Usage::default()
        }
    );
    assert_eq!(out.cost, Some(Usd::from_micros(20 + 14)));
    let ended = h
        .events()
        .into_iter()
        .rev()
        .find_map(|e| match e.kind {
            EventKind::TurnEnded {
                cost, model_calls, ..
            } => Some((cost, model_calls)),
            _ => None,
        })
        .unwrap();
    assert_eq!(ended, (Some(Usd::from_micros(34)), 2));

    h.p.push_text("ok"); // 10 in, 1 out
    let out = h.turn("again").await;
    assert_eq!(out.cost, Some(Usd::from_micros(12)));
    let status = h.s.status();
    assert_eq!(status.session_usage.input_tokens, 30);
    assert_eq!(status.session_usage.output_tokens, 8);
    assert_eq!(status.session_cost, Some(Usd::from_micros(46)));
    assert_eq!(status.turns, 2);
    assert_eq!(status.model, "scripted-model");
    // The budget counts the last reply's context and output.
    assert_eq!(status.budget.used, 11);

    // Without prices there is no cost.
    let mut h = setup().start().await;
    h.p.push_text("ok");
    assert_eq!(h.turn("go").await.cost, None);
    assert_eq!(h.s.status().session_cost, None);
}

#[tokio::test(start_paused = true)]
async fn todo_write_replaces_list() {
    let tool = TodoWriteTool::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = test_tool_context(dir.path());
    let input = json!({"todos": [
        {"content": "Read the code", "status": "completed", "activeForm": "Reading the code"},
        {"content": "Fix the bug", "status": "in_progress", "activeForm": "Fixing the bug"},
        {"content": "Run the tests", "status": "pending", "activeForm": "Running the tests"},
    ]});
    assert_eq!(
        keel_core::tool::validate_input(&tool.spec().input_schema, &input),
        Ok(())
    );
    assert_eq!(tool.access(&input), AccessKind::Read);
    let out = tool.call(input, &ctx).await.unwrap();
    assert_eq!(out.text_content(), "3 todos: 1 done, 1 in progress");
    assert_eq!(
        out.display.as_deref(),
        Some("[x] Read the code\n[~] Fix the bug\n[ ] Run the tests")
    );
    assert_eq!(tool.todos().len(), 3);
    assert_eq!(tool.todos()[1].status, TodoStatus::InProgress);

    let out = tool
        .call(
            json!({"todos": [{"content": "Ship", "status": "pending", "activeForm": "Shipping"}]}),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(out.text_content(), "1 todos: 0 done, 0 in progress");
    assert_eq!(tool.todos().len(), 1);
    assert_eq!(tool.todos()[0].content, "Ship");

    let err = tool
        .call(
            json!({"todos": [{"content": "x", "status": "someday"}]}),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::InvalidInput(_)));
    assert_eq!(tool.todos().len(), 1, "a bad call leaves the list alone");
    assert_eq!(tool.name(), "TodoWrite");
}

#[tokio::test(start_paused = true)]
async fn set_mode_persists_mode_changed() {
    let mut h = setup().start().await;
    h.s.set_mode(PermissionMode::Plan);
    assert_eq!(h.s.status().mode, PermissionMode::Plan);
    assert_eq!(h.s.mode(), PermissionMode::Plan);
    h.p.push_text("ok");
    h.turn("go").await;
    let kinds = h.kinds();
    assert_eq!(
        kinds[..3],
        ["session_started", "mode_changed", "user_message"]
    );
    assert!(h.events().iter().any(|e| matches!(
        e.kind,
        EventKind::ModeChanged {
            mode: PermissionMode::Plan
        }
    )));
}

#[test]
fn environment_block_names_cwd_model_mode() {
    let dir = tempfile::tempdir().unwrap();
    let block = environment_block(
        dir.path(),
        "claude-opus-5-5",
        PermissionMode::Plan,
        false,
        "2026-12-21",
    );
    assert!(block.contains(&format!("Working directory: {}", dir.path().display())));
    assert!(block.contains("Model: claude-opus-5-5"));
    assert!(block.contains("Permission mode: plan"));
    assert!(block.contains("Today's date: 2026-12-21"));
    assert!(block.contains(&format!("Platform: {}", std::env::consts::OS)));
    assert!(block.contains("Git repository: no"));
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let block = environment_block(
        dir.path(),
        "m",
        PermissionMode::Default,
        false,
        "2026-12-21",
    );
    assert!(block.contains("Git repository: yes"));
}

const PROMPT_CAP: u64 = 660;
const TODO_CAP: u64 = 245;
const BLOCK_CAP: u64 = 135;

#[test]
fn base_system_prompt_is_plain_and_complete() {
    let prompt = base_system_prompt();
    let lines = prompt.lines().count();
    assert!((15..=60).contains(&lines), "{lines} lines");
    for needle in ["keel", "Read a file before you edit", "30 KB", "AGENTS.md"] {
        assert!(prompt.contains(needle), "missing {needle:?}");
    }
    assert!(prompt.is_ascii(), "no emoji or fancy characters");
}

/// What this crate adds to every request has budgets of its own, by keel's
/// count of a byte every three: a word added here is paid for here, and not
/// first noticed in the sum the command line checks.
#[test]
fn the_prompt_the_block_and_the_todo_tool_stay_in_their_budgets() {
    let prompt = util::estimate_tokens(&base_system_prompt());
    let todo = serde_json::to_string(&TodoWriteTool::new().spec()).unwrap();
    let todo = util::estimate_tokens(&todo);
    // The block at its longest: every mode, with a sandbox and without.
    let cwd = std::path::Path::new("/home/alice/projects/a-project-with-a-long-name");
    let modes = [
        PermissionMode::Default,
        PermissionMode::AcceptEdits,
        PermissionMode::Auto,
        PermissionMode::Plan,
        PermissionMode::BypassPermissions,
    ];
    let block = modes
        .iter()
        .flat_map(|mode| [(*mode, true), (*mode, false)])
        .map(|(mode, sandboxed)| {
            let model = "anthropic/claude-opus-5-5";
            util::estimate_tokens(&environment_block(
                cwd,
                model,
                mode,
                sandboxed,
                "2026-12-29",
            ))
        })
        .max()
        .unwrap_or_default();
    assert!(
        prompt <= PROMPT_CAP && todo <= TODO_CAP && block <= BLOCK_CAP,
        "the base prompt takes {prompt} tokens, TodoWrite {todo}, the block at its longest {block}"
    );
}

#[tokio::test(start_paused = true)]
async fn long_tool_output_is_fit_and_spilled() {
    let dir = tempfile::tempdir().unwrap();
    let spill = dir.path().join("spill");
    let mut h = setup().tool(EchoTool::new(AccessKind::Read)).start().await;
    h.s.opts.spill_dir = Some(spill.clone());
    let big = vec!["x".repeat(100); 600].join("\n");
    h.p.push_tool_use("t/1", "echo", json!({ "text": big }));
    h.p.push_text("ok");
    h.turn("go").await;
    let results = h.last_results();
    assert!(results[0].1.len() < 31_000, "{}", results[0].1.len());
    assert!(results[0].1.contains("bytes left out"));
    let files: Vec<_> = std::fs::read_dir(&spill).unwrap().collect();
    assert_eq!(files.len(), 1);
    let path = files[0].as_ref().unwrap().path();
    assert!(path.file_name().unwrap().to_string_lossy().contains("t_1"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), big);
    assert!(results[0].1.contains(&path.display().to_string()));
}
