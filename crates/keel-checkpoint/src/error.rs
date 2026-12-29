//! What can go wrong, told apart once.

use keel_core::checkpoint::CheckpointError;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// There is no `git` to run. `take` turns this into "no checkpoint".
    #[error("no git program found")]
    NoGit,
    #[error("no checkpoint {0}")]
    NotFound(String),
    #[error("{0}")]
    Git(String),
    /// A git that had to be stopped.
    #[error("git {0} took more than {1} seconds and was stopped")]
    Slow(String, u64),
    #[error("{0}")]
    Io(String),
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

impl From<Error> for CheckpointError {
    fn from(e: Error) -> Self {
        match e {
            Error::NoGit | Error::Slow(..) => CheckpointError::Git(e.to_string()),
            Error::NotFound(id) => CheckpointError::NotFound(id),
            Error::Git(text) => CheckpointError::Git(text),
            Error::Io(text) => CheckpointError::Io(text),
        }
    }
}
