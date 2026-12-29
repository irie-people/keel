//! Test doubles shared by every crate. Compiled for this crate's own tests and
//! for others under the `testing` feature:
//! `keel-core = { workspace = true, features = ["testing"] }` in their
//! `[dev-dependencies]`. Nothing here sleeps, polls or reaches the network.

use crate::CancellationToken;
use crate::event::Event;
use crate::ids::SessionId;
use crate::message::{ContentBlock, Message};
use crate::money::Pricing;
use crate::permission::{Approval, Approver, PermissionRequest};
use crate::provider::{
    ModelInfo, ModelRequest, ModelResponse, Provider, ProviderError, ResponseStream, StopReason,
    StreamEvent, Usage,
};
use crate::store::{SessionMeta, SessionStore, StoreError};
use crate::tool::{
    AccessKind, InMemoryFileTracker, ProgressSink, Tool, ToolContext, ToolError, ToolLimits,
    ToolOutput, ToolSpec,
};
use async_trait::async_trait;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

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

    /// A finished response that calls `tool` with `input` (after optional
    /// text), as this provider would answer it; the call's id is `id`.
    pub fn tool_use_response(
        &self,
        text: Option<&str>,
        id: &str,
        tool: &str,
        input: serde_json::Value,
    ) -> ModelResponse {
        let mut content = Vec::new();
        if let Some(t) = text {
            content.push(ContentBlock::text(t));
        }
        content.push(ContentBlock::ToolUse {
            id: id.to_string(),
            name: tool.to_string(),
            input,
        });
        ModelResponse {
            message: Message::new(crate::message::Role::Assistant, content),
            stop: StopReason::ToolUse,
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
            model: "scripted-model".to_string(),
            provider: self.name.clone(),
            id: None,
        }
    }

    /// Queue a tool call for the next answer.
    pub fn push_tool_use(&self, id: &str, tool: &str, input: serde_json::Value) {
        self.push(self.tool_use_response(None, id, tool, input));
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
        let checked = crate::message::check_transcript(&request.messages);
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        if let Err(why) = checked {
            return Err(ProviderError::InvalidRequest(format!(
                "scripted provider: the transcript breaks a rule: {why}"
            )));
        }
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

/// A session store in memory.
#[derive(Debug, Default)]
pub struct MemoryStore {
    sessions: Mutex<BTreeMap<SessionId, (SessionMeta, Vec<Event>)>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// The events of one session so far (empty for an unknown id).
    pub fn events(&self, id: &SessionId) -> Vec<Event> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .map(|(_, e)| e.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl SessionStore for MemoryStore {
    async fn create(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(meta.id.clone(), (meta.clone(), Vec::new()));
        Ok(())
    }

    async fn append(&self, id: &SessionId, events: &[Event]) -> Result<(), StoreError> {
        let mut all = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let (_, stored) = all
            .get_mut(id)
            .ok_or_else(|| StoreError::NotFound(id.as_str().to_string()))?;
        stored.extend(events.iter().filter(|e| !e.is_ephemeral()).cloned());
        Ok(())
    }

    async fn load(&self, id: &SessionId) -> Result<(SessionMeta, Vec<Event>), StoreError> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
            .ok_or_else(|| StoreError::NotFound(id.as_str().to_string()))
    }

    async fn list(&self) -> Result<Vec<SessionMeta>, StoreError> {
        let mut metas: Vec<SessionMeta> = self
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|(m, _)| m.clone())
            .collect();
        metas.sort_by_key(|m| std::cmp::Reverse(m.created_at));
        Ok(metas)
    }
}

/// Answers every permission request the same way, and records them.
#[derive(Debug)]
pub struct AutoApprover {
    answer: Approval,
    asked: Mutex<Vec<PermissionRequest>>,
}

impl AutoApprover {
    pub fn new(answer: Approval) -> Self {
        Self {
            answer,
            asked: Mutex::new(Vec::new()),
        }
    }

    /// Allows everything, once each.
    pub fn allow() -> Self {
        Self::new(Approval::AllowOnce)
    }

    /// Refuses everything with `feedback`.
    pub fn deny(feedback: &str) -> Self {
        Self::new(Approval::Deny {
            feedback: feedback.to_string(),
        })
    }

    /// Every request asked so far, oldest first.
    pub fn asked(&self) -> Vec<PermissionRequest> {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl Approver for AutoApprover {
    async fn ask(&self, request: &PermissionRequest) -> Approval {
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.clone());
        self.answer.clone()
    }
}

/// A tool named `echo` that answers with its input's `text` (or the whole
/// input as JSON), as the access kind it was built with. `{"fail": "why"}`
/// makes it fail with `ToolError::Failed(why)`.
#[derive(Debug)]
pub struct EchoTool {
    access: AccessKind,
}

impl EchoTool {
    pub fn new(access: AccessKind) -> Self {
        Self { access }
    }

    pub fn spec_for(access: AccessKind) -> ToolSpec {
        ToolSpec::new(
            "echo",
            format!("Echoes its input back ({access:?} access)."),
            serde_json::json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
            }),
        )
    }
}

#[async_trait]
impl Tool for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }

    fn spec(&self) -> ToolSpec {
        Self::spec_for(self.access)
    }

    fn access(&self, _input: &serde_json::Value) -> AccessKind {
        self.access
    }

    async fn call(
        &self,
        input: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        if let Some(why) = input.get("fail").and_then(|v| v.as_str()) {
            return Err(ToolError::Failed(why.to_string()));
        }
        let text = match input.get("text").and_then(|v| v.as_str()) {
            Some(t) => t.to_string(),
            None => serde_json::to_string(&input).unwrap_or_default(),
        };
        Ok(ToolOutput::text(text))
    }
}

/// A tool context for tests, with `dir` as the working directory and a fresh
/// in-memory file tracker.
pub fn test_tool_context(dir: &std::path::Path) -> ToolContext {
    ToolContext {
        session_id: SessionId::new(),
        call_id: "toolu_test".to_string(),
        cwd: dir.to_path_buf(),
        cancel: CancellationToken::new(),
        files: Arc::new(InMemoryFileTracker::new()),
        limits: ToolLimits::default(),
        progress: ProgressSink::noop(),
        guard: Arc::new(crate::tool::OpenGuard),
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
