//! The event-sourced session log.
//!
//! Everything that happens in a session is an [`Event`]. Persisted kinds go to
//! the store and rebuild the transcript on resume; ephemeral kinds (streamed
//! text, progress) are shown and dropped. `seq` counts persisted events from 1;
//! an ephemeral event carries the seq of the last persisted one before it.

use crate::hooks::{HookEvent, HookVerdict};
use crate::ids::{CheckpointId, Seq};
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
    /// Sent by another program (an editor, a script driving keel).
    Host,
    /// Said by the user while a turn was running.
    Steer,
    /// Put there by a hook (a `Stop` hook that sends the model back to work).
    Hook,
    /// The task a session gave its subagent.
    Subagent,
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
    /// The model kept making the same call and getting the same result.
    Stuck,
    /// A hook asked for the turn to end.
    Stopped,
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
        /// What writing the summary cost; zero in logs from before it was counted.
        #[serde(default)]
        usage: Usage,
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
    /// Hooks ran at a moment and had something to say: a verdict, a refusal
    /// or a line for the user. A moment where every hook stayed silent leaves
    /// no event.
    HookRan {
        event: HookEvent,
        /// What the matchers were compared with (the tool's name).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verdict: Option<HookVerdict>,
        /// What the hooks said, for the user.
        #[serde(default)]
        message: String,
        duration_ms: u64,
    },
    /// The work tree was copied, before the first change of a turn.
    CheckpointTaken {
        id: CheckpointId,
        /// The seq of the user message that started the turn. Rewinding to
        /// that message, or to an earlier one with no checkpoint of its own
        /// since, puts this copy back.
        before: Seq,
    },
    /// The conversation was taken back: every earlier event with
    /// `seq >= to_seq` is out of force (see [`in_force`]).
    Rewound {
        to_seq: Seq,
        /// The files were put back too.
        files: bool,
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
    /// Something the user should see that is not an error: a hook's message,
    /// a folder too big to checkpoint.
    Warning {
        text: String,
    },

    /// A kind this keel does not know, from a log a newer keel wrote. It is
    /// read, so the session still opens, and then ignored. Never write one.
    #[serde(other)]
    Unknown,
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
                | EventKind::Warning { .. }
        )
    }
}

/// The events that still count. A `Rewound` event takes every earlier event
/// with `seq >= to_seq` out of force; the log itself is never rewritten, so
/// a rewind can be read back, and undone by a later one. The `Rewound` events
/// themselves stay in.
pub fn in_force(events: &[Event]) -> Vec<&Event> {
    let mut out: Vec<&Event> = Vec::with_capacity(events.len());
    for e in events {
        if let EventKind::Rewound { to_seq, .. } = &e.kind {
            out.retain(|kept| kept.seq < *to_seq);
        }
        out.push(e);
    }
    out
}

/// Rebuild the conversation from a session's persisted events: the messages
/// a provider would be sent next, of the events [`in_force`]. A `Compacted`
/// event does not change the messages here (the engine's new transcript
/// follows as `UserMessage`s), so a resume replays only the events after the
/// last `Compacted`, as keel-agent does; replaying the whole log would put
/// the old history back ahead of the summary.
pub fn transcript(events: &[Event]) -> Vec<Message> {
    let mut out = Vec::new();
    for e in in_force(events) {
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

    fn said(seq: Seq, text: &str) -> Event {
        Event::new(
            seq,
            EventKind::UserMessage {
                message: Message::user(text),
                origin: InputOrigin::Terminal,
            },
        )
    }

    fn rewound(seq: Seq, to_seq: Seq) -> Event {
        Event::new(
            seq,
            EventKind::Rewound {
                to_seq,
                files: false,
            },
        )
    }

    #[test]
    fn a_rewind_takes_later_events_out_of_force() {
        let events = vec![
            said(1, "one"),
            said(2, "two"),
            said(3, "three"),
            rewound(4, 2),
            said(5, "another two"),
        ];
        let texts: Vec<String> = transcript(&events).iter().map(Message::text).collect();
        assert_eq!(texts, ["one", "another two"]);
        let seqs: Vec<Seq> = in_force(&events).iter().map(|e| e.seq).collect();
        assert_eq!(seqs, [1, 4, 5]);
    }

    #[test]
    fn a_later_rewind_can_reach_behind_an_earlier_one() {
        let events = vec![
            said(1, "one"),
            said(2, "two"),
            rewound(3, 2),
            said(4, "second try"),
            rewound(5, 1),
            said(6, "from the start"),
        ];
        let texts: Vec<String> = transcript(&events).iter().map(Message::text).collect();
        assert_eq!(texts, ["from the start"]);
        let seqs: Vec<Seq> = in_force(&events).iter().map(|e| e.seq).collect();
        assert_eq!(seqs, [5, 6]);
    }

    #[test]
    fn a_kind_from_a_newer_keel_is_read_as_unknown() {
        let line = r#"{"seq":9,"ts":"2026-12-29T00:00:00Z","kind":"teleported","where":"mars"}"#;
        let event: Event = serde_json::from_str(line).unwrap();
        assert_eq!(event.seq, 9);
        assert_eq!(event.kind, EventKind::Unknown);
        assert!(!event.is_ephemeral());
        assert!(transcript(&[event]).is_empty());
    }

    #[test]
    fn the_new_kinds_round_trip_and_old_lines_still_parse() {
        let hook = Event::new(
            4,
            EventKind::HookRan {
                event: HookEvent::PreToolUse,
                subject: Some("Bash".into()),
                verdict: Some(HookVerdict::Deny),
                message: "not on a Friday".into(),
                duration_ms: 12,
            },
        );
        let json = serde_json::to_string(&hook).unwrap();
        assert!(json.contains(r#""kind":"hook_ran""#), "{json}");
        assert!(json.contains(r#""event":"PreToolUse""#), "{json}");
        assert!(json.contains(r#""verdict":"deny""#), "{json}");
        assert_eq!(serde_json::from_str::<Event>(&json).unwrap(), hook);

        let taken = Event::new(
            5,
            EventKind::CheckpointTaken {
                id: CheckpointId("abc123".into()),
                before: 3,
            },
        );
        let json = serde_json::to_string(&taken).unwrap();
        assert_eq!(serde_json::from_str::<Event>(&json).unwrap(), taken);

        // A `compacted` line from before the summary's cost was counted.
        let old = r#"{"seq":7,"ts":"2026-12-29T00:00:00Z","kind":"compacted","summary":"s","messages_before":4,"tokens_before":900,"tokens_after":90}"#;
        let event: Event = serde_json::from_str(old).unwrap();
        assert!(matches!(
            event.kind,
            EventKind::Compacted { usage, .. } if usage == Usage::default()
        ));
        assert!(EventKind::Warning { text: "w".into() }.is_ephemeral());
    }
}
