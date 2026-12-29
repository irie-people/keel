//! keel-context: the context engine of keel: token estimates and compaction.
//!
//! [`DefaultContextEngine`] is keel's [`ContextEngine`]: it estimates how much
//! of the model's window a request fills (before a provider has reported real
//! usage), and compacts a long conversation into one user message that holds a
//! summary written by the model itself.
#![forbid(unsafe_code)]

use keel_core::config::ContextConfig;
use keel_core::message::{ContentBlock, Message, Role, ToolResultContent};
use keel_core::provider::{
    self, ModelRequest, RequestPurpose, StopReason, SystemBlock, ThinkingMode, ToolSpec, Usage,
};
use keel_core::util::{IMAGE_TOKENS, estimate_tokens};
use keel_core::{CancellationToken, Compaction, ContextEngine, Provider, ProviderError};

/// Tokens each message adds for its framing (role, separators).
const PER_MESSAGE_TOKENS: u64 = 4;

/// The most the model may write for a summary.
const SUMMARY_MAX_TOKENS: u32 = 8_000;

/// The result text for a tool call that was still unanswered when the
/// conversation was compacted.
const UNANSWERED_CALL: &str = "this call was not run: the conversation was compacted first";

/// keel's context engine: estimates by bytes and compacts by summary.
#[derive(Clone, Debug, Default)]
pub struct DefaultContextEngine {
    config: ContextConfig,
}

impl DefaultContextEngine {
    /// An engine with the user's context settings.
    pub fn new(config: ContextConfig) -> Self {
        Self { config }
    }

    /// The settings this engine was made with (the loop reads `compact_at`).
    pub fn config(&self) -> &ContextConfig {
        &self.config
    }
}

/// The instruction sent as the last user message of a compaction request.
/// `instructions` is what the user asked the summary to keep, if anything.
/// Public so the terminal can show it in `/compact`'s help.
pub fn compaction_prompt(instructions: Option<&str>) -> String {
    let mut prompt = String::from(
        "Stop the task for a moment. The conversation above is about to be replaced by a \
summary, and whoever continues the work will see nothing but that summary. Write it now, \
for them.

Cover, in this order:
1. The goal: what the user asked for, and the user's latest request in their own words \
when it is short.
2. Done and verified: what was changed or found, and how it was checked.
3. Proposed but not done: plans, ideas and changes that were discussed and not carried out.
4. Files: every file read, created or changed, each with its current state.
5. Decisions: what was decided, and why.
6. Open questions and problems not yet solved, with their error messages.
7. The next step: exactly what to do next.

Copy file paths, commands, error messages, names and numbers exactly as they appear; never \
paraphrase them. Leave out pleasantries and anything that no longer matters. Do not call \
any tool: answer with the summary as plain text only.",
    );
    if let Some(keep) = instructions.map(str::trim).filter(|s| !s.is_empty()) {
        prompt.push_str("\n\nThe user asked this summary to take particular care of: ");
        prompt.push_str(keep);
    }
    prompt
}

/// The single user message that replaces the conversation.
fn summary_message(summary: &str, instructions: Option<&str>) -> Message {
    let mut text = format!(
        "Summary of the conversation so far, written when the context was compacted:\n\n\
         {summary}\n\nContinue from here."
    );
    if let Some(words) = instructions.map(str::trim).filter(|s| !s.is_empty()) {
        text.push_str("\n\nWhen compacting, the user said: ");
        text.push_str(words);
    }
    Message::user(text)
}

/// Tokens one content block counts for.
fn block_tokens(block: &ContentBlock) -> u64 {
    match block {
        ContentBlock::Text { text } => estimate_tokens(text),
        ContentBlock::Image { .. } => IMAGE_TOKENS,
        ContentBlock::Thinking { thinking, .. } => estimate_tokens(thinking),
        ContentBlock::RedactedThinking { data } => estimate_tokens(data),
        ContentBlock::ToolUse { id, name, input } => {
            estimate_tokens(id) + estimate_tokens(name) + estimate_tokens(&input.to_string())
        }
        ContentBlock::ToolResult {
            tool_use_id,
            content,
            ..
        } => {
            estimate_tokens(tool_use_id)
                + content
                    .iter()
                    .map(|c| match c {
                        ToolResultContent::Text { text } => estimate_tokens(text),
                        ToolResultContent::Image { .. } => IMAGE_TOKENS,
                    })
                    .sum::<u64>()
        }
        ContentBlock::Opaque { raw, .. } => estimate_tokens(&raw.to_string()),
    }
}

/// Tokens the messages count for, framing included.
fn messages_tokens(messages: &[Message]) -> u64 {
    messages
        .iter()
        .map(|m| PER_MESSAGE_TOKENS + m.content.iter().map(block_tokens).sum::<u64>())
        .sum()
}

/// The messages of a compaction request: `messages`, with error results for
/// calls the last assistant message left unanswered, then the prompt.
fn request_messages(messages: &[Message], instructions: Option<&str>) -> Vec<Message> {
    let mut out = messages.to_vec();
    if let Some(last) = out.last()
        && last.role == Role::Assistant
        && last.has_tool_use()
    {
        let results = last
            .tool_uses()
            .map(|(id, _, _)| ContentBlock::tool_result(id, UNANSWERED_CALL, true))
            .collect();
        out.push(Message::new(Role::User, results));
    }
    out.push(Message::user(compaction_prompt(instructions)));
    out
}

/// Where to cut `messages` to drop about the oldest half: just before a user
/// message that answers no tool call, so the rest stands on its own. `None`
/// when no such place exists after the first message.
fn half_cut(messages: &[Message]) -> Option<usize> {
    let clean = |i: &usize| {
        let m = &messages[*i];
        m.role == Role::User && m.tool_results().next().is_none()
    };
    let mid = messages.len() / 2;
    (mid.max(1)..messages.len())
        .find(clean)
        .or_else(|| (1..mid).rev().find(clean))
}

/// Ask the model for a summary of `messages`; with it, what the call used.
async fn summarise(
    messages: &[Message],
    provider: &dyn Provider,
    model: &str,
    instructions: Option<&str>,
    cancel: CancellationToken,
) -> Result<(String, Usage), ProviderError> {
    let mut request = ModelRequest::simple(model, request_messages(messages, instructions));
    request.max_tokens = SUMMARY_MAX_TOKENS;
    request.thinking = ThinkingMode::Off;
    request.purpose = RequestPurpose::Compaction;
    let response = provider::complete(provider, request, cancel).await?;
    if response.stop == StopReason::ContextWindowExceeded {
        return Err(ProviderError::ContextTooLong(
            "the summary request did not fit the context window".to_string(),
        ));
    }
    let summary = response.message.text().trim().to_string();
    if summary.is_empty() {
        return Err(ProviderError::Other("empty summary".to_string()));
    }
    Ok((summary, response.usage))
}

#[keel_core::async_trait]
impl ContextEngine for DefaultContextEngine {
    fn estimate(&self, system: &[SystemBlock], messages: &[Message], tools: &[ToolSpec]) -> u64 {
        let system_tokens: u64 = system.iter().map(|b| estimate_tokens(&b.text)).sum();
        let tool_tokens: u64 = tools
            .iter()
            .map(|t| estimate_tokens(&serde_json::to_string(t).unwrap_or_default()))
            .sum();
        system_tokens + tool_tokens + messages_tokens(messages)
    }

    async fn compact(
        &self,
        messages: &[Message],
        provider: &dyn Provider,
        model: &str,
        instructions: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<Compaction, ProviderError> {
        let tokens_before = messages_tokens(messages);
        let first = summarise(
            messages,
            provider,
            model,
            instructions,
            cancel.child_token(),
        )
        .await;
        let (summary, usage) = match first {
            Err(ProviderError::ContextTooLong(why)) => {
                let Some(cut) = half_cut(messages) else {
                    return Err(ProviderError::ContextTooLong(why));
                };
                tracing::debug!(
                    cut,
                    "summary request too long; dropping the oldest messages"
                );
                summarise(&messages[cut..], provider, model, instructions, cancel).await?
            }
            other => other?,
        };
        let fresh = vec![summary_message(&summary, instructions)];
        Ok(Compaction {
            tokens_after: messages_tokens(&fresh),
            summary,
            messages: fresh,
            messages_before: messages.len(),
            tokens_before,
            usage,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::message::{ImageSource, check_transcript};
    use keel_core::testing::ScriptedProvider;
    use serde_json::json;

    fn engine() -> DefaultContextEngine {
        DefaultContextEngine::new(ContextConfig::default())
    }

    fn call(id: &str) -> Message {
        Message::new(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: id.to_string(),
                name: "Read".to_string(),
                input: json!({"file_path": "src/main.rs"}),
            }],
        )
    }

    fn conversation() -> Vec<Message> {
        vec![
            Message::user("fix the build"),
            call("t1"),
            Message::new(
                Role::User,
                vec![ContentBlock::tool_result("t1", "fn main() {}", false)],
            ),
            Message::assistant("the build is fixed"),
            Message::user("now the tests"),
            Message::assistant("the tests pass"),
        ]
    }

    #[test]
    fn estimate_counts_text_tools_and_images() {
        let e = engine();
        assert_eq!(e.estimate(&[], &[], &[]), 0);
        // 9 bytes -> 3 tokens, plus 4 for the message.
        assert_eq!(e.estimate(&[], &[Message::user("123456789")], &[]), 7);
        assert_eq!(e.estimate(&[SystemBlock::new("123456")], &[], &[]), 2);

        let spec = ToolSpec::new("echo", "Echoes.", json!({"type": "object"}));
        let spec_len = serde_json::to_string(&spec).unwrap().len() as u64;
        assert_eq!(e.estimate(&[], &[], &[spec]), spec_len.div_ceil(3));

        let image = ImageSource {
            media_type: "image/png".into(),
            data: "AAAA".into(),
        };
        let with_image = Message::new(
            Role::User,
            vec![
                ContentBlock::Image {
                    source: image.clone(),
                },
                ContentBlock::ToolResult {
                    tool_use_id: "abc".into(),
                    content: vec![
                        ToolResultContent::Image { source: image },
                        ToolResultContent::text("123"),
                    ],
                    is_error: false,
                },
            ],
        );
        assert_eq!(
            e.estimate(&[], &[with_image], &[]),
            4 + IMAGE_TOKENS + 1 + IMAGE_TOKENS + 1
        );

        let input = json!({"file_path": "src/main.rs"});
        assert_eq!(
            e.estimate(&[], &[call("t1")], &[]),
            4 + 1 + 2 + estimate_tokens(&input.to_string())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn compact_builds_a_valid_request_and_fresh_history() {
        let p = ScriptedProvider::new();
        p.push_text("  The user wants the tests fixed. Next: run cargo test.  ");
        let messages = conversation();
        let c = engine()
            .compact(&messages, &p, "m1", None, CancellationToken::new())
            .await
            .unwrap();

        let reqs = p.requests();
        assert_eq!(reqs.len(), 1);
        let req = &reqs[0];
        assert_eq!(check_transcript(&req.messages), Ok(()));
        assert!(req.tools.is_empty());
        assert!(req.system.is_empty());
        assert_eq!(req.model, "m1");
        assert_eq!(req.purpose, RequestPurpose::Compaction);
        assert_eq!(req.thinking, ThinkingMode::Off);
        assert_eq!(req.max_tokens, 8_000);
        assert_eq!(req.messages.len(), messages.len() + 1);
        assert_eq!(req.messages.last().unwrap().text(), compaction_prompt(None));

        assert_eq!(
            c.summary,
            "The user wants the tests fixed. Next: run cargo test."
        );
        assert_eq!(c.messages.len(), 1);
        assert_eq!(c.messages[0].role, Role::User);
        assert_eq!(
            c.messages[0].text(),
            "Summary of the conversation so far, written when the context was compacted:\n\n\
             The user wants the tests fixed. Next: run cargo test.\n\nContinue from here."
        );
        assert_eq!(c.messages_before, 6);
        assert_eq!(c.tokens_before, engine().estimate(&[], &messages, &[]));
        assert_eq!(c.tokens_after, engine().estimate(&[], &c.messages, &[]));
        assert!(c.tokens_after < c.tokens_before);
    }

    #[tokio::test(start_paused = true)]
    async fn compact_appends_error_results_for_dangling_tool_use() {
        let p = ScriptedProvider::new();
        p.push_text("summary");
        let messages = vec![Message::user("read it"), call("t9")];
        engine()
            .compact(&messages, &p, "m", None, CancellationToken::new())
            .await
            .unwrap();
        let req = &p.requests()[0];
        assert_eq!(check_transcript(&req.messages), Ok(()));
        assert_eq!(req.messages.len(), 4);
        let results: Vec<_> = req.messages[2].tool_results().collect();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, "t9");
        assert!(results[0].2, "an error result");
    }

    #[tokio::test(start_paused = true)]
    async fn compact_ignores_tool_use_in_the_reply() {
        let p = ScriptedProvider::new();
        p.push(p.tool_use_response(Some("the summary"), "t1", "Read", json!({})));
        let c = engine()
            .compact(&conversation(), &p, "m", None, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(c.summary, "the summary");
        assert_eq!(c.messages.len(), 1);
        assert!(!c.messages[0].has_tool_use());

        p.push(p.tool_use_response(None, "t2", "Read", json!({})));
        let err = engine()
            .compact(&conversation(), &p, "m", None, CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(err, ProviderError::Other("empty summary".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn compact_retries_after_context_too_long_with_half_the_messages() {
        let p = ScriptedProvider::new();
        p.push_error(ProviderError::ContextTooLong("too big".into()));
        p.push_text("shorter summary");
        let messages = conversation();
        let c = engine()
            .compact(&messages, &p, "m", None, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(c.summary, "shorter summary");
        assert_eq!(c.messages_before, 6);
        let reqs = p.requests();
        assert_eq!(reqs.len(), 2);
        // The cut falls just before "now the tests" (index 4): the first user
        // message at or after the middle that answers no tool call.
        assert_eq!(reqs[1].messages.len(), 3);
        assert_eq!(reqs[1].messages[0].text(), "now the tests");
        assert_eq!(check_transcript(&reqs[1].messages), Ok(()));

        // A second refusal is the caller's to handle.
        p.push_error(ProviderError::ContextTooLong("too big".into()));
        p.push_error(ProviderError::ContextTooLong("still too big".into()));
        let err = engine()
            .compact(&messages, &p, "m", None, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, ProviderError::ContextTooLong(_)));

        // Nowhere to cut: the error comes back at once.
        p.push_error(ProviderError::ContextTooLong("too big".into()));
        let one = vec![Message::user("only one")];
        let err = engine()
            .compact(&one, &p, "m", None, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, ProviderError::ContextTooLong(_)));
        assert_eq!(p.remaining(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn compact_keeps_the_users_instructions() {
        let p = ScriptedProvider::new();
        p.push_text("summary");
        let c = engine()
            .compact(
                &conversation(),
                &p,
                "m",
                Some("keep the failing test names"),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let prompt = p.requests()[0].messages.last().unwrap().text();
        assert!(prompt.ends_with("keep the failing test names"), "{prompt}");
        assert!(prompt.starts_with(&compaction_prompt(None)));
        let text = c.messages[0].text();
        assert!(
            text.ends_with(
                "Continue from here.\n\nWhen compacting, the user said: keep the failing test names"
            ),
            "{text}"
        );
    }

    #[test]
    fn half_cut_skips_tool_results() {
        assert_eq!(half_cut(&conversation()), Some(4));
        let short = vec![Message::user("a"), Message::user("b")];
        assert_eq!(half_cut(&short), Some(1));
        assert_eq!(half_cut(&[Message::user("a")]), None);
    }
}
