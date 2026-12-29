//! Which revision of the protocol to speak with a server.

use super::error::McpError;
use serde_json::{Value, json};

/// The revision without a handshake that keel speaks.
pub(crate) const MODERN: &str = "2026-07-28";
/// The newest revision that opens with `initialize`.
pub(crate) const LATEST: &str = "2025-11-25";
/// The revisions that open with `initialize`, newest first.
pub(crate) const LEGACY: [&str; 4] = [LATEST, "2025-06-18", "2025-03-26", "2024-11-05"];

pub(super) const HEADER_MISMATCH: i64 = -32020;
const MISSING_CAPABILITY: i64 = -32021;
const UNSUPPORTED_VERSION: i64 = -32022;

/// What was agreed with the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Session {
    /// Whether the version is one without a handshake.
    pub modern: bool,
    pub version: String,
    /// Whether the server says when its tools change.
    pub list_changed: bool,
}

/// What the answer to `server/discover` tells.
pub(super) enum Verdict {
    Modern(Session),
    /// Open with `initialize`, offering this version.
    Legacy(&'static str),
    Fail(McpError),
}

/// Read the answer to `server/discover`. Only an error the current revision
/// defines shows a server that speaks it; any other means an older one.
pub(super) fn judge(answer: Result<Value, McpError>) -> Verdict {
    let error = match answer {
        Ok(found) => {
            return match versions(found.get("supportedVersions")) {
                Some(supported) => choose(&supported, list_changed(&found)),
                None => Verdict::Legacy(LATEST),
            };
        }
        Err(error) => error,
    };
    match (&error, error.rpc()) {
        (_, Some(rpc)) if rpc.code == UNSUPPORTED_VERSION => {
            let supported = rpc.data.as_ref().and_then(|d| versions(d.get("supported")));
            match supported {
                // It refused the version it names; asking again changes nothing.
                Some(supported) if !supported.iter().any(|v| v == MODERN) => {
                    choose(&supported, false)
                }
                _ => Verdict::Fail(error),
            }
        }
        (_, Some(rpc)) if matches!(rpc.code, HEADER_MISMATCH | MISSING_CAPABILITY) => {
            Verdict::Fail(error)
        }
        (McpError::Answer(_) | McpError::Status { .. } | McpError::Protocol(_), _) => {
            Verdict::Legacy(LATEST)
        }
        _ => Verdict::Fail(error),
    }
}

/// The version to speak with a server that lists `supported`.
fn choose(supported: &[String], list_changed: bool) -> Verdict {
    if supported.iter().any(|v| v == MODERN) {
        return Verdict::Modern(Session {
            modern: true,
            version: MODERN.to_string(),
            list_changed,
        });
    }
    match LEGACY.iter().find(|v| supported.iter().any(|s| s == *v)) {
        Some(version) => Verdict::Legacy(version),
        None => {
            let supported: Vec<&str> = supported.iter().map(String::as_str).collect();
            Verdict::Fail(no_common_version(&supported))
        }
    }
}

fn versions(listed: Option<&Value>) -> Option<Vec<String>> {
    let listed = listed?.as_array()?;
    Some(
        listed
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
    )
}

pub(super) fn no_common_version(theirs: &[&str]) -> McpError {
    McpError::Protocol(format!(
        "the server speaks MCP {}, and keel speaks {MODERN} and {}",
        theirs.join(", "),
        LEGACY.join(", ")
    ))
}

pub(super) fn list_changed(opened: &Value) -> bool {
    opened
        .pointer("/capabilities/tools/listChanged")
        .is_some_and(|v| v == &json!(true))
}
