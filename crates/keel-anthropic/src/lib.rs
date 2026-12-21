//! keel-anthropic: the Anthropic Messages API provider for keel.
//!
//! Streams `POST /v1/messages` over server-sent events with raw reqwest (there
//! is no official Rust SDK), places prompt-cache breakpoints, maps keel's
//! thinking and effort settings onto each model's rules, retries failures that
//! happen before the first byte, and classifies every error once into
//! [`ProviderError`].
#![forbid(unsafe_code)]

mod auth;
mod body;
mod catalog;
mod errors;
mod retry;
pub mod sse;
mod stream;

pub use auth::{Credential, CredentialSource, EnvChain, has_credential_hint};
pub use body::build_body;
pub use catalog::catalog;
pub use retry::RetryPolicy;

use async_trait::async_trait;
use futures::StreamExt;
use keel_core::provider::{ModelInfo, ModelRequest, ResponseStream, StreamEvent};
use keel_core::{CancellationToken, Provider, ProviderConfig, ProviderError};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// The API version keel speaks.
const API_VERSION: &str = "2026-10-21";
/// Where requests go when the config names no base URL.
const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
/// How long a connection may take to open.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a stream may go without a byte before it counts as broken.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Install rustls' aws-lc-rs crypto provider for the process. Safe to call
/// any number of times; the first install wins.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// The Anthropic provider: one per registry entry.
pub struct AnthropicProvider {
    name: String,
    base_url: String,
    client: reqwest::Client,
    credentials: Arc<dyn CredentialSource>,
    retry: RetryPolicy,
    /// Models learned from `list_models`, over the static catalog.
    discovered: RwLock<BTreeMap<String, ModelInfo>>,
}

/// One HTTP call for [`AnthropicProvider::send`].
struct Call<'a> {
    method: reqwest::Method,
    path: &'a str,
    body: Option<&'a [u8]>,
    accept: &'a str,
    /// The requested model, to tell a missing model from a missing route.
    model: &'a str,
    attempts: u32,
}

impl AnthropicProvider {
    /// `cfg` must be ProviderConfig::Anthropic{base_url, api_key_env}; another
    /// variant is ProviderError::InvalidRequest. Calls install_crypto_provider().
    /// base_url default "https://api.anthropic.com". No network, no credential
    /// lookup here (lazy, on the first request).
    pub fn new(name: &str, cfg: &ProviderConfig) -> Result<Self, ProviderError> {
        let ProviderConfig::Anthropic {
            base_url,
            api_key_env,
        } = cfg
        else {
            return Err(ProviderError::InvalidRequest(format!(
                "provider {name:?} is not configured as kind \"anthropic\""
            )));
        };
        install_crypto_provider();
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|e| ProviderError::Other(format!("cannot build the HTTP client: {e}")))?;
        let base_url = base_url
            .as_deref()
            .unwrap_or(DEFAULT_BASE_URL)
            .trim_end_matches('/')
            .to_string();
        let key_env = api_key_env.as_deref().unwrap_or("ANTHROPIC_API_KEY");
        Ok(Self {
            name: name.to_string(),
            base_url,
            client,
            credentials: Arc::new(EnvChain::new(key_env)),
            retry: RetryPolicy::default(),
            discovered: RwLock::new(BTreeMap::new()),
        })
    }

    /// Use another credential source (tests, or a host with its own sign-in).
    pub fn with_credentials(mut self, source: Arc<dyn CredentialSource>) -> Self {
        self.credentials = source;
        self
    }

    /// Use another retry policy (tests use a zero base so nothing sleeps).
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = policy;
        self
    }

    fn info_or_default(&self, model: &str) -> ModelInfo {
        self.model_info(model)
            .unwrap_or_else(|| ModelInfo::unknown(&self.name, model))
    }

    fn request(&self, call: &Call<'_>, cred: &Credential) -> reqwest::RequestBuilder {
        let mut rb = self
            .client
            .request(
                call.method.clone(),
                format!("{}{}", self.base_url, call.path),
            )
            .header("anthropic-version", API_VERSION)
            .header("content-type", "application/json")
            .header("accept", call.accept)
            .header("user-agent", format!("keel/{}", keel_core::VERSION));
        rb = match cred {
            Credential::ApiKey(k) => rb.header("x-api-key", k),
            Credential::Bearer(t) => rb.header("authorization", format!("Bearer {t}")),
        };
        if let Some(b) = call.body {
            rb = rb.body(b.to_vec());
        }
        rb
    }

    /// Send a request until it succeeds or may not be retried: a 401 refreshes
    /// the credential and tries once more; rate limits, overload, server and
    /// network errors back off up to `attempts` tries. Every wait races
    /// `cancel`.
    async fn send(
        &self,
        call: Call<'_>,
        cancel: &CancellationToken,
    ) -> Result<reqwest::Response, ProviderError> {
        let mut cred = race(cancel, self.credentials.credential()).await??;
        let mut refreshed = false;
        let mut tries = 0u32;
        loop {
            let (error, retry) = match race(cancel, self.request(&call, &cred).send()).await? {
                Err(e) => (ProviderError::Network(network_message(&e)), true),
                Ok(resp) if resp.status().is_success() => return Ok(resp),
                Ok(resp) => {
                    let status = resp.status();
                    let headers = resp.headers().clone();
                    let bytes = race(cancel, resp.bytes()).await?.unwrap_or_default();
                    if status == reqwest::StatusCode::UNAUTHORIZED && !refreshed {
                        refreshed = true;
                        cred = race(cancel, self.credentials.refresh()).await??;
                        continue;
                    }
                    let f = errors::classify_http(status, &headers, &bytes, call.model);
                    (f.error, f.retry)
                }
            };
            tries += 1;
            if !retry || tries >= call.attempts {
                return Err(error);
            }
            let wait = self.retry.delay(tries - 1, error.retry_after());
            tracing::debug!(provider = %self.name, %error, ?wait, "retrying");
            if !wait.is_zero() {
                race(cancel, tokio::time::sleep(wait)).await?;
            }
        }
    }
}

/// Run `fut` unless `cancel` fires first.
async fn race<F: Future>(cancel: &CancellationToken, fut: F) -> Result<F::Output, ProviderError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ProviderError::Cancelled),
        out = fut => Ok(out),
    }
}

/// A reqwest error with its causes, which carry the useful part.
fn network_message(e: &reqwest::Error) -> String {
    use std::error::Error;
    let mut msg = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    msg
}

/// A model entry of `GET /v1/models`, over what the catalog knows.
fn listed_model(provider: &str, m: &Value) -> Option<ModelInfo> {
    let id = m.get("id").and_then(Value::as_str)?;
    let mut info =
        catalog::lookup(provider, id).unwrap_or_else(|| ModelInfo::unknown(provider, id));
    if let Some(n) = m.get("display_name").and_then(Value::as_str) {
        info.display_name = n.to_string();
    }
    if let Some(n) = m.get("max_input_tokens").and_then(Value::as_u64) {
        info.context_window = n;
    }
    if let Some(n) = m
        .get("max_tokens")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
    {
        info.max_output_tokens = n;
    }
    Some(info)
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model_info(&self, model: &str) -> Option<ModelInfo> {
        let found = self
            .discovered
            .read()
            .ok()
            .and_then(|d| d.get(model).cloned());
        found.or_else(|| catalog::lookup(&self.name, model))
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let never = CancellationToken::new();
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let path = match &after {
                Some(id) => format!("/v1/models?limit=1000&after_id={id}"),
                None => "/v1/models?limit=1000".to_string(),
            };
            let call = Call {
                method: reqwest::Method::GET,
                path: &path,
                body: None,
                accept: "application/json",
                model: "",
                attempts: self.retry.attempts,
            };
            let page: Value = self
                .send(call, &never)
                .await?
                .json()
                .await
                .map_err(|e| ProviderError::Stream(format!("bad model list: {e}")))?;
            let data = page.get("data").and_then(Value::as_array);
            out.extend(
                data.into_iter()
                    .flatten()
                    .filter_map(|m| listed_model(&self.name, m)),
            );
            let more = page.get("has_more").and_then(Value::as_bool) == Some(true);
            match (more, page.get("last_id").and_then(Value::as_str)) {
                (true, Some(last)) if after.as_deref() != Some(last) => {
                    after = Some(last.to_string());
                }
                _ => break,
            }
        }
        if let Ok(mut d) = self.discovered.write() {
            for info in &out {
                d.insert(info.id.clone(), info.clone());
            }
        }
        Ok(out)
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ResponseStream, ProviderError> {
        let info = self.info_or_default(&request.model);
        let body = serde_json::to_vec(&build_body(&request, &info)).map_err(|e| {
            ProviderError::InvalidRequest(format!("cannot encode the request: {e}"))
        })?;
        let call = Call {
            method: reqwest::Method::POST,
            path: "/v1/messages",
            body: Some(&body),
            accept: "text/event-stream",
            model: &request.model,
            attempts: self.retry.attempts,
        };
        let resp = self.send(call, &cancel).await?;
        Ok(events(resp, &self.name, &request.model, cancel))
    }

    async fn count_tokens(&self, request: &ModelRequest) -> Result<Option<u64>, ProviderError> {
        let info = self.info_or_default(&request.model);
        let mut body = build_body(request, &info);
        if let Value::Object(o) = &mut body {
            o.remove("max_tokens");
            o.remove("stream");
        }
        let Ok(bytes) = serde_json::to_vec(&body) else {
            return Ok(None);
        };
        let call = Call {
            method: reqwest::Method::POST,
            path: "/v1/messages/count_tokens",
            body: Some(&bytes),
            accept: "application/json",
            model: &request.model,
            attempts: 1,
        };
        let Ok(resp) = self.send(call, &CancellationToken::new()).await else {
            return Ok(None);
        };
        let Ok(v) = resp.json::<Value>().await else {
            return Ok(None);
        };
        Ok(v.get("input_tokens").and_then(Value::as_u64))
    }
}

/// The events of a successful response: frames parsed as bytes arrive, each
/// read racing `cancel` and the idle timeout.
fn events(
    resp: reqwest::Response,
    provider: &str,
    model: &str,
    cancel: CancellationToken,
) -> ResponseStream {
    let mut assembler = stream::Assembler::new(provider, model);
    let mut body = resp.bytes_stream();
    let mut parser = sse::SseParser::new();
    Box::pin(async_stream::stream! {
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    yield Err(ProviderError::Cancelled);
                    return;
                }
                c = tokio::time::timeout(IDLE_TIMEOUT, body.next()) => c,
            };
            let bytes = match chunk {
                Err(_) => {
                    yield Err(ProviderError::Stream("no data for 5 minutes".into()));
                    return;
                }
                Ok(None) => {
                    yield Err(ProviderError::Stream("ended early".into()));
                    return;
                }
                Ok(Some(Err(e))) => {
                    yield Err(ProviderError::Stream(network_message(&e)));
                    return;
                }
                Ok(Some(Ok(b))) => b,
            };
            for frame in parser.push(&bytes) {
                match assembler.frame(&frame) {
                    Ok(stream::Step::Events(evs)) => {
                        for e in evs {
                            yield Ok(e);
                        }
                    }
                    Ok(stream::Step::Done(evs)) => {
                        for e in evs {
                            yield Ok::<StreamEvent, ProviderError>(e);
                        }
                        return;
                    }
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests;
