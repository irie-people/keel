//! What a caller that does not wait its turn, leaves early or asks too much
//! gets from `keel mcp`.
// Helpers outside a `#[test]` unwrap too.
#![allow(clippy::unwrap_used)]

mod server_support;

use async_trait::async_trait;
use keel_core::CancellationToken;
use keel_core::checkpoint::RewindReport;
use keel_core::config::KeelConfig;
use keel_core::event::{Event, EventKind, InputOrigin};
use keel_core::ext::CommandInfo;
use keel_core::host::{
    HostError, HostFactory, HostStatus, OpenRequest, SessionHost, TurnReport, UserInput,
};
use keel_core::ids::{Seq, SessionId};
use keel_core::money::Usd;
use keel_core::permission::PermissionMode;
use keel_core::store::SessionMeta;
use keel_core::testing::{HostStep, ScriptedHosts, ScriptedTurn};
use serde_json::{Value, json};
use server_support::{endless, initialized, over};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Barrier, Notify};

/// Folder trust is a prefix test, so only canonical folders below the server's
/// may be passed on.
#[tokio::test]
async fn a_cwd_outside_the_servers_folder_is_refused() {
    let caller = initialized().await;
    let project = caller.folder.project.clone();
    let beside = caller.folder.temp.path().join("download");
    std::fs::create_dir(&beside).unwrap();
    std::fs::write(project.join("file"), "").unwrap();
    std::os::unix::fs::symlink(&beside, project.join("link")).unwrap();
    let outside = beside.to_str().unwrap();
    for cwd in ["../download", "..", "/", "link", outside] {
        let said = caller
            .fails("launch", json!({"prompt": "go", "cwd": cwd}))
            .await;
        assert!(said.contains(project.to_str().unwrap()), "{cwd}: {said}");
    }
    for cwd in ["missing", "file"] {
        let said = caller
            .fails("launch", json!({"prompt": "go", "cwd": cwd}))
            .await;
        assert!(said.contains("not an existing folder"), "{cwd}: {said}");
    }
    assert!(caller.hosts.requests().is_empty());

    // What gets through carries no `..` for the trust test to be fooled by.
    caller.hosts.push_text("ok");
    caller
        .ok("launch", json!({"prompt": "go", "cwd": "../project"}))
        .await;
    let config = KeelConfig::parse("").unwrap();
    let cwd = caller.hosts.requests()[0].cwd.clone();
    assert_eq!(cwd, project);
    assert!(!config.trusts(&cwd));
    caller.hang_up().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wait_sent_after_a_send_reports_that_sends_turn() {
    let caller = initialized().await;
    caller.hosts.push_text("turn 0");
    let id = caller.launch("go").await;
    caller.ok("wait", json!({"session_id": id})).await;
    for n in 1..=500 {
        let answer = format!("turn {n}");
        caller.hosts.push_text(&answer);
        let (_, waited) = tokio::join!(
            caller.ok("send", json!({"session_id": id, "text": "next"})),
            caller.ok("wait", json!({"session_id": id})),
        );
        assert_eq!(waited["answer"], answer.as_str(), "the turn before");
    }
    caller.hang_up().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_sent_after_a_send_stops_that_sends_turn() {
    let caller = initialized().await;
    caller.hosts.push_text("turn 0");
    let id = caller.launch("go").await;
    caller.ok("wait", json!({"session_id": id})).await;
    for _ in 0..200 {
        caller.hosts.push_turn(endless());
        let (_, stopped) = tokio::join!(
            caller.ok("send", json!({"session_id": id, "text": "next"})),
            caller.ok("stop", json!({"session_id": id})),
        );
        assert_eq!(stopped["cancelled"], true);
    }
    caller.hang_up().await;
}

/// Sessions of `ScriptedHosts` with one of their moments held up.
#[derive(Default)]
struct Late {
    over: Notify,
    go: Notify,
    held: AtomicUsize,
    unread: Mutex<Vec<String>>,
}

struct Held {
    hosts: Arc<ScriptedHosts>,
    hold: Hold,
    opens: AtomicUsize,
    opening: Notify,
    go: Notify,
}

#[derive(Clone)]
enum Hold {
    /// The second `open` takes until it is let go.
    SecondOpen,
    /// The first `open` dies.
    FirstOpenPanics,
    /// No `close` ends until this many are under way.
    Close(Arc<Barrier>),
    /// The configured mode is this one.
    Configured(PermissionMode),
    /// The first turn, once over, does not return until it is let go: what is
    /// said meanwhile is too late for it to read.
    Late(Arc<Late>),
}

impl Held {
    fn new(hold: Hold) -> Arc<Self> {
        Arc::new(Self {
            hosts: Arc::new(ScriptedHosts::new()),
            hold,
            opens: AtomicUsize::new(0),
            opening: Notify::new(),
            go: Notify::new(),
        })
    }
}

#[async_trait]
impl HostFactory for Held {
    async fn open(&self, mut request: OpenRequest) -> Result<Arc<dyn SessionHost>, HostError> {
        let nth = self.opens.fetch_add(1, Ordering::SeqCst);
        match self.hold {
            Hold::SecondOpen if nth == 1 => {
                self.opening.notify_one();
                self.go.notified().await;
            }
            Hold::FirstOpenPanics if nth == 0 => panic!("a factory that dies"),
            Hold::Configured(mode) => {
                request.mode.get_or_insert(mode);
            }
            _ => {}
        }
        let inner = self.hosts.open(request).await?;
        Ok(Arc::new(HeldHost {
            inner,
            hold: self.hold.clone(),
        }))
    }
    async fn list(&self, cwd: Option<&Path>) -> Result<Vec<SessionMeta>, HostError> {
        self.hosts.list(cwd).await
    }
}

struct HeldHost {
    inner: Arc<dyn SessionHost>,
    hold: Hold,
}

#[async_trait]
impl SessionHost for HeldHost {
    fn id(&self) -> SessionId {
        self.inner.id()
    }
    fn status(&self) -> HostStatus {
        self.inner.status()
    }
    fn commands(&self) -> Vec<CommandInfo> {
        self.inner.commands()
    }
    async fn prompt(
        &self,
        input: UserInput,
        cancel: CancellationToken,
    ) -> Result<TurnReport, HostError> {
        let report = self.inner.prompt(input, cancel).await;
        if let Hold::Late(late) = &self.hold
            && late.held.fetch_add(1, Ordering::SeqCst) == 0
        {
            late.over.notify_one();
            late.go.notified().await;
        }
        report
    }
    fn steer(&self, text: String) {
        if let Hold::Late(late) = &self.hold {
            late.unread.lock().unwrap().push(text.clone());
        }
        self.inner.steer(text);
    }
    fn take_steers(&self) -> Vec<String> {
        match &self.hold {
            Hold::Late(late) => std::mem::take(&mut late.unread.lock().unwrap()),
            _ => Vec::new(),
        }
    }
    async fn set_mode(&self, mode: PermissionMode) -> Result<(), HostError> {
        self.inner.set_mode(mode).await
    }
    async fn compact(
        &self,
        instructions: Option<String>,
        cancel: CancellationToken,
    ) -> Result<(), HostError> {
        self.inner.compact(instructions, cancel).await
    }
    async fn rewind(&self, to: Seq, files: bool) -> Result<RewindReport, HostError> {
        self.inner.rewind(to, files).await
    }
    async fn history(&self) -> Result<Vec<Event>, HostError> {
        self.inner.history().await
    }
    async fn close(&self) {
        if let Hold::Close(together) = &self.hold {
            together.wait().await;
        }
        self.inner.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn input_that_ends_during_an_open_stops_the_turns_and_closes_both() {
    let held = Held::new(Hold::SecondOpen);
    held.hosts.push_turn(endless());
    held.hosts.push_turn(endless());
    let caller = over(held.clone(), held.hosts.clone());
    caller.initialize().await;
    caller.launch("one").await;
    let peer = caller.peer.clone();
    let second = json!({"name": "launch", "arguments": {"prompt": "two"}});
    let second = tokio::spawn(async move { peer.request("tools/call", second).await });
    held.opening.notified().await;
    // The second launch is inside `open` as the input ends.
    let ended = tokio::spawn(caller.hang_up());
    // Paused time: this returns once everything else is idle.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let first = held.hosts.host(0).unwrap();
    assert!(!first.status().busy, "the first turn ran on");
    held.go.notify_one();
    let hosts = ended.await.unwrap();
    let _ = second.await.unwrap();
    for index in [0, 1] {
        let host = hosts.host(index).unwrap();
        assert!(host.is_closed() && !host.status().busy, "session {index}");
    }
}

#[tokio::test(start_paused = true)]
async fn sessions_close_side_by_side() {
    let held = Held::new(Hold::Close(Arc::new(Barrier::new(2))));
    held.hosts.push_text("one");
    held.hosts.push_text("two");
    let caller = over(held.clone(), held.hosts.clone());
    caller.initialize().await;
    caller.launch("one").await;
    caller.launch("two").await;
    let hosts = tokio::time::timeout(Duration::from_secs(60), caller.hang_up())
        .await
        .expect("one close waited for the other");
    assert!(hosts.host(0).unwrap().is_closed() && hosts.host(1).unwrap().is_closed());
}

#[tokio::test]
async fn a_call_that_panics_is_still_answered() {
    let held = Held::new(Hold::FirstOpenPanics);
    let caller = over(held.clone(), held.hosts.clone());
    caller.initialize().await;
    let call = json!({"name": "launch", "arguments": {"prompt": "go"}});
    let error = caller.request("tools/call", call).await.unwrap_err();
    assert_eq!(error.message, "the call failed");
    caller.request("ping", Value::Null).await.unwrap();
    caller.hang_up().await;
}

#[tokio::test]
async fn open_sessions_are_capped() {
    let caller = initialized().await;
    let mut ids = Vec::new();
    for _ in 0..8 {
        caller.hosts.push_text("ok");
        ids.push(caller.launch("go").await);
    }
    let said = caller.fails("launch", json!({"prompt": "go"})).await;
    assert!(said.starts_with("8 sessions are open"), "{said}");
    assert_eq!(caller.hosts.requests().len(), 8);
    caller
        .ok("stop", json!({"session_id": ids[0], "close": true}))
        .await;
    caller.hosts.push_text("ok");
    caller.launch("go").await;
    caller.hang_up().await;
}

#[tokio::test]
async fn a_read_gives_at_least_one_event_and_at_most_500() {
    let caller = initialized().await;
    let steps = (0..600)
        .map(|_| HostStep::Emit(EventKind::SystemNote { text: "n".into() }))
        .collect();
    caller.hosts.push_turn(ScriptedTurn::steps(steps, "done"));
    let id = caller.launch("go").await;
    caller.ok("wait", json!({"session_id": id})).await;
    for (limit, count) in [(0, 1), (500, 500), (u64::MAX, 500)] {
        let page = caller
            .ok("read", json!({"session_id": id, "limit": limit}))
            .await;
        assert_eq!(page["events"].as_array().unwrap().len(), count, "{limit}");
        assert_eq!(page["last_seq"], count);
        assert_eq!(page["more"], true);
    }
    caller.hang_up().await;
}

#[tokio::test]
async fn an_empty_message_is_not_sent() {
    let caller = initialized().await;
    caller.hosts.push_turn(endless());
    let id = caller.launch("go").await;
    let said = caller
        .fails("send", json!({"session_id": id, "text": " \n"}))
        .await;
    assert!(said.contains("text is empty"), "{said}");
    assert!(caller.hosts.host(0).unwrap().steers().is_empty());
    caller.hang_up().await;
}

/// A turn that ends as `ScriptedTurn::text` does, having used this much.
fn costing(text: &str, tokens: u64, cents: i64) -> ScriptedTurn {
    let mut turn = ScriptedTurn::text(text);
    turn.report.usage.output_tokens = tokens;
    turn.report.cost = Some(Usd::from_cents(cents));
    turn
}

#[tokio::test]
async fn what_is_sent_too_late_for_a_turn_starts_another() {
    let late = Arc::new(Late::default());
    let held = Held::new(Hold::Late(late.clone()));
    held.hosts.push_turn(costing("one", 3, 10));
    held.hosts.push_turn(costing("two", 4, 20));
    let caller = over(held.clone(), held.hosts.clone());
    caller.initialize().await;
    let id = caller.launch("go").await;
    late.over.notified().await;
    for text in ["more", "and this"] {
        let sent = caller
            .ok("send", json!({"session_id": id, "text": text}))
            .await;
        assert_eq!(sent["did"], "steered");
    }
    late.go.notify_one();
    let waited = caller.ok("wait", json!({"session_id": id})).await;
    assert_eq!(waited["answer"], "two");
    assert_eq!(waited["usage"]["output_tokens"], 7);
    assert_eq!(waited["cost"], "$0.3000");
    assert_eq!(waited["model_calls"], 2);
    let prompts = held.hosts.host(0).unwrap().prompts();
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[1].text, "more\n\nand this");
    assert_eq!(prompts[1].origin, InputOrigin::Host);
    caller.hang_up().await;
}

#[tokio::test]
async fn a_stopped_turn_starts_no_other() {
    let late = Arc::new(Late::default());
    let held = Held::new(Hold::Late(late.clone()));
    held.hosts.push_text("one");
    let caller = over(held.clone(), held.hosts.clone());
    caller.initialize().await;
    let id = caller.launch("go").await;
    late.over.notified().await;
    caller
        .ok("send", json!({"session_id": id, "text": "more"}))
        .await;
    let peer = caller.peer.clone();
    let stop = json!({"name": "stop", "arguments": {"session_id": id}});
    let stopped = tokio::spawn(async move { peer.request("tools/call", stop).await });
    // Let it send first; the ping's answer then shows the server has read it.
    tokio::task::yield_now().await;
    caller.request("ping", Value::Null).await.unwrap();
    late.go.notify_one();
    stopped.await.unwrap().unwrap();
    assert_eq!(held.hosts.host(0).unwrap().prompts().len(), 1);
    caller.hang_up().await;
}

#[tokio::test]
async fn a_configured_bypass_mode_is_not_handed_to_a_caller() {
    let held = Held::new(Hold::Configured(PermissionMode::BypassPermissions));
    held.hosts.push_text("ok");
    held.hosts.push_text("ok");
    let caller = over(held.clone(), held.hosts.clone());
    caller.initialize().await;
    caller.launch("go").await;
    caller
        .ok("launch", json!({"prompt": "go", "mode": "auto"}))
        .await;
    for index in [0, 1] {
        let host = held.hosts.host(index).unwrap();
        assert_eq!(host.status().mode, PermissionMode::Auto);
    }
    caller.hang_up().await;
}

#[tokio::test]
async fn a_mode_above_the_configured_one_is_refused() {
    let held = Held::new(Hold::Configured(PermissionMode::Default));
    held.hosts.push_text("ok");
    let caller = over(held.clone(), held.hosts.clone());
    caller.initialize().await;
    for mode in ["acceptEdits", "auto"] {
        let said = caller
            .fails("launch", json!({"prompt": "go", "mode": mode}))
            .await;
        assert!(said.contains("above default"), "{said}");
    }
    // What was opened to learn the ceiling is closed, and ran nothing.
    for host in held.hosts.hosts() {
        assert!(host.is_closed() && host.prompts().is_empty());
    }
    caller
        .ok("launch", json!({"prompt": "go", "mode": "plan"}))
        .await;
    assert_eq!(
        held.hosts.host(2).unwrap().status().mode,
        PermissionMode::Plan
    );
    caller.hang_up().await;
}
