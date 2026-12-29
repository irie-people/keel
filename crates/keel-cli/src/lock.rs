//! One writer for a session: a lock file beside its log.
//!
//! Two keel processes that write to one session give its events the same
//! numbers and answer each other's open calls as interrupted. So whoever opens
//! a session to write takes its lock first and keeps it until the session
//! closes. The operating system frees the lock of a process that died.

use keel_core::SessionId;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// How often to look again when the file changed between opening and locking.
const TRIES: usize = 8;

/// Why a session could not be taken.
#[derive(Debug)]
pub enum LockError {
    /// Another keel has the session open; its process id, when the file says.
    Held(Option<u32>),
    Io(std::io::Error),
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LockError::Held(Some(pid)) if *pid == std::process::id() => {
                write!(f, "this keel already has it open")
            }
            LockError::Held(Some(pid)) => write!(f, "another keel (process {pid}) has it open"),
            LockError::Held(None) => write!(f, "another keel has it open"),
            LockError::Io(e) => write!(f, "cannot take its lock: {e}"),
        }
    }
}

/// The right to write to one session, held until dropped.
#[derive(Debug)]
pub struct SessionLock {
    file: File,
    path: PathBuf,
}

impl SessionLock {
    /// Take the lock of session `id`, whose log lies in `dir`. Never waits: a
    /// session someone else holds is an answer, not a queue.
    pub fn take(dir: &Path, id: &SessionId) -> Result<Self, LockError> {
        let path = dir.join(format!("{}.lock", id.as_str()));
        for _ in 0..TRIES {
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .map_err(LockError::Io)?;
            match file.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => return Err(LockError::Held(holder(&mut file))),
                Err(TryLockError::Error(e)) => return Err(LockError::Io(e)),
            }
            // A holder deletes the file as it lets go. Between the open and
            // the lock above it may have done so, and then this lock is on a
            // file nobody else will ever open: take the one at the path.
            if !still_there(&file, &path) {
                continue;
            }
            file.set_len(0).map_err(LockError::Io)?;
            write!(file, "{}", std::process::id()).map_err(LockError::Io)?;
            file.flush().map_err(LockError::Io)?;
            return Ok(Self { file, path });
        }
        Err(LockError::Io(std::io::Error::other(
            "the lock file kept changing",
        )))
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        // Deleted while still held: whoever opens the path next makes a new
        // file, and whoever opened this one finds it is no longer at the path.
        let _ = std::fs::remove_file(&self.path);
        let _ = self.file.unlock();
    }
}

/// The process id a lock file names.
fn holder(file: &mut File) -> Option<u32> {
    let mut text = String::new();
    file.seek(SeekFrom::Start(0)).ok()?;
    file.take(32).read_to_string(&mut text).ok()?;
    text.trim().parse().ok()
}

/// Whether the open `file` is the one `path` names now.
#[cfg(unix)]
fn still_there(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (file.metadata(), std::fs::metadata(path)) {
        (Ok(open), Ok(named)) => open.dev() == named.dev() && open.ino() == named.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn still_there(_file: &File, path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_taker_is_told_who_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let id = SessionId::new();
        let first = SessionLock::take(dir.path(), &id).unwrap();
        match SessionLock::take(dir.path(), &id) {
            Err(LockError::Held(pid)) => assert_eq!(pid, Some(std::process::id())),
            other => panic!("expected a held lock, got {other:?}"),
        }
        drop(first);
        SessionLock::take(dir.path(), &id).unwrap();
    }

    #[test]
    fn letting_go_removes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let id = SessionId::new();
        let path = dir.path().join(format!("{}.lock", id.as_str()));
        let lock = SessionLock::take(dir.path(), &id).unwrap();
        assert!(path.is_file());
        drop(lock);
        assert!(!path.exists());
    }

    #[test]
    fn a_lock_left_by_a_dead_process_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let id = SessionId::new();
        let path = dir.path().join(format!("{}.lock", id.as_str()));
        std::fs::write(&path, "4242").unwrap();
        let lock = SessionLock::take(dir.path(), &id).unwrap();
        let pid = std::fs::read_to_string(&path).unwrap();
        assert_eq!(pid, std::process::id().to_string());
        drop(lock);
    }

    #[test]
    fn two_sessions_do_not_share_a_lock() {
        let dir = tempfile::tempdir().unwrap();
        let one = SessionLock::take(dir.path(), &SessionId::new()).unwrap();
        let two = SessionLock::take(dir.path(), &SessionId::new()).unwrap();
        drop((one, two));
    }

    #[test]
    fn the_message_names_the_holder() {
        assert_eq!(
            LockError::Held(Some(1)).to_string(),
            "another keel (process 1) has it open"
        );
        assert_eq!(
            LockError::Held(Some(std::process::id())).to_string(),
            "this keel already has it open"
        );
    }
}
