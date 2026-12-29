//! The hooks at every moment, and what their words do.

use super::*;
use keel_core::hooks::{HookAgent, HookCall, HookEvent, HookOutcome, HookVerdict};
use keel_core::ids::SessionId;
use keel_core::store::StoreError;
use keel_core::testing::FakeHooks;

fn context(text: &str) -> HookOutcome {
    HookOutcome {
        context: Some(text.into()),
        ..HookOutcome::default()
    }
}

fn stop(reason: &str) -> HookOutcome {
    HookOutcome {
        stop: Some(reason.into()),
        ..HookOutcome::default()
    }
}

fn hooked(hooks: &Arc<FakeHooks>) -> Setup {
    let mut s = setup().tool(EchoTool::new(AccessKind::Read));
    s.hooks = hooks.clone();
    s
}

/// The hooks that have something to say, as the log has them.
fn ran(h: &H) -> Vec<(HookEvent, String)> {
    h.events()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::HookRan { event, message, .. } => Some((event, message)),
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_session_meets_its_moments_in_order() {
    let hooks = Arc::new(FakeHooks::new());
    let mut h = hooked(&hooks).start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "ping"}));
    h.p.push_tool_use("t2", "echo", json!({"fail": "disk full"}));
    h.p.push_text("all done");
    h.turn("go").await;
    h.s.close().await.unwrap();
    h.s.close().await.unwrap();
    assert_eq!(
        hooks.events(),
        [
            HookEvent::SessionStart,
            HookEvent::UserPromptSubmit,
            HookEvent::PreToolUse,
            HookEvent::PostToolUse,
            HookEvent::PreToolUse,
            HookEvent::PostToolUseFailure,
            HookEvent::Stop,
            HookEvent::SessionEnd,
        ],
        "and a second close runs nothing"
    );
    let calls = hooks.calls();
    for call in &calls {
        assert_eq!(&call.session_id, h.s.session_id());
        assert_eq!(call.cwd, h.dir.path());
        assert_eq!(call.agent, None);
    }
    assert_eq!(calls[0].subject.as_deref(), Some("startup"));
    let start = json!({"source": "startup", "model": "scripted-model"});
    assert_eq!(Value::from(calls[0].fields.clone()), start);
    assert_eq!(calls[1].subject, None);
    assert_eq!(calls[1].fields["prompt"], "go");
    assert_eq!(calls[3].subject.as_deref(), Some("echo"));
    assert_eq!(
        Value::from(calls[3].fields.clone()),
        json!({
            "tool_name": "echo",
            "tool_input": {"text": "ping"},
            "tool_use_id": "t1",
            "tool_response": "ping",
            "duration_ms": 0,
        })
    );
    assert_eq!(calls[5].fields["error"], "disk full");
    assert_eq!(calls[5].fields["is_interrupt"], false);
    assert_eq!(calls[6].fields["stop_hook_active"], false);
    assert_eq!(calls[6].fields["last_assistant_message"], "all done");
    assert_eq!(calls[7].subject.as_deref(), Some("other"));
    assert_eq!(calls[7].fields["reason"], "other");
    // Hooks that say nothing leave nothing.
    assert!(ran(&h).is_empty() && h.warnings().is_empty());

    h.resume_with(hooked(&hooks)).await;
    let last = hooks.calls().pop().unwrap();
    assert_eq!(last.event, HookEvent::SessionStart);
    assert_eq!(last.fields["source"], "resume");
}

#[tokio::test(start_paused = true)]
async fn context_from_the_start_and_the_prompt_rides_in_the_users_message() {
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(HookEvent::SessionStart, context("the branch is main"));
    hooks.push(HookEvent::UserPromptSubmit, context("CI is red"));
    let mut h = hooked(&hooks).start().await;
    h.p.push_text("ok");
    h.p.push_text("ok");
    h.turn("one").await;
    h.turn("two").await;
    let reqs = h.p.requests();
    let first: Vec<&str> = reqs[0].messages[0]
        .content
        .iter()
        .filter_map(ContentBlock::as_text)
        .collect();
    assert_eq!(
        first,
        [
            "one",
            "[keel] A hook adds: the branch is main",
            "[keel] A hook adds: CI is red"
        ]
    );
    assert_eq!(reqs[1].messages[2], Message::user("two"));
    assert_eq!(reqs[0].system, reqs[1].system);
    assert!(reqs[0].system.is_empty(), "never in the system prompt");

    // Going back to before the first message does not lose the start's words.
    h.s.rewind(h.said()[0].0, false).await.unwrap();
    h.p.push_text("ok");
    h.turn("three").await;
    let sent = h.p.requests().pop().unwrap().messages;
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].text(),
        "three\n[keel] A hook adds: the branch is main"
    );
}

#[tokio::test(start_paused = true)]
async fn a_blocked_prompt_is_never_sent() {
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(HookEvent::SessionStart, context("the branch is main"));
    hooks.block(HookEvent::UserPromptSubmit, "it holds a key");
    let mut h = hooked(&hooks).start().await;
    let out = h.turn("my key is 123").await;
    assert_eq!((out.reason, out.model_calls), (TurnEnd::Stopped, 0));
    assert_eq!(h.warnings(), ["a hook refused this prompt: it holds a key"]);
    assert_eq!(h.kinds()[2..], ["hook_ran", "turn_started", "turn_ended"]);
    assert!(h.s.messages().is_empty());
    h.p.push_text("ok");
    h.turn("hello").await;
    let sent = h.p.requests().pop().unwrap().messages;
    assert_eq!(
        sent[0].text(),
        "hello\n[keel] A hook adds: the branch is main"
    );
    assert_eq!(sent.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_turn_at_any_moment() {
    let echo = |id: &str| tool_use(id, "echo", json!({"text": id}));
    for (event, calls, results) in [
        (HookEvent::SessionStart, 0, 0),
        (HookEvent::UserPromptSubmit, 0, 0),
        (HookEvent::PreToolUse, 1, 2),
        (HookEvent::PermissionRequest, 1, 2),
        (HookEvent::Notification, 1, 2),
        (HookEvent::PostToolUse, 1, 2),
        (HookEvent::Stop, 2, 2),
    ] {
        let hooks = Arc::new(FakeHooks::new());
        hooks.push(event, stop("enough"));
        let mut s = setup().tool(EchoTool::new(AccessKind::Execute));
        s.hooks = hooks.clone();
        let mut h = s.start().await;
        let r = reply(&h.p, vec![echo("a"), echo("b")], StopReason::ToolUse);
        h.p.push(r);
        h.p.push_text("done");
        let out = h.turn("go").await;
        assert_eq!(out.reason, TurnEnd::Stopped, "{event}");
        assert_eq!(out.model_calls, calls, "{event}");
        let answered: usize =
            h.s.messages()
                .iter()
                .map(|m| m.tool_results().count())
                .sum();
        assert_eq!(answered, results, "{event}");
        assert_eq!(check_transcript(h.s.messages()), Ok(()), "{event}");
        let line = format!("a {event} hook ended the turn: enough");
        assert!(h.warnings().contains(&line), "{event}: {:?}", h.warnings());
        if results > 0 && event != HookEvent::Stop {
            let last = h.last_results().pop().unwrap();
            assert_eq!(last.1, "not run: a hook ended the turn", "{event}");
        }
        // Only that turn: the next one runs.
        let left = h.p.remaining();
        for _ in 0..left {
            h.turn("again").await;
        }
        h.p.push_text("fine");
        assert_eq!(h.turn("again").await.reason, TurnEnd::Completed, "{event}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_hooks_after_a_call_change_what_the_model_reads() {
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(HookEvent::PreToolUse, context("before"));
    hooks.push(
        HookEvent::PostToolUse,
        HookOutcome {
            updated_output: Some("[redacted]".into()),
            context: Some("after".into()),
            blocked: true,
            reason: "that is a secret".into(),
            messages: vec!["line 1".into(), "line 2".into()],
            ..HookOutcome::default()
        },
    );
    hooks.push(HookEvent::PostToolUseFailure, context("try a bigger disk"));
    let mut h = hooked(&hooks).start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "hunter2"}));
    h.p.push_tool_use("t2", "echo", json!({"fail": "disk full"}));
    h.p.push_text("ok");
    let out = h.turn("go").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    let post = &hooks.calls_of(HookEvent::PostToolUse)[0];
    assert_eq!(post.fields["tool_response"], "hunter2");
    let reqs = h.p.requests();
    let (_, content, is_error) = reqs[1].messages[2].tool_results().next().unwrap();
    assert!(!is_error);
    assert_eq!(
        tool_result_text(content),
        "[redacted]\n\
         [keel] A hook adds: before\n\
         [keel] A hook adds: after\n\
         [keel] A hook objects to this result: that is a secret"
    );
    let want = "disk full\n[keel] A hook adds: try a bigger disk";
    assert_eq!(h.last_results(), [("t2".into(), want.into(), true)]);
    // What a hook says to the user is shown line by line and kept.
    assert_eq!(h.warnings(), ["line 1", "line 2"]);
    let kept = "line 1\nline 2\nthat is a secret\nreplaced the result";
    assert!(ran(&h).contains(&(HookEvent::PostToolUse, kept.into())));
}

#[tokio::test(start_paused = true)]
async fn a_blocked_stop_sends_the_model_back_eight_times() {
    let hooks = Arc::new(FakeHooks::new());
    for _ in 0..9 {
        hooks.block(HookEvent::Stop, "the tests fail");
    }
    let mut h = hooked(&hooks).start().await;
    for i in 1..=9 {
        h.p.push_text(&format!("answer {i}"));
    }
    let out = h.turn("go").await;
    assert_eq!((out.reason, out.model_calls), (TurnEnd::Completed, 9));
    assert_eq!(out.text, "answer 9");
    let active: Vec<Value> = hooks
        .calls_of(HookEvent::Stop)
        .iter()
        .map(|c| c.fields["stop_hook_active"].clone())
        .collect();
    assert_eq!(active[0], false);
    assert!(active.len() == 9 && active[1..].iter().all(|a| *a == true));
    let back = h.said();
    assert_eq!(back.len(), 9);
    assert!(back[1..].iter().all(|(_, origin, text)| {
        *origin == InputOrigin::Hook && text == "[keel] A hook wants more done: the tests fail"
    }));
    assert_eq!(h.warnings().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_subagent_meets_the_subagent_moments() {
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(HookEvent::SubagentStart, context("be brief"));
    hooks.block(HookEvent::SubagentStop, "say more");
    let mut s = hooked(&hooks);
    let mut meta = SessionMeta::new(s.dir.path(), "scripted/scripted-model");
    meta.parent = Some(SessionId::new());
    meta.agent = Some("explore".into());
    s.meta = Some(meta);
    let mut h = s.start().await;
    h.p.push_text("short");
    h.p.push_text("longer");
    let out = h.turn("look around").await;
    assert_eq!(out.text, "longer");
    let id = h.s.session_id().to_string();
    let agent = Some(HookAgent {
        id: id.clone(),
        kind: "explore".into(),
    });
    assert!(hooks.calls().iter().all(|c| c.agent == agent));
    let start = &hooks.calls_of(HookEvent::SubagentStart)[0];
    assert_eq!(start.subject.as_deref(), Some("explore"));
    assert_eq!(start.fields["agent_id"], id);
    let stops = hooks.calls_of(HookEvent::SubagentStop);
    assert_eq!(stops.len(), 2);
    assert_eq!(stops[0].fields["agent_type"], "explore");
    assert_eq!(stops[0].fields["last_assistant_message"], "short");
    assert_eq!(stops[1].fields["stop_hook_active"], true);
    assert!(h.said()[0].2.contains("be brief"));

    // What its parent's session is told is not told here.
    h.s.close().await.unwrap();
    let met = hooks.events();
    for event in [
        HookEvent::SessionStart,
        HookEvent::UserPromptSubmit,
        HookEvent::Stop,
        HookEvent::SessionEnd,
    ] {
        assert!(!met.contains(&event), "{event}");
    }
}

#[tokio::test(start_paused = true)]
async fn pre_compact_says_what_set_it_off_and_can_refuse() {
    let hooks = Arc::new(FakeHooks::new());
    let mut h = hooked(&hooks).start().await;
    h.p.push_text("hi");
    h.turn("hello").await;
    let event = HookEvent::PreCompact;
    let compact = async |h: &mut H, words: Option<&str>| {
        let words = words.map(str::to_string);
        h.s.compact(words, CancellationToken::new()).await.unwrap();
    };

    hooks.block(event, "not now");
    compact(&mut h, None).await;
    hooks.push(event, stop("never"));
    compact(&mut h, None).await;
    assert_eq!(h.s.messages().len(), 2);
    assert_eq!(h.p.requests().len(), 1);
    assert_eq!(
        h.warnings(),
        [
            "a hook refused to compact the conversation: not now",
            "a PreCompact hook ended the turn: never"
        ]
    );

    hooks.push(event, context("keep the paths"));
    h.p.push_text("S");
    compact(&mut h, Some("keep the names")).await;
    let summary = h.s.messages()[0].text();
    assert!(summary.ends_with("keep the names\nkeep the paths"));
    let calls = hooks.calls_of(event);
    assert_eq!(calls[0].subject.as_deref(), Some("manual"));
    assert_eq!(calls[0].fields["custom_instructions"], Value::Null);
    assert_eq!(calls[2].fields["trigger"], "manual");
    assert_eq!(calls[2].fields["custom_instructions"], "keep the names");
}

#[tokio::test(start_paused = true)]
async fn a_refused_compaction_in_a_turn() {
    let event = HookEvent::PreCompact;
    // Before the call, as the window fills: the call is made as it is.
    let hooks = Arc::new(FakeHooks::new());
    hooks.block(event, "not now");
    let mut s = hooked(&hooks);
    s.model.context_window = 200;
    let mut h = s.start().await;
    h.p.push_text("done");
    assert_eq!(h.turn(&"a".repeat(600)).await.reason, TurnEnd::Completed);
    assert_eq!(hooks.calls_of(event)[0].fields["trigger"], "auto");
    assert!(!h.kinds().contains(&"compacted"));

    // After the provider said the context is too long: the failure stands.
    let too_long = || ProviderError::ContextTooLong("prompt is too long".into());
    let hooks = Arc::new(FakeHooks::new());
    hooks.block(event, "not now");
    let mut h = hooked(&hooks).start().await;
    h.p.push_error(too_long());
    assert_eq!(h.turn("go").await.reason, TurnEnd::Error);
    assert!(h.kinds().contains(&"error"));

    // A stop ends the turn at either place.
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(event, stop("enough"));
    let mut h = hooked(&hooks).start().await;
    h.p.push_error(too_long());
    assert_eq!(h.turn("go").await.reason, TurnEnd::Stopped);
}

/// Hooks during which the user interrupts, at one moment.
struct Interrupts(HookEvent);

#[keel_core::async_trait]
impl HookRunner for Interrupts {
    fn wants(&self, event: HookEvent) -> bool {
        event == self.0
    }
    async fn run(&self, _: HookCall, cancel: &CancellationToken) -> HookOutcome {
        cancel.cancel();
        HookOutcome::default()
    }
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_hook_is_not_taken_for_a_yes() {
    let mut s = setup();
    s.hooks = Arc::new(Interrupts(HookEvent::UserPromptSubmit));
    let mut h = s.start().await;
    assert_eq!(h.turn("one").await.reason, TurnEnd::Interrupted);
    assert!(h.s.messages().is_empty(), "the prompt was not cleared");

    for event in [HookEvent::PreToolUse, HookEvent::PermissionRequest] {
        let mut s = setup().tool(EchoTool::new(AccessKind::Execute));
        s.hooks = Arc::new(Interrupts(event));
        let mut h = s.start().await;
        h.p.push_tool_use("t1", "echo", json!({"text": "x"}));
        assert_eq!(h.turn("go").await.reason, TurnEnd::Interrupted);
        let want = ("t1".into(), "interrupted by the user".into(), true);
        assert_eq!(h.last_results(), [want]);
        assert!(h.approver.asked().is_empty());
        assert!(!h.kinds().contains(&"tool_started"));
    }
}

/// Hooks for nothing, that fail the test when they are run all the same.
struct Unwanted;

#[keel_core::async_trait]
impl HookRunner for Unwanted {
    fn wants(&self, _: HookEvent) -> bool {
        false
    }
    async fn run(&self, call: HookCall, _: &CancellationToken) -> HookOutcome {
        panic!("{} was not wanted", call.event);
    }
}

#[tokio::test(start_paused = true)]
async fn hooks_nobody_wants_are_not_run() {
    let mut s = setup().tool(EchoTool::new(AccessKind::Execute));
    s.hooks = Arc::new(Unwanted);
    let mut h = s.start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "x"}));
    h.p.push_text("ok");
    assert_eq!(h.turn("go").await.reason, TurnEnd::Completed);
    h.s.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_log_keeps_a_hooks_verdict() {
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(
        HookEvent::PreToolUse,
        HookOutcome {
            verdict: Some(HookVerdict::Allow),
            ..HookOutcome::default()
        },
    );
    let mut h = hooked(&hooks).start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "x"}));
    h.p.push_text("ok");
    h.turn("go").await;
    assert!(h.events().iter().any(|e| matches!(
        &e.kind,
        EventKind::HookRan {
            event: HookEvent::PreToolUse,
            subject: Some(subject),
            verdict: Some(HookVerdict::Allow),
            ..
        } if subject == "echo"
    )));
}

/// A store that keeps each session in a file.
struct Filed(Arc<MemoryStore>);

#[keel_core::async_trait]
impl SessionStore for Filed {
    async fn create(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        self.0.create(meta).await
    }
    async fn append(&self, id: &SessionId, events: &[Event]) -> Result<(), StoreError> {
        self.0.append(id, events).await
    }
    async fn load(&self, id: &SessionId) -> Result<(SessionMeta, Vec<Event>), StoreError> {
        self.0.load(id).await
    }
    async fn list(&self) -> Result<Vec<SessionMeta>, StoreError> {
        self.0.list().await
    }
    fn transcript_path(&self, id: &SessionId) -> Option<PathBuf> {
        Some(PathBuf::from(format!("/home/alice/{id}.jsonl")))
    }
}

#[tokio::test(start_paused = true)]
async fn a_hook_is_told_where_the_log_is() {
    let hooks = Arc::new(FakeHooks::new());
    let mut h = hooked(&hooks).start().await;
    h.s.deps.store = Arc::new(Filed(h.store.clone()));
    h.p.push_text("ok");
    h.turn("go").await;
    let want = PathBuf::from(format!("/home/alice/{}.jsonl", h.s.session_id()));
    let calls = hooks.calls();
    assert_eq!(calls[0].transcript_path, None, "the store had no files yet");
    assert!(calls.len() == 3);
    assert!(
        calls[1..]
            .iter()
            .all(|c| c.transcript_path.as_ref() == Some(&want))
    );
}
