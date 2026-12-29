//! One model call: the request, and the reply as it streams in.

use crate::session::AgentSession;
use futures::StreamExt;
use keel_core::CancellationToken;
use keel_core::event::EventKind;
use keel_core::provider::{
    CacheHints, ModelRequest, ModelResponse, ProviderError, RequestPurpose, Speed, StreamEvent,
};

impl AgentSession {
    /// The request for the next model call.
    pub(crate) fn request(&self) -> ModelRequest {
        ModelRequest {
            model: self.deps.model.id.clone(),
            system: self.opts.system.clone(),
            messages: self.messages.clone(),
            tools: self.specs.clone(),
            max_tokens: self.opts.max_tokens.min(self.deps.model.max_output_tokens),
            effort: self.opts.effort,
            thinking: self.opts.thinking,
            cache: CacheHints::default(),
            speed: Speed::Standard,
            stop_sequences: Vec::new(),
            purpose: RequestPurpose::Turn,
            session_id: Some(self.log.session_id().clone()),
        }
    }

    /// One streamed model call: deltas go to the sink, the finished reply
    /// comes back. A cancelled call ends with `ProviderError::Cancelled` and
    /// its partial reply is dropped.
    pub(crate) async fn stream_once(
        &self,
        request: ModelRequest,
        cancel: &CancellationToken,
    ) -> Result<ModelResponse, ProviderError> {
        let provider = self.deps.provider.clone();
        let mut stream = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            s = provider.stream(request, cancel.child_token()) => s?,
        };
        loop {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                ev = stream.next() => ev,
            };
            match next {
                None => {
                    return Err(ProviderError::Stream(
                        "the stream ended without a completed message".to_string(),
                    ));
                }
                Some(Err(e)) => return Err(e),
                Some(Ok(event)) => match event {
                    StreamEvent::TextDelta { text, .. } => {
                        self.log.show(EventKind::TextDelta { text });
                    }
                    StreamEvent::ThinkingDelta { text, .. } => {
                        self.log.show(EventKind::ThinkingDelta { text });
                    }
                    StreamEvent::ToolInputDelta { partial_json, .. } => {
                        self.log.show(EventKind::ToolInputDelta { partial_json });
                    }
                    StreamEvent::Completed(response) => return Ok(response),
                    StreamEvent::MessageStart { .. }
                    | StreamEvent::ToolUseStart { .. }
                    | StreamEvent::BlockStop { .. }
                    | StreamEvent::Usage(_) => {}
                },
            }
        }
    }
}
