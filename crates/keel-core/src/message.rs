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
}
