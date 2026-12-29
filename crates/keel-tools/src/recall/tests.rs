use super::*;
use keel_core::Message;
use keel_core::event::InputOrigin;
use keel_core::testing::{MemoryStore, ScriptedProvider, test_tool_context};

const HERE: &str = "/home/alice/app";

struct Fixture {
    store: Arc<MemoryStore>,
    ctx: ToolContext,
    _dir: tempfile::TempDir,
}

fn said(text: &str) -> EventKind {
    EventKind::UserMessage {
        message: Message::user(text),
        origin: InputOrigin::Terminal,
    }
}

fn answered(text: &str) -> EventKind {
    EventKind::AssistantMessage {
        response: ScriptedProvider::new().text_response(text),
    }
}

fn called(description: &str) -> EventKind {
    EventKind::ToolStarted {
        call_id: "t1".into(),
        name: "Bash".into(),
        input: json!({}),
        description: description.into(),
    }
}

impl Fixture {
    /// A store with this session in it, which works in [`HERE`].
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut f = Self {
            store: Arc::new(MemoryStore::new()),
            ctx: test_tool_context(dir.path()),
            _dir: dir,
        };
        let meta = f.add(HERE, "now", vec![said("hello")]).await;
        f.ctx.session_id = meta.id;
        f
    }

    async fn add(&self, project: &str, title: &str, kinds: Vec<EventKind>) -> SessionMeta {
        let meta = SessionMeta {
            title: Some(title.to_string()),
            ..SessionMeta::new(project, "m")
        };
        self.put(&meta, kinds).await;
        meta
    }

    async fn put(&self, meta: &SessionMeta, kinds: Vec<EventKind>) {
        self.store.create(meta).await.unwrap();
        let events: Vec<Event> = (0..).zip(kinds).map(|(i, k)| Event::new(i, k)).collect();
        self.store.append(&meta.id, &events).await.unwrap();
    }

    async fn call(&self, input: Value) -> Result<String, ToolError> {
        let tool = RecallTool::new(self.store.clone());
        Ok(tool.call(input, &self.ctx).await?.text_content())
    }
}

#[tokio::test(start_paused = true)]
async fn a_search_stays_in_the_project_unless_told_otherwise() {
    let f = Fixture::new().await;
    let past = f
        .add(HERE, "the flaky test", vec![said("why is it flaky")])
        .await;
    let worktree = SessionMeta {
        project_root: Some(HERE.into()),
        ..SessionMeta::new("/home/alice/trees/x", "m")
    };
    f.put(&worktree, vec![said("still flaky")]).await;
    let other = f
        .add("/home/alice/site", "css", vec![said("a flaky layout")])
        .await;

    let out = f.call(json!({"query": "flaky"})).await.unwrap();
    assert!(out.starts_with(HINT), "{out}");
    assert!(out.contains("the flaky test"), "{out}");
    assert!(out.contains(&format!("session {} at 0", past.id)), "{out}");
    assert!(out.contains(worktree.id.as_str()), "{out}");
    assert!(!out.contains(other.id.as_str()), "{out}");

    let out = f
        .call(json!({"query": "flaky", "all_projects": true}))
        .await
        .unwrap();
    assert!(out.contains("css · /home/alice/site"), "{out}");
}

#[tokio::test(start_paused = true)]
async fn a_search_says_when_only_others_match_and_when_there_are_more() {
    let f = Fixture::new().await;
    assert_eq!(
        f.call(json!({"query": "kestrel"})).await.unwrap(),
        "No session mentions that"
    );
    f.add("/home/alice/site", "css", vec![said("kestrel")])
        .await;
    let out = f.call(json!({"query": "kestrel"})).await.unwrap();
    assert!(out.ends_with("all_projects shows them"), "{out}");

    let many = (0..HITS + 2).map(|_| said("osprey")).collect();
    f.add(HERE, "birds", many).await;
    let out = f.call(json!({"query": "osprey"})).await.unwrap();
    assert_eq!(out.matches("session ").count(), HITS);
    assert!(out.contains("(2 more; "), "{out}");
}

#[tokio::test(start_paused = true)]
async fn this_session_is_named_as_such() {
    let f = Fixture::new().await;
    let out = f.call(json!({"query": "hello"})).await.unwrap();
    assert!(out.contains("now · this session"), "{out}");
}

#[tokio::test(start_paused = true)]
async fn reading_shows_what_was_said_around_a_match() {
    let f = Fixture::new().await;
    let mut kinds: Vec<EventKind> = (0..20).map(|i| said(&format!("m{i}."))).collect();
    kinds[9] = EventKind::TurnStarted;
    kinds[10] = called("Bash cargo test");
    kinds[11] = answered("it passes");
    let past = f.add(HERE, "long", kinds).await;

    // At an event that says nothing, the entry before it is the middle.
    let id = past.id.as_str();
    let out = f.call(json!({"session": id, "at": 9})).await.unwrap();
    assert!(out.starts_with(HINT), "{out}");
    assert!(out.contains("(4 earlier, up to 3)"), "{out}");
    assert!(out.contains("[4] User: m4."), "{out}");
    assert!(out.contains("[10] Call: Bash cargo test"), "{out}");
    assert!(out.contains("[11] Agent: it passes"), "{out}");
    assert!(out.contains("[17] User: m17."), "{out}");
    assert!(out.ends_with("(2 later, from 18)"), "{out}");

    // Without a place it is the end that shows.
    let out = f.call(json!({"session": id})).await.unwrap();
    assert!(out.ends_with("[19] User: m19."), "{out}");
}

#[tokio::test(start_paused = true)]
async fn what_was_rewound_is_not_read_back() {
    let f = Fixture::new().await;
    let rewound = EventKind::Rewound {
        to_seq: 1,
        files: false,
    };
    let kinds = vec![said("keep"), said("drop"), rewound];
    let past = f.add(HERE, "undone", kinds).await;
    let out = f.call(json!({"session": past.id.as_str()})).await.unwrap();
    assert!(out.contains("keep") && !out.contains("drop"), "{out}");
}

#[tokio::test(start_paused = true)]
async fn a_bad_call_says_what_is_wrong() {
    let f = Fixture::new().await;
    for (input, why) in [
        (json!({}), "give a query"),
        (json!({"query": "  "}), "give a query"),
        (json!({"session": "nope"}), "no session nope"),
    ] {
        let err = f.call(input).await.unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput(_)), "{err}");
        assert!(err.to_string().contains(why), "{err}");
    }
}
