use super::*;
use crate::{FileStore, MetaLine};
use keel_core::event::InputOrigin;
use keel_core::message::{ContentBlock, Message, Role};
use keel_core::provider::{ModelResponse, StopReason, Usage};
use keel_core::store::{SessionMeta, SessionStore, StoreError};
use std::io::Write;

fn said_as(seq: u64, text: &str, origin: InputOrigin) -> Event {
    Event::new(
        seq,
        EventKind::UserMessage {
            message: Message::user(text),
            origin,
        },
    )
}

fn said(seq: u64, text: &str) -> Event {
    said_as(seq, text, InputOrigin::Terminal)
}

fn answered(seq: u64, content: Vec<ContentBlock>) -> Event {
    Event::new(
        seq,
        EventKind::AssistantMessage {
            response: ModelResponse {
                message: Message::new(Role::Assistant, content),
                stop: StopReason::EndTurn,
                usage: Usage::default(),
                model: "example-model".into(),
                provider: "ollama".into(),
                id: None,
            },
        },
    )
}

fn result(seq: u64, text: &str) -> Event {
    Event::new(
        seq,
        EventKind::ToolResults {
            message: Message::new(
                Role::User,
                vec![ContentBlock::tool_result("c1", text, false)],
            ),
        },
    )
}

fn store() -> (tempfile::TempDir, FileStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path()).unwrap();
    (dir, store)
}

async fn session(store: &FileStore, events: &[Event]) -> SessionMeta {
    let meta = SessionMeta::new("/home/alice/p", "ollama/example-model");
    store.create(&meta).await.unwrap();
    store.append(&meta.id, events).await.unwrap();
    meta
}

async fn found(store: &FileStore, query: &str) -> Vec<(SessionId, u64)> {
    let hits = store.search(query, 50).await.unwrap();
    hits.into_iter().map(|h| (h.id, h.seq)).collect()
}

#[test]
fn the_bundled_sqlite_has_fts5() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE VIRTUAL TABLE t USING fts5(body)")
        .unwrap();
}

#[tokio::test]
async fn finds_words_answers_inputs_and_results() {
    let (_d, store) = store();
    let a = session(
        &store,
        &[
            said(1, "please fix the\nwalrus parser"),
            answered(
                2,
                vec![
                    ContentBlock::Thinking {
                        thinking: "secretive pondering".into(),
                        signature: None,
                    },
                    ContentBlock::text("Looking at the narwhal module."),
                    ContentBlock::ToolUse {
                        id: "c1".into(),
                        name: "Grep".into(),
                        input: serde_json::json!({"pattern": "one\npangolin"}),
                    },
                ],
            ),
        ],
    )
    .await;
    let mut b = SessionMeta::new("/home/alice/p", "ollama/example-model");
    b.parent = Some(a.id.clone());
    b.title = Some("Old title".into());
    store.create(&b).await.unwrap();
    let title = EventKind::Title {
        title: "Axolotl hunt".into(),
    };
    store
        .append(
            &b.id,
            &[result(1, "src/lib.rs: quokka found"), Event::new(2, title)],
        )
        .await
        .unwrap();

    let hits = store.search("walrus", 10).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!((hits[0].id.clone(), hits[0].seq), (a.id.clone(), 1));
    assert_eq!(hits[0].snippet, "please fix the walrus parser");
    assert_eq!(hits[0].title, None);
    assert_eq!(found(&store, "narwhal").await, [(a.id.clone(), 2)]);
    assert_eq!(found(&store, "pangolin").await, [(a.id.clone(), 2)]);
    assert_eq!(found(&store, "grep pattern").await, [(a.id.clone(), 2)]);
    let hits = store.search("quokka", 10).await.unwrap();
    assert_eq!((hits[0].id.clone(), hits[0].seq), (b.id.clone(), 1));
    assert!(hits[0].snippet.contains("quokka"));
    assert_eq!(hits[0].title.as_deref(), Some("Axolotl hunt"));
    assert!(found(&store, "pondering").await.is_empty());
}

#[tokio::test]
async fn leaves_out_the_loops_messages_and_the_end_of_long_results() {
    let (_d, store) = store();
    let long = format!("early {} latecomer", "é ".repeat(2000));
    let a = session(
        &store,
        &[
            said_as(1, "ferret summary", InputOrigin::Loop),
            said_as(2, "ferret from a hook", InputOrigin::Hook),
            said_as(3, "ferret task", InputOrigin::Subagent),
            result(4, &long),
        ],
    )
    .await;
    assert_eq!(found(&store, "ferret").await, [(a.id.clone(), 3)]);
    assert_eq!(found(&store, "early").await, [(a.id.clone(), 4)]);
    assert!(found(&store, "latecomer").await.is_empty());
}

#[tokio::test]
async fn ranks_better_then_newer_and_holds_the_limit() {
    let (_d, store) = store();
    let at = |seq, text: &str, ts: &str| Event {
        ts: ts.parse().unwrap(),
        ..said(seq, text)
    };
    let a = session(
        &store,
        &[
            at(
                1,
                "otter and much else besides here",
                "2026-01-03T00:00:00Z",
            ),
            at(2, "otter otter", "2026-01-01T00:00:00Z"),
            at(3, "otter otter", "2026-01-02T00:00:00Z"),
        ],
    )
    .await;
    let seqs: Vec<u64> = found(&store, "otter").await.iter().map(|h| h.1).collect();
    assert_eq!(seqs, [3, 2, 1]);
    let hits = store.search("otter", 2).await.unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].id, a.id);
    assert!(store.search("otter", 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_query_is_words_not_syntax() {
    let (_d, store) = store();
    let a = session(&store, &[said(1, "cats AND dogs NOT near the col: x*")]).await;
    for query in [
        "\"cats",
        "cats AND",
        "NOT near",
        "col: x*",
        "(dogs) ^cats -",
        "NEAR(cats dogs)",
        "cats \0 \"\" + dogs",
    ] {
        let hits = found(&store, query).await;
        let expected = if query.starts_with("NEAR(") {
            // The word is `NEAR(cats`, a phrase the text does not hold.
            vec![]
        } else {
            vec![(a.id.clone(), 1)]
        };
        assert_eq!(hits, expected, "{query:?}");
    }
    assert!(found(&store, "cats OR zebras").await.is_empty());
    for nothing in ["", "  ", "\"", "* - ( )"] {
        assert!(found(&store, nothing).await.is_empty(), "{nothing:?}");
    }
}

#[tokio::test]
async fn a_deleted_rubbish_or_foreign_index_is_built_again() {
    let (dir, store) = store();
    let a = session(&store, &[said(1, "heron")]).await;
    let expected = [(a.id.clone(), 1)];
    assert_eq!(found(&store, "heron").await, expected);
    let index = index_path(dir.path());

    fs::remove_file(&index).unwrap();
    assert_eq!(found(&store, "heron").await, expected);

    remove(dir.path());
    fs::write(&index, "rubbish ".repeat(2000)).unwrap();
    assert_eq!(found(&store, "heron").await, expected);

    Connection::open(&index)
        .unwrap()
        .execute_batch("PRAGMA user_version = 0; DROP TABLE logs; CREATE TABLE old (x)")
        .unwrap();
    assert_eq!(found(&store, "heron").await, expected);

    Connection::open(&index)
        .unwrap()
        .execute_batch("DROP TABLE entries")
        .unwrap();
    assert_eq!(found(&store, "heron").await, expected);
}

#[tokio::test]
async fn reads_on_without_indexing_anything_twice() {
    let (_d, store) = store();
    let a = session(&store, &[said(1, "ibis one")]).await;
    assert_eq!(found(&store, "ibis").await.len(), 1);
    store.append(&a.id, &[said(2, "ibis two")]).await.unwrap();
    let mut seqs: Vec<u64> = found(&store, "ibis").await.iter().map(|h| h.1).collect();
    seqs.sort_unstable();
    assert_eq!(seqs, [1, 2]);
    assert_eq!(found(&store, "ibis").await.len(), 2);

    // Half a line is left for later; a torn one that `load` cuts is no harm.
    let mut file = OpenOptions::new()
        .append(true)
        .open(store.path_of(&a.id))
        .unwrap();
    file.write_all(b"{\"seq\":3,\"ts").unwrap();
    assert_eq!(found(&store, "ibis").await.len(), 2);
    store.load(&a.id).await.unwrap();
    store.append(&a.id, &[said(3, "ibis three")]).await.unwrap();
    assert_eq!(found(&store, "ibis").await.len(), 3);

    fs::remove_file(store.path_of(&a.id)).unwrap();
    assert!(found(&store, "ibis").await.is_empty());
}

#[tokio::test]
async fn a_log_that_cannot_be_read_does_not_hide_the_others() {
    let (dir, store) = store();
    fs::write(dir.path().join("bad.jsonl"), "garbage\n").unwrap();
    let a = session(&store, &[said(1, "lemur")]).await;
    let mut file = OpenOptions::new()
        .append(true)
        .open(store.path_of(&a.id))
        .unwrap();
    file.write_all(b"not json\n").unwrap();
    store
        .append(&a.id, &[said(2, "lemur again")])
        .await
        .unwrap();
    assert_eq!(found(&store, "lemur").await.len(), 2);
}

#[tokio::test]
async fn appends_go_on_whatever_the_index_does() {
    let (dir, store) = store();
    let a = session(&store, &[said(1, "tapir one")]).await;
    let index = index_path(dir.path());
    // Missing.
    store.append(&a.id, &[said(2, "two")]).await.unwrap();
    assert_eq!(found(&store, "tapir").await.len(), 1);

    // Locked: the search answers from what it has.
    let other = Connection::open(&index).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    store
        .append(&a.id, &[said(3, "tapir three")])
        .await
        .unwrap();
    assert_eq!(found(&store, "tapir").await.len(), 1);
    other.execute_batch("ROLLBACK").unwrap();
    drop(other);
    assert_eq!(found(&store, "tapir").await.len(), 2);

    // Read-only: it is kept, and answers from what it has.
    let mut permissions = fs::metadata(&index).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&index, permissions).unwrap();
    store.append(&a.id, &[said(4, "tapir four")]).await.unwrap();
    assert_eq!(found(&store, "tapir").await.len(), 2);
    assert!(fs::metadata(&index).unwrap().permissions().readonly());
    assert_eq!(store.load(&a.id).await.unwrap().1.len(), 4);
}

#[tokio::test]
async fn a_log_from_before_round_two_loads_forks_and_is_searched() {
    const OLD: &str = include_str!("../../../keel-core/tests/fixtures/session-v1.jsonl");
    let (_d, store) = store();
    let first: Event = serde_json::from_str(OLD.lines().next().unwrap()).unwrap();
    let EventKind::SessionStarted { meta } = first.kind else {
        panic!("the fixture starts a session");
    };
    let header = serde_json::to_string(&MetaLine { meta: meta.clone() }).unwrap();
    fs::write(store.path_of(&meta.id), format!("{header}\n{OLD}")).unwrap();

    assert_eq!(store.load(&meta.id).await.unwrap().1.len(), 25);
    let copy = store.fork(&meta.id, None).await.unwrap();
    assert_eq!(store.load(&copy.id).await.unwrap().1.len(), 25);
    let hits = store.search("All tests pass", 10).await.unwrap();
    let mut ids: Vec<SessionId> = hits.iter().map(|h| h.id.clone()).collect();
    ids.sort();
    let mut both = vec![meta.id.clone(), copy.id.clone()];
    both.sort();
    assert_eq!(ids, both);
    assert!(hits.iter().all(|h| h.seq == 10));
    assert_eq!(hits[0].title.as_deref(), Some("Run the tests"));
}

#[tokio::test]
async fn a_long_pasted_query_is_still_answered() {
    let (_d, store) = store();
    session(&store, &[said(1, "heron")]).await;
    assert_eq!(found(&store, &"heron ".repeat(20_000)).await.len(), 1);
}

#[tokio::test]
async fn a_word_the_tokenizer_drops_does_not_empty_the_answer() {
    let (_d, store) = store();
    session(&store, &[said(1, "step \u{24b6} heron")]).await;
    assert_eq!(found(&store, "\u{24b6} heron").await.len(), 1);
}

#[tokio::test]
async fn a_search_answers_while_another_process_holds_the_lock_file() {
    let (dir, store) = store();
    let a = session(&store, &[said(1, "heron")]).await;
    assert_eq!(found(&store, "heron").await.len(), 1);
    store
        .append(&a.id, &[said(2, "heron again")])
        .await
        .unwrap();
    // As a suspended keel (Ctrl-Z during a search) would.
    let held = File::open(lock_path(dir.path())).unwrap();
    held.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let (path, query) = (dir.path().to_path_buf(), "heron");
    let searching = std::thread::spawn(move || {
        let _ = tx.send(search(&path, query, 10).map(|hits| hits.len()).ok());
    });
    // The deadline only ends the test if the search hangs.
    let answer = rx.recv_timeout(Duration::from_secs(5));
    drop(held);
    searching.join().unwrap();
    assert_eq!(
        answer,
        Ok(Some(1)),
        "what the index had, without catching up"
    );
    assert_eq!(found(&store, "heron").await.len(), 2);
}

#[tokio::test]
async fn an_index_held_exclusively_is_left_alone() {
    let (dir, store) = store();
    session(&store, &[said(1, "heron")]).await;
    assert_eq!(found(&store, "heron").await.len(), 1);
    let other = Connection::open(index_path(dir.path())).unwrap();
    other
        .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; DELETE FROM logs")
        .unwrap();
    assert!(found(&store, "heron").await.is_empty());
    other.execute_batch("ROLLBACK").unwrap();
    drop(other);
    assert_eq!(found(&store, "heron").await.len(), 1);
}

#[tokio::test]
async fn only_this_layouts_file_is_touched_and_other_failures_remove_nothing() {
    let (dir, store) = store();
    session(&store, &[said(1, "heron")]).await;
    let others = ["index.sqlite", "index-v2.sqlite", "index-v2.lock"];
    for name in others {
        fs::write(dir.path().join(name), name).unwrap();
    }
    assert_eq!(found(&store, "heron").await.len(), 1);
    fs::write(index_path(dir.path()), "rubbish ".repeat(2000)).unwrap();
    assert_eq!(found(&store, "heron").await.len(), 1);
    for name in others {
        assert_eq!(fs::read_to_string(dir.path().join(name)).unwrap(), name);
    }

    // A folder in the file's place cannot be opened, which is not damage.
    remove(dir.path());
    fs::create_dir(index_path(dir.path())).unwrap();
    assert!(matches!(
        store.search("heron", 10).await,
        Err(StoreError::Io(_))
    ));
    assert!(index_path(dir.path()).is_dir());
}
