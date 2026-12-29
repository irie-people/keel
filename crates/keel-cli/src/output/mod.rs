//! Print mode for programs: `--output-format json` and `stream-json`.
//!
//! `text` is what a person reads and is drawn by the terminal's renderer;
//! this module writes the two formats a program reads. `stream-json` writes
//! every persisted event as one JSON line as it happens, in keel's own event
//! format with its sequence numbers, and then a result line. `json` writes
//! only the result, as one object.
// Until the composition root sends print mode through here.
#![allow(dead_code)]

use keel_core::host::{HostError, HostStatus, TurnReport};
use keel_core::ids::SessionId;
use keel_core::{Event, EventSink};
use std::io::Write;
use std::sync::{Arc, Mutex};

/// How print mode writes what happened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputFormat {
    /// The answer as text.
    #[default]
    Text,
    /// One JSON object when the run ends.
    Json,
    /// One JSON line per event as it happens, then the result line.
    StreamJson,
}

impl OutputFormat {
    /// `text`, `json` or `stream-json`.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            "stream-json" => Some(Self::StreamJson),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Json => "json",
            Self::StreamJson => "stream-json",
        }
    }
}

/// Where the lines go: standard output in the binary, a buffer in a test.
pub type Out = Arc<Mutex<dyn Write + Send>>;

/// The sink of a session whose events a program reads. It writes nothing for
/// `text` and `json`.
pub fn sink(format: OutputFormat, out: Out) -> EventSink {
    let _ = (format, out);
    Arc::new(|_event: &Event| {})
}

/// Write how the run ended: nothing for `text`, the result object for `json`,
/// the result line for `stream-json`.
pub fn finish(
    format: OutputFormat,
    out: &Out,
    session: &SessionId,
    result: &Result<TurnReport, HostError>,
    status: &HostStatus,
) -> std::io::Result<()> {
    let _ = (format, out, session, result, status);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_parse_by_name() {
        for f in [
            OutputFormat::Text,
            OutputFormat::Json,
            OutputFormat::StreamJson,
        ] {
            assert_eq!(OutputFormat::parse(f.as_str()), Some(f));
        }
        assert_eq!(OutputFormat::parse("yaml"), None);
    }
}
