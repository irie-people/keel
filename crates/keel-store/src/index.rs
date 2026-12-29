//! Full-text search over the logs, through a SQLite (FTS5) file beside them.
//!
//! The file is a cache. It is brought up to date when a search asks, each log
//! read on from where it was left, and rebuilt when it is missing, broken or
//! of another layout.

mod text;

#[cfg(test)]
mod tests;

use crate::parse_meta;
use keel_core::event::{Event, EventKind};
use keel_core::ids::SessionId;
use keel_core::store::SearchHit;
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The layout of the tables. It is part of the file names, so that an older
/// and a newer keel sharing the folder each keep their own.
const LAYOUT: i64 = 1;
/// How long a search waits for another process before it answers from the
/// index as it is.
const BUSY: Duration = Duration::from_millis(250);
/// The tries for the lock file, spread over less than [`BUSY`].
const TRIES: u32 = 10;

fn index_path(dir: &Path) -> PathBuf {
    dir.join(format!("index-v{LAYOUT}.sqlite"))
}

fn lock_path(dir: &Path) -> PathBuf {
    dir.join(format!("index-v{LAYOUT}.lock"))
}

const SCHEMA: &str = "
CREATE TABLE logs (session TEXT PRIMARY KEY, offset INTEGER NOT NULL,
                   seen INTEGER NOT NULL, title TEXT);
CREATE VIRTUAL TABLE entries USING fts5(body, session UNINDEXED, seq UNINDEXED,
    at UNINDEXED, tokenize = 'unicode61 remove_diacritics 2');
";

#[derive(Debug, thiserror::Error)]
pub(crate) enum IndexError {
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("not the tables of layout {LAYOUT} (marked {0})")]
    Layout(i64),
    #[error("{0} has no session header")]
    Header(PathBuf),
}

impl IndexError {
    fn code(&self) -> Option<ErrorCode> {
        match self {
            IndexError::Sql(e) => e.sqlite_error_code(),
            _ => None,
        }
    }

    /// Someone else holds it: nothing wrong with the file.
    fn is_busy(&self) -> bool {
        matches!(
            self.code(),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
        )
    }

    fn is_broken(&self) -> bool {
        matches!(
            self.code(),
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
        )
    }
}

pub(crate) fn search(dir: &Path, query: &str, limit: usize) -> Result<Vec<SearchHit>, IndexError> {
    let Some(query) = text::as_words(query) else {
        return Ok(Vec::new());
    };
    // One process at a time catches up, so none indexes a line twice or
    // removes a file another is building. Released when the file is closed.
    let Some(_lock) = lock(dir) else {
        return Ok(as_it_is(dir, &query, limit));
    };
    match attempt(dir, &query, limit) {
        // Damage that only shows once a page is read.
        Err(e) if e.is_broken() => {
            tracing::warn!("search index is broken, building it again: {e}");
            remove(dir);
            attempt(dir, &query, limit)
        }
        Err(e) if e.is_busy() => Ok(as_it_is(dir, &query, limit)),
        result => result,
    }
}

/// The lock file, held. `None` when another process keeps it (it may be
/// suspended, so there is no waiting for it) or it cannot be had.
fn lock(dir: &Path) -> Option<File> {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(lock_path(dir))
        .inspect_err(|e| tracing::warn!("search index: no lock file: {e}"))
        .ok()?;
    for _ in 0..TRIES {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(TryLockError::WouldBlock) => std::thread::sleep(BUSY / (TRIES + 1)),
            Err(TryLockError::Error(e)) => {
                tracing::warn!("search index: cannot lock: {e}");
                return None;
            }
        }
    }
    None
}

/// What the index says now, neither brought up to date nor repaired: nothing
/// when there is none yet or it cannot be read.
fn as_it_is(dir: &Path, query: &str, limit: usize) -> Vec<SearchHit> {
    let read = || {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(index_path(dir), flags)?;
        db.busy_timeout(BUSY)?;
        query_hits(&db, query, limit)
    };
    read().unwrap_or_else(|e| {
        tracing::warn!("search index not read: {e}");
        Vec::new()
    })
}

fn attempt(dir: &Path, query: &str, limit: usize) -> Result<Vec<SearchHit>, IndexError> {
    let mut db = open(dir)?;
    if let Err(e) = catch_up(&mut db, dir) {
        if e.is_broken() {
            return Err(e);
        }
        tracing::warn!("search index not brought up to date: {e}");
    }
    query_hits(&db, query, limit)
}

/// Open the index, building it when there is none. The file is removed only
/// when SQLite says it is broken or it has another layout; any other failure
/// says nothing against it.
fn open(dir: &Path) -> Result<Connection, IndexError> {
    let path = index_path(dir);
    // A journal left by a deleted file must not be replayed into a new one.
    if matches!(path.try_exists(), Ok(false)) {
        remove(dir);
    }
    match try_open(&path) {
        Err(e) if e.is_broken() || matches!(e, IndexError::Layout(_)) => {
            tracing::warn!("search index cannot be used, building it again: {e}");
            remove(dir);
            try_open(&path)
        }
        result => result,
    }
}

fn try_open(path: &Path) -> Result<Connection, IndexError> {
    let mut db = Connection::open(path)?;
    db.busy_timeout(BUSY)?;
    // Readers go on while one process writes.
    db.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != LAYOUT {
        let tables: i64 = db.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))?;
        if version != 0 || tables != 0 {
            return Err(IndexError::Layout(version));
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        tx.pragma_update(None, "user_version", LAYOUT)?;
        tx.commit()?;
    }
    let tables: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name IN ('logs', 'entries')",
        [],
        |r| r.get(0),
    )?;
    if tables != 2 {
        return Err(IndexError::Layout(version));
    }
    Ok(db)
}

fn remove(dir: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let mut path = index_path(dir).into_os_string();
        path.push(suffix);
        let path = PathBuf::from(path);
        if let Err(e) = fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("cannot remove {}: {e}", path.display());
        }
    }
}

/// Read what every log has gained, and forget logs that are gone.
fn catch_up(db: &mut Connection, dir: &Path) -> Result<(), IndexError> {
    let mut known: HashMap<String, u64> = db
        .prepare("SELECT session, seen FROM logs")?
        .query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?
        .collect::<Result<_, _>>()?;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(id) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| SessionId::parse(s).ok())
        else {
            continue;
        };
        let seen = known.remove(id.as_str());
        let size = match fs::metadata(&path) {
            Ok(m) => m.len(),
            Err(e) => {
                tracing::warn!("not indexing {}: {e}", path.display());
                continue;
            }
        };
        if seen == Some(size) {
            continue;
        }
        match index_log(db, &path, &id) {
            // Every other log would fail the same way.
            Err(e) if e.is_broken() || e.is_busy() => return Err(e),
            Err(e) => tracing::warn!("not indexing {}: {e}", path.display()),
            Ok(()) => {}
        }
    }
    for gone in known.keys() {
        db.execute("DELETE FROM entries WHERE session = ?1", [gone])?;
        db.execute("DELETE FROM logs WHERE session = ?1", [gone])?;
    }
    Ok(())
}

/// Index one log from where it was left, in one transaction.
fn index_log(db: &mut Connection, path: &Path, id: &SessionId) -> Result<(), IndexError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (mut offset, mut title) = tx
        .query_row(
            "SELECT offset, title FROM logs WHERE session = ?1",
            [id.as_str()],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
        .unwrap_or((0, None));
    let mut file = File::open(path)?;
    // The offset is only good if it still ends a line.
    if offset > 0 && !ends_line(&mut file, offset)? {
        tx.execute("DELETE FROM entries WHERE session = ?1", [id.as_str()])?;
        offset = 0;
    }
    let mut new = Vec::new();
    file.seek(SeekFrom::Start(offset))?;
    file.read_to_end(&mut new)?;

    // `done` stops after the last good line: a torn or half-written tail is
    // read again once the log has grown.
    let (mut at, mut done) = (0, 0);
    for line in new.split_inclusive(|&b| b == b'\n') {
        let Some(json) = line.strip_suffix(b"\n") else {
            break;
        };
        let header = offset == 0 && at == 0;
        at += line.len();
        if header {
            let meta = parse_meta(path, &String::from_utf8_lossy(json))
                .map_err(|_| IndexError::Header(path.to_path_buf()))?;
            title = meta.title;
            done = at;
            continue;
        }
        let event: Event = match serde_json::from_slice(json) {
            Ok(event) => event,
            Err(e) => {
                tracing::warn!("not indexing a line of {}: {e}", path.display());
                continue;
            }
        };
        done = at;
        if let EventKind::Title { title: new_title } = &event.kind {
            title = Some(new_title.clone());
        }
        let body = text::of(&event);
        if !body.is_empty() {
            tx.execute(
                "INSERT INTO entries (body, session, seq, at) VALUES (?1, ?2, ?3, ?4)",
                params![
                    body,
                    id.as_str(),
                    event.seq as i64,
                    event.ts.as_microsecond()
                ],
            )?;
        }
    }
    tx.execute(
        "INSERT OR REPLACE INTO logs (session, offset, seen, title) VALUES (?1, ?2, ?3, ?4)",
        params![
            id.as_str(),
            (offset + done as u64) as i64,
            (offset + new.len() as u64) as i64,
            title
        ],
    )?;
    tx.commit()?;
    Ok(())
}

fn ends_line(file: &mut File, offset: u64) -> std::io::Result<bool> {
    let mut byte = [0];
    file.seek(SeekFrom::Start(offset - 1))?;
    Ok(file.read(&mut byte)? == 1 && byte[0] == b'\n')
}

fn query_hits(db: &Connection, query: &str, limit: usize) -> Result<Vec<SearchHit>, IndexError> {
    let mut statement = db.prepare(
        "SELECT entries.session, entries.seq, snippet(entries, 0, '', '', '…', 16), logs.title
         FROM entries LEFT JOIN logs ON logs.session = entries.session
         WHERE entries MATCH ?1
         ORDER BY bm25(entries), entries.at DESC, entries.rowid DESC
         LIMIT ?2",
    )?;
    let rows = statement.query_map(
        params![query, i64::try_from(limit).unwrap_or(i64::MAX)],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        },
    )?;
    let mut hits = Vec::new();
    for row in rows {
        let (session, seq, snippet, title) = row?;
        let Ok(id) = SessionId::parse(&session) else {
            continue;
        };
        hits.push(SearchHit {
            id,
            seq: seq as u64,
            snippet: snippet.split_whitespace().collect::<Vec<_>>().join(" "),
            title,
        });
    }
    Ok(hits)
}
