//! The provider-neutral conversation.
//!
//! This model is a superset that maps losslessly onto Anthropic's Messages API
//! and lossily onto OpenAI-style chat completions. Providers convert to and
//! from their wire formats; nothing else in keel sees a wire format.
//!
//! Rules every crate relies on:
//! - The transcript is **append-only** between compactions. Assistant messages
//!   are stored exactly as the provider returned them and replayed unchanged
//!   (Anthropic's preserved thinking rejects edited history).
//! - All `ToolResult` blocks answering one assistant message go in **one**
//!   user message, in the order of the `ToolUse` blocks.
//! - `Role::System` messages are mid-conversation operator notes (reminders,
//!   hook context). Providers that cannot take them inline convert them.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Who a message is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    /// A mid-conversation operator message (never `messages[0]`; see the
    /// Anthropic docs on mid-conversation system messages).
    System,
}

/// One message of the conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

/// A piece of message content.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        source: ImageSource,
    },
    /// Model reasoning. `signature` is set by providers whose thinking must be
    /// replayed verbatim (Anthropic). A block without a signature came from
    /// a provider that does not verify it, and other providers drop it.
    Thinking {
        thinking: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    RedactedThinking {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: Vec<ToolResultContent>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
    /// A provider-specific block (server tool use and results, compaction
    /// blocks, citations...). Replayed verbatim to the provider named here,
    /// dropped when the request goes to any other provider.
    Opaque {
        provider: String,
        raw: Value,
    },
}

/// Content allowed inside a tool result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolResultContent {
    Text { text: String },
    Image { source: ImageSource },
}

/// A base64-encoded image.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageSource {
    /// e.g. `image/png`, `image/jpeg`, `image/gif`, `image/webp`.
    pub media_type: String,
    /// Standard base64, no line breaks.
    pub data: String,
}

impl Message {
    pub fn new(role: Role, content: Vec<ContentBlock>) -> Self {
        Self { role, content }
    }

    /// A user message with one text block.
    pub fn user(text: impl Into<String>) -> Self {
        Self::new(Role::User, vec![ContentBlock::text(text)])
    }

    /// An assistant message with one text block.
    pub fn assistant(text: impl Into<String>) -> Self {
        Self::new(Role::Assistant, vec![ContentBlock::text(text)])
    }

    /// A mid-conversation system message with one text block.
    pub fn system(text: impl Into<String>) -> Self {
        Self::new(Role::System, vec![ContentBlock::text(text)])
    }

    /// All text blocks joined with newlines (thinking excluded).
    pub fn text(&self) -> String {
        let mut out = String::new();
        for b in &self.content {
            if let ContentBlock::Text { text } = b {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(text);
            }
        }
        out
    }

    /// The tool calls in this message, in order: `(id, name, input)`.
    pub fn tool_uses(&self) -> impl Iterator<Item = (&str, &str, &Value)> {
        self.content.iter().filter_map(|b| match b {
            ContentBlock::ToolUse { id, name, input } => Some((id.as_str(), name.as_str(), input)),
            _ => None,
        })
    }

    pub fn has_tool_use(&self) -> bool {
        self.tool_uses().next().is_some()
    }

    /// The tool results in this message, in order: `(tool_use_id, content, is_error)`.
    pub fn tool_results(&self) -> impl Iterator<Item = (&str, &[ToolResultContent], bool)> {
        self.content.iter().filter_map(|b| match b {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => Some((tool_use_id.as_str(), content.as_slice(), *is_error)),
            _ => None,
        })
    }
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text),
            _ => None,
        }
    }

    /// A tool result block with a single text part.
    pub fn tool_result(
        tool_use_id: impl Into<String>,
        text: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::ToolResult {
            tool_use_id: tool_use_id.into(),
            content: vec![ToolResultContent::text(text)],
            is_error,
        }
    }
}

impl ToolResultContent {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text),
            _ => None,
        }
    }
}

/// Join the text parts of a tool result.
pub fn tool_result_text(content: &[ToolResultContent]) -> String {
    let mut out = String::new();
    for c in content {
        if let ToolResultContent::Text { text } = c {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(text);
        }
    }
    out
}

/// Check the rules of this module that providers rely on, as a request would
/// be sent: the first message is not a system note; no message is empty; every
/// assistant `tool_use` is answered by the very next message, a user message
/// whose `tool_result` blocks come first and carry exactly those ids in order;
/// and no `tool_result` answers a call that was not made. The error names the
/// first message that breaks a rule.
pub fn check_transcript(messages: &[Message]) -> Result<(), String> {
    if let Some(first) = messages.first()
        && first.role == Role::System
    {
        return Err("message 0 is a system note; it must follow a user message".to_string());
    }
    let mut pending: Vec<String> = Vec::new();
    for (i, m) in messages.iter().enumerate() {
        if m.content.is_empty() {
            return Err(format!("message {i} ({:?}) has no content", m.role));
        }
        let results: Vec<&str> = m.tool_results().map(|(id, _, _)| id).collect();
        if pending.is_empty() {
            if !results.is_empty() {
                return Err(format!(
                    "message {i}: tool results {results:?} answer no tool call"
                ));
            }
        } else {
            if m.role != Role::User || results.is_empty() {
                return Err(format!(
                    "message {i}: the tool calls {pending:?} of message {} have no results; \
                     they must fill the next message",
                    i.saturating_sub(1)
                ));
            }
            let leading = m
                .content
                .iter()
                .take_while(|b| matches!(b, ContentBlock::ToolResult { .. }))
                .count();
            if leading != results.len() {
                return Err(format!(
                    "message {i}: tool results must come before any other block"
                ));
            }
            if results != pending.iter().map(String::as_str).collect::<Vec<_>>() {
                return Err(format!(
                    "message {i}: tool results {results:?} do not match the calls {pending:?} in order"
                ));
            }
            pending.clear();
        }
        if m.role == Role::Assistant {
            pending = m.tool_uses().map(|(id, _, _)| id.to_string()).collect();
        }
    }
    if !pending.is_empty() {
        return Err(format!(
            "the last message's tool calls {pending:?} have no results yet"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn content_block_wire_shape() {
        let b = ContentBlock::ToolUse {
            id: "t1".into(),
            name: "Read".into(),
            input: json!({"file_path": "/a"}),
        };
        let v = serde_json::to_value(&b).unwrap();
        assert_eq!(v["type"], "tool_use");
        assert_eq!(v["name"], "Read");
        let back: ContentBlock = serde_json::from_value(v).unwrap();
        assert_eq!(back, b);

        let r = ContentBlock::tool_result("t1", "ok", false);
        let v = serde_json::to_value(&r).unwrap();
        assert!(v.get("is_error").is_none(), "false is_error is omitted");
    }

    #[test]
    fn helpers() {
        let m = Message::new(
            Role::Assistant,
            vec![
                ContentBlock::Thinking {
                    thinking: "hmm".into(),
                    signature: None,
                },
                ContentBlock::text("a"),
                ContentBlock::ToolUse {
                    id: "1".into(),
                    name: "Bash".into(),
                    input: json!({}),
                },
                ContentBlock::text("b"),
            ],
        );
        assert_eq!(m.text(), "a\nb");
        assert!(m.has_tool_use());
        assert_eq!(m.tool_uses().count(), 1);
    }

    fn call(id: &str) -> Message {
        Message::new(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: id.to_string(),
                name: "Read".to_string(),
                input: json!({"file_path": "a.rs"}),
            }],
        )
    }

    fn answer(ids: &[&str]) -> Message {
        Message::new(
            Role::User,
            ids.iter()
                .map(|id| ContentBlock::tool_result(*id, "ok", false))
                .collect(),
        )
    }

    #[test]
    fn check_transcript_accepts_a_valid_tool_round_trip() {
        let ok = vec![
            Message::user("hi"),
            Message::new(
                Role::Assistant,
                vec![
                    ContentBlock::text("looking"),
                    ContentBlock::ToolUse {
                        id: "a".into(),
                        name: "Read".into(),
                        input: json!({}),
                    },
                    ContentBlock::ToolUse {
                        id: "b".into(),
                        name: "Read".into(),
                        input: json!({}),
                    },
                ],
            ),
            Message::new(
                Role::User,
                vec![
                    ContentBlock::tool_result("a", "1", false),
                    ContentBlock::tool_result("b", "2", true),
                    ContentBlock::text("and a note after"),
                ],
            ),
            Message::assistant("done"),
            Message::user("thanks"),
            Message::user("two user messages in a row are fine"),
        ];
        assert_eq!(check_transcript(&ok), Ok(()));
    }

    #[test]
    fn check_transcript_catches_each_broken_rule() {
        let system_first = vec![Message::system("note"), Message::user("hi")];
        assert!(
            check_transcript(&system_first)
                .unwrap_err()
                .contains("message 0")
        );

        let empty = vec![Message::new(Role::User, vec![])];
        assert!(check_transcript(&empty).unwrap_err().contains("no content"));

        let dangling = vec![Message::user("hi"), call("a")];
        assert!(
            check_transcript(&dangling)
                .unwrap_err()
                .contains("no results yet")
        );

        let skipped = vec![Message::user("hi"), call("a"), Message::user("next prompt")];
        assert!(
            check_transcript(&skipped)
                .unwrap_err()
                .contains("fill the next message")
        );

        let split = vec![
            Message::user("hi"),
            Message::new(
                Role::Assistant,
                vec![
                    ContentBlock::ToolUse {
                        id: "a".into(),
                        name: "Read".into(),
                        input: json!({}),
                    },
                    ContentBlock::ToolUse {
                        id: "b".into(),
                        name: "Read".into(),
                        input: json!({}),
                    },
                ],
            ),
            answer(&["a"]),
            answer(&["b"]),
        ];
        assert!(
            check_transcript(&split)
                .unwrap_err()
                .contains("do not match")
        );

        let reordered = vec![
            Message::user("hi"),
            Message::new(
                Role::Assistant,
                vec![
                    ContentBlock::ToolUse {
                        id: "a".into(),
                        name: "Read".into(),
                        input: json!({}),
                    },
                    ContentBlock::ToolUse {
                        id: "b".into(),
                        name: "Read".into(),
                        input: json!({}),
                    },
                ],
            ),
            answer(&["b", "a"]),
        ];
        assert!(
            check_transcript(&reordered)
                .unwrap_err()
                .contains("in order")
        );

        let orphan = vec![Message::user("hi"), answer(&["zzz"])];
        assert!(
            check_transcript(&orphan)
                .unwrap_err()
                .contains("answer no tool call")
        );

        let text_first = vec![
            Message::user("hi"),
            call("a"),
            Message::new(
                Role::User,
                vec![
                    ContentBlock::text("first"),
                    ContentBlock::tool_result("a", "ok", false),
                ],
            ),
        ];
        assert!(
            check_transcript(&text_first)
                .unwrap_err()
                .contains("before any other block")
        );
    }
}
