//! Test doubles shared by every crate. Compiled for this crate's own tests and
//! for others under the `testing` feature:
//! `keel-core = { workspace = true, features = ["testing"] }` in their
//! `[dev-dependencies]`. Nothing here sleeps, polls or reaches the network.

use crate::CancellationToken;
use crate::message::{ContentBlock, Message};
use crate::money::Pricing;
use crate::provider::{
    ModelInfo, ModelRequest, ModelResponse, Provider, ProviderError, ResponseStream, StopReason,
    StreamEvent, Usage,
};
use async_trait::async_trait;
use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

type Scripted = Mutex<VecDeque<Result<ModelResponse, ProviderError>>>;

/// A provider that answers each call from a queue, in order, and records every
/// request it was given. An empty queue is an error, so a test that makes one
/// call too many fails instead of hanging.
#[derive(Debug)]
pub struct ScriptedProvider {
    name: String,
    queue: Scripted,
    requests: Mutex<Vec<ModelRequest>>,
}

impl ScriptedProvider {
    /// Registered as `scripted`.
    pub fn new() -> Self {
        Self::named("scripted")
    }

    /// Registered under `name`, to stand in for a real provider in a registry.
    pub fn named(name: &str) -> Self {
        Self {
            name: name.to_string(),
            queue: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
        }
    }

    pub fn push(&self, response: ModelResponse) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(Ok(response));
    }

    /// Queue a plain text answer that ends the turn.
    pub fn push_text(&self, text: &str) {
        self.push(self.text_response(text));
    }

    /// Queue a failure for the next call.
    pub fn push_error(&self, error: ProviderError) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(Err(error));
    }

    /// A finished response with one text block and a little usage, as this
    /// provider would answer it.
    pub fn text_response(&self, text: &str) -> ModelResponse {
        ModelResponse {
            message: Message::assistant(text),
            stop: StopReason::EndTurn,
            usage: Usage {
                input_tokens: 10,
                output_tokens: u64::try_from(text.len() / 3 + 1).unwrap_or(1),
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
            model: "scripted-model".to_string(),
            provider: self.name.clone(),
            id: None,
        }
    }

    /// Every request made so far, oldest first.
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How many answers are still queued.
    pub fn remaining(&self) -> usize {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    fn info(&self, model: &str) -> ModelInfo {
        ModelInfo {
            id: model.to_string(),
            provider: self.name.clone(),
            display_name: model.to_string(),
            context_window: 200_000,
            max_output_tokens: 16_000,
            supports_tools: true,
            supports_images: true,
            supports_thinking: false,
            supports_effort: false,
            supports_caching: true,
            pricing: Some(Pricing::FREE),
        }
    }
}

impl Default for ScriptedProvider {
    fn default() -> Self {
        Self::new()
    }
}

/// The events a real provider would stream for `response`: a start, each
/// block's deltas and stop, the usage, then the completed message.
pub fn stream_events(response: &ModelResponse) -> Vec<StreamEvent> {
    let mut events = vec![StreamEvent::MessageStart {
        id: response.id.clone(),
        model: response.model.clone(),
    }];
    for (index, block) in response.message.content.iter().enumerate() {
        match block {
            ContentBlock::Text { text } => events.push(StreamEvent::TextDelta {
                index,
                text: text.clone(),
            }),
            ContentBlock::Thinking { thinking, .. } => events.push(StreamEvent::ThinkingDelta {
                index,
                text: thinking.clone(),
            }),
            ContentBlock::ToolUse { id, name, input } => {
                events.push(StreamEvent::ToolUseStart {
                    index,
                    id: id.clone(),
                    name: name.clone(),
                });
                events.push(StreamEvent::ToolInputDelta {
                    index,
                    partial_json: input.to_string(),
                });
            }
            _ => {}
        }
        events.push(StreamEvent::BlockStop { index });
    }
    events.push(StreamEvent::Usage(response.usage));
    events.push(StreamEvent::Completed(response.clone()));
    events
}

#[async_trait]
impl Provider for ScriptedProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model_info(&self, model: &str) -> Option<ModelInfo> {
        Some(self.info(model))
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(vec![self.info("scripted-model")])
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ResponseStream, ProviderError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let next = self
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .ok_or_else(|| {
                ProviderError::Other(
                    "scripted provider: no answer queued for this call".to_string(),
                )
            })?;
        let response = next?;
        let events = stream_events(&response).into_iter().map(Ok);
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::complete;
    use serde_json::json;

    #[tokio::test]
    async fn answers_in_order_and_records_requests() {
        let p = ScriptedProvider::new();
        p.push_text("one");
        p.push_text("two");
        let r1 = complete(
            &p,
            ModelRequest::simple("m", vec![Message::user("a")]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let r2 = complete(
            &p,
            ModelRequest::simple("m", vec![Message::user("b")]),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(r1.message.text(), "one");
        assert_eq!(r2.message.text(), "two");
        assert_eq!(r2.provider, "scripted");
        let reqs = p.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[1].messages[0].text(), "b");
        assert_eq!(p.remaining(), 0);
    }

    #[tokio::test]
    async fn an_empty_queue_is_an_error_not_a_hang() {
        let p = ScriptedProvider::new();
        let err = complete(
            &p,
            ModelRequest::simple("m", vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ProviderError::Other(_)), "{err}");
        p.push_error(ProviderError::Overloaded("busy".into()));
        let err = complete(
            &p,
            ModelRequest::simple("m", vec![]),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(err.is_retryable());
    }

    #[tokio::test]
    async fn a_cancelled_token_cancels() {
        let p = ScriptedProvider::new();
        p.push_text("never");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = p
            .stream(ModelRequest::simple("m", vec![]), cancel)
            .await
            .err();
        assert_eq!(err, Some(ProviderError::Cancelled));
    }

    #[test]
    fn stream_events_cover_every_block() {
        let p = ScriptedProvider::new();
        let mut response = p.text_response("hi");
        response.message.content.push(ContentBlock::ToolUse {
            id: "t1".into(),
            name: "Read".into(),
            input: json!({"file_path": "/a"}),
        });
        let events = stream_events(&response);
        assert!(matches!(events[0], StreamEvent::MessageStart { .. }));
        assert!(matches!(events[1], StreamEvent::TextDelta { index: 0, .. }));
        assert!(matches!(events[2], StreamEvent::BlockStop { index: 0 }));
        assert!(matches!(
            events[3],
            StreamEvent::ToolUseStart { index: 1, .. }
        ));
        assert!(matches!(
            events[4],
            StreamEvent::ToolInputDelta { index: 1, .. }
        ));
        assert!(matches!(events[5], StreamEvent::BlockStop { index: 1 }));
        assert!(matches!(events[6], StreamEvent::Usage(_)));
        assert!(matches!(events.last(), Some(StreamEvent::Completed(_))));
    }
}
