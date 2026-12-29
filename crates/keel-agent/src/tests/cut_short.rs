//! What an interrupt, a dropped turn, a refused reply or a store that fails
//! leaves behind.

use super::*;
use keel_core::InboxItem;
use keel_core::checkpoint::{CheckpointError, RewindReport};
use keel_core::hooks::{HookCall, HookEvent, HookOutcome};
use keel_core::ids::{CheckpointId, SessionId};
use keel_core::store::StoreError;
use std::sync::atomic::{AtomicBool, Ordering};

/// A write that says it started and, on `ctx.cancel`, needs a moment to stop
/// what it began, as a shell does to end its process group. With `never` it
/// does not come back at all.
struct SlowToStop {
    started: Arc<Notify>,
    clean: Arc<AtomicBool>,
    never: bool,
}

#[keel_core::async_trait]
impl Tool for SlowToStop {
    fn name(&self) -> &str {
        "slow"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("slow", "Slow.", json!({"type": "object"}))
    }
    fn access(&self, _: &Value) -> AccessKind {
        AccessKind::Write
    }
    async fn call(&self, _: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        self.started.notify_one();
        if self.never {
            return std::future::pending().await;
        }
        ctx.cancel.cancelled().await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        self.clean.store(true, Ordering::SeqCst);
        Err(ToolError::Cancelled)
    }
}

/// `slow`, `echo` and `write`, and nothing asks.
fn slow(never: bool) -> (Setup, Arc<Notify>, Arc<AtomicBool>) {
    let (started, clean): (Arc<Notify>, Arc<AtomicBool>) = Default::default();
    let mut s = setup()
        .tool(SlowToStop {
            started: started.clone(),
            clean: clean.clone(),
            never,
        })
        .tool(EchoTool::new(AccessKind::Write));
    s.mode = PermissionMode::BypassPermissions;
    (s, started, clean)
}

fn prompt(text: &str) -> (String, InputOrigin) {
    (text.to_string(), InputOrigin::Terminal)
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_tool_has_five_seconds_to_stop_what_it_started() {
    for never in [false, true] {
        let (s, started, clean) = slow(never);
        let mut h = s.start().await;
        h.p.push_tool_use("t1", "slow", json!({}));
        let cancel = CancellationToken::new();
        let (text, origin) = prompt("go");
        let (out, asked) = tokio::join!(h.s.run_turn(text, origin, cancel.clone()), async {
            started.notified().await;
            cancel.cancel();
            tokio::time::Instant::now()
        });
        assert_eq!(out.unwrap().reason, TurnEnd::Interrupted);
        let took = asked.elapsed().as_secs();
        assert_eq!(
            (took, clean.load(Ordering::SeqCst)),
            if never { (5, false) } else { (4, true) }
        );
        let want = ("t1".into(), "interrupted by the user".into(), true);
        assert_eq!(h.last_results(), [want]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_dropped_turn_says_of_each_call_how_far_it_came() {
    let (s, started, _) = slow(true);
    let mut h = s.start().await;
    let calls = vec![
        tool_use("a", "echo", json!({"text": "pushed"})),
        tool_use("b", "echo", json!({"fail": "no"})),
        tool_use("c", "slow", json!({})),
        tool_use("d", "echo", json!({"text": "later"})),
    ];
    let r = reply(&h.p, calls, StopReason::ToolUse);
    h.p.push(r);
    let (text, origin) = prompt("go");
    tokio::select! {
        _ = h.s.run_turn(text, origin, CancellationToken::new()) => panic!("it should wait"),
        () = started.notified() => {}
    }
    // The next session on this log and the next turn of this one say the same.
    let resumed = h.resume_with(setup()).await;
    let after_a_crash = resumed.last_results();
    let said: Vec<&str> = after_a_crash.iter().map(|r| r.1.as_str()).collect();
    assert!(said[0].starts_with("this call ran to its end"), "{said:?}");
    assert!(said[1].starts_with("this call ran and failed"), "{said:?}");
    assert!(said[2].starts_with("this call was cut off while it ran"));
    assert_eq!(said[3], "this call was interrupted before it ran");
    assert!(after_a_crash.iter().all(|r| r.2));
}

#[tokio::test(start_paused = true)]
async fn the_turn_after_a_dropped_one_answers_its_calls() {
    let (s, started, _) = slow(true);
    let mut h = s.start().await;
    let calls = vec![
        tool_use("a", "echo", json!({"text": "pushed"})),
        tool_use("b", "slow", json!({})),
    ];
    let r = reply(&h.p, calls, StopReason::ToolUse);
    h.p.push(r);
    let (text, origin) = prompt("go");
    tokio::select! {
        _ = h.s.run_turn(text, origin, CancellationToken::new()) => panic!("it should wait"),
        () = started.notified() => {}
    }
    h.p.push_text("ok");
    h.turn("and now?").await;
    let results = h.last_results();
    assert!(results[0].1.starts_with("this call ran to its end"));
    assert!(results[1].1.starts_with("this call was cut off"));
}

/// A checkpointer whose copy takes for ever.
struct Endless(Arc<Notify>);

#[keel_core::async_trait]
impl Checkpointer for Endless {
    async fn take(&self, _: &str) -> Result<Option<CheckpointId>, CheckpointError> {
        self.0.notify_one();
        std::future::pending().await
    }
    async fn restore(&self, id: &CheckpointId) -> Result<RewindReport, CheckpointError> {
        Err(CheckpointError::NotFound(id.to_string()))
    }
    async fn diff(
        &self,
        id: &CheckpointId,
        _: Option<&CheckpointId>,
    ) -> Result<String, CheckpointError> {
        Err(CheckpointError::NotFound(id.to_string()))
    }
}

#[tokio::test(start_paused = true)]
async fn an_interrupt_does_not_wait_for_a_checkpoint() {
    let copying = Arc::new(Notify::new());
    let (mut s, ..) = slow(true);
    s.checkpoints = Arc::new(Endless(copying.clone()));
    let mut h = s.start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "x"}));
    let cancel = CancellationToken::new();
    let (text, origin) = prompt("go");
    let both = async {
        tokio::join!(h.s.run_turn(text, origin, cancel.clone()), async {
            copying.notified().await;
            cancel.cancel();
        })
    };
    let ended = tokio::time::timeout(Duration::from_secs(3600), both).await;
    let (out, ()) = ended.expect("an hour later the turn still runs");
    assert_eq!(out.unwrap().reason, TurnEnd::Interrupted);
    assert!(!h.kinds().contains(&"tool_started"));
}

#[tokio::test(start_paused = true)]
async fn the_calls_of_a_reply_that_did_not_end_well_do_not_run() {
    let refusal = StopReason::Refusal {
        category: None,
        explanation: None,
    };
    let other = StopReason::Other {
        reason: "odd".into(),
    };
    for (stop, end) in [(refusal, TurnEnd::Refusal), (other, TurnEnd::Error)] {
        let mut h = setup().tool(EchoTool::new(AccessKind::Read)).start().await;
        let calls = vec![tool_use("t1", "echo", json!({"text": "x"}))];
        let r = reply(&h.p, calls, stop);
        h.p.push(r);
        assert_eq!(h.turn("go").await.reason, end);
        assert!(!h.kinds().contains(&"tool_started"));
        assert!(h.last_results()[0].2);
        // And the conversation can go on.
        h.p.push_text("ok");
        assert_eq!(h.turn("again").await.reason, TurnEnd::Completed);
    }
}

/// Interrupts the turn while the hooks of one moment run, so that they never
/// say their no.
struct Interrupts(HookEvent, CancellationToken);

#[keel_core::async_trait]
impl HookRunner for Interrupts {
    fn wants(&self, event: HookEvent) -> bool {
        event == self.0
    }
    async fn run(&self, call: HookCall, _: &CancellationToken) -> HookOutcome {
        if call.fields.get("prompt") != Some(&json!("go")) {
            self.1.cancel();
        }
        HookOutcome::default()
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_hook_cut_short_is_not_a_completed_turn() {
    let cancel = CancellationToken::new();
    let mut s = setup();
    s.hooks = Arc::new(Interrupts(HookEvent::Stop, cancel.clone()));
    let mut h = s.start().await;
    h.p.push_text("done");
    let (text, origin) = prompt("go");
    let out = h.s.run_turn(text, origin, cancel).await.unwrap();
    assert_eq!(out.reason, TurnEnd::Interrupted);
}

#[tokio::test(start_paused = true)]
async fn a_steer_whose_hooks_are_cut_short_waits_for_the_next_turn() {
    let cancel = CancellationToken::new();
    let mut s = setup().tool(EchoTool::new(AccessKind::Read));
    s.hooks = Arc::new(Interrupts(HookEvent::UserPromptSubmit, cancel.clone()));
    let mut h = s.start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "x"}));
    let inbox = h.s.inbox();
    *h.on_event.lock().unwrap() = Some(Box::new(move |e| {
        if matches!(e.kind, EventKind::ToolStarted { .. }) {
            inbox.post(InboxItem::User("wait".into()));
            inbox.post(InboxItem::Note("news".into()));
        }
    }));
    let (text, origin) = prompt("go");
    let out = h.s.run_turn(text, origin, cancel).await.unwrap();
    assert_eq!((out.reason, out.model_calls), (TurnEnd::Interrupted, 1));
    let kept = [
        InboxItem::User("wait".into()),
        InboxItem::Note("news".into()),
    ];
    assert_eq!(h.s.inbox().drain(), kept);
}

/// A store that is lost right after it kept a write that ends with a
/// `Compacted`, or when a test says so.
#[derive(Default)]
struct Dies {
    inner: Arc<MemoryStore>,
    dead: AtomicBool,
}

#[keel_core::async_trait]
impl SessionStore for Dies {
    async fn create(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        self.inner.create(meta).await
    }
    async fn append(&self, id: &SessionId, events: &[Event]) -> Result<(), StoreError> {
        if self.dead.load(Ordering::SeqCst) {
            return Err(StoreError::Io("gone".into()));
        }
        if matches!(events.last().unwrap().kind, EventKind::Compacted { .. }) {
            self.dead.store(true, Ordering::SeqCst);
        }
        self.inner.append(id, events).await
    }
    async fn load(&self, id: &SessionId) -> Result<(SessionMeta, Vec<Event>), StoreError> {
        self.inner.load(id).await
    }
    async fn list(&self) -> Result<Vec<SessionMeta>, StoreError> {
        self.inner.list().await
    }
}

fn dying() -> (Setup, Arc<Dies>) {
    let mut s = setup();
    let store = Arc::new(Dies {
        inner: s.store.clone(),
        ..Dies::default()
    });
    s.around = Some(store.clone());
    (s, store)
}

#[tokio::test(start_paused = true)]
async fn a_compaction_cut_short_does_not_lose_the_conversation() {
    let (s, _) = dying();
    let mut h = s.start().await;
    h.p.push_text("remembered");
    h.turn("remember this").await;
    h.p.push_text("a summary");
    h.s.compact(None, CancellationToken::new()).await.unwrap();
    let resumed = h.resume_with(setup()).await;
    assert_eq!(resumed.s.messages(), h.s.messages());
    assert!(!resumed.s.messages().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_store_that_fails_loses_neither_steers_nor_mode_changes() {
    let (s, store) = dying();
    let mut h = s.start().await;
    let waiting = [InboxItem::User("one".into()), InboxItem::Note("two".into())];
    for item in waiting.clone() {
        h.s.inbox().post(item);
    }
    store.dead.store(true, Ordering::SeqCst);
    let (text, origin) = prompt("go");
    let failed = h.s.run_turn(text, origin, CancellationToken::new()).await;
    assert!(matches!(failed, Err(AgentError::Store(_))));
    h.s.set_mode(PermissionMode::Plan);
    h.s.set_mode(PermissionMode::Default);
    let (text, origin) = prompt("go");
    let failed = h.s.run_turn(text, origin, CancellationToken::new()).await;
    assert!(matches!(failed, Err(AgentError::Store(_))));

    store.dead.store(false, Ordering::SeqCst);
    h.p.push_text("ok");
    h.turn("go").await;
    let said: Vec<String> = h.said().into_iter().map(|s| s.2).collect();
    assert_eq!(said, ["one", "[keel] two", "go"]);
    let kinds = h.kinds();
    assert_eq!(kinds.iter().filter(|k| **k == "mode_changed").count(), 2);
}
