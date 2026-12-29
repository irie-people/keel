//! The host's tests: keel-core's doubles, no clock, no sleeps.

use super::*;
use crate::session::{AgentDeps, SessionOptions};
use keel_core::context::{Compaction, ContextEngine};
use keel_core::event::TurnEnd;
use keel_core::ext::SkillInfo;
use keel_core::hooks::{EndReason, HookEvent};
use keel_core::message::Message;
use keel_core::provider::{ModelInfo, ModelRequest, Provider, ProviderError, SystemBlock};
use keel_core::store::SessionMeta;
use keel_core::testing::{AutoApprover, FakeHooks, MemoryStore, ScriptedProvider};
use keel_core::tool::{
    AccessKind, InMemoryFileTracker, Tool, ToolContext, ToolError, ToolOutput, ToolRegistry,
    ToolSpec,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use tokio::sync::Notify;

// ---- doubles ----

/// A read tool that says it started, then waits for the interrupt.
struct BlockTool {
    started: Arc<Notify>,
}

#[async_trait]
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

/// Counts bytes; never asked to compact here.
struct Bytes;

#[async_trait]
impl ContextEngine for Bytes {
    fn estimate(&self, system: &[SystemBlock], messages: &[Message], _: &[ToolSpec]) -> u64 {
        let system: usize = system.iter().map(|b| b.text.len()).sum();
        let messages: usize = messages.iter().map(|m| m.text().len()).sum();
        (system + messages) as u64
    }

    async fn compact(
        &self,
        messages: &[Message],
        _: &dyn Provider,
        _: &str,
        _: Option<&str>,
        _: CancellationToken,
    ) -> Result<Compaction, ProviderError> {
        let fresh = vec![Message::user("Summary: short")];
        Ok(Compaction {
            summary: "short".to_string(),
            messages_before: messages.len(),
            tokens_before: self.estimate(&[], messages, &[]),
            tokens_after: self.estimate(&[], &fresh, &[]),
            messages: fresh,
            usage: Usage::default(),
        })
    }
}

/// One skill the user may run, one only the model may use, and two commands,
/// one of them under the first skill's name.
struct Files {
    skills: Vec<SkillInfo>,
    commands: Vec<CommandInfo>,
}

impl Files {
    fn new() -> Self {
        let skill = |name: &str, user: bool| SkillInfo {
            name: name.to_string(),
            description: format!("the {name} skill"),
            dir: PathBuf::from("/home/alice/skills").join(name),
            model_may_use: true,
            user_may_run: user,
        };
        let command = |name: &str| CommandInfo {
            name: name.to_string(),
            description: format!("the {name} command"),
            argument_hint: Some("<file>".to_string()),
        };
        Self {
            skills: vec![skill("deploy", true), skill("quiet", false)],
            commands: vec![command("fix"), command("deploy")],
        }
    }
}

impl Catalog for Files {
    fn skills(&self) -> &[SkillInfo] {
        &self.skills
    }
    fn commands(&self) -> &[CommandInfo] {
        &self.commands
    }
    fn agents(&self) -> &[keel_core::AgentDef] {
        &[]
    }
    fn skill(&self, name: &str) -> Result<String, ExtError> {
        match name {
            "deploy" => Ok("Ship it to $ARGUMENTS, then check.".to_string()),
            "quiet" => Ok("Only the model reads this.".to_string()),
            _ => Err(ExtError::NotFound {
                kind: "skill",
                name: name.to_string(),
            }),
        }
    }
    fn command(&self, name: &str, args: &str) -> Result<String, ExtError> {
        match name {
            "fix" => Ok(format!("Fix the failing test in {args}.")),
            "deploy" => Ok("the command, which the skill hides".to_string()),
            _ => Err(ExtError::NotFound {
                kind: "command",
                name: name.to_string(),
            }),
        }
    }
}

// ---- the harness ----

struct H {
    host: Arc<LiveHost>,
    provider: Arc<ScriptedProvider>,
    inbox: Inbox,
    started: Arc<Notify>,
    stopped: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<Event>>>,
    hooks: Arc<FakeHooks>,
}

async fn start() -> H {
    start_with(None).await
}

/// A host that tells `on_mode` of each change of mode.
async fn start_with(on_mode: Option<ModeHook>) -> H {
    let provider = Arc::new(ScriptedProvider::new());
    let started = Arc::new(Notify::new());
    let stopped = Arc::new(AtomicBool::new(false));
    let seen: Arc<Mutex<Vec<Event>>> = Arc::default();
    let inbox = Inbox::new();
    let hooks = Arc::new(FakeHooks::new());
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(BlockTool {
        started: started.clone(),
    }));
    let sink: EventSink = {
        let seen = seen.clone();
        Arc::new(move |e: &Event| lock(&seen).push(e.clone()))
    };
    let deps = AgentDeps {
        provider: provider.clone(),
        model: ModelInfo::unknown("scripted", "scripted-model"),
        tools: Arc::new(tools),
        policy: Arc::new(keel_core::ModePolicy),
        guard: Arc::new(keel_core::OpenGuard),
        approver: Arc::new(AutoApprover::allow()),
        context: Arc::new(Bytes),
        store: Arc::new(MemoryStore::new()),
        files: Arc::new(InMemoryFileTracker::new()),
        sink,
        hooks: hooks.clone(),
        checkpoints: Arc::new(keel_core::NoCheckpoints),
        inbox: inbox.clone(),
    };
    let opts = SessionOptions {
        meta: SessionMeta::new("/home/alice/project", "scripted/scripted-model"),
        ..SessionOptions::default()
    };
    let closer: Closer = {
        let stopped = stopped.clone();
        Box::new(move || {
            Box::pin(async move {
                stopped.store(true, Ordering::SeqCst);
            })
        })
    };
    let parts = HostParts {
        model_spec: "scripted/scripted-model".to_string(),
        catalog: Arc::new(Files::new()),
        closers: vec![closer],
        on_mode,
    };
    let host = LiveHost::start(deps, opts, parts).await.unwrap();
    H {
        host,
        provider,
        inbox,
        started,
        stopped,
        seen,
        hooks,
    }
}

impl H {
    async fn say(&self, text: &str) -> TurnReport {
        self.host
            .prompt(UserInput::text(text), CancellationToken::new())
            .await
            .unwrap()
    }

    /// What the model was sent as the user's last message.
    fn last_sent(&self) -> String {
        let requests: Vec<ModelRequest> = self.provider.requests();
        let last = requests.last().unwrap();
        last.messages.last().unwrap().text()
    }

    /// A turn that waits inside the blocking tool, and its cancel token.
    async fn blocked_turn(
        &self,
    ) -> (
        tokio::task::JoinHandle<Result<TurnReport, HostError>>,
        CancellationToken,
    ) {
        self.provider.push_tool_use("call-1", "block", json!({}));
        let cancel = CancellationToken::new();
        let turn = {
            let host = self.host.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { host.prompt(UserInput::text("wait"), cancel).await })
        };
        self.started.notified().await;
        (turn, cancel)
    }
}

fn kinds(events: &[Event]) -> Vec<&'static str> {
    events
        .iter()
        .filter_map(|e| match e.kind {
            EventKind::SessionStarted { .. } => Some("started"),
            EventKind::UserMessage { .. } => Some("user"),
            EventKind::AssistantMessage { .. } => Some("assistant"),
            EventKind::TurnEnded { .. } => Some("ended"),
            EventKind::ModeChanged { .. } => Some("mode"),
            EventKind::Compacted { .. } => Some("compacted"),
            _ => None,
        })
        .collect()
}

// ---- tests ----

#[tokio::test]
async fn a_prompt_runs_a_turn_and_the_status_follows() {
    let h = start().await;
    let before = h.host.status();
    assert_eq!(before.model, "scripted/scripted-model");
    assert_eq!(before.window, 128_000);
    assert_eq!((before.turns, before.busy), (0, false));

    h.provider.push_text("hello there");
    let report = h.say("hi").await;
    assert_eq!(report.reason, TurnEnd::Completed);
    assert_eq!(report.text, "hello there");
    assert_eq!(report.model_calls, 1);

    let after = h.host.status();
    assert_eq!((after.turns, after.busy), (1, false));
    assert_eq!(after.usage, report.usage);
    // The reply's context and its own length: 10 in, 4 out.
    assert_eq!(after.used_tokens, 14);
    let history = h.host.history().await.unwrap();
    assert_eq!(kinds(&history), ["started", "user", "assistant", "ended"]);
}

#[tokio::test]
async fn the_status_is_current_when_the_turn_end_passes() {
    // A front end that reads the status from inside its sink, as the last
    // event of a turn goes by, sees that turn counted.
    let h = start().await;
    h.provider.push_text("done");
    h.say("go").await;
    let seen = lock(&h.seen).clone();
    assert!(matches!(
        seen.last().map(|e| &e.kind),
        Some(EventKind::TurnEnded { .. })
    ));
    assert_eq!(h.host.status().turns, 1);
}

#[tokio::test]
async fn a_second_prompt_is_busy_and_does_not_queue() {
    let h = start().await;
    let (turn, cancel) = h.blocked_turn().await;
    assert!(h.host.status().busy);
    let second = h
        .host
        .prompt(UserInput::text("me too"), CancellationToken::new())
        .await;
    assert_eq!(second, Err(HostError::Busy));
    let compact = h.host.compact(None, CancellationToken::new()).await;
    assert_eq!(compact, Err(HostError::Busy));
    assert_eq!(h.host.rewind(1, false).await, Err(HostError::Busy));

    cancel.cancel();
    let report = turn.await.unwrap().unwrap();
    assert_eq!(report.reason, TurnEnd::Interrupted);
    assert!(!h.host.status().busy);
    // Only the first prompt reached the model.
    assert_eq!(h.provider.requests().len(), 1);
}

#[tokio::test]
async fn steering_and_the_mode_go_around_a_running_turn() {
    let h = start().await;
    let (turn, cancel) = h.blocked_turn().await;
    h.host.steer("use the other file".to_string());
    h.host.set_mode(PermissionMode::Plan).await.unwrap();
    assert_eq!(h.host.status().mode, PermissionMode::Plan);
    cancel.cancel();
    turn.await.unwrap().unwrap();

    // The loop empties the inbox itself; whatever it left is the user's line.
    let left = h.inbox.drain();
    assert!(left.is_empty() || left == [InboxItem::User("use the other file".to_string())]);
    // The change of mode is in the log by the end of the next turn.
    h.provider.push_text("planning");
    h.say("go on").await;
    let history = h.host.history().await.unwrap();
    assert!(history.iter().any(|e| matches!(
        e.kind,
        EventKind::ModeChanged {
            mode: PermissionMode::Plan
        }
    )));
}

#[tokio::test]
async fn what_no_turn_read_is_handed_back_when_none_runs() {
    let h = start().await;
    h.host.steer("first".to_string());
    h.inbox.post(InboxItem::Note("command 2 ended".to_string()));
    h.host.steer("second".to_string());
    assert_eq!(h.host.take_steers(), ["first", "second"]);
    // News of keel's own waits for the next turn, and nothing is given twice.
    assert!(h.host.take_steers().is_empty());
    assert_eq!(
        h.inbox.drain(),
        [InboxItem::Note("command 2 ended".to_string())]
    );
}

#[tokio::test]
async fn a_running_turn_keeps_what_was_said_to_it() {
    let h = start().await;
    let (turn, cancel) = h.blocked_turn().await;
    h.host.steer("use the other file".to_string());
    // Taking it now would make the start of the next turn out of words meant
    // for this one.
    assert!(h.host.take_steers().is_empty());
    assert!(!h.inbox.is_empty());
    cancel.cancel();
    turn.await.unwrap().unwrap();
    // The turn was cut short before a request carried the line, so it is
    // still there for whoever drives the session.
    let left = h.host.take_steers();
    assert!(left.is_empty() || left == ["use the other file"]);
    assert!(h.inbox.is_empty());
}

#[tokio::test]
async fn a_change_of_mode_is_passed_on() {
    let passed: Arc<Mutex<Vec<PermissionMode>>> = Arc::default();
    let hook: ModeHook = {
        let passed = passed.clone();
        Arc::new(move |mode| {
            let passed = passed.clone();
            Box::pin(async move { lock(&passed).push(mode) })
        })
    };
    let h = start_with(Some(hook)).await;
    h.host.set_mode(PermissionMode::Plan).await.unwrap();
    h.host.set_mode(PermissionMode::Auto).await.unwrap();
    assert_eq!(*lock(&passed), [PermissionMode::Plan, PermissionMode::Auto]);

    // A closed host passes nothing on.
    h.host.close().await;
    assert_eq!(
        h.host.set_mode(PermissionMode::Plan).await,
        Err(HostError::Closed)
    );
    assert_eq!(lock(&passed).len(), 2);
}

#[tokio::test]
async fn a_slash_command_becomes_its_text() {
    let h = start().await;
    h.provider.push_text("ok");
    h.say("/fix src/lib.rs").await;
    assert_eq!(h.last_sent(), "Fix the failing test in src/lib.rs.");

    // What is not a command stays as typed, a path included.
    h.provider.push_text("ok");
    h.say("/usr/bin/env is missing").await;
    assert_eq!(h.last_sent(), "/usr/bin/env is missing");
}

#[tokio::test]
async fn a_skill_runs_by_name_unless_it_is_the_models_alone() {
    let h = start().await;
    // The skill wins over the command of the same name, and takes the words.
    h.provider.push_text("ok");
    h.say("/deploy staging").await;
    assert_eq!(h.last_sent(), "Ship it to staging, then check.");

    h.provider.push_text("ok");
    h.say("/quiet").await;
    assert_eq!(h.last_sent(), "/quiet");

    let names: Vec<String> = h.host.commands().into_iter().map(|c| c.name).collect();
    assert_eq!(names, ["deploy", "fix"]);
    let deploy = &h.host.commands()[0];
    assert_eq!(deploy.description, "the deploy skill");
}

#[tokio::test]
async fn only_what_the_user_typed_is_expanded() {
    let h = start().await;
    h.provider.push_text("ok");
    let input = UserInput::from("/fix src/lib.rs", InputOrigin::Subagent);
    h.host
        .prompt(input, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(h.last_sent(), "/fix src/lib.rs");
}

#[tokio::test]
async fn compacting_goes_through_the_host() {
    let h = start().await;
    h.provider
        .push_text("a long answer that will be summarised");
    h.say("tell me").await;
    h.host
        .compact(Some("keep the names".to_string()), CancellationToken::new())
        .await
        .unwrap();
    let history = h.host.history().await.unwrap();
    assert!(kinds(&history).contains(&"compacted"));
    // The status shows the smaller conversation.
    assert_eq!(h.host.status().used_tokens, "Summary: short".len() as u64);
}

#[tokio::test]
async fn closing_ends_a_running_turn_and_stops_what_the_session_started() {
    let h = start().await;
    let (turn, _cancel) = h.blocked_turn().await;
    h.host.close().await;
    let report = turn.await.unwrap().unwrap();
    assert_eq!(report.reason, TurnEnd::Interrupted);
    assert!(h.stopped.load(Ordering::SeqCst));

    let again = h
        .host
        .prompt(UserInput::text("hello?"), CancellationToken::new())
        .await;
    assert_eq!(again, Err(HostError::Closed));
    assert_eq!(
        h.host.set_mode(PermissionMode::Plan).await,
        Err(HostError::Closed)
    );
    assert_eq!(
        h.host.compact(None, CancellationToken::new()).await,
        Err(HostError::Closed)
    );
    // The log can still be read, and closing twice is harmless.
    assert!(!h.host.history().await.unwrap().is_empty());
    h.host.close().await;
}

#[tokio::test]
async fn the_last_hooks_are_told_why_the_session_ends() {
    let h = start().await;
    let (turn, _cancel) = h.blocked_turn().await;
    h.host.close_for(EndReason::Clear).await;
    turn.await.unwrap().unwrap();
    h.host.close().await;
    let ends = [HookEvent::Interrupt, HookEvent::SessionEnd];
    assert!(h.hooks.events().ends_with(&ends), "{:?}", h.hooks.events());
    assert_eq!(
        h.hooks.calls_of(HookEvent::SessionEnd)[0].fields["reason"],
        "clear"
    );
}

#[tokio::test]
async fn a_turn_dropped_half_way_leaves_the_host_usable() {
    let h = start().await;
    let (turn, _cancel) = h.blocked_turn().await;
    turn.abort();
    assert!(turn.await.unwrap_err().is_cancelled());
    assert!(!h.host.status().busy);
    h.provider.push_text("back");
    let report = h.say("still there?").await;
    assert_eq!(report.text, "back");
}
