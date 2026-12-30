//! Checkpoints, going back, and sessions opened again.

use super::*;
use keel_core::checkpoint::{CheckpointError, RewindReport};
use keel_core::event::transcript;
use keel_core::ids::CheckpointId;
use keel_core::testing::FakeCheckpoints;

/// A checkpointer that always fails.
struct Broken;

#[keel_core::async_trait]
impl Checkpointer for Broken {
    async fn take(&self, _: &str) -> Result<Option<CheckpointId>, CheckpointError> {
        Err(CheckpointError::Io("the disk is full".into()))
    }
    async fn restore(&self, _: &CheckpointId) -> Result<RewindReport, CheckpointError> {
        Err(CheckpointError::Io("the disk is full".into()))
    }
    async fn diff(
        &self,
        _: &CheckpointId,
        _: Option<&CheckpointId>,
    ) -> Result<String, CheckpointError> {
        Err(CheckpointError::Io("the disk is full".into()))
    }
}

/// `echo` reads, `write` writes, nothing asks.
fn writing(checkpoints: Arc<dyn Checkpointer>) -> Setup {
    let mut s = setup()
        .tool(EchoTool::new(AccessKind::Read))
        .tool(OrderTool {
            ran: Arc::default(),
        });
    s.mode = PermissionMode::BypassPermissions;
    s.checkpoints = checkpoints;
    s
}

impl H {
    /// A turn that writes once and answers `done`.
    async fn write_turn(&mut self, text: &str) {
        self.p.push_tool_use("w", "write", json!({"text": text}));
        self.p.push_text(&format!("done with {text}"));
        assert_eq!(self.turn(text).await.reason, TurnEnd::Completed);
    }

    fn texts(&self) -> Vec<String> {
        let messages = self.s.messages().iter();
        messages
            .filter(|m| m.tool_results().next().is_none() && !m.has_tool_use())
            .map(Message::text)
            .collect()
    }

    fn seq_of(&self, text: &str) -> u64 {
        let said = self.said();
        said.iter().find(|(_, _, t)| t == text).unwrap().0
    }
}

#[tokio::test(start_paused = true)]
async fn a_checkpoint_is_taken_once_before_a_turns_first_write() {
    let cps = Arc::new(FakeCheckpoints::new());
    let mut h = writing(cps.clone()).start().await;
    h.p.push_tool_use("r", "echo", json!({"text": "look"}));
    h.p.push_text("read it");
    h.turn("read").await;
    assert!(cps.taken().is_empty(), "a turn that only reads takes none");

    let r = reply(
        &h.p,
        vec![
            tool_use("a", "echo", json!({"text": "look"})),
            tool_use("b", "write", json!({"text": "1"})),
            tool_use("c", "write", json!({"text": "2"})),
        ],
        StopReason::ToolUse,
    );
    h.p.push(r);
    h.write_turn("3").await;
    assert_eq!(cps.taken(), ["turn 2"]);
    let events = h.events();
    let at = |want: &dyn Fn(&EventKind) -> bool| events.iter().position(|e| want(&e.kind)).unwrap();
    let taken = at(&|k| matches!(k, EventKind::CheckpointTaken { .. }));
    let wrote = at(&|k| matches!(k, EventKind::ToolStarted { name, .. } if name == "write"));
    assert_eq!(taken + 1, wrote);
    assert_eq!(
        events[taken].kind,
        EventKind::CheckpointTaken {
            id: CheckpointId("cp-1".into()),
            before: h.seq_of("3"),
        }
    );
    h.write_turn("4").await;
    assert_eq!(cps.taken().len(), 2, "each turn that writes takes its own");
}

/// A read by its access whose child may edit files, as `Task` is.
struct ChildTool {
    checkpoints: Arc<FakeCheckpoints>,
    /// How many checkpoints there were when each call ran.
    before: Arc<Mutex<Vec<usize>>>,
}

#[keel_core::async_trait]
impl Tool for ChildTool {
    fn name(&self) -> &str {
        "child"
    }
    fn spec(&self) -> ToolSpec {
        let schema = json!({"type": "object", "properties": {"edits": {"type": "boolean"}}});
        ToolSpec::new("child", "Runs a child.", schema)
    }
    fn access(&self, _: &Value) -> AccessKind {
        AccessKind::Read
    }
    fn changes_files(&self, input: &Value) -> bool {
        input["edits"] == true
    }
    async fn call(&self, _: Value, _: &ToolContext) -> Result<ToolOutput, ToolError> {
        let taken = self.checkpoints.taken().len();
        self.before.lock().unwrap().push(taken);
        Ok(ToolOutput::text("done"))
    }
}

#[tokio::test(start_paused = true)]
async fn a_checkpoint_is_taken_before_a_child_that_edits() {
    let cps = Arc::new(FakeCheckpoints::new());
    let before: Arc<Mutex<Vec<usize>>> = Arc::default();
    let s = writing(cps.clone()).tool(ChildTool {
        checkpoints: cps.clone(),
        before: before.clone(),
    });
    let mut h = s.start().await;
    h.p.push_tool_use("a", "child", json!({"edits": false}));
    h.p.push_text("looked");
    h.turn("look").await;
    assert!(cps.taken().is_empty());

    // The child's edits come before the session's own, and one copy, made
    // before both, covers them.
    h.p.push_tool_use("b", "child", json!({"edits": true}));
    h.write_turn("edit").await;
    assert_eq!(*before.lock().unwrap(), [0, 1]);
    assert_eq!(cps.taken(), ["turn 2"]);
    h.s.rewind(h.seq_of("edit"), true).await.unwrap();
    assert_eq!(cps.restored(), [CheckpointId("cp-1".into())]);
}

/// Checkpoints switched off, or a restore that leaves something behind.
struct Partly {
    enabled: bool,
    skipped: &'static [&'static str],
}

impl Partly {
    fn leaving(skipped: &'static [&'static str]) -> Arc<Self> {
        Arc::new(Self {
            enabled: true,
            skipped,
        })
    }
}

#[keel_core::async_trait]
impl Checkpointer for Partly {
    fn enabled(&self) -> bool {
        self.enabled
    }
    async fn take(&self, _: &str) -> Result<Option<CheckpointId>, CheckpointError> {
        assert!(self.enabled, "asked for a copy while switched off");
        Ok(Some(CheckpointId("cp".into())))
    }
    async fn restore(&self, _: &CheckpointId) -> Result<RewindReport, CheckpointError> {
        Ok(RewindReport {
            skipped: self.skipped.iter().map(PathBuf::from).collect(),
            ..RewindReport::default()
        })
    }
    async fn diff(
        &self,
        _: &CheckpointId,
        _: Option<&CheckpointId>,
    ) -> Result<String, CheckpointError> {
        Ok(String::new())
    }
}

#[tokio::test(start_paused = true)]
async fn checkpoints_that_are_off_are_neither_taken_nor_missed() {
    let off = Partly {
        enabled: false,
        skipped: &[],
    };
    let mut h = writing(Arc::new(off)).start().await;
    h.write_turn("one").await;
    assert!(h.warnings().is_empty());
    assert!(!h.kinds().contains(&"checkpoint_taken"));
}

#[tokio::test(start_paused = true)]
async fn a_file_that_could_not_be_put_back_is_told() {
    let mut h = writing(Partly::leaving(&["locked.txt"])).start().await;
    h.write_turn("one").await;
    let report = h.s.rewind(h.seq_of("one"), true).await.unwrap();
    assert_eq!(report.skipped, [PathBuf::from("locked.txt")]);
    assert_eq!(h.warnings(), ["left as it is: locked.txt"]);
}

/// A folder the checkpoint never held is not a file that failed: it is said
/// in a line of its own, and many are one line, not one each.
#[tokio::test(start_paused = true)]
async fn folders_without_a_copy_are_told_in_one_line() {
    let left = &["inner/", "locked.txt", "vendor/lib/"];
    let mut h = writing(Partly::leaving(left)).start().await;
    h.write_turn("one").await;
    h.s.rewind(h.seq_of("one"), true).await.unwrap();
    assert_eq!(
        h.warnings(),
        [
            "left as it is: locked.txt",
            "left as they are, the checkpoint has no copy of them: inner/, vendor/lib/",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_checkpoint_that_fails_is_said_once_and_stops_nothing() {
    let unavailable = Arc::new(FakeCheckpoints::unavailable());
    let broken: Arc<dyn Checkpointer> = Arc::new(Broken);
    for (cps, why) in [
        (broken, "the disk is full"),
        (unavailable, "no checkpoint can be taken"),
    ] {
        let mut h = writing(cps).start().await;
        h.write_turn("1").await;
        assert_eq!(h.last_results(), [("w".into(), "1".into(), false)]);
        h.write_turn("2").await;
        assert_eq!(h.last_results(), [("w".into(), "2".into(), false)]);
        let warnings = h.warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains(why), "{warnings:?}");
        assert!(!h.kinds().contains(&"checkpoint_taken"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_rewind_takes_back_the_conversation_and_the_files() {
    let cps = Arc::new(FakeCheckpoints::new());
    let mut h = writing(cps.clone()).start().await;
    h.write_turn("one").await;
    h.p.push_text("just talk");
    h.turn("two").await;
    h.write_turn("three").await;
    h.write_turn("four").await;

    // "two" changed nothing: the first change after it is that of "three".
    let to = h.seq_of("two");
    let report = h.s.rewind(to, true).await.unwrap();
    assert_eq!(cps.restored(), [CheckpointId("cp-2".into())]);
    assert_eq!(report.restored, [PathBuf::from("restored.txt")]);
    assert!(report.undo.is_some());
    assert_eq!(h.texts(), ["one", "done with one"]);
    let last = h.events().pop().unwrap();
    let rewound = EventKind::Rewound {
        to_seq: to,
        files: true,
    };
    assert_eq!(last.kind, rewound);
    assert_eq!(h.s.messages(), transcript(&h.events()));

    // The next turn goes on from there, and so does a resumed session.
    h.p.push_text("fresh");
    h.turn("two again").await;
    let sent = h.p.requests().pop().unwrap().messages;
    assert_eq!(sent.len(), 5);
    assert_eq!(sent[4].text(), "two again");
    let mut resumed = h.resume_with(writing(cps)).await;
    assert_eq!(resumed.s.messages(), h.s.messages());
    resumed.p.push_text("still here");
    let out = resumed.turn("go on").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    assert_eq!(resumed.s.status().turns, 6, "what was spent still counts");
}

#[tokio::test(start_paused = true)]
async fn a_rewind_can_leave_the_files_and_a_later_one_still_finds_them() {
    let cps = Arc::new(FakeCheckpoints::new());
    let mut h = writing(cps.clone()).start().await;
    h.p.push_text("hello");
    h.turn("talk").await;
    h.write_turn("first try").await;
    let to = h.seq_of("first try");
    let report = h.s.rewind(to, false).await.unwrap();
    assert_eq!(report, RewindReport::default());
    assert!(cps.restored().is_empty());

    // The first try's change is still on disk, so its checkpoint, though out
    // of force, is the one from before the first change.
    h.write_turn("second try").await;
    h.s.rewind(h.seq_of("talk"), true).await.unwrap();
    assert_eq!(cps.restored(), [CheckpointId("cp-1".into())]);
    assert!(h.s.messages().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_rewind_with_no_checkpoint_says_the_files_stay() {
    let mut h = writing(Arc::new(FakeCheckpoints::new())).start().await;
    h.p.push_text("hello");
    h.turn("talk").await;
    let report = h.s.rewind(h.seq_of("talk"), true).await.unwrap();
    assert_eq!(report, RewindReport::default());
    assert!(h.warnings()[0].contains("the files stay as they are"));
    let last = h.events().pop().unwrap().kind;
    assert!(matches!(last, EventKind::Rewound { files: false, .. }));
}

#[tokio::test(start_paused = true)]
async fn only_a_prompt_in_force_can_be_gone_back_to() {
    let mut h = writing(Arc::new(FakeCheckpoints::new())).start().await;
    h.p.push_text("hello");
    h.turn("one").await;
    h.p.push_text("hello");
    h.turn("two").await;
    let two = h.seq_of("two");
    h.s.inbox().post(keel_core::InboxItem::User("and".into()));
    h.p.push_text("hello");
    h.turn("three").await;
    h.s.rewind(two, false).await.unwrap();
    h.s.inbox().post(keel_core::InboxItem::User("steer".into()));
    h.s.inbox().post(keel_core::InboxItem::Note("news".into()));
    h.p.push_text("hello");
    h.turn("four").await;
    h.s.inbox().post(keel_core::InboxItem::User("late".into()));
    let before = h.events().len();
    let (steer, news) = (h.seq_of("steer"), h.seq_of("[keel] news"));
    // Nothing there, not a message, a reply, rewound, a steer, keel's own.
    for to in [0, 999, 1, 4, two, steer, news] {
        let err = h.s.rewind(to, true).await.unwrap_err();
        assert!(matches!(err, AgentError::Rewind(_)), "{to}: {err}");
    }
    assert_eq!(h.events().len(), before, "a refused rewind leaves no trace");
    assert!(!h.s.inbox().is_empty());

    // One that is done forgets what the user said since, not keel's news.
    let news = keel_core::InboxItem::Note("command 2 ended".into());
    h.s.inbox().post(news.clone());
    h.s.rewind(h.seq_of("four"), false).await.unwrap();
    assert_eq!(h.s.inbox().drain(), [news]);
}

#[tokio::test(start_paused = true)]
async fn files_that_cannot_be_put_back_leave_the_conversation_alone() {
    let mut h = writing(Arc::new(FakeCheckpoints::new())).start().await;
    h.write_turn("one").await;
    let mut h = h.resume_with(writing(Arc::new(Broken))).await;
    let to = h.seq_of("one");
    let before = h.s.messages().to_vec();
    let err = h.s.rewind(to, true).await.unwrap_err();
    assert!(matches!(err, AgentError::Checkpoint(_)), "{err}");
    assert_eq!(h.s.messages(), before);
    assert!(!h.kinds().contains(&"rewound"));
}

#[tokio::test(start_paused = true)]
async fn a_rewind_reaches_behind_a_compaction() {
    let mut h = writing(Arc::new(FakeCheckpoints::new())).start().await;
    h.p.push_text("hello");
    h.turn("one").await;
    h.p.push_text("hello");
    h.turn("two").await;
    h.p.push_text("a summary");
    h.s.compact(None, CancellationToken::new()).await.unwrap();
    assert_eq!(h.s.messages().len(), 1);
    h.s.rewind(h.seq_of("two"), false).await.unwrap();
    assert_eq!(h.texts(), ["one", "hello"]);
    let resumed = h.resume_with(setup()).await;
    assert_eq!(resumed.s.messages(), h.s.messages());
}

#[tokio::test(start_paused = true)]
async fn a_log_from_before_this_round_resumes_and_takes_a_turn() {
    let old: Vec<Event> = include_str!("../../../keel-core/tests/fixtures/session-v1.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let EventKind::SessionStarted { meta } = &old[0].kind else {
        panic!("a log starts with its session");
    };
    let store = Arc::new(MemoryStore::new());
    store.create(meta).await.unwrap();
    store.append(&meta.id, &old).await.unwrap();
    let mut s = setup().tool(EchoTool::new(AccessKind::Read));
    s.store = store;
    s.meta = Some(meta.clone());
    s.resume = Some(old.clone());
    let mut h = s.start().await;
    // The old `allow_always` names no rule, so there is none to add.
    assert!(h.warnings().is_empty());
    assert_eq!(h.s.status().turns, 2);
    h.p.push_tool_use("n1", "echo", json!({"text": "hi"}));
    h.p.push_text("carried on");
    let out = h.turn("carry on").await;
    assert_eq!(out.reason, TurnEnd::Completed);
    assert_eq!(out.text, "carried on");
    let first = &h.p.requests()[0].messages;
    assert!(first[0].text().starts_with("Summary of the work so far"));
    assert_eq!(h.events()[old.len()].seq, 26);

    // It can be taken back to a prompt from before.
    h.s.rewind(14, false).await.unwrap();
    assert_eq!(h.texts(), ["run the tests", "All tests pass."]);
}
