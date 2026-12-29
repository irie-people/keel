//! The context engine: how big the conversation is and how it is compacted.

use crate::CancellationToken;
use crate::event::Event;
use crate::message::Message;
use crate::provider::{ModelRequest, Provider, ProviderError, SystemBlock, Usage};
use crate::tool::ToolSpec;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// How full the context window is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBudget {
    /// Tokens the last request used, or an estimate before any request.
    pub used: u64,
    /// The model's window.
    pub window: u64,
}

impl ContextBudget {
    pub fn new(used: u64, window: u64) -> Self {
        Self { used, window }
    }

    /// `used / window`, 0 for an unknown window.
    pub fn fraction(&self) -> f64 {
        if self.window == 0 {
            0.0
        } else {
            self.used as f64 / self.window as f64
        }
    }

    /// True once the window is fuller than `threshold` (0.75 = three quarters).
    pub fn over(&self, threshold: f64) -> bool {
        self.fraction() >= threshold
    }
}

/// What a compaction did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Compaction {
    /// The summary the model wrote.
    pub summary: String,
    /// The new transcript: starts with a user message carrying the summary.
    pub messages: Vec<Message>,
    pub messages_before: usize,
    /// The estimate before, in tokens.
    pub tokens_before: u64,
    /// The estimate after, in tokens.
    pub tokens_after: u64,
    /// What the summarising call used, so the session's totals include it.
    #[serde(default)]
    pub usage: Usage,
}

/// Estimates the context and compacts it. keel-context has the default.
#[async_trait]
pub trait ContextEngine: Send + Sync {
    /// A cheap estimate in tokens of what a request with these parts costs in
    /// context, for before a provider has reported usage.
    fn estimate(&self, system: &[SystemBlock], messages: &[Message], tools: &[ToolSpec]) -> u64;

    /// Replace `messages` with a shorter transcript that keeps what matters,
    /// asking `model` on `provider` for the summary. `instructions` is what
    /// the user asked to keep, if anything. The new transcript starts fresh:
    /// no assistant message from before survives, so preserved thinking never
    /// sees an edited history.
    async fn compact(
        &self,
        messages: &[Message],
        provider: &dyn Provider,
        model: &str,
        instructions: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<Compaction, ProviderError>;

    /// [`compact`](Self::compact) for a live session. `log` is all of it, from
    /// its first event: an engine may take from it what a summary would only
    /// repeat. `next` is the request the session would send now: one that only
    /// adds to it finds the conversation in the provider's cache. By default
    /// neither is looked at.
    async fn compact_live(
        &self,
        _log: &[Event],
        next: ModelRequest,
        provider: &dyn Provider,
        instructions: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<Compaction, ProviderError> {
        self.compact(&next.messages, provider, &next.model, instructions, cancel)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_fraction_and_threshold() {
        let b = ContextBudget::new(75, 100);
        assert!((b.fraction() - 0.75).abs() < 1e-9);
        assert!(b.over(0.75));
        assert!(!b.over(0.76));
        assert_eq!(ContextBudget::new(5, 0).fraction(), 0.0);
    }
}
