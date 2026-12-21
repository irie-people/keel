//! keel-store: where keel keeps sessions.
//!
//! [`FileStore`] writes one JSONL file per session: the first line is
//! `{"meta": ...}`, every later line is one persisted [`Event`]. The files are
//! small and appended to in whole batches, so plain std file I/O is used.
#![forbid(unsafe_code)]

use async_trait::async_trait;
use keel_core::event::{Event, EventKind};
use keel_core::ids::SessionId;
use keel_core::store::{SessionMeta, SessionStore, StoreError};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// The first line of a session file.
#[derive(Serialize, Deserialize)]
struct MetaLine {
    meta: SessionMeta,
}

/// A session store keeping each session in `dir/<id>.jsonl`.
#[derive(Clone, Debug)]
pub struct FileStore {
    dir: PathBuf,
}

impl FileStore {
    /// Opens the store, creating `dir` if needed. Sessions are `dir/<id>.jsonl`.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    /// The directory holding the session files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file that holds (or would hold) the session `id`. Ids are file-name
    /// safe, so the result always stays inside [`FileStore::dir`].
    pub fn path_of(&self, id: &SessionId) -> PathBuf {
        self.dir.join(format!("{}.jsonl", id.as_str()))
    }
}

fn corrupt(path: &Path, message: impl Into<String>) -> StoreError {
    StoreError::Corrupt {
        path: path.display().to_string(),
        message: message.into(),
    }
}

fn open_error(id: &SessionId, e: std::io::Error) -> StoreError {
    if e.kind() == std::io::ErrorKind::NotFound {
        StoreError::NotFound(id.to_string())
    } else {
        e.into()
    }
}

fn parse_meta(path: &Path, line: &str) -> Result<SessionMeta, StoreError> {
    serde_json::from_str::<MetaLine>(line)
        .map(|m| m.meta)
        .map_err(|e| corrupt(path, format!("line 1 is not a session header: {e}")))
}

#[async_trait]
impl SessionStore for FileStore {
    async fn create(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        let path = self.path_of(&meta.id);
        let mut line = serde_json::to_string(&MetaLine { meta: meta.clone() })
            .map_err(|e| StoreError::Io(e.to_string()))?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.write_all(line.as_bytes())?;
        file.sync_data()?;
        Ok(())
    }

    async fn append(&self, id: &SessionId, events: &[Event]) -> Result<(), StoreError> {
        let mut batch = String::new();
        let mut durable = false;
        for event in events.iter().filter(|e| !e.is_ephemeral()) {
            let line = serde_json::to_string(event).map_err(|e| StoreError::Io(e.to_string()))?;
            batch.push_str(&line);
            batch.push('\n');
            durable |= matches!(
                event.kind,
                EventKind::TurnEnded { .. }
                    | EventKind::SessionStarted { .. }
                    | EventKind::Compacted { .. }
            );
        }
        let mut file = OpenOptions::new()
            .append(true)
            .open(self.path_of(id))
            .map_err(|e| open_error(id, e))?;
        if batch.is_empty() {
            return Ok(());
        }
        file.write_all(batch.as_bytes())?;
        if durable {
            file.sync_data()?;
        }
        Ok(())
    }

    async fn load(&self, id: &SessionId) -> Result<(SessionMeta, Vec<Event>), StoreError> {
        let path = self.path_of(id);
        let bytes = fs::read(&path).map_err(|e| open_error(id, e))?;
        let text = String::from_utf8_lossy(&bytes);
        let ends_clean = text.ends_with('\n');
        let lines: Vec<&str> = text.split_terminator('\n').collect();
        let Some(first) = lines.first() else {
            return Err(corrupt(&path, "the file is empty"));
        };
        let meta = parse_meta(&path, first)?;
        let mut events = Vec::with_capacity(lines.len());
        // Byte length of the good prefix, for truncating a torn tail.
        let mut good_len = first.len() + 1;
        let mut torn = false;
        for (i, line) in lines.iter().enumerate().skip(1) {
            match serde_json::from_str::<Event>(line) {
                Ok(event) => {
                    events.push(event);
                    good_len += line.len() + 1;
                }
                Err(_) if i + 1 == lines.len() => {
                    torn = true;
                }
                Err(e) => return Err(corrupt(&path, format!("line {}: {e}", i + 1))),
            }
        }
        if torn {
            let file = OpenOptions::new().write(true).open(&path)?;
            file.set_len(good_len as u64)?;
            file.sync_data()?;
        } else if !ends_clean {
            // A whole last line that lost only its newline: restore it so the
            // next append starts on its own line.
            let mut file = OpenOptions::new().append(true).open(&path)?;
            file.write_all(b"\n")?;
        }
        Ok((meta, events))
    }

    async fn list(&self) -> Result<Vec<SessionMeta>, StoreError> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let path = match entry {
                Ok(e) => e.path(),
                Err(e) => {
                    tracing::warn!("skipping a directory entry: {e}");
                    continue;
                }
            };
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            match read_header(&path) {
                Ok(meta) => out.push(meta),
                Err(e) => tracing::warn!("skipping {}: {e}", path.display()),
            }
        }
        out.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(out)
    }

    fn transcript_path(&self, id: &SessionId) -> Option<PathBuf> {
        Some(self.path_of(id))
    }
}

fn read_header(path: &Path) -> Result<SessionMeta, StoreError> {
    let mut first = String::new();
    BufReader::new(File::open(path)?).read_line(&mut first)?;
    parse_meta(path, first.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::event::{InputOrigin, TurnEnd};
    use keel_core::message::Message;
    use keel_core::money::Usd;
    use keel_core::permission::{Approval, PermissionMode, PermissionRequest};
    use keel_core::provider::{ModelResponse, StopReason, Usage};
    use keel_core::tool::AccessKind;

    fn store() -> (tempfile::TempDir, FileStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = FileStore::open(dir.path().join("sessions")).unwrap();
        (dir, s)
    }

    fn meta(cwd: &str) -> SessionMeta {
        SessionMeta::new(cwd, "anthropic/example-model")
    }

    fn note(seq: u64) -> Event {
        Event::new(
            seq,
            EventKind::SystemNote {
                text: format!("n{seq}"),
            },
        )
    }

    fn every_persisted_kind(m: &SessionMeta) -> Vec<EventKind> {
        vec![
            EventKind::SessionStarted { meta: m.clone() },
            EventKind::UserMessage {
                message: Message::user("hi"),
                origin: InputOrigin::Argument,
            },
            EventKind::SystemNote {
                text: "note".into(),
            },
            EventKind::AssistantMessage {
                response: ModelResponse {
                    message: Message::assistant("hello"),
                    stop: StopReason::EndTurn,
                    usage: Usage::default(),
                    model: "example-model".into(),
                    provider: "anthropic".into(),
                    id: Some("msg_1".into()),
                },
            },
            EventKind::ToolResults {
                message: Message::user("result"),
            },
            EventKind::ToolStarted {
                call_id: "c1".into(),
                name: "Read".into(),
                input: serde_json::json!({"path": "a.txt"}),
                description: "Read a.txt".into(),
            },
            EventKind::ToolFinished {
                call_id: "c1".into(),
                name: "Read".into(),
                is_error: false,
                duration_ms: 12,
                display: Some("ok".into()),
            },
            EventKind::PermissionAsked {
                call_id: "c1".into(),
                request: PermissionRequest {
                    tool: "Read".into(),
                    description: "Read a.txt".into(),
                    access: AccessKind::Read,
                    input: serde_json::json!({}),
                },
            },
            EventKind::PermissionAnswered {
                call_id: "c1".into(),
                approval: Approval::Deny {
                    feedback: "no".into(),
                },
            },
            EventKind::Compacted {
                summary: "s".into(),
                messages_before: 10,
                tokens_before: 1000,
                tokens_after: 100,
            },
            EventKind::TurnStarted,
            EventKind::TurnEnded {
                reason: TurnEnd::Completed,
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 2,
                    cache_read_tokens: 3,
                    cache_write_tokens: 4,
                },
                cost: Some(Usd::from_cents(3)),
                model_calls: 2,
            },
            EventKind::ModelChanged {
                model: "other".into(),
            },
            EventKind::ModeChanged {
                mode: PermissionMode::Plan,
            },
            EventKind::Error {
                message: "boom".into(),
                fatal: false,
            },
            EventKind::Title { title: "t".into() },
        ]
    }

    #[tokio::test]
    async fn create_append_load_round_trip_every_event_kind() {
        let (_d, s) = store();
        let m = meta("/home/alice/p");
        s.create(&m).await.unwrap();
        let events: Vec<Event> = every_persisted_kind(&m)
            .into_iter()
            .enumerate()
            .map(|(i, k)| Event::new(i as u64 + 1, k))
            .collect();
        s.append(&m.id, &events[..5]).await.unwrap();
        s.append(&m.id, &events[5..]).await.unwrap();
        let (got_meta, got) = s.load(&m.id).await.unwrap();
        assert_eq!(got_meta, m);
        assert_eq!(got, events);
        assert_eq!(s.transcript_path(&m.id), Some(s.path_of(&m.id)));
    }

    #[tokio::test]
    async fn ephemeral_events_are_not_written() {
        let (_d, s) = store();
        let m = meta("/home/alice/p");
        s.create(&m).await.unwrap();
        let events = vec![
            Event::new(1, EventKind::TextDelta { text: "a".into() }),
            note(1),
            Event::new(1, EventKind::Status { text: "x".into() }),
        ];
        s.append(&m.id, &events).await.unwrap();
        let (_, got) = s.load(&m.id).await.unwrap();
        assert_eq!(got, vec![events[1].clone()]);
    }

    #[tokio::test]
    async fn append_to_missing_session_is_not_found() {
        let (_d, s) = store();
        let id = SessionId::parse("nope").unwrap();
        assert!(matches!(
            s.append(&id, &[note(1)]).await,
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(s.load(&id).await, Err(StoreError::NotFound(_))));
    }

    #[tokio::test]
    async fn torn_last_line_is_dropped_and_file_truncated() {
        let (_d, s) = store();
        let m = meta("/home/alice/p");
        s.create(&m).await.unwrap();
        s.append(&m.id, &[note(1), note(2)]).await.unwrap();
        let mut f = OpenOptions::new()
            .append(true)
            .open(s.path_of(&m.id))
            .unwrap();
        f.write_all(br#"{"seq":3,"ts":"2026-01-01T00:00:00Z","kind":"syst"#)
            .unwrap();
        drop(f);
        let (_, got) = s.load(&m.id).await.unwrap();
        assert_eq!(got.len(), 2);
        let on_disk = fs::read_to_string(s.path_of(&m.id)).unwrap();
        assert!(on_disk.ends_with('\n'));
        assert_eq!(on_disk.lines().count(), 3);
        s.append(&m.id, &[note(3)]).await.unwrap();
        let (_, got) = s.load(&m.id).await.unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[2].seq, 3);
    }

    #[tokio::test]
    async fn corrupt_middle_line_errors_with_line_number() {
        let (_d, s) = store();
        let m = meta("/home/alice/p");
        s.create(&m).await.unwrap();
        s.append(&m.id, &[note(1)]).await.unwrap();
        let mut f = OpenOptions::new()
            .append(true)
            .open(s.path_of(&m.id))
            .unwrap();
        f.write_all(b"not json\n").unwrap();
        drop(f);
        s.append(&m.id, &[note(2)]).await.unwrap();
        match s.load(&m.id).await {
            Err(StoreError::Corrupt { message, .. }) => {
                assert!(message.contains("line 3"), "{message}")
            }
            other => panic!("expected Corrupt, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn list_newest_first_and_latest_by_cwd() {
        let (_d, s) = store();
        let mut a = meta("/home/alice/a");
        let mut b = meta("/home/alice/b");
        let mut c = meta("/home/alice/a");
        a.created_at = "2026-01-01T00:00:00Z".parse().unwrap();
        b.created_at = "2026-01-02T00:00:00Z".parse().unwrap();
        c.created_at = "2026-01-03T00:00:00Z".parse().unwrap();
        for m in [&a, &b, &c] {
            s.create(m).await.unwrap();
        }
        // A stray file and an unreadable one are skipped.
        fs::write(s.dir().join("notes.txt"), "x").unwrap();
        fs::write(s.dir().join("bad.jsonl"), "garbage\n").unwrap();
        let ids: Vec<_> = s.list().await.unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![c.id.clone(), b.id.clone(), a.id.clone()]);
        let latest = s.latest(Path::new("/home/alice/a")).await.unwrap().unwrap();
        assert_eq!(latest.id, c.id);
        assert!(
            s.latest(Path::new("/home/alice/z"))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn find_by_prefix_unique_or_error() {
        let (_d, s) = store();
        for id in ["abc111", "abc222", "xyz333"] {
            let mut m = meta("/home/alice/p");
            m.id = SessionId::parse(id).unwrap();
            s.create(&m).await.unwrap();
        }
        assert_eq!(s.find("xyz").await.unwrap().id.as_str(), "xyz333");
        assert_eq!(s.find("abc111").await.unwrap().id.as_str(), "abc111");
        assert!(matches!(s.find("abc").await, Err(StoreError::NotFound(_))));
        assert!(matches!(s.find("zzz").await, Err(StoreError::NotFound(_))));
    }

    #[tokio::test]
    async fn create_twice_is_an_error() {
        let (_d, s) = store();
        let m = meta("/home/alice/p");
        s.create(&m).await.unwrap();
        assert!(matches!(s.create(&m).await, Err(StoreError::Io(_))));
    }

    #[tokio::test]
    async fn concurrent_appends_keep_whole_lines() {
        let (_d, s) = store();
        let m = meta("/home/alice/p");
        s.create(&m).await.unwrap();
        let writer = |base: u64| {
            let s = s.clone();
            let id = m.id.clone();
            async move {
                for i in 0..100 {
                    s.append(&id, &[note(base + i)]).await.unwrap();
                }
            }
        };
        tokio::join!(writer(0), writer(1000));
        let (_, got) = s.load(&m.id).await.unwrap();
        assert_eq!(got.len(), 200);
    }
}
