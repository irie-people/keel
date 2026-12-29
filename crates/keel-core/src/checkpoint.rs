//! Checkpoints: copies of the work tree that a turn can be taken back to.
//!
//! A checkpoint is taken before the first write of a turn, so the files a
//! command changed come back too, not only the ones an edit tool touched.
//! The copies are kept outside the user's own git state. keel-checkpoint has
//! the real one; the loop in keel-agent decides when.

use crate::ids::CheckpointId;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// What a restore changed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewindReport {
    /// Files written back to what they held.
    pub restored: Vec<PathBuf>,
    /// Files removed because they did not exist then.
    pub removed: Vec<PathBuf>,
    /// Files the checkpoint holds, or that were made since, which could not
    /// be put back or removed: the user is told about each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<PathBuf>,
    /// A checkpoint taken just before restoring, so that the restore itself
    /// can be taken back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<CheckpointId>,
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
}
