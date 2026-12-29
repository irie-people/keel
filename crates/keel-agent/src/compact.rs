//! Compacting the conversation, when the window fills or the user asks.

use crate::hooks::because;
use crate::session::{AgentError, AgentSession};
use keel_core::CancellationToken;
use keel_core::event::{EventKind, InputOrigin};
use keel_core::hooks::{HookEvent, HookVerdict};
use serde_json::json;

/// What set a compaction off, under the names the hooks know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trigger {
    /// The user's `/compact`.
    Manual,
    /// The window is full.
    Auto,
}

/// How a compaction that did not fail went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Compacted {
    /// The conversation is the summary now.
    Done,
    /// A hook refused; nothing changed.
    Refused,
    /// A hook ended the turn; nothing changed.
    Stopped,
}

impl AgentSession {
    /// Replace the conversation with the context engine's summary, unless a
    /// `PreCompact` hook refuses. Persists `Compacted`, then each new message
    /// as a `UserMessage`, so a replay from the last `Compacted` rebuilds
    /// exactly the new history.
    pub(crate) async fn compact_now(
        &mut self,
        trigger: Trigger,
        instructions: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Compacted, AgentError> {
        let name = match trigger {
            Trigger::Manual => "manual",
            Trigger::Auto => "auto",
        };
        let hook = self
            .fire(
                HookEvent::PreCompact,
                Some(name),
                || json!({"trigger": name, "custom_instructions": instructions}),
                cancel,
            )
            .await?;
        if hook.stop.is_some() {
            return Ok(Compacted::Stopped);
        }
        if hook.blocked || hook.verdict == Some(HookVerdict::Deny) {
            self.log.warn(because(
                "a hook refused to compact the conversation",
                &hook.reason,
            ));
            return Ok(Compacted::Refused);
        }
        // What a hook adds here is for whoever writes the summary.
        let wanted: Vec<&str> = instructions
            .into_iter()
            .chain(hook.context.as_deref())
            .collect();
        let instructions = (!wanted.is_empty()).then(|| wanted.join("\n"));

        self.log.show(EventKind::Status {
            text: "compacting the conversation".to_string(),
        });
        let (_, log) = self.deps.store.load(self.session_id()).await?;
        let compaction = self
            .deps
            .context
            .compact_live(
                &log,
                self.request(),
                self.deps.provider.as_ref(),
                instructions.as_deref(),
                cancel.clone(),
            )
            .await?;
        // One write: a log that ends between the two would resume empty.
        let mut events = vec![EventKind::Compacted {
            summary: compaction.summary,
            messages_before: compaction.messages_before,
            tokens_before: compaction.tokens_before,
            tokens_after: compaction.tokens_after,
            usage: compaction.usage,
        }];
        events.extend(
            compaction
                .messages
                .iter()
                .map(|message| EventKind::UserMessage {
                    message: message.clone(),
                    origin: InputOrigin::Loop,
                }),
        );
        self.log.persist_all(events).await?;
        self.messages = compaction.messages;
        self.last_usage = None;
        Ok(Compacted::Done)
    }

    /// Compact the conversation now (the user's `/compact`), keeping what
    /// `instructions` asks for. Nothing happens to an empty conversation, or
    /// when a hook refuses; the user is told why.
    pub async fn compact(
        &mut self,
        instructions: Option<String>,
        cancel: CancellationToken,
    ) -> Result<(), AgentError> {
        self.flush_pending().await?;
        self.repair_dangling().await?;
        if self.messages.is_empty() {
            return Ok(());
        }
        self.compact_now(Trigger::Manual, instructions.as_deref(), &cancel)
            .await?;
        Ok(())
    }
}
