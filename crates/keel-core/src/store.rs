//! The session store: where a session's events are kept and read back.

use crate::event::Event;
use crate::ids::SessionId;
use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// What is known about a session without reading its events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: SessionId,
    pub cwd: PathBuf,
    /// The model spec the session started with (`anthropic/claude-opus-5-6`).
    pub model: String,
    pub created_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub keel_version: String,
}

impl SessionMeta {
    /// A new session, created now.
    pub fn new(cwd: impl Into<PathBuf>, model: impl Into<String>) -> Self {
        Self {
            id: SessionId::new(),
            cwd: cwd.into(),
            model: model.into(),
            created_at: Timestamp::now(),
            title: None,
            keel_version: crate::VERSION.to_string(),
        }
    }
}

/// Why the store failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("no session {0}")]
    NotFound(String),
    #[error("session store i/o: {0}")]
    Io(String),
    #[error("corrupt session log {path}: {message}")]
    Corrupt { path: String, message: String },
}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e.to_string())
    }
}

/// Keeps sessions. Events are appended in order and read back whole.
#[async_trait]
pub trait SessionStore: Send + Sync {
    async fn create(&self, meta: &SessionMeta) -> Result<(), StoreError>;

    /// Append persisted events (the caller filters out ephemeral ones).
    async fn append(&self, id: &SessionId, events: &[Event]) -> Result<(), StoreError>;

    async fn load(&self, id: &SessionId) -> Result<(SessionMeta, Vec<Event>), StoreError>;

    /// Every session, newest first.
    async fn list(&self) -> Result<Vec<SessionMeta>, StoreError>;

    /// The newest session started in `cwd`, if any.
    async fn latest(&self, cwd: &Path) -> Result<Option<SessionMeta>, StoreError> {
        Ok(self.list().await?.into_iter().find(|m| m.cwd == cwd))
    }

    /// A session whose id ends with `prefix_or_suffix` or equals it, when
    /// exactly one does (`--resume 3f9a2c1b`).
    async fn find(&self, needle: &str) -> Result<SessionMeta, StoreError> {
        let all = self.list().await?;
        if let Some(exact) = all.iter().find(|m| m.id.as_str() == needle) {
            return Ok(exact.clone());
        }
        let mut hits = all
            .into_iter()
            .filter(|m| m.id.as_str().ends_with(needle) || m.id.as_str().starts_with(needle));
        match (hits.next(), hits.next()) {
            (Some(one), None) => Ok(one),
            (Some(_), Some(_)) => Err(StoreError::NotFound(format!(
                "{needle} matches more than one session"
            ))),
            (None, _) => Err(StoreError::NotFound(needle.to_string())),
        }
    }

    /// The path of the session's log, when it lives in a file (for hooks).
    fn transcript_path(&self, _id: &SessionId) -> Option<PathBuf> {
        None
    }
}
