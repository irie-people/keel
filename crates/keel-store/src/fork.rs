//! Copying a session into a new one, byte for byte, so that whatever a newer
//! keel wrote survives.

use crate::tail::{is_torn, seq_of};
use crate::{FileStore, MetaLine, corrupt, open_error, parse_meta};
use keel_core::ids::{Seq, SessionId};
use keel_core::store::{SessionMeta, StoreError};
use serde_json::Value;
use std::fs;
use std::io::Write;

pub(crate) fn fork(
    store: &FileStore,
    id: &SessionId,
    before: Option<Seq>,
) -> Result<SessionMeta, StoreError> {
    let path = store.path_of(id);
    let bytes = fs::read(&path).map_err(|e| open_error(id, e))?;
    let lines: Vec<&[u8]> = bytes.split_inclusive(|&b| b == b'\n').collect();
    let Some((header, mut events)) = lines.split_first() else {
        return Err(corrupt(&path, "the file is empty"));
    };
    let source = parse_meta(&path, &String::from_utf8_lossy(header))?;
    // A torn last line is not part of the session (as `load` has it).
    if let Some((last, rest)) = events.split_last()
        && is_torn(last)
    {
        events = rest;
    }
    if let Some(before) = before {
        let cut = events
            .iter()
            .position(|line| seq_of(line) == Some(before))
            .ok_or_else(|| StoreError::NotFound(format!("{id} with event {before}")))?;
        events = &events[..cut];
    }
    let copy = SessionMeta {
        title: source.title,
        agent: source.agent,
        project_root: source.project_root,
        forked_from: Some(source.id),
        ..SessionMeta::new(source.cwd, source.model)
    };
    let mut out = serde_json::to_vec(&MetaLine { meta: copy.clone() })
        .map_err(|e| StoreError::Io(e.to_string()))?;
    out.push(b'\n');
    for (i, line) in events.iter().enumerate() {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        // The session's start names the session: it has to name the copy.
        match (i == 0).then(|| renamed(line, &copy)).flatten() {
            Some(started) => out.extend_from_slice(&started?),
            None => out.extend_from_slice(line),
        }
        out.push(b'\n');
    }
    // Written under a name `list` ignores, then moved: a failure on the way
    // removes it and leaves no half a session.
    let mut file = tempfile::NamedTempFile::new_in(store.dir())?;
    file.write_all(&out)?;
    file.as_file().sync_data()?;
    file.persist_noclobber(store.path_of(&copy.id))
        .map_err(|e| StoreError::Io(e.error.to_string()))?;
    Ok(copy)
}

/// A `session_started` line with `meta` in place of its own, its other
/// fields kept. `None` for any other line.
fn renamed(line: &[u8], meta: &SessionMeta) -> Option<Result<Vec<u8>, StoreError>> {
    let mut event: Value = serde_json::from_slice(line).ok()?;
    if event.get("kind")?.as_str()? != "session_started" {
        return None;
    }
    let written = serde_json::to_value(meta).and_then(|meta| {
        event["meta"] = meta;
        serde_json::to_vec(&event)
    });
    Some(written.map_err(|e| StoreError::Io(e.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::event::{Event, EventKind, InputOrigin, transcript};
    use keel_core::message::Message;
    use keel_core::store::SessionStore;
    use proptest::prelude::*;

    const UNKNOWN: &str =
        r#"{"seq":2,"ts":"2026-12-29T00:00:00Z","kind":"teleported","where":"mars",  "n":1.50}"#;
    const EXTRA: &str = r#"{"kind":"system_note","later_field":[1],"seq":3,"ts":"2026-12-29T00:00:00Z","text":"n"}"#;
    const LAST: &str = r#"{"seq":4,"ts":"2026-12-29T00:00:00Z","kind":"system_note","text":"end"}"#;

    async fn session(dir: &std::path::Path, tail: &str) -> (FileStore, SessionMeta) {
        let store = FileStore::open(dir).unwrap();
        let mut meta = SessionMeta::new("/home/alice/p", "ollama/example-model");
        meta.title = Some("Trip".into());
        meta.parent = Some(SessionId::new());
        store.create(&meta).await.unwrap();
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(store.path_of(&meta.id))
            .unwrap();
        file.write_all(tail.as_bytes()).unwrap();
        (store, meta)
    }

    fn body(store: &FileStore, id: &SessionId) -> Vec<String> {
        let text = fs::read_to_string(store.path_of(id)).unwrap();
        text.lines().skip(1).map(str::to_string).collect()
    }

    #[tokio::test]
    async fn copies_lines_as_bytes_under_a_new_header() {
        let dir = tempfile::tempdir().unwrap();
        let log = format!("{UNKNOWN}\n{EXTRA}\n{LAST}\n");
        let (store, meta) = session(dir.path(), &log).await;
        let copy = store.fork(&meta.id, None).await.unwrap();
        assert_eq!(body(&store, &copy.id), [UNKNOWN, EXTRA, LAST]);
        assert_ne!(copy.id, meta.id);
        assert_eq!(copy.forked_from, Some(meta.id.clone()));
        assert_eq!(copy.parent, None);
        assert_eq!(copy.cwd, meta.cwd);
        assert_eq!(copy.model, meta.model);
        assert_eq!(copy.title, meta.title);
        let (loaded, events) = store.load(&copy.id).await.unwrap();
        assert_eq!(loaded, copy);
        assert_eq!(events.len(), 3);
        let more = Event::new(5, EventKind::TurnStarted);
        store
            .append(&copy.id, std::slice::from_ref(&more))
            .await
            .unwrap();
        assert_eq!(store.load(&copy.id).await.unwrap().1.last(), Some(&more));
        assert_eq!(body(&store, &meta.id), [UNKNOWN, EXTRA, LAST]);
    }

    #[tokio::test]
    async fn before_cuts_there_and_must_be_in_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = format!("{UNKNOWN}\n{EXTRA}\n{LAST}\n");
        let (store, meta) = session(dir.path(), &log).await;
        let copy = store.fork(&meta.id, Some(3)).await.unwrap();
        assert_eq!(body(&store, &copy.id), [UNKNOWN]);
        let files = || fs::read_dir(dir.path()).unwrap().count();
        let had = files();
        assert!(matches!(
            store.fork(&meta.id, Some(9)).await,
            Err(StoreError::NotFound(_))
        ));
        assert_eq!(files(), had, "a refused fork leaves nothing");
        let missing = SessionId::parse("nope").unwrap();
        assert!(matches!(
            store.fork(&missing, None).await,
            Err(StoreError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn a_torn_tail_stays_behind_and_a_lost_newline_is_restored() {
        let dir = tempfile::tempdir().unwrap();
        let (store, meta) = session(dir.path(), &format!("{EXTRA}\n{{\"seq\":4,\"ts")).await;
        let copy = store.fork(&meta.id, None).await.unwrap();
        assert_eq!(body(&store, &copy.id), [EXTRA]);
        let (store, meta) = session(dir.path(), LAST).await;
        let copy = store.fork(&meta.id, None).await.unwrap();
        let text = fs::read_to_string(store.path_of(&copy.id)).unwrap();
        assert!(text.ends_with(&format!("{LAST}\n")));
    }

    #[tokio::test]
    async fn a_whole_last_line_with_a_value_this_build_does_not_know_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let newer = r#"{"seq":5,"ts":"2026-12-29T00:00:00Z","kind":"turn_ended","end":"paused"}"#;
        let (store, meta) = session(dir.path(), &format!("{LAST}\n{newer}\n")).await;
        let copy = store.fork(&meta.id, None).await.unwrap();
        assert_eq!(body(&store, &copy.id), [LAST, newer]);
        let cut = store.fork(&meta.id, Some(5)).await.unwrap();
        assert_eq!(body(&store, &cut.id), [LAST]);
    }

    #[tokio::test]
    async fn the_forks_start_names_the_fork() {
        let dir = tempfile::tempdir().unwrap();
        let (store, meta) = session(dir.path(), "").await;
        let started = EventKind::SessionStarted { meta: meta.clone() };
        let note = EventKind::SystemNote { text: "n".into() };
        let events = [Event::new(1, started), Event::new(2, note)];
        store.append(&meta.id, &events).await.unwrap();
        let copy = store.fork(&meta.id, None).await.unwrap();
        let (_, got) = store.load(&copy.id).await.unwrap();
        assert_eq!(
            got[0].kind,
            EventKind::SessionStarted { meta: copy.clone() }
        );
        assert_eq!((got[0].seq, got[0].ts), (1, events[0].ts));
        assert_eq!(body(&store, &copy.id)[1], body(&store, &meta.id)[1]);
    }

    fn kind() -> impl Strategy<Value = EventKind> {
        let said = |text: String| EventKind::UserMessage {
            message: Message::user(text),
            origin: InputOrigin::Terminal,
        };
        prop_oneof![
            any::<String>().prop_map(said),
            any::<String>().prop_map(|text| EventKind::SystemNote { text }),
            any::<String>().prop_map(|text| EventKind::ToolResults {
                message: Message::user(text)
            }),
            (1u64..20).prop_map(|to_seq| EventKind::Rewound {
                to_seq,
                files: false
            }),
            Just(EventKind::TurnStarted),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]
        #[test]
        fn a_whole_fork_has_the_same_transcript(kinds in prop::collection::vec(kind(), 0..30)) {
            let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
            runtime.block_on(async {
                let dir = tempfile::tempdir().unwrap();
                let (store, meta) = session(dir.path(), "").await;
                let events: Vec<Event> = kinds
                    .into_iter()
                    .enumerate()
                    .map(|(i, k)| Event::new(i as u64 + 1, k))
                    .collect();
                store.append(&meta.id, &events).await.unwrap();
                let copy = store.fork(&meta.id, None).await.unwrap();
                let original = store.load(&meta.id).await.unwrap().1;
                let copied = store.load(&copy.id).await.unwrap().1;
                assert_eq!(transcript(&copied), transcript(&original));
            });
        }
    }
}
