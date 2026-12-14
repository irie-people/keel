//! Talking to models.
//!
//! A [`Provider`] turns a [`ModelRequest`] into a stream of [`StreamEvent`]s
//! that ends with exactly one [`StreamEvent::Completed`] carrying the fully
//! assembled assistant [`Message`]. Providers own their wire format, auth,
//! retries before the first byte (429/529/5xx with backoff, honouring
//! `retry-after`), prompt-cache markers and per-model quirks. The agent loop
//! owns everything above one request.

use crate::CancellationToken;
use crate::ids::SessionId;
use crate::message::Message;
use crate::money::Pricing;
use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// What the model sees of a tool: its name, what it does and the JSON Schema
/// of its input. Tool names follow Claude Code's (`Read`, `Bash`,
/// `mcp__server__tool`), so a user's permission rules and hook matchers work
/// unchanged. The `Tool` trait itself is planned for `tool.rs`
/// (docs/HANDOFF.md §3); this type stays here, with the request it goes into.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// A JSON Schema object: `{"type": "object", "properties": {...}}`.
    pub input_schema: serde_json::Value,
}

impl ToolSpec {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: serde_json::Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
        }
    }
}

/// How hard the model should think. Maps to Anthropic's `output_config.effort`
/// and to `reasoning_effort` on OpenAI-style APIs (where `XHigh`/`Max` clamp to `high`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    #[serde(rename = "xhigh")]
    XHigh,
    Max,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
            Effort::Max => "max",
        }
    }

    pub fn parse(s: &str) -> Option<Effort> {
        match s.to_ascii_lowercase().as_str() {
            "low" => Some(Effort::Low),
            "medium" | "med" => Some(Effort::Medium),
            "high" => Some(Effort::High),
            "xhigh" | "x-high" | "extra-high" => Some(Effort::XHigh),
            "max" => Some(Effort::Max),
            _ => None,
        }
    }
}

/// Whether and how the model reasons before answering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum ThinkingMode {
    /// The provider's best default for the model (adaptive where supported).
    #[default]
    Auto,
    /// Adaptive thinking, with what the API should show of it.
    Adaptive { display: ThinkingDisplay },
    /// As little thinking as the model allows (some models cannot turn it off;
    /// the provider then lowers effort instead).
    Off,
}

/// What of the reasoning comes back (Anthropic `thinking.display`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingDisplay {
    /// Empty thinking blocks (the API default on current Claude models).
    #[default]
    Omitted,
    /// A readable summary of the reasoning.
    Summarized,
    /// Short between-tool-call progress notes (beta on some models).
    Updates,
}

/// Standard or fast output (Anthropic `speed: "fast"`, premium-priced).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speed {
    #[default]
    Standard,
    Fast,
}

/// Why a request is being made (for logs, cost ledgers and provider tuning).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestPurpose {
    #[default]
    Turn,
    Subagent,
    Compaction,
    Title,
    Classifier,
    Other,
}

/// One block of the system prompt. Keep these byte-stable across turns: any
/// change invalidates the prompt cache from that point on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemBlock {
    pub text: String,
    /// Put a cache breakpoint after this block (providers that support caching).
    #[serde(default)]
    pub cache: bool,
}

impl SystemBlock {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            cache: false,
        }
    }

    pub fn cached(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            cache: true,
        }
    }
}

/// Prompt-cache settings for one request. Providers decide breakpoint
/// placement (tools, system, the newest messages) within these limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheHints {
    pub enabled: bool,
    /// Use the 1-hour TTL instead of 5 minutes (costs more to write).
    #[serde(default)]
    pub long_ttl: bool,
}

impl Default for CacheHints {
    fn default() -> Self {
        Self {
            enabled: true,
            long_ttl: false,
        }
    }
}

/// Everything a provider needs for one model call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelRequest {
    /// The provider's own model id (no `provider/` prefix).
    pub model: String,
    pub system: Vec<SystemBlock>,
    pub messages: Vec<Message>,
    /// Deterministically ordered (the registry sorts by name).
    pub tools: Vec<ToolSpec>,
    pub max_tokens: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    #[serde(default)]
    pub thinking: ThinkingMode,
    #[serde(default)]
    pub cache: CacheHints,
    #[serde(default)]
    pub speed: Speed,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop_sequences: Vec<String>,
    #[serde(default)]
    pub purpose: RequestPurpose,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

impl ModelRequest {
    /// A minimal request: one model, messages, defaults for the rest.
    pub fn simple(model: impl Into<String>, messages: Vec<Message>) -> Self {
        Self {
            model: model.into(),
            system: Vec::new(),
            messages,
            tools: Vec::new(),
            max_tokens: 16_000,
            effort: None,
            thinking: ThinkingMode::Auto,
            cache: CacheHints::default(),
            speed: Speed::Standard,
            stop_sequences: Vec::new(),
            purpose: RequestPurpose::Other,
            session_id: None,
        }
    }
}

/// Token counts. `input_tokens` excludes cached tokens (Anthropic semantics);
/// providers that report a single prompt count put cache hits in
/// `cache_read_tokens` and the rest in `input_tokens`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
}

impl Usage {
    /// Everything the model read: uncached + cache reads + cache writes.
    /// This is the size of the context the request used.
    pub fn context_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    /// Add another call's usage to this running total (saturating).
    pub fn add(&mut self, other: &Usage) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
    }

    /// Share of the context that came from the cache, 0.0..=1.0.
    pub fn cache_hit_ratio(&self) -> f64 {
        let total = self.context_tokens();
        if total == 0 {
            0.0
        } else {
            self.cache_read_tokens as f64 / total as f64
        }
    }
}

/// Why the model stopped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    StopSequence,
    /// A server tool paused a long turn; send the conversation back to continue.
    PauseTurn,
    /// A safety classifier declined (Anthropic `stop_reason: "refusal"`).
    Refusal {
        #[serde(default)]
        category: Option<String>,
        #[serde(default)]
        explanation: Option<String>,
    },
    ContextWindowExceeded,
    Other {
        reason: String,
    },
}

/// The finished result of one model call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelResponse {
    /// Role::Assistant, content exactly as the provider returned it.
    pub message: Message,
    pub stop: StopReason,
    pub usage: Usage,
    /// The model that actually answered (may differ after a server-side fallback).
    pub model: String,
    /// The provider's name in the registry.
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// One event of a streamed model call. `index` is the content block index.
#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    MessageStart {
        id: Option<String>,
        model: String,
    },
    TextDelta {
        index: usize,
        text: String,
    },
    ThinkingDelta {
        index: usize,
        text: String,
    },
    ToolUseStart {
        index: usize,
        id: String,
        name: String,
    },
    ToolInputDelta {
        index: usize,
        partial_json: String,
    },
    BlockStop {
        index: usize,
    },
    /// Running usage (may arrive more than once; the last one wins).
    Usage(Usage),
    /// The last event: the assembled message. Always sent on success.
    Completed(ModelResponse),
}

/// A boxed stream of events.
pub type ResponseStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, ProviderError>> + Send>>;

/// A classified provider failure. Map vendor errors once, here.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    #[error("not signed in or bad credentials: {0}")]
    Auth(String),
    #[error("rate limited: {message}")]
    RateLimited {
        retry_after: Option<Duration>,
        message: String,
    },
    #[error("provider overloaded: {0}")]
    Overloaded(String),
    #[error("prompt is too long for the model's context window: {0}")]
    ContextTooLong(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("unknown model: {0}")]
    UnknownModel(String),
    #[error("server error {status}: {message}")]
    Server { status: u16, message: String },
    #[error("network error: {0}")]
    Network(String),
    #[error("stream broke off: {0}")]
    Stream(String),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Other(String),
}

impl ProviderError {
    /// Worth retrying the same request after a pause.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            ProviderError::RateLimited { .. }
                | ProviderError::Overloaded(_)
                | ProviderError::Server { .. }
                | ProviderError::Network(_)
                | ProviderError::Stream(_)
        )
    }

    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            ProviderError::RateLimited { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

/// What keel knows about a model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// The provider's model id.
    pub id: String,
    /// The provider's name in the registry.
    pub provider: String,
    pub display_name: String,
    /// Input context window in tokens.
    pub context_window: u64,
    /// Largest `max_tokens` the model accepts.
    pub max_output_tokens: u32,
    #[serde(default)]
    pub supports_tools: bool,
    #[serde(default)]
    pub supports_images: bool,
    #[serde(default)]
    pub supports_thinking: bool,
    #[serde(default)]
    pub supports_effort: bool,
    #[serde(default)]
    pub supports_caching: bool,
    /// `None` when unknown; [`Pricing::FREE`] for local models.
    #[serde(default)]
    pub pricing: Option<Pricing>,
}

impl ModelInfo {
    /// Conservative defaults for a model nobody described (128K window, tools on).
    pub fn unknown(provider: &str, id: &str) -> Self {
        Self {
            id: id.to_string(),
            provider: provider.to_string(),
            display_name: id.to_string(),
            context_window: 128_000,
            max_output_tokens: 16_000,
            supports_tools: true,
            supports_images: false,
            supports_thinking: false,
            supports_effort: false,
            supports_caching: false,
            pricing: None,
        }
    }
}

/// A model backend.
#[async_trait]
pub trait Provider: Send + Sync {
    /// The name this provider is registered under (`anthropic`, `ollama`, ...).
    fn name(&self) -> &str;

    /// What is known about `model` without a network call (static catalog or
    /// cached discovery). `None` if the provider has never heard of it.
    fn model_info(&self, model: &str) -> Option<ModelInfo>;

    /// Models the provider can serve right now (may call the network).
    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError>;

    /// Start a streamed model call. Retries before the first event are the
    /// provider's job; once events flow, a failure ends the stream with `Err`.
    /// Cancelling `cancel` must end the stream promptly with
    /// `Err(ProviderError::Cancelled)`.
    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ResponseStream, ProviderError>;

    /// Exact input token count for `request`, if the provider can tell.
    async fn count_tokens(&self, _request: &ModelRequest) -> Result<Option<u64>, ProviderError> {
        Ok(None)
    }
}

/// Run a request to completion and return the final response (no deltas).
pub async fn complete(
    provider: &dyn Provider,
    request: ModelRequest,
    cancel: CancellationToken,
) -> Result<ModelResponse, ProviderError> {
    use futures::StreamExt;
    let mut stream = provider.stream(request, cancel).await?;
    while let Some(ev) = stream.next().await {
        if let StreamEvent::Completed(resp) = ev? {
            return Ok(resp);
        }
    }
    Err(ProviderError::Stream(
        "stream ended without a completed message".into(),
    ))
}

/// `provider/model`, as written in config and on the command line.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
}

impl std::fmt::Display for ModelRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.provider, self.model)
    }
}

/// The built-in aliases. Config `[aliases]` entries add to and override these.
pub fn default_aliases() -> BTreeMap<String, String> {
    [
        ("opus", "anthropic/claude-opus-5-5"),
        ("sonnet", "anthropic/claude-sonnet-5-5"),
        ("haiku", "anthropic/claude-haiku-5-5"),
        ("fable", "anthropic/claude-fable-5-2"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect()
}

/// All configured providers, plus model aliases.
#[derive(Clone, Default)]
pub struct ProviderRegistry {
    providers: BTreeMap<String, Arc<dyn Provider>>,
    aliases: BTreeMap<String, String>,
    default_provider: String,
}

impl ProviderRegistry {
    /// `default_provider` serves model names written without a `provider/` prefix.
    pub fn new(default_provider: impl Into<String>) -> Self {
        Self {
            providers: BTreeMap::new(),
            aliases: default_aliases(),
            default_provider: default_provider.into(),
        }
    }

    pub fn register(&mut self, provider: Arc<dyn Provider>) {
        self.providers.insert(provider.name().to_string(), provider);
    }

    pub fn alias(&mut self, alias: impl Into<String>, target: impl Into<String>) {
        self.aliases.insert(alias.into(), target.into());
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Provider>> {
        self.providers.get(name).cloned()
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.providers.keys().map(String::as_str)
    }

    pub fn aliases(&self) -> &BTreeMap<String, String> {
        &self.aliases
    }

    pub fn default_provider(&self) -> &str {
        &self.default_provider
    }

    /// Resolve `opus`, `anthropic/claude-opus-5-5`, `ollama/qwen4:35b` or a bare
    /// model name. A prefix before the first `/` counts as a provider only if
    /// one is registered under that name (so OpenRouter-style `org/model` ids
    /// still work as bare names).
    pub fn resolve(&self, spec: &str) -> Result<(Arc<dyn Provider>, ModelRef), ProviderError> {
        let spec = spec.trim();
        let target = self.aliases.get(spec).map(String::as_str).unwrap_or(spec);
        let (provider, model) = match target.split_once('/') {
            Some((p, m)) if self.providers.contains_key(p) => (p.to_string(), m.to_string()),
            _ => (self.default_provider.clone(), target.to_string()),
        };
        let p = self.providers.get(&provider).cloned().ok_or_else(|| {
            ProviderError::UnknownModel(format!("no provider named {provider:?} for {spec:?}"))
        })?;
        Ok((p, ModelRef { provider, model }))
    }

    /// What is known about a model spec, falling back to [`ModelInfo::unknown`].
    pub fn model_info(&self, spec: &str) -> Result<ModelInfo, ProviderError> {
        let (p, r) = self.resolve(spec)?;
        Ok(p.model_info(&r.model)
            .unwrap_or_else(|| ModelInfo::unknown(&r.provider, &r.model)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::ScriptedProvider;

    #[test]
    fn resolve_aliases_and_prefixes() {
        let mut reg = ProviderRegistry::new("anthropic");
        reg.register(Arc::new(ScriptedProvider::named("anthropic")));
        reg.register(Arc::new(ScriptedProvider::named("ollama")));
        let (_, r) = reg.resolve("opus").unwrap();
        assert_eq!(r.to_string(), "anthropic/claude-opus-5-5");
        let (_, r) = reg.resolve("ollama/qwen4:35b").unwrap();
        assert_eq!(
            (r.provider.as_str(), r.model.as_str()),
            ("ollama", "qwen4:35b")
        );
        let (_, r) = reg.resolve("meta-llama/llama-5").unwrap();
        assert_eq!(
            (r.provider.as_str(), r.model.as_str()),
            ("anthropic", "meta-llama/llama-5")
        );
    }

    #[test]
    fn unknown_provider_is_an_error_and_unknown_model_gets_defaults() {
        let mut reg = ProviderRegistry::new("anthropic");
        assert!(
            matches!(reg.resolve("opus"), Err(ProviderError::UnknownModel(_))),
            "nothing registered yet"
        );
        reg.register(Arc::new(ScriptedProvider::named("anthropic")));
        let info = reg.model_info("some-new-model").unwrap();
        assert_eq!(info.provider, "anthropic");
        assert_eq!(info.id, "some-new-model");
        reg.alias("fast", "anthropic/claude-haiku-5-5");
        assert_eq!(reg.resolve("fast").unwrap().1.model, "claude-haiku-5-5");
    }

    #[test]
    fn usage_sums_saturate() {
        let mut u = Usage {
            input_tokens: u64::MAX,
            ..Usage::default()
        };
        u.add(&Usage {
            input_tokens: 1,
            output_tokens: 2,
            ..Usage::default()
        });
        assert_eq!(u.input_tokens, u64::MAX);
        assert_eq!(u.output_tokens, 2);
        assert_eq!(u.context_tokens(), u64::MAX);
    }

    #[test]
    fn effort_serde() {
        assert_eq!(serde_json::to_string(&Effort::XHigh).unwrap(), "\"xhigh\"");
        assert_eq!(Effort::parse("XHIGH"), Some(Effort::XHigh));
    }
}
