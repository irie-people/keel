//! The event-sourced session log.
//!
//! Everything that happens in a session is an [`Event`]. Persisted kinds go to
//! the store and rebuild the transcript on resume; ephemeral kinds (streamed
//! text, progress) are shown and dropped. `seq` counts persisted events from 1;
//! an ephemeral event carries the seq of the last persisted one before it.

use crate::ids::Seq;
use crate::message::Message;
use crate::money::Usd;
use crate::permission::{Approval, PermissionMode, PermissionRequest};
use crate::provider::{ModelResponse, Usage};
use crate::store::SessionMeta;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One thing that happened.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub seq: Seq,
    pub ts: Timestamp,
    #[serde(flatten)]
    pub kind: EventKind,
}

impl Event {
    /// An event stamped now.
    pub fn new(seq: Seq, kind: EventKind) -> Self {
        Self {
            seq,
            ts: Timestamp::now(),
            kind,
        }
    }

    pub fn is_ephemeral(&self) -> bool {
        self.kind.is_ephemeral()
    }
}

/// Where a user message came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputOrigin {
    /// Typed or pasted at the prompt.
    #[default]
    Terminal,
    /// The task given on the command line.
    Argument,
    /// Sent by the loop itself (a continuation after `max_tokens`).
    Loop,
    /// Sent by another program (a host, a hook).
    Host,
}

/// How a turn ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEnd {
    /// The model answered and stopped.
    Completed,
    /// The user interrupted.
    Interrupted,
    /// A provider or tool failure ended it; see the `Error` event before.
    Error,
    /// The loop hit its cap on model calls for one prompt.
    MaxTurns,
    /// The model declined.
    Refusal,
}

/// What happened.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EventKind {
    // ---- persisted ----
    SessionStarted {
        meta: SessionMeta,
    },
    UserMessage {
        message: Message,
        #[serde(default)]
        origin: InputOrigin,
    },
    /// An operator note shown to the model as a mid-conversation system
    /// message (a hook's context, "output was cut").
    SystemNote {
        text: String,
    },
    AssistantMessage {
        response: ModelResponse,
    },
    /// One user message holding every tool result of the previous assistant
    /// message, in order.
    ToolResults {
        message: Message,
    },
    ToolStarted {
        call_id: String,
        name: String,
        input: Value,
        description: String,
    },
    ToolFinished {
        call_id: String,
        name: String,
        is_error: bool,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display: Option<String>,
    },
    PermissionAsked {
        call_id: String,
        request: PermissionRequest,
    },
    PermissionAnswered {
        call_id: String,
        approval: Approval,
    },
    Compacted {
        summary: String,
        messages_before: usize,
        tokens_before: u64,
        tokens_after: u64,
    },
    TurnStarted,
    TurnEnded {
        reason: TurnEnd,
        usage: Usage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost: Option<Usd>,
        model_calls: u32,
    },
    ModelChanged {
        model: String,
    },
    ModeChanged {
        mode: PermissionMode,
    },
    Error {
        message: String,
        fatal: bool,
    },
    Title {
        title: String,
    },

    // ---- ephemeral ----
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ToolInputDelta {
        partial_json: String,
    },
    ToolProgress {
        call_id: String,
        line: String,
    },
    /// The live status line (`thinking…`, `running Bash 12s`).
    Status {
        text: String,
    },
}

impl EventKind {
    /// Shown, never stored.
    pub fn is_ephemeral(&self) -> bool {
        matches!(
            self,
            EventKind::TextDelta { .. }
                | EventKind::ThinkingDelta { .. }
                | EventKind::ToolInputDelta { .. }
                | EventKind::ToolProgress { .. }
                | EventKind::Status { .. }
        )
    }
}

/// Rebuild the conversation from a session's persisted events: the messages
/// a provider would be sent next. A `Compacted` event does not change the
/// messages here (the engine's new transcript follows as `UserMessage`s), so
/// a resume replays only the events after the last `Compacted`, as
/// keel-agent does; replaying the whole log would put the old history back
/// ahead of the summary.
pub fn transcript(events: &[Event]) -> Vec<Message> {
    let mut out = Vec::new();
    for e in events {
        match &e.kind {
            EventKind::UserMessage { message, .. } | EventKind::ToolResults { message } => {
                out.push(message.clone());
            }
            EventKind::AssistantMessage { response } => out.push(response.message.clone()),
            EventKind::SystemNote { text } => out.push(Message::system(text.clone())),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Message;

    #[test]
    fn events_round_trip_as_json() {
        let e = Event::new(
            3,
            EventKind::UserMessage {
                message: Message::user("hi"),
                origin: InputOrigin::Argument,
            },
        );
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"kind\":\"user_message\""));
        assert!(json.contains("\"origin\":\"argument\""));
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(back, e);
    }

    #[test]
    fn ephemeral_kinds_are_known() {
        assert!(EventKind::TextDelta { text: "a".into() }.is_ephemeral());
        assert!(EventKind::Status { text: "a".into() }.is_ephemeral());
        assert!(!EventKind::TurnStarted.is_ephemeral());
        assert!(
            !EventKind::Error {
                message: "x".into(),
                fatal: true
            }
            .is_ephemeral()
        );
    }

    #[test]
    fn transcript_replays_messages_in_order() {
        let events = vec![
            Event::new(1, EventKind::TurnStarted),
            Event::new(
                2,
                EventKind::UserMessage {
                    message: Message::user("one"),
                    origin: InputOrigin::Terminal,
                },
            ),
            Event::new(
                3,
                EventKind::SystemNote {
                    text: "note".into(),
                },
            ),
            Event::new(
                4,
                EventKind::ToolResults {
                    message: Message::user("result"),
                },
            ),
        ];
        let t = transcript(&events);
        assert_eq!(t.len(), 3);
        assert_eq!(t[0].text(), "one");
        assert_eq!(t[1].role, crate::message::Role::System);
        assert_eq!(t[2].text(), "result");
    }
}
