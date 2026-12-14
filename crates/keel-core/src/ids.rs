//! Identifiers.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Sequence number of a persisted event within one session. The first event is 1.
/// Ephemeral events carry the seq of the last persisted event before them.
pub type Seq = u64;

/// Why a string is not an id.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a valid id: {0:?} (1 to 64 ASCII letters, digits, '-' or '_')")]
pub struct InvalidId(pub String);

/// A session's id: a UUID v7 string, so ids sort by creation time.
///
/// Ids name files and directories in the store, so one only ever holds ASCII
/// letters, digits, `-` and `_`: an id read from a flag, a file name or a URL
/// cannot name a path outside the sessions directory.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionId(String);

impl SessionId {
    pub const MAX_LEN: usize = 64;

    /// A fresh, time-ordered id.
    pub fn new() -> Self {
        Self(uuid::Uuid::now_v7().to_string())
    }

    /// Check and wrap an id read from outside (a file name, a flag, a URL...).
    pub fn parse(s: &str) -> Result<Self, InvalidId> {
        check_id(s)?;
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The last 8 characters: the random part of a UUID v7, good for display
    /// and for prefix-free matching (`keel --resume 3f9a2c1b`). Ids are ASCII,
    /// so the cut always falls on a character boundary.
    pub fn short(&self) -> &str {
        let n = self.0.len();
        &self.0[n.saturating_sub(8)..]
    }
}

fn check_id(s: &str) -> Result<(), InvalidId> {
    let ok = !s.is_empty()
        && s.len() <= SessionId::MAX_LEN
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(InvalidId(s.to_string()))
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for SessionId {
    type Err = InvalidId;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for SessionId {
    type Error = InvalidId;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        check_id(&s)?;
        Ok(Self(s))
    }
}

impl From<SessionId> for String {
    fn from(id: SessionId) -> String {
        id.0
    }
}

impl AsRef<str> for SessionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A checkpoint's id, as the checkpointer chose it (a git commit sha, a
/// snapshot directory name...). Opaque to everyone else.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CheckpointId(pub String);

impl fmt::Display for CheckpointId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_ordered() {
        let a = SessionId::new();
        let b = SessionId::new();
        assert_ne!(a, b);
        assert!(a < b, "v7 ids sort by time");
        assert_eq!(a.short().len(), 8);
        assert_eq!(a.as_str().len(), 36);
        assert!(
            SessionId::parse(a.as_str()).is_ok(),
            "our own ids pass the check"
        );
    }

    #[test]
    fn serde_is_a_plain_string() {
        let id = SessionId::parse("abc").unwrap();
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"abc\"");
        let back: SessionId = serde_json::from_str("\"abc\"").unwrap();
        assert_eq!(back, id);
        assert!(
            serde_json::from_str::<SessionId>("\"../x\"").is_err(),
            "deserializing checks too"
        );
    }

    #[test]
    fn rejects_anything_that_is_not_a_file_name() {
        for bad in ["", "../etc", "a/b", "caf\u{e9}", "a b", &"x".repeat(65)] {
            assert!(SessionId::parse(bad).is_err(), "{bad:?} should be refused");
            assert!(bad.parse::<SessionId>().is_err());
        }
        for good in [
            "abc",
            "A-1_b",
            &"x".repeat(64),
            "0193e6b2-5c3e-7d4a-9f1b-2c3d4e5f6a7b",
        ] {
            assert!(SessionId::parse(good).is_ok(), "{good:?} should pass");
        }
    }

    #[test]
    fn short_of_a_short_id_is_the_whole_id() {
        assert_eq!(SessionId::parse("ab").unwrap().short(), "ab");
    }
}
