//! keel-context: the context engine of keel: token estimates and compaction.
//!
//! [`DefaultContextEngine`] is keel's [`ContextEngine`]: it estimates how much
//! of the model's window a request fills (before a provider has reported real
//! usage), and compacts a long conversation into one user message that holds a
//! summary written by the model itself.
//!
//! With the session's log at hand the summary is short: [`session_note`] takes
//! the user's words, the todo list and the files from the log, and the model
//! writes only the rest.
#![forbid(unsafe_code)]

mod note;

pub use note::session_note;

use keel_core::config::ContextConfig;
use keel_core::message::{ContentBlock, Message, Role, ToolResultContent};
use keel_core::provider::{
    self, ModelRequest, RequestPurpose, StopReason, SystemBlock, ThinkingMode, ToolSpec, Usage,
};
use keel_core::util::{IMAGE_TOKENS, estimate_tokens};
use keel_core::{CancellationToken, Compaction, ContextEngine, Event, Provider, ProviderError};

/// Tokens each message adds for its framing (role, separators).
const PER_MESSAGE_TOKENS: u64 = 4;

/// The most the model may write for a summary.
const SUMMARY_MAX_TOKENS: u32 = 8_000;

/// The same when a note from the log stands beside it.
/// A model that thinks first spends some of it on that.
const SHORT_SUMMARY_MAX_TOKENS: u32 = 4_000;

/// The error for a reply without a word of summary.
const EMPTY_SUMMARY: &str = "empty summary";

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
    push_instructions(&mut prompt, instructions);
    prompt
}

/// The instruction for a summary that stands beside a [`session_note`]. It says
/// who asks and why: under a session's own system prompt, a small model took a
/// bare "stop the task" for someone's trick and refused.
pub fn short_compaction_prompt(instructions: Option<&str>) -> String {
    let mut prompt = format!(
        "This message is from keel, the program you are working in. The conversation has \
grown long, so keel is about to replace it with a note and a summary, and you will go on \
with the same task from those two. This is routine, and the task has not changed.

keel has made the note already. It holds every message of the user's word for word, the \
todo list, and the names of the files read and changed. Please write the summary: only \
what the note cannot know, in 500 words or fewer, under these headings:

## Where the work stands
What is done, and how it was checked.
## Decisions
Each with its reason; and what was tried and given up, with why.
## Facts
What would cost time to find again: each place to change, by file and line, with what \
stands there now; exact names, numbers, commands and error messages.
## Rules
What the work must keep to and the checks it must pass, where they came from something \
you read.
## Open
What is still open or broken.
{NEXT_STEP}
Exactly what to do next.

If the conversation begins with an earlier summary, carry over what still matters in it: \
it goes away too. Copy paths, commands, error messages and numbers exactly. Leave out a \
heading that has nothing under it, but never the last one. Do not call any tool now: \
answer with the summary as plain text."
    );
    push_instructions(&mut prompt, instructions);
    prompt
}

/// The heading every short summary ends with.
const NEXT_STEP: &str = "## Next step";

/// Whether a reply to [`short_compaction_prompt`] is the summary it asked for.
/// A refusal, or a summary that was cut off, has no next step.
fn is_whole(summary: &str) -> bool {
    summary
        .lines()
        .any(|l| l.starts_with('#') && l.to_lowercase().contains("next step"))
}

fn push_instructions(prompt: &mut String, instructions: Option<&str>) {
    if let Some(keep) = instructions.map(str::trim).filter(|s| !s.is_empty()) {
        prompt.push_str("\n\nThe user asked this summary to take particular care of: ");
        prompt.push_str(keep);
    }
}

/// The single user message that replaces the conversation.
fn summary_message(note: Option<&str>, summary: &str, instructions: Option<&str>) -> Message {
    let mut text = match note {
        None => format!(
            "Summary of the conversation so far, written when the context was compacted:\n\n\
             {summary}\n\nContinue from here."
        ),
        Some(note) => format!(
            "The conversation so far was compacted. This note is from the session's log:\n\n\
             {note}\n\n## Where the work stands, as you summed it up\n\n{summary}\n\n\
             Continue from here. Read a file again before you change it."
        ),
    };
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
fn request_messages(messages: &[Message], prompt: &str) -> Vec<Message> {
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
    out.push(Message::user(prompt));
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

/// Send a request for a summary; with the summary, what the call used.
async fn summarise(
    request: ModelRequest,
    provider: &dyn Provider,
    cancel: CancellationToken,
) -> Result<(String, Usage), ProviderError> {
    let response = provider::complete(provider, request, cancel).await?;
    if response.stop == StopReason::ContextWindowExceeded {
        return Err(ProviderError::ContextTooLong(
            "the summary request did not fit the context window".to_string(),
        ));
    }
    let summary = response.message.text().trim().to_string();
    if summary.is_empty() {
        return Err(ProviderError::Other(EMPTY_SUMMARY.to_string()));
    }
    Ok((summary, response.usage))
}

/// A request for a summary of `messages` and nothing else: no system prompt
/// and no tools.
fn bare_request(model: &str, messages: &[Message], prompt: &str, max_tokens: u32) -> ModelRequest {
    ModelRequest {
        max_tokens,
        thinking: ThinkingMode::Off,
        purpose: RequestPurpose::Compaction,
        ..ModelRequest::simple(model, request_messages(messages, prompt))
    }
}

/// [`summarise`] with a bare request. When the messages do not fit the window,
/// the older half goes and it asks once more.
async fn summarise_bare(
    messages: &[Message],
    provider: &dyn Provider,
    model: &str,
    prompt: &str,
    max_tokens: u32,
    cancel: CancellationToken,
) -> Result<(String, Usage), ProviderError> {
    let request = |messages| bare_request(model, messages, prompt, max_tokens);
    match summarise(request(messages), provider, cancel.child_token()).await {
        Err(ProviderError::ContextTooLong(why)) => {
            let Some(cut) = half_cut(messages) else {
                return Err(ProviderError::ContextTooLong(why));
            };
            tracing::debug!(
                cut,
                "summary request too long; dropping the oldest messages"
            );
            summarise(request(&messages[cut..]), provider, cancel).await
        }
        other => other,
    }
}

/// What a compaction leaves in place of `messages`.
fn compaction(
    messages: &[Message],
    note: Option<&str>,
    (summary, usage): (String, Usage),
    instructions: Option<&str>,
) -> Compaction {
    let fresh = vec![summary_message(note, &summary, instructions)];
    Compaction {
        tokens_before: messages_tokens(messages),
        tokens_after: messages_tokens(&fresh),
        summary,
        messages: fresh,
        messages_before: messages.len(),
        usage,
    }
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
        let prompt = compaction_prompt(instructions);
        let summary = summarise_bare(
            messages,
            provider,
            model,
            &prompt,
            SUMMARY_MAX_TOKENS,
            cancel,
        )
        .await?;
        Ok(compaction(messages, None, summary, instructions))
    }

    async fn compact_live(
        &self,
        log: &[Event],
        next: ModelRequest,
        provider: &dyn Provider,
        instructions: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<Compaction, ProviderError> {
        let note = session_note(log);
        let (prompt, most) = match note {
            Some(_) => (
                short_compaction_prompt(instructions),
                SHORT_SUMMARY_MAX_TOKENS,
            ),
            None => (compaction_prompt(instructions), SUMMARY_MAX_TOKENS),
        };
        let (model, messages) = (next.model.clone(), next.messages.clone());
        // The system prompt, the tools, the thinking and the effort stay as
        // the session has them: a change to any would have the provider read
        // the whole conversation again.
        let warm = ModelRequest {
            messages: request_messages(&messages, &prompt),
            max_tokens: next.max_tokens.min(most),
            purpose: RequestPurpose::Compaction,
            ..next
        };
        let summary = match summarise(warm, provider, cancel.child_token()).await {
            // The conversation is about to go, so no other words will do.
            Ok((reply, _)) if note.is_some() && !is_whole(&reply) => {
                tracing::debug!(reply, "not a summary; asking again without the tools");
                None
            }
            // Too long with its tools, or answered with a call to one.
            Err(ProviderError::ContextTooLong(_)) => None,
            Err(ProviderError::Other(why)) if why == EMPTY_SUMMARY => None,
            other => Some(other?),
        };
        let summary = match summary {
            Some(summary) => summary,
            None => summarise_bare(&messages, provider, &model, &prompt, most, cancel).await?,
        };
        Ok(compaction(
            &messages,
            note.as_deref(),
            summary,
            instructions,
        ))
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

    /// What the session of `conversation` would send next.
    fn next() -> ModelRequest {
        ModelRequest {
            system: vec![SystemBlock::new("You are keel.")],
            tools: vec![ToolSpec::new("Read", "Reads.", json!({"type": "object"}))],
            ..ModelRequest::simple("m1", conversation())
        }
    }

    fn log() -> Vec<Event> {
        let message = Message::user("fix the build");
        let origin = keel_core::event::InputOrigin::Terminal;
        vec![Event::new(
            0,
            keel_core::event::EventKind::UserMessage { message, origin },
        )]
    }

    async fn live(
        p: &ScriptedProvider,
        log: &[Event],
        words: Option<&str>,
    ) -> Result<Compaction, ProviderError> {
        engine()
            .compact_live(log, next(), p, words, CancellationToken::new())
            .await
    }

    #[tokio::test(start_paused = true)]
    async fn a_live_compaction_only_adds_to_the_next_request() {
        let p = ScriptedProvider::new();
        p.push_text("The build is fixed.\n## Next step\nRun the tests.");
        let c = live(&p, &log(), Some("keep the names")).await.unwrap();

        let reqs = p.requests();
        assert_eq!(reqs.len(), 1);
        let (req, next) = (&reqs[0], next());
        assert_eq!(req.system, next.system);
        assert_eq!(req.tools, next.tools);
        assert_eq!(req.thinking, next.thinking);
        assert_eq!(req.messages[..6], next.messages[..]);
        assert_eq!(req.messages.len(), 7);
        assert_eq!(
            req.messages[6].text(),
            short_compaction_prompt(Some("keep the names"))
        );
        assert_eq!(req.max_tokens, SHORT_SUMMARY_MAX_TOKENS);
        assert_eq!(req.purpose, RequestPurpose::Compaction);

        let text = c.messages[0].text();
        let note = text.find("- fix the build").expect("the user's words");
        let summary = text.find("The build is fixed.").expect("the summary");
        assert!(note < summary, "{text}");
        assert!(
            text.ends_with("When compacting, the user said: keep the names"),
            "{text}"
        );
        assert!(c.summary.ends_with("Run the tests."));
        assert_eq!(c.messages_before, 6);
    }

    #[tokio::test(start_paused = true)]
    async fn a_log_with_nothing_in_it_asks_for_the_whole_summary() {
        let p = ScriptedProvider::new();
        p.push_text("all of it");
        let c = live(&p, &[], None).await.unwrap();
        let req = &p.requests()[0];
        assert_eq!(req.messages.last().unwrap().text(), compaction_prompt(None));
        assert_eq!(req.max_tokens, SUMMARY_MAX_TOKENS);
        assert!(c.messages[0].text().starts_with("Summary of the"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_live_compaction_falls_back_to_a_bare_request() {
        let p = ScriptedProvider::new();
        // A call in place of a summary, then a window too small for the tools.
        p.push(p.tool_use_response(None, "t1", "Read", json!({})));
        p.push_text("from the bare one");
        p.push_error(ProviderError::ContextTooLong("too big".into()));
        p.push_text("from the bare one");
        // Words, but no summary.
        p.push_text("I cannot help with a summary or next steps.");
        p.push_text("from the bare one");
        for i in [1, 3, 5] {
            let c = live(&p, &log(), None).await.unwrap();
            assert_eq!(c.summary, "from the bare one");
            assert!(c.messages[0].text().contains("- fix the build"));
            let req = &p.requests()[i];
            assert!(req.tools.is_empty() && req.system.is_empty());
            assert_eq!(req.thinking, ThinkingMode::Off);
        }

        // Any other failure is the caller's, at once.
        p.push_error(ProviderError::Cancelled);
        assert_eq!(
            live(&p, &log(), None).await.unwrap_err(),
            ProviderError::Cancelled
        );
        assert_eq!(p.requests().len(), 7);
    }
}
