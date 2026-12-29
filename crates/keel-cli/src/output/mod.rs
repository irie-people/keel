//! Print mode for programs: `--output-format json` and `stream-json`.
//!
//! `text` is what a person reads and is drawn by the terminal's renderer;
//! this module writes the two formats a program reads. `stream-json` writes
//! every persisted event as one JSON line as it happens, in keel's own event
//! format with its sequence numbers, and then a result line. `json` writes
//! only the result, as one object on one line. Standard output carries
//! nothing else; what keel has to say to a person goes to standard error.

use keel_core::event::{EventKind, TurnEnd};
use keel_core::host::{HostStatus, TurnReport};
use keel_core::ids::SessionId;
use keel_core::{Event, EventSink};
use keel_tui::theme::clean;
use serde_json::{Map, Value, json};
use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};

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

/// A run whose output a program reads.
pub struct Program {
    format: OutputFormat,
    out: Out,
    err: Out,
    /// The last error the session told of, for the result.
    error: Mutex<Option<String>>,
}

impl Program {
    pub fn new(format: OutputFormat, out: Out, err: Out) -> Arc<Self> {
        Arc::new(Self {
            format,
            out,
            err,
            error: Mutex::new(None),
        })
    }

    /// The sink to give the session.
    pub fn sink(self: &Arc<Self>) -> EventSink {
        let program = self.clone();
        Arc::new(move |event: &Event| program.take(event))
    }

    fn take(&self, event: &Event) {
        match &event.kind {
            // For a person: a program's output has no place for it.
            EventKind::Warning { text } => {
                line(&self.err, &format!("keel: {}", clean(text)));
                return;
            }
            EventKind::Error { message, .. } => {
                *self.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(message.clone());
            }
            _ => {}
        }
        if self.format == OutputFormat::StreamJson && !event.is_ephemeral() {
            match serde_json::to_string(event) {
                Ok(json) => line(&self.out, &json),
                Err(e) => tracing::warn!("an event could not be written as JSON: {e}"),
            }
        }
    }

    /// Write how the run ended: one line, the last. `session` and `status`
    /// are absent when the session could not be opened.
    pub fn finish(
        &self,
        session: Option<&SessionId>,
        result: &Result<TurnReport, String>,
        status: Option<&HostStatus>,
    ) {
        let error = self
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let value = result_value(session, result, status, error);
        line(&self.out, &value.to_string());
    }
}

/// One line, flushed, so that a reader on a pipe has it at once.
fn line(out: &Out, text: &str) {
    let mut out = out.lock().unwrap_or_else(PoisonError::into_inner);
    // When the reader went away there is no one left to tell.
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}

/// The result: how the turn ended, what the model said last, and what it
/// took. Money is a decimal string of dollars, or null where the price is
/// not known.
fn result_value(
    session: Option<&SessionId>,
    result: &Result<TurnReport, String>,
    status: Option<&HostStatus>,
    last_error: Option<String>,
) -> Value {
    let mut map = Map::new();
    map.insert("kind".into(), json!("result"));
    map.insert("session".into(), json!(session.map(SessionId::as_str)));
    match result {
        Ok(report) => {
            let failed = report.reason != TurnEnd::Completed;
            map.insert("reason".into(), json!(report.reason));
            map.insert("is_error".into(), json!(failed));
            map.insert("result".into(), json!(report.text));
            map.insert("usage".into(), json!(report.usage));
            map.insert("cost".into(), json!(report.cost));
            map.insert("model_calls".into(), json!(report.model_calls));
            if let Some(error) = last_error.filter(|_| failed) {
                map.insert("error".into(), json!(error));
            }
        }
        Err(why) => {
            map.insert("reason".into(), json!(TurnEnd::Error));
            map.insert("is_error".into(), json!(true));
            map.insert("result".into(), json!(""));
            map.insert("error".into(), json!(why));
        }
    }
    if let Some(status) = status {
        map.insert("model".into(), json!(status.model));
        map.insert("mode".into(), json!(status.mode.to_string()));
        map.insert("turns".into(), json!(status.turns));
        map.insert("session_usage".into(), json!(status.usage));
        map.insert("session_cost".into(), json!(status.cost));
        map.insert("context_tokens".into(), json!(status.used_tokens));
        map.insert("context_window".into(), json!(status.window));
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::Usd;
    use keel_core::provider::Usage;

    fn buffer() -> (Arc<Mutex<Vec<u8>>>, Out) {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let out: Out = buffer.clone();
        (buffer, out)
    }

    fn text(buffer: &Arc<Mutex<Vec<u8>>>) -> String {
        String::from_utf8_lossy(&buffer.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }

    fn report(reason: TurnEnd) -> TurnReport {
        TurnReport {
            reason,
            text: "done".to_string(),
            usage: Usage {
                input_tokens: 10,
                output_tokens: 2,
                ..Usage::default()
            },
            cost: Some(Usd::from_micros(1_500)),
            model_calls: 1,
        }
    }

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

    #[test]
    fn stream_json_is_the_kept_events_then_the_result() {
        let (out, to_out) = buffer();
        let (err, to_err) = buffer();
        let program = Program::new(OutputFormat::StreamJson, to_out, to_err);
        let sink = program.sink();
        sink(&Event::new(1, EventKind::TurnStarted));
        sink(&Event::new(
            0,
            EventKind::TextDelta {
                text: "do".to_string(),
            },
        ));
        sink(&Event::new(
            0,
            EventKind::Warning {
                text: "mind \x1b[2Jthis".to_string(),
            },
        ));
        let id = SessionId::new();
        program.finish(Some(&id), &Ok(report(TurnEnd::Completed)), None);

        let written = text(&out);
        let lines: Vec<Value> = written
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or(Value::Null))
            .collect();
        assert_eq!(lines.len(), 2, "{written}");
        assert_eq!(lines[0]["kind"], "turn_started");
        assert_eq!(lines[0]["seq"], 1);
        assert_eq!(lines[1]["kind"], "result");
        assert_eq!(lines[1]["session"], id.as_str());
        assert_eq!(lines[1]["reason"], "completed");
        assert_eq!(lines[1]["is_error"], false);
        assert_eq!(lines[1]["result"], "done");
        assert_eq!(lines[1]["usage"]["input_tokens"], 10);
        // Money is written to the millionth of a dollar, as it is counted.
        assert_eq!(lines[1]["cost"], "0.001500");
        assert_eq!(text(&err), "keel: mind ␛[2Jthis\n");
    }

    #[test]
    fn json_is_one_object_and_names_what_went_wrong() {
        let (out, to_out) = buffer();
        let (_err, to_err) = buffer();
        let program = Program::new(OutputFormat::Json, to_out, to_err);
        let sink = program.sink();
        sink(&Event::new(1, EventKind::TurnStarted));
        sink(&Event::new(
            2,
            EventKind::Error {
                message: "the model went away".to_string(),
                fatal: true,
            },
        ));
        let status = HostStatus {
            model: "ollama/qwen3:4b".to_string(),
            turns: 1,
            ..HostStatus::default()
        };
        program.finish(
            Some(&SessionId::new()),
            &Ok(report(TurnEnd::Error)),
            Some(&status),
        );
        let written = text(&out);
        assert_eq!(written.lines().count(), 1, "{written}");
        let value: Value = serde_json::from_str(written.trim()).unwrap_or(Value::Null);
        assert_eq!(value["reason"], "error");
        assert_eq!(value["is_error"], true);
        assert_eq!(value["error"], "the model went away");
        assert_eq!(value["model"], "ollama/qwen3:4b");
        assert_eq!(value["turns"], 1);
    }

    #[test]
    fn a_session_that_did_not_open_still_gets_a_result() {
        let (out, to_out) = buffer();
        let (_err, to_err) = buffer();
        let program = Program::new(OutputFormat::Json, to_out, to_err);
        program.finish(None, &Err("no session abc".to_string()), None);
        let value: Value = serde_json::from_str(text(&out).trim()).unwrap_or(Value::Null);
        assert_eq!(value["session"], Value::Null);
        assert_eq!(value["is_error"], true);
        assert_eq!(value["error"], "no session abc");
    }
}
