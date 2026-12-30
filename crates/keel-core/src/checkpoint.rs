//! Checkpoints: copies of the work tree that a turn can be taken back to.
//!
//! A checkpoint is taken before the first write of a turn, so the files a
//! command changed come back too, not only the ones an edit tool touched.
//! The copies are kept outside the user's own git state. keel-checkpoint has
//! the real one; the loop in keel-agent decides when.

use crate::ids::CheckpointId;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// How many names a line about what a restore left gives before it counts
/// the rest.
const NAMED: usize = 5;

/// What a restore changed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewindReport {
    /// Files written back to what they held.
    pub restored: Vec<PathBuf>,
    /// Files removed because they did not exist then.
    pub removed: Vec<PathBuf>,
    /// What the restore left as it is: files it could not put back or
    /// remove, what was made since that no copy holds, and, each with a slash
    /// at its end, the folders the checkpoint has no copy of (a repository
    /// inside the work tree, a folder that could not be read). The user is
    /// told: see [`RewindReport::told`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<PathBuf>,
    /// A checkpoint taken just before restoring, so that the restore itself
    /// can be taken back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<CheckpointId>,
}

impl RewindReport {
    /// What was left as it is: the files, then the folders.
    pub fn left(&self) -> (Vec<&Path>, Vec<&Path>) {
        self.skipped
            .iter()
            .map(PathBuf::as_path)
            .partition(|path| !is_folder(path))
    }

    /// What to tell the user of what was left: a line for the files and a
    /// line for the folders, each with its first few names. A name is as the
    /// disk has it, so whoever prints a line makes it safe to print first.
    pub fn told(&self) -> Vec<String> {
        let (files, folders) = self.left();
        let mut lines = Vec::new();
        match files.len() {
            0 => {}
            1 => lines.push(format!("left as it is: {}", names(&files))),
            _ => lines.push(format!("left as they are: {}", names(&files))),
        }
        match folders.len() {
            0 => {}
            1 => lines.push(format!(
                "left as it is, the checkpoint has no copy of it: {}",
                names(&folders)
            )),
            _ => lines.push(format!(
                "left as they are, the checkpoint has no copy of them: {}",
                names(&folders)
            )),
        }
        lines
    }
}

/// Whether a path of a report is a folder's: those end with a slash.
fn is_folder(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().ends_with(b"/")
}

/// The first few of `paths`, and how many more there are.
fn names(paths: &[&Path]) -> String {
    let shown: Vec<String> = paths
        .iter()
        .take(NAMED)
        .map(|path| path.display().to_string())
        .collect();
    match paths.len() - shown.len() {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

/// Why a checkpoint could not be taken or put back.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CheckpointError {
    #[error("no checkpoint {0}")]
    NotFound(String),
    #[error("git: {0}")]
    Git(String),
    #[error("checkpoint i/o: {0}")]
    Io(String),
}

impl From<std::io::Error> for CheckpointError {
    fn from(e: std::io::Error) -> Self {
        CheckpointError::Io(e.to_string())
    }
}

/// Keeps copies of one work tree.
#[async_trait]
pub trait Checkpointer: Send + Sync {
    /// False for one that keeps nothing because checkpoints are switched
    /// off. The loop then takes none and does not warn that a turn cannot be
    /// taken back, which it does when [`Checkpointer::take`] gives `None`.
    fn enabled(&self) -> bool {
        true
    }

    /// Copy the work tree as it is now. `Ok(None)` when the folder cannot be
    /// covered (too many files, no git to copy with); the caller says so once
    /// and goes on.
    async fn take(&self, label: &str) -> Result<Option<CheckpointId>, CheckpointError>;

    /// Put the work tree back to a checkpoint. Only files that differ are
    /// written, and only files the checkpoints know of are removed.
    async fn restore(&self, id: &CheckpointId) -> Result<RewindReport, CheckpointError>;

    /// What changed from `from` to `to`, as a unified diff; `to` absent means
    /// the work tree as it is now.
    async fn diff(
        &self,
        from: &CheckpointId,
        to: Option<&CheckpointId>,
    ) -> Result<String, CheckpointError>;
}

/// Takes none.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoCheckpoints;

#[async_trait]
impl Checkpointer for NoCheckpoints {
    fn enabled(&self) -> bool {
        false
    }

    async fn take(&self, _label: &str) -> Result<Option<CheckpointId>, CheckpointError> {
        Ok(None)
    }

    async fn restore(&self, id: &CheckpointId) -> Result<RewindReport, CheckpointError> {
        Err(CheckpointError::NotFound(id.to_string()))
    }

    async fn diff(
        &self,
        from: &CheckpointId,
        _to: Option<&CheckpointId>,
    ) -> Result<String, CheckpointError> {
        Err(CheckpointError::NotFound(from.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn no_checkpoints_takes_none_and_restores_none() {
        let none = NoCheckpoints;
        assert!(!none.enabled());
        assert_eq!(none.take("turn 1").await, Ok(None));
        let id = CheckpointId("abc".into());
        assert_eq!(
            none.restore(&id).await,
            Err(CheckpointError::NotFound("abc".into()))
        );
        assert!(none.diff(&id, None).await.is_err());
    }

    fn report(skipped: &[&str]) -> RewindReport {
        RewindReport {
            skipped: skipped.iter().map(PathBuf::from).collect(),
            ..RewindReport::default()
        }
    }

    #[test]
    fn a_report_that_left_nothing_tells_nothing() {
        let all_back = RewindReport {
            restored: vec!["a.txt".into()],
            removed: vec!["b.txt".into()],
            ..RewindReport::default()
        };
        assert!(all_back.told().is_empty());
        assert_eq!(all_back.left(), (Vec::new(), Vec::new()));
    }

    #[test]
    fn files_and_folders_that_were_left_are_told_apart() {
        let one = report(&["locked.txt", "inner/"]);
        assert_eq!(
            one.left(),
            (vec![Path::new("locked.txt")], vec![Path::new("inner/")])
        );
        assert_eq!(
            one.told(),
            [
                "left as it is: locked.txt",
                "left as it is, the checkpoint has no copy of it: inner/",
            ]
        );
        let more = report(&["a/inner/", "big.bin", "odd/", "sub/locked.txt"]);
        assert_eq!(
            more.told(),
            [
                "left as they are: big.bin, sub/locked.txt",
                "left as they are, the checkpoint has no copy of them: a/inner/, odd/",
            ]
        );
    }

    #[test]
    fn a_long_list_names_the_first_few_and_counts_the_rest() {
        let many = report(&["a", "b", "c", "d", "e", "f", "g", "only/"]);
        assert_eq!(
            many.told(),
            [
                "left as they are: a, b, c, d, e and 2 more",
                "left as it is, the checkpoint has no copy of it: only/",
            ]
        );
    }

    #[test]
    fn a_report_keeps_a_folders_slash_when_it_is_written_and_read() {
        let before = report(&["inner/", "locked.txt"]);
        let text = serde_json::to_string(&before).unwrap();
        let after: RewindReport = serde_json::from_str(&text).unwrap();
        assert_eq!(after, before);
        assert_eq!(after.left().1, [Path::new("inner/")]);
    }
}
