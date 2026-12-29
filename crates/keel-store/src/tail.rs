//! Reading the end of a log: what a client that has seen up to a sequence
//! number is missing, without decoding what it has.

use crate::{FileStore, corrupt, open_error};
use keel_core::event::Event;
use keel_core::ids::{Seq, SessionId};
use keel_core::store::StoreError;
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

/// The first stretch read from the end; it grows fourfold until it reaches
/// back to an event the caller has.
const WINDOW: u64 = 64 * 1024;

/// An event line, as far as its number.
#[derive(Deserialize)]
pub(crate) struct SeqOnly {
    pub(crate) seq: Seq,
}

pub(crate) fn seq_of(line: &[u8]) -> Option<Seq> {
    serde_json::from_slice::<SeqOnly>(line).ok().map(|s| s.seq)
}

pub(crate) fn is_json(line: &[u8]) -> bool {
    serde_json::from_slice::<IgnoredAny>(line).is_ok()
}

/// Whether a log's last line (with its line break, if it has one) is a write
/// that did not finish: it is not JSON, or it lacks the break and is no event.
/// A whole line this build cannot decode is a newer keel's, and stays.
pub(crate) fn is_torn(line: &[u8]) -> bool {
    match line.strip_suffix(b"\n") {
        Some(json) => !is_json(json),
        None => serde_json::from_slice::<Event>(line).is_err(),
    }
}

pub(crate) fn load_after(
    store: &FileStore,
    id: &SessionId,
    after: Seq,
) -> Result<Vec<Event>, StoreError> {
    let path = store.path_of(id);
    let mut file = File::open(&path).map_err(|e| open_error(id, e))?;
    let size = file.metadata()?.len();
    let mut window = WINDOW;
    let mut buf = Vec::new();
    loop {
        let start = size.saturating_sub(window);
        buf.clear();
        file.seek(SeekFrom::Start(start))?;
        (&mut file).take(size - start).read_to_end(&mut buf)?;
        // Skip the header, or the line the window cut in two.
        let body = buf.iter().position(|&b| b == b'\n').map(|i| &buf[i + 1..]);
        let reaches_back = start == 0
            || body
                .and_then(|b| b.split(|&c| c == b'\n').next())
                .and_then(seq_of)
                .is_some_and(|seq| seq <= after);
        if reaches_back {
            break;
        }
        window = window.saturating_mul(4);
    }
    let mut lines = buf.split_inclusive(|&b| b == b'\n').skip(1).peekable();
    let mut events = Vec::new();
    while let Some(line) = lines.next() {
        if seq_of(line).is_some_and(|seq| seq <= after) {
            continue;
        }
        match serde_json::from_slice::<Event>(line) {
            Ok(event) => events.push(event),
            // A torn last line: a writer is mid-append, or died there.
            Err(_) if lines.peek().is_none() && is_torn(line) => {}
            Err(e) if is_json(line) => tracing::warn!("{}: skipping: {e}", path.display()),
            Err(e) => return Err(corrupt(&path, format!("after event {after}: {e}"))),
        }
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::event::EventKind;
    use keel_core::store::{SessionMeta, SessionStore};
    use std::io::Write;

    const NEWER: &str =
        r#"{"seq":2,"ts":"2026-12-29T00:00:00Z","kind":"turn_ended","end":"paused"}"#;

    #[tokio::test]
    async fn load_skips_a_newer_keels_line_and_leaves_the_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::open(dir.path()).unwrap();
        let meta = SessionMeta::new("/home/alice/p", "ollama/example-model");
        store.create(&meta).await.unwrap();
        let path = store.path_of(&meta.id);
        store.append(&meta.id, &[note(1, 1)]).await.unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(file, "{NEWER}").unwrap();
        for more in [false, true] {
            if more {
                store.append(&meta.id, &[note(3, 1)]).await.unwrap();
            }
            let had = std::fs::read(&path).unwrap();
            let read: Vec<Seq> = store
                .load(&meta.id)
                .await
                .unwrap()
                .1
                .iter()
                .map(|e| e.seq)
                .collect();
            assert_eq!(read, if more { vec![1, 3] } else { vec![1] });
            assert_eq!(seqs(&store, &meta.id, 0).await, read);
            assert_eq!(std::fs::read(&path).unwrap(), had);
        }
    }

    fn note(seq: Seq, size: usize) -> Event {
        Event::new(
            seq,
            EventKind::SystemNote {
                text: "x".repeat(size),
            },
        )
    }

    async fn seqs(store: &FileStore, id: &SessionId, after: Seq) -> Vec<Seq> {
        let events = store.load_after(id, after).await.unwrap();
        events.into_iter().map(|e| e.seq).collect()
    }

    #[tokio::test]
    async fn gives_only_what_follows() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::open(dir.path()).unwrap();
        let meta = SessionMeta::new("/home/alice/p", "ollama/example-model");
        store.create(&meta).await.unwrap();
        assert!(seqs(&store, &meta.id, 0).await.is_empty());
        // Long enough that the first window does not reach the start.
        let events: Vec<Event> = (1..=60).map(|seq| note(seq, 5_000)).collect();
        store.append(&meta.id, &events).await.unwrap();
        assert_eq!(
            seqs(&store, &meta.id, 0).await,
            (1..=60).collect::<Vec<_>>()
        );
        assert_eq!(
            seqs(&store, &meta.id, 30).await,
            (31..=60).collect::<Vec<_>>()
        );
        assert_eq!(seqs(&store, &meta.id, 59).await, [60]);
        assert!(seqs(&store, &meta.id, 60).await.is_empty());
        assert!(seqs(&store, &meta.id, 999).await.is_empty());
        assert_eq!(store.load_after(&meta.id, 58).await.unwrap(), events[58..]);
    }

    #[tokio::test]
    async fn skips_what_it_cannot_read_and_a_torn_tail() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::open(dir.path()).unwrap();
        let meta = SessionMeta::new("/home/alice/p", "ollama/example-model");
        store.create(&meta).await.unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(store.path_of(&meta.id))
            .unwrap();
        file.write_all(b"not json\n").unwrap();
        store.append(&meta.id, &[note(2, 1)]).await.unwrap();
        file.write_all(b"{\"seq\":3,\"ts\":\"2026").unwrap();
        assert!(matches!(
            store.load_after(&meta.id, 0).await,
            Err(StoreError::Corrupt { .. })
        ));
        let missing = SessionId::parse("nope").unwrap();
        assert!(matches!(
            store.load_after(&missing, 0).await,
            Err(StoreError::NotFound(_))
        ));
    }
}
