//! The Ollama provider: the native `/api/chat` endpoint with NDJSON streaming.
//!
//! Ollama's own API rather than its OpenAI shim, because only the native one
//! takes `options.num_ctx` (without it Ollama silently cuts the prompt from
//! the front), `think`, and reports thinking apart from the answer.

use crate::wire::{
    LOCAL_SILENCE, LineBuf, RetryPolicy, build_client, error_message, send_with_retry,
};
use async_stream::stream;
use async_trait::async_trait;
use futures::StreamExt;
use keel_core::message::tool_result_text;
use keel_core::provider::{RequestPurpose, ThinkingMode};
use keel_core::tool::INVALID_INPUT_KEY;
use keel_core::{
    CancellationToken, ContentBlock, Message, ModelInfo, ModelRequest, ModelResponse, Pricing,
    Provider, ProviderConfig, ProviderError, Role, StopReason, StreamEvent, ToolResultContent,
    Usage,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// The context length asked of Ollama when the config names none.
const DEFAULT_NUM_CTX: u32 = 65_536;
/// A model loaded with less context than this is loaded again with more: an
/// agent does not get far in it.
const MIN_SHARED_CTX: u32 = 16_384;
/// Largest reply keel asks for from a local model unless discovery says more.
const DEFAULT_MAX_OUTPUT: u32 = 32_000;

/// What `build_body` needs besides the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// The context length sent as `options.num_ctx`.
    pub num_ctx: u32,
    /// The final value of the `think` field; `None` leaves it out. See
    /// [`resolve_think`] for how the provider picks it.
    pub think: Option<bool>,
}

/// Decide the `think` field: an explicit setting wins; otherwise a model that
/// can think is told to, unless the request turns thinking off; a model that
/// cannot think is sent no field at all (Ollama rejects it there).
pub fn resolve_think(
    configured: Option<bool>,
    can_think: bool,
    mode: ThinkingMode,
) -> Option<bool> {
    match configured {
        Some(b) => Some(b),
        None if can_think => Some(mode != ThinkingMode::Off),
        None => None,
    }
}

fn texts_joined(content: &[ContentBlock]) -> String {
    content
        .iter()
        .filter_map(ContentBlock::as_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `/api/chat` request body for `req`. Pure: no I/O.
///
/// `tool_names_by_call_id` names tool calls made before this request's
/// messages; the calls inside `req.messages` are found by this function.
pub fn build_body(
    req: &ModelRequest,
    opts: &Options,
    tool_names_by_call_id: &BTreeMap<String, String>,
) -> Value {
    let mut names: BTreeMap<&str, &str> = tool_names_by_call_id
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    for m in &req.messages {
        for (id, name, _) in m.tool_uses() {
            names.insert(id, name);
        }
    }

    let mut messages: Vec<Value> = Vec::new();
    let system: Vec<&str> = req.system.iter().map(|b| b.text.as_str()).collect();
    if !system.is_empty() {
        messages.push(json!({"role": "system", "content": system.join("\n\n")}));
    }
    for m in &req.messages {
        push_messages(m, &names, &mut messages);
    }

    let mut options = json!({
        "num_ctx": opts.num_ctx,
        "num_predict": req.max_tokens.min(opts.num_ctx / 4),
    });
    if !req.stop_sequences.is_empty() {
        options["stop"] = json!(req.stop_sequences);
    }
    let mut body = json!({
        "model": req.model,
        "stream": true,
        "messages": messages,
        "options": options,
        "keep_alive": "30m",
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
    if let Some(think) = opts.think {
        body["think"] = json!(think);
    }
    body
}

fn push_messages(m: &Message, names: &BTreeMap<&str, &str>, out: &mut Vec<Value>) {
    match m.role {
        Role::System => out.push(json!({"role": "system", "content": texts_joined(&m.content)})),
        Role::Assistant => {
            let thinking: Vec<&str> = m
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Thinking {
                        thinking,
                        signature: None,
                    } => Some(thinking.as_str()),
                    _ => None,
                })
                .collect();
            let calls: Vec<Value> = m
                .tool_uses()
                .map(|(_, name, input)| json!({"function": {"name": name, "arguments": input}}))
                .collect();
            let text = texts_joined(&m.content);
            if text.is_empty() && thinking.is_empty() && calls.is_empty() {
                return;
            }
            let mut msg = json!({"role": "assistant", "content": text});
            if !thinking.is_empty() {
                msg["thinking"] = json!(thinking.join("\n"));
            }
            if !calls.is_empty() {
                msg["tool_calls"] = Value::Array(calls);
            }
            out.push(msg);
        }
        Role::User => {
            let mut text: Vec<&str> = Vec::new();
            let mut images: Vec<&str> = Vec::new();
            let flush = |text: &mut Vec<&str>, images: &mut Vec<&str>, out: &mut Vec<Value>| {
                if text.is_empty() && images.is_empty() {
                    return;
                }
                let mut msg = json!({"role": "user", "content": text.join("\n")});
                if !images.is_empty() {
                    msg["images"] = json!(images);
                }
                out.push(msg);
                text.clear();
                images.clear();
            };
            for b in &m.content {
                match b {
                    ContentBlock::Text { text: t } => text.push(t),
                    ContentBlock::Image { source } => images.push(&source.data),
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } => {
                        flush(&mut text, &mut images, out);
                        let has_image = content
                            .iter()
                            .any(|c| matches!(c, ToolResultContent::Image { .. }));
                        let mut body = tool_result_text(content);
                        if has_image {
                            if !body.is_empty() {
                                body.push('\n');
                            }
                            body.push_str("[image omitted]");
                        }
                        let mut msg = json!({"role": "tool", "content": body});
                        if let Some(name) = names.get(tool_use_id.as_str()) {
                            msg["tool_name"] = json!(name);
                        }
                        out.push(msg);
                    }
                    _ => {}
                }
            }
            flush(&mut text, &mut images, out);
        }
    }
}

/// Makes tool-call ids: Ollama gives none. One generator serves a whole
/// provider, seeded from the clock, so ids stay unique across a session and
/// across resumed ones (a per-response counter would collide on replay).
#[derive(Debug)]
pub struct IdGen {
    prefix: &'static str,
    seed: u64,
    next: AtomicU64,
}

impl IdGen {
    /// A generator seeded from the clock's nanoseconds.
    pub fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        Self::with_seed(nanos)
    }

    /// A generator with a chosen seed.
    pub fn with_seed(seed: u64) -> Self {
        Self {
            prefix: "ollama",
            seed,
            next: AtomicU64::new(0),
        }
    }

    /// Begin ids with `prefix` instead of `ollama`.
    pub fn with_prefix(mut self, prefix: &'static str) -> Self {
        self.prefix = prefix;
        self
    }

    /// The next id: `<prefix>_<seed hex>_<n>`.
    pub fn next_id(&self) -> String {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        format!("{}_{:x}_{n}", self.prefix, self.seed)
    }
}

impl Default for IdGen {
    fn default() -> Self {
        Self::new()
    }
}

fn not_found(model: &str) -> ProviderError {
    ProviderError::UnknownModel(format!("{model}: run `ollama pull {model}`"))
}

/// Turns the NDJSON of one `/api/chat` reply into [`StreamEvent`]s. Feed it
/// bytes as they arrive (a chunk may end mid-line or mid-character), then call
/// [`Assembler::finish`] when the connection closes.
pub struct Assembler {
    provider: String,
    requested: String,
    ids: Arc<IdGen>,
    lines: LineBuf,
    started: bool,
    model: String,
    thinking: String,
    thinking_idx: Option<usize>,
    text: String,
    text_idx: Option<usize>,
    open: Vec<usize>,
    next_index: usize,
    tools: Vec<ContentBlock>,
    done: bool,
    failed: bool,
}

type Events = Vec<Result<StreamEvent, ProviderError>>;

impl Assembler {
    /// An assembler for a reply from `provider` to a request for `requested_model`.
    pub fn new(provider: &str, requested_model: &str, ids: Arc<IdGen>) -> Self {
        Self {
            provider: provider.to_string(),
            requested: requested_model.to_string(),
            ids,
            lines: LineBuf::default(),
            started: false,
            model: requested_model.to_string(),
            thinking: String::new(),
            thinking_idx: None,
            text: String::new(),
            text_idx: None,
            open: Vec::new(),
            next_index: 0,
            tools: Vec::new(),
            done: false,
            failed: false,
        }
    }

    /// True once the reply is complete or has failed; nothing more will come out.
    pub fn is_finished(&self) -> bool {
        self.done || self.failed
    }

    /// Feed bytes; get the events they completed.
    pub fn push(&mut self, bytes: &[u8]) -> Events {
        let mut out = Vec::new();
        for line in self.lines.push(bytes) {
            if self.is_finished() {
                break;
            }
            self.line(&line, &mut out);
        }
        out
    }

    /// The connection closed: handle a last line without a newline, and report
    /// a reply that never said `done`.
    pub fn finish(&mut self) -> Events {
        let mut out = Vec::new();
        if let Some(rest) = self.lines.take_rest()
            && !self.is_finished()
        {
            self.line(&rest, &mut out);
        }
        if !self.is_finished() {
            self.failed = true;
            out.push(Err(ProviderError::Stream(
                "Ollama closed the connection before the reply was complete".into(),
            )));
        }
        out
    }

    fn fail(&mut self, e: ProviderError, out: &mut Events) {
        self.failed = true;
        out.push(Err(e));
    }

    fn close_open(&mut self, out: &mut Events) {
        for index in self.open.drain(..) {
            out.push(Ok(StreamEvent::BlockStop { index }));
        }
    }

    fn line(&mut self, line: &str, out: &mut Events) {
        if line.trim().is_empty() {
            return;
        }
        let v: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                let shown = keel_core::util::truncate_middle(line, 120);
                return self.fail(
                    ProviderError::Stream(format!(
                        "Ollama sent a line that is not JSON ({e}): {shown}"
                    )),
                    out,
                );
            }
        };
        if let Some(err) = v.get("error") {
            let msg = err
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| err.to_string());
            let e = if msg.contains("not found") {
                not_found(&self.requested)
            } else {
                ProviderError::Stream(msg)
            };
            return self.fail(e, out);
        }
        if let Some(m) = v.get("model").and_then(Value::as_str) {
            self.model = m.to_string();
        }
        if !self.started {
            self.started = true;
            out.push(Ok(StreamEvent::MessageStart {
                id: None,
                model: self.model.clone(),
            }));
        }
        if let Some(msg) = v.get("message") {
            if let Some(t) = msg.get("thinking").and_then(Value::as_str)
                && !t.is_empty()
            {
                let index = self.block(true);
                self.thinking.push_str(t);
                out.push(Ok(StreamEvent::ThinkingDelta {
                    index,
                    text: t.to_string(),
                }));
            }
            if let Some(t) = msg.get("content").and_then(Value::as_str)
                && !t.is_empty()
            {
                let index = self.block(false);
                self.text.push_str(t);
                out.push(Ok(StreamEvent::TextDelta {
                    index,
                    text: t.to_string(),
                }));
            }
            if let Some(calls) = msg.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    self.tool_call(call, out);
                }
            }
        }
        if v.get("done").and_then(Value::as_bool) == Some(true) {
            self.complete(&v, out);
        }
    }

    /// The index of the thinking or text block, opening it on first use.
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

    fn tool_call(&mut self, call: &Value, out: &mut Events) {
        let f = call.get("function").unwrap_or(call);
        let name = f
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let input = match f.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(Value::String(s)) if s.trim().is_empty() => json!({}),
            Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
                Ok(v @ Value::Object(_)) => v,
                _ => json!({ INVALID_INPUT_KEY: s }),
            },
            Some(v) => v.clone(),
        };
        self.close_open(out);
        let index = self.next_index;
        self.next_index += 1;
        let id = self.ids.next_id();
        out.push(Ok(StreamEvent::ToolUseStart {
            index,
            id: id.clone(),
            name: name.clone(),
        }));
        out.push(Ok(StreamEvent::ToolInputDelta {
            index,
            partial_json: input.to_string(),
        }));
        out.push(Ok(StreamEvent::BlockStop { index }));
        self.tools.push(ContentBlock::ToolUse { id, name, input });
    }

    fn complete(&mut self, v: &Value, out: &mut Events) {
        self.close_open(out);
        let count = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
        let usage = Usage {
            input_tokens: count("prompt_eval_count"),
            output_tokens: count("eval_count"),
            ..Usage::default()
        };
        out.push(Ok(StreamEvent::Usage(usage)));
        let stop = if !self.tools.is_empty() {
            StopReason::ToolUse
        } else if v.get("done_reason").and_then(Value::as_str) == Some("length") {
            StopReason::MaxTokens
        } else {
            StopReason::EndTurn
        };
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
        content.append(&mut self.tools);
        self.done = true;
        out.push(Ok(StreamEvent::Completed(ModelResponse {
            message: Message::new(Role::Assistant, content),
            stop,
            usage,
            model: self.model.clone(),
            provider: self.provider.clone(),
            id: None,
        })));
    }
}

/// The base URL: the config's, else `OLLAMA_HOST` (given a scheme if it has
/// none), else the local default. A trailing slash is dropped.
fn resolve_base_url(configured: Option<&str>, env: Option<&str>) -> String {
    let raw = configured
        .filter(|s| !s.trim().is_empty())
        .or(env.filter(|s| !s.trim().is_empty()))
        .map(str::trim);
    let url = match raw {
        Some(u) if u.contains("://") => u.to_string(),
        Some(u) => format!("http://{u}"),
        None => "http://127.0.0.1:11434".to_string(),
    };
    url.trim_end_matches('/').to_string()
}

/// A model served by a local (or remote) Ollama.
pub struct OllamaProvider {
    name: String,
    base: String,
    num_ctx: Option<u32>,
    think: Option<bool>,
    client: reqwest::Client,
    retry: RetryPolicy,
    ids: Arc<IdGen>,
    models: Mutex<HashMap<String, ModelInfo>>,
}

impl OllamaProvider {
    /// A provider registered as `name`, from `ProviderConfig::Ollama`. The base
    /// URL defaults to `OLLAMA_HOST`, else `http://127.0.0.1:11434`; `num_ctx`
    /// to what the model is loaded with, else 65,536. Makes no network call.
    pub fn new(name: &str, cfg: &ProviderConfig) -> Result<Self, ProviderError> {
        let ProviderConfig::Ollama {
            base_url,
            num_ctx,
            think,
            ..
        } = cfg
        else {
            return Err(ProviderError::InvalidRequest(format!(
                "provider {name} is not configured as an Ollama provider"
            )));
        };
        let env = std::env::var("OLLAMA_HOST").ok();
        Ok(Self {
            name: name.to_string(),
            base: resolve_base_url(base_url.as_deref(), env.as_deref()),
            num_ctx: *num_ctx,
            think: *think,
            client: build_client(LOCAL_SILENCE)?,
            retry: RetryPolicy::default(),
            ids: Arc::new(IdGen::new()),
            models: Mutex::new(HashMap::new()),
        })
    }

    /// Use another retry policy (tests pass a zero pause).
    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// The server it asks, as [`OllamaProvider::new`] settled it.
    pub fn base_url(&self) -> &str {
        &self.base
    }

    fn default_info(&self, model: &str) -> ModelInfo {
        ModelInfo {
            id: model.to_string(),
            provider: self.name.clone(),
            display_name: model.to_string(),
            context_window: u64::from(self.num_ctx.unwrap_or(DEFAULT_NUM_CTX)),
            max_output_tokens: DEFAULT_MAX_OUTPUT,
            supports_tools: true,
            supports_images: false,
            supports_thinking: false,
            supports_effort: false,
            supports_caching: false,
            pricing: Some(Pricing::FREE),
        }
    }

    fn cached(&self, model: &str) -> Option<ModelInfo> {
        self.models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(model)
            .cloned()
    }

    fn send_error(&self, e: &reqwest::Error) -> ProviderError {
        if e.is_connect() {
            ProviderError::Network(format!(
                "Ollama is not reachable at {}: start it with `ollama serve`",
                self.base
            ))
        } else {
            ProviderError::Network(e.to_string())
        }
    }

    fn status_error(&self, model: &str, status: reqwest::StatusCode, body: &str) -> ProviderError {
        let message = error_message(body);
        match status.as_u16() {
            404 => not_found(model),
            401 | 403 => ProviderError::Auth(message),
            400 | 413 | 422 => ProviderError::InvalidRequest(message),
            429 => ProviderError::RateLimited {
                retry_after: None,
                message,
            },
            s => ProviderError::Server { status: s, message },
        }
    }

    /// The models in memory and the context each was loaded with (`GET /api/ps`).
    pub async fn loaded(&self) -> Result<Vec<(String, Option<u64>)>, ProviderError> {
        let url = format!("{}/api/ps", self.base);
        let resp = send_with_retry(
            self.retry,
            &CancellationToken::new(),
            || self.client.get(&url),
            |s, _, body| self.status_error("", s, body),
            |e| self.send_error(e),
        )
        .await?;
        let v: Value = resp.json().await.map_err(|e| {
            ProviderError::Other(format!("Ollama's /api/ps reply is not JSON: {e}"))
        })?;
        let models = v.get("models").and_then(Value::as_array);
        Ok(models
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let name = m.get("name").and_then(Value::as_str)?;
                let context = m.get("context_length").and_then(Value::as_u64);
                Some((name.to_string(), context))
            })
            .collect())
    }

    /// The context to ask for: the config's, else the one the model is loaded
    /// with. Asking a shared server for another makes it load the model again,
    /// which stops whoever else is using it and may need twice the memory.
    async fn context_for(&self, model: &str) -> u32 {
        if let Some(n) = self.num_ctx {
            return n;
        }
        let loaded = self.loaded().await.unwrap_or_default();
        loaded
            .iter()
            .find(|(name, _)| name == model || name.strip_suffix(":latest") == Some(model))
            .and_then(|(_, context)| u32::try_from((*context)?).ok())
            .filter(|n| *n >= MIN_SHARED_CTX)
            .unwrap_or(DEFAULT_NUM_CTX)
    }

    /// Ask Ollama about `model` (`POST /api/show`): its capabilities (tools,
    /// thinking, vision) and context length. The answer is cached per model;
    /// the context window is the smaller of the configured `num_ctx` and the
    /// model's own length.
    pub async fn discover(&self, model: &str) -> Result<ModelInfo, ProviderError> {
        self.discover_with(model, &CancellationToken::new()).await
    }

    async fn discover_with(
        &self,
        model: &str,
        cancel: &CancellationToken,
    ) -> Result<ModelInfo, ProviderError> {
        if let Some(info) = self.cached(model) {
            return Ok(info);
        }
        let url = format!("{}/api/show", self.base);
        let resp = send_with_retry(
            self.retry,
            cancel,
            || self.client.post(&url).json(&json!({"model": model})),
            |s, _, body| self.status_error(model, s, body),
            |e| self.send_error(e),
        )
        .await?;
        let v: Value = resp.json().await.map_err(|e| {
            ProviderError::Other(format!("Ollama's /api/show reply is not JSON: {e}"))
        })?;
        let info = self.info_from_show(model, &v, self.context_for(model).await);
        self.models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(model.to_string(), info.clone());
        Ok(info)
    }

    fn info_from_show(&self, model: &str, v: &Value, num_ctx: u32) -> ModelInfo {
        let mut info = self.default_info(model);
        info.context_window = u64::from(num_ctx);
        if let Some(caps) = v.get("capabilities").and_then(Value::as_array) {
            let has = |c: &str| caps.iter().any(|x| x.as_str() == Some(c));
            info.supports_tools = has("tools");
            info.supports_thinking = has("thinking");
            info.supports_images = has("vision");
        }
        if let Some(mi) = v.get("model_info").and_then(Value::as_object) {
            let arch = mi.get("general.architecture").and_then(Value::as_str);
            let by_arch = arch.and_then(|a| mi.get(&format!("{a}.context_length")));
            let len = by_arch
                .or_else(|| {
                    mi.iter()
                        .find(|(k, _)| k.ends_with(".context_length"))
                        .map(|(_, v)| v)
                })
                .and_then(Value::as_u64);
            if let Some(len) = len {
                info.context_window = len.min(u64::from(num_ctx));
            }
        }
        info
    }
}

#[async_trait]
impl Provider for OllamaProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model_info(&self, model: &str) -> Option<ModelInfo> {
        Some(
            self.cached(model)
                .unwrap_or_else(|| self.default_info(model)),
        )
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let url = format!("{}/api/tags", self.base);
        let cancel = CancellationToken::new();
        let resp = send_with_retry(
            self.retry,
            &cancel,
            || self.client.get(&url),
            |s, _, body| self.status_error("", s, body),
            |e| self.send_error(e),
        )
        .await?;
        let v: Value = resp.json().await.map_err(|e| {
            ProviderError::Other(format!("Ollama's /api/tags reply is not JSON: {e}"))
        })?;
        Ok(v.get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| m.get("name").and_then(Value::as_str))
            .map(|n| self.model_info(n).unwrap_or_else(|| self.default_info(n)))
            .collect())
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<keel_core::provider::ResponseStream, ProviderError> {
        let info = match self.discover_with(&request.model, &cancel).await {
            Err(ProviderError::Cancelled) => return Err(ProviderError::Cancelled),
            Ok(info) => info,
            Err(e) => {
                tracing::debug!("could not discover {}: {e}; using defaults", request.model);
                self.default_info(&request.model)
            }
        };
        // A compaction keeps the session's thinking for the providers whose
        // cache hangs on it. Here it only makes the user wait.
        let mode = match request.purpose {
            RequestPurpose::Compaction => ThinkingMode::Off,
            _ => request.thinking,
        };
        let opts = Options {
            num_ctx: u32::try_from(info.context_window).unwrap_or(DEFAULT_NUM_CTX),
            think: resolve_think(self.think, info.supports_thinking, mode),
        };
        let body = build_body(&request, &opts, &BTreeMap::new());
        let url = format!("{}/api/chat", self.base);
        let model = request.model.clone();
        let resp = send_with_retry(
            self.retry,
            &cancel,
            || self.client.post(&url).json(&body),
            |s, _, text| self.status_error(&model, s, text),
            |e| self.send_error(e),
        )
        .await?;

        let mut asm = Assembler::new(&self.name, &model, self.ids.clone());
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
