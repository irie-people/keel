//! What of an event is searched, and how a query is read.

use keel_core::event::{Event, EventKind, InputOrigin};
use keel_core::message::{ContentBlock, tool_result_text};
use serde_json::Value;
use std::collections::HashSet;

/// How much of a tool result is kept, in bytes.
const RESULT_CUT: usize = 2048;

/// The searchable text of an event; empty when it has none. Thinking is left
/// out, and so are the loop's and hooks' own messages: after a compaction the
/// loop writes the kept history again.
pub(super) fn of(event: &Event) -> String {
    let mut parts: Vec<String> = Vec::new();
    match &event.kind {
        EventKind::UserMessage { message, origin }
            if !matches!(origin, InputOrigin::Loop | InputOrigin::Hook) =>
        {
            parts.push(message.text());
        }
        EventKind::AssistantMessage { response } => {
            for block in &response.message.content {
                match block {
                    ContentBlock::Text { text } => parts.push(text.clone()),
                    ContentBlock::ToolUse { name, input, .. } => {
                        parts.push(name.clone());
                        words_of(input, &mut parts);
                    }
                    _ => {}
                }
            }
        }
        EventKind::ToolResults { message } => {
            for (_, content, _) in message.tool_results() {
                let mut text = tool_result_text(content);
                text.truncate(cut(&text));
                parts.push(text);
            }
        }
        _ => {}
    }
    parts.retain(|p| !p.is_empty());
    parts.join("\n")
}

/// Where to cut a result: the last character boundary within [`RESULT_CUT`].
fn cut(text: &str) -> usize {
    let mut end = text.len().min(RESULT_CUT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// The keys and values of a tool's input, without JSON's escapes, which would
/// glue an `n` onto the word after a newline.
fn words_of(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Null => {}
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => items.iter().for_each(|v| words_of(v, out)),
        Value::Object(map) => {
            for (key, v) in map {
                out.push(key.clone());
                words_of(v, out);
            }
        }
        other => out.push(other.to_string()),
    }
}

/// The user's words as an FTS5 query: each one a quoted string, so that
/// nothing in it is syntax, all of them required. `None` when no word holds a
/// letter or digit.
pub(super) fn as_words(query: &str) -> Option<String> {
    // A repeated word asks nothing new, and thousands of them are slow.
    let mut seen = HashSet::new();
    let words: Vec<String> = query
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| w.chars().any(char::is_alphanumeric) && seen.insert(*w))
        .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}
