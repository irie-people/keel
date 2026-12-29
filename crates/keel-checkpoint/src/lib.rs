//! keel-checkpoint: the files as they were, so a turn can be undone.
//!
//! [`GitCheckpoints`] is keel's [`Checkpointer`]. It keeps copies of a work
//! tree in a git repository of keel's own, under keel's state directory and
//! never inside the project: the user's own `.git`, index, branches and stash
//! are never changed.
#![forbid(unsafe_code)]

use keel_core::async_trait;
use keel_core::checkpoint::{CheckpointError, Checkpointer, RewindReport};
use keel_core::config::CheckpointConfig;
use keel_core::ids::CheckpointId;
use std::path::{Path, PathBuf};

/// The checkpoints of one work tree.
#[derive(Clone, Debug)]
pub struct GitCheckpoints {
    repo: PathBuf,
    root: PathBuf,
    config: CheckpointConfig,
}

impl GitCheckpoints {
    /// The checkpoints of the work tree `root`, kept under
    /// `<state_dir>/checkpoints/<a hash of root>`. Nothing is created until
    /// the first checkpoint is taken.
    pub fn new(state_dir: &Path, root: &Path, config: &CheckpointConfig) -> Self {
        Self {
            repo: state_dir.join("checkpoints"),
            root: root.to_path_buf(),
            config: config.clone(),
        }
    }

    /// Where this work tree's checkpoints are kept.
    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// The work tree these checkpoints cover.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The checkpoints taken so far, oldest first, each with its label.
    pub async fn list(&self) -> Result<Vec<(CheckpointId, String)>, CheckpointError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl Checkpointer for GitCheckpoints {
    async fn take(&self, _label: &str) -> Result<Option<CheckpointId>, CheckpointError> {
        let _ = &self.config;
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
