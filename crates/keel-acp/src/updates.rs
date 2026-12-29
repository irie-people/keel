//! keel's events as the protocol's `session/update`s.
//!
//! One [`Tracker`] per session does both the live turn and the replay of a
//! loaded one. They differ in what the client has seen: live, it typed the
//! user's message itself and got the reply as deltas; in a replay it has seen
//! nothing, and the log holds no deltas.

use crate::calls;
use crate::wire::ClientCaps;
use keel_core::event::{Event, EventKind, InputOrigin};
use keel_core::ids::SessionId;
use keel_core::message::{ContentBlock, Message};
use keel_core::provider::StopReason;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::Duration;
use tokio::time::Instant;

/// Lines of a running command the client is shown: an update replaces the
/// call's whole content, so all of a long output would be sent again and again.
const TAIL: usize = 20;
/// The least time between two progress updates of one call. What falls
/// between is in the next one, or in the result.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// A call the client knows and has not seen the end of.
struct Call {
    /// Its id on the wire.
    id: String,
    tool: String,
    display: Option<String>,
    tail: VecDeque<String>,
    shown: Option<Instant>,
}

pub struct Tracker {
    cwd: PathBuf,
    caps: ClientCaps,
    /// By keel's id.
    calls: HashMap<String, Call>,
    /// Every id a call had. The protocol wants one per call and session, and
    /// a local model's server may number its calls from the start each time.
    ids: HashSet<String>,
    /// Deltas of the reply under way were sent, so the finished message
    /// need not be.
    text_sent: bool,
    thought_sent: bool,
    /// Tells a reply that was started again from its first try.
    count: u64,
    /// The last error of the turn: what a failed prompt answers with.
    error: Option<String>,
    /// Why the model's last reply stopped.
    stop: Option<StopReason>,
}

fn text_block(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn chunk(kind: &str, id: &str, content: Value) -> Value {
    json!({"sessionUpdate": kind, "messageId": id, "content": content})
}

fn update(kind: &str, mut fields: Map<String, Value>) -> Value {
    fields.insert("sessionUpdate".into(), json!(kind));
    Value::Object(fields)
}

fn status(is_error: bool) -> &'static str {
    if is_error { "failed" } else { "completed" }
}

impl Tracker {
    pub fn new(cwd: PathBuf, caps: ClientCaps) -> Self {
        Self {
            cwd,
            caps,
            calls: HashMap::new(),
            ids: HashSet::new(),
            text_sent: false,
            thought_sent: false,
            count: 0,
            error: None,
            stop: None,
        }
    }

    /// Forget how the last turn ended.
    pub fn begin(&mut self) {
        self.error = None;
        self.stop = None;
        self.text_sent = false;
        self.thought_sent = false;
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The id the client knows a call by.
    pub fn call_id(&self, id: &str) -> String {
        self.calls
            .get(id)
            .map_or_else(|| id.to_string(), |call| call.id.clone())
    }

    pub fn cut_short(&self) -> bool {
        self.stop == Some(StopReason::MaxTokens)
    }

    /// What the client is told about an event as it happens.
    pub fn live(&mut self, event: &Event) -> Vec<Value> {
        self.event(event, false)
    }

    /// What the client is told about an event of a loaded session's log.
    pub fn replay(&mut self, event: &Event) -> Vec<Value> {
        self.event(event, true)
    }

    fn event(&mut self, event: &Event, replay: bool) -> Vec<Value> {
        let seq = event.seq;
        match &event.kind {
            EventKind::TextDelta { text } => {
                self.text_sent = true;
                let id = format!("agent-{seq}.{}", self.count);
                vec![chunk("agent_message_chunk", &id, text_block(text))]
            }
            EventKind::ThinkingDelta { text } => {
                self.thought_sent = true;
                let id = format!("thought-{seq}.{}", self.count);
                vec![chunk("agent_thought_chunk", &id, text_block(text))]
            }
            EventKind::AssistantMessage { response } => {
                self.stop = Some(response.stop.clone());
                self.reply(seq, &response.message)
            }
            EventKind::UserMessage { message, origin } if replay => user(seq, message, *origin),
            EventKind::ToolStarted {
                call_id,
                name,
                input,
                description,
            } => self.started(seq, call_id, name, input, description),
            EventKind::ToolProgress { call_id, line } => {
                self.progress(call_id, line).into_iter().collect()
            }
            EventKind::ToolFinished {
                call_id,
                is_error,
                display,
                ..
            } => self
                .finished(call_id, *is_error, display.as_deref())
                .into_iter()
                .collect(),
            EventKind::ToolResults { message } => self.results(message),
            EventKind::TurnEnded { .. } => self.settle(),
            EventKind::ModeChanged { mode } if !replay => {
                vec![json!({"sessionUpdate": "current_mode_update", "currentModeId": mode.as_str()})]
            }
            EventKind::Title { title } => {
                vec![json!({"sessionUpdate": "session_info_update", "title": title})]
            }
            EventKind::Compacted { summary, .. } if self.caps.compaction => vec![json!({
                "sessionUpdate": "compaction_update",
                "compactionId": format!("compaction-{seq}"),
                "status": "completed",
                "summary": [text_block(summary)],
            })],
            EventKind::Error { message, .. } if !replay => {
                self.error = Some(message.clone());
                // Without notices the prompt's own answer says it, if the
                // error ended the turn.
                if self.caps.notices {
                    vec![notice("error", message)]
                } else {
                    Vec::new()
                }
            }
            EventKind::Warning { text } if self.caps.notices => vec![notice("warning", text)],
            EventKind::Warning { text } => {
                let id = format!("note-{}", unique());
                let text = format!("\n\n[keel] {text}\n\n");
                vec![chunk("agent_message_chunk", &id, text_block(&text))]
            }
            EventKind::Status { text } => {
                tracing::debug!(status = %text, "acp: session status");
                // A model call that is tried again streams its reply anew.
                if self.text_sent || self.thought_sent {
                    self.count += 1;
                    self.text_sent = false;
                    self.thought_sent = false;
                }
                Vec::new()
            }
            // The client's own message, live; what a replay leaves out.
            EventKind::UserMessage { .. }
            | EventKind::ModeChanged { .. }
            | EventKind::Error { .. }
            // The client did not say it can take these.
            | EventKind::Compacted { .. }
            // The approver asks the client itself, and has its answer.
            | EventKind::PermissionAsked { .. }
            | EventKind::PermissionAnswered { .. }
            // A hook's words for the user come as a `Warning`.
            | EventKind::HookRan { .. }
            // For the model, not the user.
            | EventKind::SystemNote { .. }
            // The protocol has no word for these, or the client has no use.
            | EventKind::SessionStarted { .. }
            | EventKind::TurnStarted
            | EventKind::ModelChanged { .. }
            | EventKind::CheckpointTaken { .. }
            | EventKind::Rewound { .. }
            | EventKind::ToolInputDelta { .. }
            | EventKind::Unknown => Vec::new(),
        }
    }

    /// A finished reply: its text when no delta brought it, and its calls,
    /// before anyone is asked about them. A refused call never starts, so
    /// this is where the client meets it.
    fn reply(&mut self, seq: u64, message: &Message) -> Vec<Value> {
        let mut out = Vec::new();
        for block in &message.content {
            match block {
                ContentBlock::Text { text } if !self.text_sent && !text.is_empty() => {
                    let id = format!("agent-{seq}");
                    out.push(chunk("agent_message_chunk", &id, text_block(text)));
                }
                ContentBlock::Thinking { thinking, .. }
                    if !self.thought_sent && !thinking.is_empty() =>
                {
                    let id = format!("thought-{seq}");
                    out.push(chunk("agent_thought_chunk", &id, text_block(thinking)));
                }
                ContentBlock::ToolUse { id, name, input } => {
                    out.extend(self.announce(seq, id, name, input, "", "pending"));
                }
                _ => {}
            }
        }
        self.text_sent = false;
        self.thought_sent = false;
        out
    }

    /// The id a new call gets on the wire. It is made from the log alone, so
    /// going through the log again gives every call the id it had.
    fn new_id(&mut self, seq: u64, id: &str) -> String {
        let mut wire = id.to_string();
        let mut number = 0u32;
        while !self.ids.insert(wire.clone()) {
            wire = match number {
                0 => format!("{id}.{seq}"),
                n => format!("{id}.{seq}.{n}"),
            };
            number += 1;
        }
        wire
    }

    /// Take a call in, and say so. One under way with the same id can get no
    /// result of its own any more, so it ends here.
    fn announce(
        &mut self,
        seq: u64,
        id: &str,
        tool: &str,
        input: &Value,
        title: &str,
        status: &str,
    ) -> Vec<Value> {
        let wire = self.new_id(seq, id);
        let mut call = calls::describe(&wire, tool, title, input, &self.cwd);
        call.insert("status".into(), json!(status));
        let replaced = self.calls.insert(
            id.to_string(),
            Call {
                id: wire,
                tool: tool.to_string(),
                display: None,
                tail: VecDeque::new(),
                shown: None,
            },
        );
        let mut out: Vec<Value> = replaced.iter().map(|old| ended(&old.id)).collect();
        out.push(update("tool_call", call));
        out
    }

    fn started(
        &mut self,
        seq: u64,
        id: &str,
        tool: &str,
        input: &Value,
        title: &str,
    ) -> Vec<Value> {
        let Some(call) = self.calls.get_mut(id) else {
            return self.announce(seq, id, tool, input, title, "in_progress");
        };
        // Said whole again: the title is known now, and a call through
        // `CallTool` is known by the tool it really meant.
        call.tool = tool.to_string();
        let mut fields = calls::describe(&call.id, tool, title, input, &self.cwd);
        fields.insert("status".into(), json!("in_progress"));
        vec![update("tool_call_update", fields)]
    }

    fn progress(&mut self, id: &str, line: &str) -> Option<Value> {
        let call = self.calls.get_mut(id)?;
        if call.tail.len() == TAIL {
            call.tail.pop_front();
        }
        call.tail.push_back(line.to_string());
        let now = Instant::now();
        if call
            .shown
            .is_some_and(|t| now.duration_since(t) < PROGRESS_EVERY)
        {
            return None;
        }
        call.shown = Some(now);
        let tail: Vec<&str> = call.tail.iter().map(String::as_str).collect();
        Some(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": call.id,
            "content": [calls::text_content(&calls::fenced(&tail.join("\n"), ""))],
        }))
    }

    /// The call ended; its result follows with those of the calls beside it.
    fn finished(&mut self, id: &str, is_error: bool, display: Option<&str>) -> Option<Value> {
        let call = self.calls.get_mut(id)?;
        call.display = display.map(str::to_string);
        Some(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": call.id,
            "status": status(is_error),
        }))
    }

    fn results(&mut self, message: &Message) -> Vec<Value> {
        let mut out = Vec::new();
        for (id, content, is_error) in message.tool_results() {
            // A call the client never met cannot be updated.
            let Some(call) = self.calls.remove(id) else {
                continue;
            };
            out.push(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": call.id,
                "status": status(is_error),
                "content": calls::result(&call.tool, content, call.display.as_deref()),
            }));
        }
        out
    }

    /// Nothing runs any more: a call still without a result will get none.
    pub fn settle(&mut self) -> Vec<Value> {
        let mut left: Vec<String> = self.calls.drain().map(|(_, call)| call.id).collect();
        left.sort();
        left.into_iter().map(|id| ended(&id)).collect()
    }
}

/// A call that will get no result.
fn ended(id: &str) -> Value {
    json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": "failed"})
}

/// An id nothing else has, for what the log does not number: a count would
/// start over when the session is resumed, with the client still holding the
/// old ones. keel-core makes such ids for sessions.
pub fn unique() -> String {
    SessionId::new().to_string()
}

/// A notice's title is short; what does not fit is its description.
fn notice(severity: &str, text: &str) -> Value {
    let text = text.trim();
    let first = text.lines().next().unwrap_or_default();
    let mut title: String = first.chars().take(120).collect();
    if title.is_empty() {
        title = severity.to_string();
    }
    let mut out = json!({"sessionUpdate": "notice", "severity": severity, "title": title});
    if title != text && !text.is_empty() {
        out["description"] = json!(text);
    }
    out
}

/// A user's message of a loaded session. What the loop or a hook said in the
/// user's place is not the user's.
fn user(seq: u64, message: &Message, origin: InputOrigin) -> Vec<Value> {
    if matches!(origin, InputOrigin::Loop | InputOrigin::Hook) {
        return Vec::new();
    }
    let id = format!("user-{seq}");
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } if !text.is_empty() => Some(text_block(text)),
            ContentBlock::Image { source } => {
                Some(json!({"type": "image", "mimeType": source.media_type, "data": source.data}))
            }
            _ => None,
        })
        .map(|content| chunk("user_message_chunk", &id, content))
        .collect()
}
