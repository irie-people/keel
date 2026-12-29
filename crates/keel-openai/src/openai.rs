//! The OpenAI-compatible provider: `chat/completions` with server-sent events.
//!
//! For hosted and self-hosted servers that copy OpenAI's API. Smaller than the
//! Ollama provider: no discovery, and the model's limits are not known.

use crate::wire::{
    LineBuf, RetryPolicy, build_client, error_message, send_with_retry, silence_for,
};
use async_stream::stream;
use async_trait::async_trait;
use futures::StreamExt;
use keel_core::message::tool_result_text;
use keel_core::provider::Effort;
use keel_core::tool::INVALID_INPUT_KEY;
use keel_core::{
    CancellationToken, ContentBlock, Message, ModelInfo, ModelRequest, ModelResponse, Provider,
    ProviderConfig, ProviderError, Role, StopReason, StreamEvent, ToolResultContent, Usage,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// `{base}/chat/completions` when `base` ends in `/v1`, else `{base}/v1/chat/completions`.
fn chat_url(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/v1") {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    }
}

fn models_url(base: &str) -> String {
    chat_url(base).replace("/chat/completions", "/models")
}

fn effort_name(e: Effort) -> &'static str {
    match e {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High | Effort::XHigh | Effort::Max => "high",
    }
}

fn build_body(req: &ModelRequest) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    let system: Vec<&str> = req.system.iter().map(|b| b.text.as_str()).collect();
    if !system.is_empty() {
        messages.push(json!({"role": "system", "content": system.join("\n\n")}));
    }
    for m in &req.messages {
        push_messages(m, &mut messages);
    }
    let mut body = json!({
        "model": req.model,
        "stream": true,
        "stream_options": {"include_usage": true},
        "messages": messages,
        "max_tokens": req.max_tokens,
    });
    if !req.tools.is_empty() {
        body["tools"] = Value::Array(
            req.tools
                .iter()
                .map(|t| {
                    json!({"type": "function", "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.input_schema,
                    }})
                })
                .collect(),
        );
    }
    if let Some(e) = req.effort {
        body["reasoning_effort"] = json!(effort_name(e));
    }
    if !req.stop_sequences.is_empty() {
        body["stop"] = json!(req.stop_sequences);
    }
    body
}

fn push_messages(m: &Message, out: &mut Vec<Value>) {
    let joined = |content: &[ContentBlock]| {
        content
            .iter()
            .filter_map(ContentBlock::as_text)
            .collect::<Vec<_>>()
            .join("\n")
    };
    match m.role {
        Role::System => out.push(json!({"role": "system", "content": joined(&m.content)})),
        Role::Assistant => {
            let text = joined(&m.content);
            let calls: Vec<Value> = m
                .tool_uses()
                .map(|(id, name, input)| {
                    json!({"id": id, "type": "function",
                        "function": {"name": name, "arguments": input.to_string()}})
                })
                .collect();
            if text.is_empty() && calls.is_empty() {
                return;
            }
            let mut msg = json!({"role": "assistant"});
            msg["content"] = if text.is_empty() {
                Value::Null
            } else {
                json!(text)
            };
            if !calls.is_empty() {
                msg["tool_calls"] = Value::Array(calls);
            }
            out.push(msg);
        }
        Role::User => {
            let mut parts: Vec<Value> = Vec::new();
            let mut has_image = false;
            let flush = |parts: &mut Vec<Value>, has_image: &mut bool, out: &mut Vec<Value>| {
                if parts.is_empty() {
                    return;
                }
                let content = if *has_image {
                    Value::Array(std::mem::take(parts))
                } else {
                    let text: Vec<String> = parts
                        .drain(..)
                        .filter_map(|p| p["text"].as_str().map(str::to_string))
                        .collect();
                    json!(text.join("\n"))
                };
                *has_image = false;
                out.push(json!({"role": "user", "content": content}));
            };
            for b in &m.content {
                match b {
                    ContentBlock::Text { text } => {
                        parts.push(json!({"type": "text", "text": text}))
                    }
                    ContentBlock::Image { source } => {
                        has_image = true;
                        parts.push(json!({"type": "image_url", "image_url": {
                            "url": format!("data:{};base64,{}", source.media_type, source.data)}}));
                    }
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } => {
                        flush(&mut parts, &mut has_image, out);
                        let mut text = tool_result_text(content);
                        if content
                            .iter()
                            .any(|c| matches!(c, ToolResultContent::Image { .. }))
                        {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str("[image omitted]");
                        }
                        out.push(
                            json!({"role": "tool", "tool_call_id": tool_use_id, "content": text}),
                        );
                    }
                    _ => {}
                }
            }
            flush(&mut parts, &mut has_image, out);
        }
    }
}

struct ToolAcc {
    block: usize,
    id: String,
    name: String,
    args: String,
}

/// Turns the SSE lines of one reply into stream events.
struct SseAssembler {
    provider: String,
    lines: LineBuf,
    started: bool,
    model: String,
    id: Option<String>,
    thinking: String,
    thinking_idx: Option<usize>,
    text: String,
    text_idx: Option<usize>,
    open: Vec<usize>,
    next_index: usize,
    tools: BTreeMap<u64, ToolAcc>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
    done: bool,
    failed: bool,
}

type Events = Vec<Result<StreamEvent, ProviderError>>;

impl SseAssembler {
    fn new(provider: &str, model: &str) -> Self {
        Self {
            provider: provider.to_string(),
            lines: LineBuf::default(),
            started: false,
            model: model.to_string(),
            id: None,
            thinking: String::new(),
            thinking_idx: None,
            text: String::new(),
            text_idx: None,
            open: Vec::new(),
            next_index: 0,
            tools: BTreeMap::new(),
            finish_reason: None,
            usage: None,
            done: false,
            failed: false,
        }
    }

    fn is_finished(&self) -> bool {
        self.done || self.failed
    }

    fn push(&mut self, bytes: &[u8]) -> Events {
        let mut out = Vec::new();
        for line in self.lines.push(bytes) {
            if self.is_finished() {
                break;
            }
            self.line(&line, &mut out);
        }
        out
    }

    fn finish(&mut self) -> Events {
        let mut out = Vec::new();
        if let Some(rest) = self.lines.take_rest()
            && !self.is_finished()
        {
            self.line(&rest, &mut out);
        }
        if !self.is_finished() {
            if self.finish_reason.is_some() {
                self.complete(&mut out);
            } else {
                self.failed = true;
                out.push(Err(ProviderError::Stream(
                    "the server closed the connection before the reply was complete".into(),
                )));
            }
        }
        out
    }

    fn line(&mut self, line: &str, out: &mut Events) {
        let Some(data) = line.strip_prefix("data:") else {
            return;
        };
        let data = data.trim();
        if data.is_empty() {
            return;
        }
        if data == "[DONE]" {
            return self.complete(out);
        }
        let v: Value = match serde_json::from_str(data) {
            Ok(v) => v,
            Err(e) => {
                self.failed = true;
                out.push(Err(ProviderError::Stream(format!(
                    "the server sent an event that is not JSON: {e}"
                ))));
                return;
            }
        };
        if let Some(err) = v.get("error") {
            self.failed = true;
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| err.to_string());
            out.push(Err(ProviderError::Stream(msg)));
            return;
        }
        if let Some(m) = v.get("model").and_then(Value::as_str) {
            self.model = m.to_string();
        }
        if self.id.is_none() {
            self.id = v.get("id").and_then(Value::as_str).map(str::to_string);
        }
        if !self.started {
            self.started = true;
            out.push(Ok(StreamEvent::MessageStart {
                id: self.id.clone(),
                model: self.model.clone(),
            }));
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            let cached = u
                .get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let prompt = n("prompt_tokens");
            self.usage = Some(Usage {
                input_tokens: prompt.saturating_sub(cached),
                output_tokens: n("completion_tokens"),
                cache_read_tokens: cached.min(prompt),
                cache_write_tokens: 0,
            });
        }
        let Some(choice) = v.get("choices").and_then(|c| c.get(0)) else {
            return;
        };
        if let Some(delta) = choice.get("delta") {
            if let Some(t) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str)
                && !t.is_empty()
            {
                let index = self.block(true);
                self.thinking.push_str(t);
                out.push(Ok(StreamEvent::ThinkingDelta {
                    index,
                    text: t.to_string(),
                }));
            }
            if let Some(t) = delta.get("content").and_then(Value::as_str)
                && !t.is_empty()
            {
                let index = self.block(false);
                self.text.push_str(t);
                out.push(Ok(StreamEvent::TextDelta {
                    index,
                    text: t.to_string(),
                }));
            }
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for c in calls {
                    self.tool_fragment(c, out);
                }
            }
        }
        if let Some(r) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(r.to_string());
        }
    }

    fn block(&mut self, thinking: bool) -> usize {
        let slot = if thinking {
            self.thinking_idx
        } else {
            self.text_idx
        };
        if let Some(i) = slot {
            return i;
        }
        let i = self.next_index;
        self.next_index += 1;
        self.open.push(i);
        if thinking {
            self.thinking_idx = Some(i);
        } else {
            self.text_idx = Some(i);
        }
        i
    }

    fn tool_fragment(&mut self, c: &Value, out: &mut Events) {
        let slot = c.get("index").and_then(Value::as_u64).unwrap_or(0);
        let f = c.get("function");
        let name = f.and_then(|f| f.get("name")).and_then(Value::as_str);
        let args = f
            .and_then(|f| f.get("arguments"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !self.tools.contains_key(&slot) {
            for index in self.open.drain(..) {
                out.push(Ok(StreamEvent::BlockStop { index }));
            }
            let block = self.next_index;
            self.next_index += 1;
            let id = c
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{slot}_{block}"));
            let name = name.unwrap_or("").to_string();
            out.push(Ok(StreamEvent::ToolUseStart {
                index: block,
                id: id.clone(),
                name: name.clone(),
            }));
            self.tools.insert(
                slot,
                ToolAcc {
                    block,
                    id,
                    name,
                    args: String::new(),
                },
            );
        }
        if let Some(acc) = self.tools.get_mut(&slot) {
            if acc.name.is_empty()
                && let Some(n) = name
            {
                acc.name = n.to_string();
            }
            if !args.is_empty() {
                acc.args.push_str(args);
                out.push(Ok(StreamEvent::ToolInputDelta {
                    index: acc.block,
                    partial_json: args.to_string(),
                }));
            }
        }
    }

    fn complete(&mut self, out: &mut Events) {
        if self.is_finished() {
            return;
        }
        for index in self.open.drain(..) {
            out.push(Ok(StreamEvent::BlockStop { index }));
        }
        let mut content = Vec::new();
        if !self.thinking.is_empty() {
            content.push(ContentBlock::Thinking {
                thinking: std::mem::take(&mut self.thinking),
                signature: None,
            });
        }
        if !self.text.is_empty() {
            content.push(ContentBlock::text(std::mem::take(&mut self.text)));
        }
        let mut has_tools = false;
        for acc in std::mem::take(&mut self.tools).into_values() {
            has_tools = true;
            out.push(Ok(StreamEvent::BlockStop { index: acc.block }));
            let input = if acc.args.trim().is_empty() {
                json!({})
            } else {
                match serde_json::from_str::<Value>(&acc.args) {
                    Ok(v @ Value::Object(_)) => v,
                    _ => json!({ INVALID_INPUT_KEY: acc.args }),
                }
            };
            content.push(ContentBlock::ToolUse {
                id: acc.id,
                name: acc.name,
                input,
            });
        }
        let usage = self.usage.unwrap_or_default();
        out.push(Ok(StreamEvent::Usage(usage)));
        let stop = match self.finish_reason.as_deref() {
            _ if has_tools => StopReason::ToolUse,
            Some("length") => StopReason::MaxTokens,
            Some("content_filter") => StopReason::Other {
                reason: "content_filter".into(),
            },
            _ => StopReason::EndTurn,
        };
        self.done = true;
        out.push(Ok(StreamEvent::Completed(ModelResponse {
            message: Message::new(Role::Assistant, content),
            stop,
            usage,
            model: self.model.clone(),
            provider: self.provider.clone(),
            id: self.id.clone(),
        })));
    }
}

/// A server that speaks the OpenAI chat-completions API.
pub struct OpenAiProvider {
    name: String,
    base: String,
    api_key: Option<String>,
    client: reqwest::Client,
    retry: RetryPolicy,
}

impl OpenAiProvider {
    /// A provider registered as `name`, from `ProviderConfig::OpenAiCompat`.
    /// The key is read from the environment variable `api_key_env` names, else
    /// `OPENAI_API_KEY`; with neither set, requests carry no authorization.
    pub fn new(name: &str, cfg: &ProviderConfig) -> Result<Self, ProviderError> {
        let ProviderConfig::OpenAiCompat {
            base_url,
            api_key_env,
            ..
        } = cfg
        else {
            return Err(ProviderError::InvalidRequest(format!(
                "provider {name} is not configured as an OpenAI-compatible provider"
            )));
        };
        let var = api_key_env.as_deref().unwrap_or("OPENAI_API_KEY");
        let api_key = std::env::var(var).ok().filter(|k| !k.trim().is_empty());
        Ok(Self {
            name: name.to_string(),
            base: base_url.trim().to_string(),
            api_key,
            client: build_client(silence_for(base_url.trim()))?,
            retry: RetryPolicy::default(),
        })
    }

    /// Use another retry policy (tests pass a zero pause).
    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Use this API key instead of the environment's.
    pub fn with_api_key(mut self, key: &str) -> Self {
        self.api_key = Some(key.to_string());
        self
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.api_key {
            Some(k) => rb.bearer_auth(k),
            None => rb,
        }
    }

    fn send_error(&self, e: &reqwest::Error) -> ProviderError {
        if e.is_connect() {
            ProviderError::Network(format!("the server at {} is not reachable", self.base))
        } else {
            ProviderError::Network(e.to_string())
        }
    }
}

fn status_error(
    model: &str,
    status: reqwest::StatusCode,
    retry_after: Option<std::time::Duration>,
    body: &str,
) -> ProviderError {
    let message = error_message(body);
    match status.as_u16() {
        401 | 403 => ProviderError::Auth(message),
        404 => ProviderError::UnknownModel(format!("{model}: {message}")),
        429 => ProviderError::RateLimited {
            retry_after,
            message,
        },
        400 | 413 | 422 => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("context") && (lower.contains("length") || lower.contains("window")) {
                ProviderError::ContextTooLong(message)
            } else {
                ProviderError::InvalidRequest(message)
            }
        }
        s => ProviderError::Server { status: s, message },
    }
}

#[async_trait]
impl Provider for OpenAiProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model_info(&self, _model: &str) -> Option<ModelInfo> {
        None
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let url = models_url(&self.base);
        let cancel = CancellationToken::new();
        let resp = send_with_retry(
            self.retry,
            &cancel,
            || self.auth(self.client.get(&url)),
            |s, ra, body| status_error("", s, ra, body),
            |e| self.send_error(e),
        )
        .await?;
        let v: Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::Other(format!("the models reply is not JSON: {e}")))?;
        Ok(v.get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| m.get("id").and_then(Value::as_str))
            .map(|id| ModelInfo::unknown(&self.name, id))
            .collect())
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<keel_core::provider::ResponseStream, ProviderError> {
        let body = build_body(&request);
        let url = chat_url(&self.base);
        let model = request.model.clone();
        let resp = send_with_retry(
            self.retry,
            &cancel,
            || self.auth(self.client.post(&url)).json(&body),
            |s, ra, text| status_error(&model, s, ra, text),
            |e| self.send_error(e),
        )
        .await?;
        let mut asm = SseAssembler::new(&self.name, &model);
        let mut bytes = resp.bytes_stream();
        Ok(Box::pin(stream! {
            loop {
                let next = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        yield Err(ProviderError::Cancelled);
                        return;
                    }
                    n = bytes.next() => n,
                };
                let events = match next {
                    Some(Ok(chunk)) => asm.push(&chunk),
                    Some(Err(e)) => {
                        yield Err(ProviderError::Stream(e.to_string()));
                        return;
                    }
                    None => {
                        for ev in asm.finish() {
                            yield ev;
                        }
                        return;
                    }
                };
                for ev in events {
                    yield ev;
                }
                if asm.is_finished() {
                    return;
                }
            }
        }))
    }
}

#[cfg(test)]
mod tests;
