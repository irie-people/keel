//! The providers a config names, and the model to use when nothing names one.

use anyhow::{Context as _, bail};
use keel_anthropic::AnthropicProvider;
use keel_core::provider::{ModelInfo, ModelRef, Provider, ProviderRegistry};
use keel_core::{KeelConfig, ProviderConfig};
use keel_openai::{DEFAULT_OLLAMA_AT_ONCE, OllamaProvider, OpenAiProvider, TextCalls, with_line};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

/// The providers from the config, the two defaults always present.
pub struct Providers {
    pub registry: ProviderRegistry,
    /// Ollama providers by name, for model discovery.
    pub ollamas: BTreeMap<String, Arc<OllamaProvider>>,
    /// The environment variable the Anthropic provider reads its key from.
    pub api_key_env: String,
    /// The providers that run on this machine or serve one request at a time.
    pub local: BTreeSet<String>,
}

/// A model, resolved: who serves it and what is known of it.
pub struct Chosen {
    pub provider: Arc<dyn Provider>,
    pub model: ModelRef,
    pub info: ModelInfo,
}

impl Chosen {
    /// `provider/model`, as a session records it.
    pub fn spec(&self) -> String {
        self.model.to_string()
    }
}

/// Whether a server address is this machine's own.
fn on_this_machine(base_url: &str) -> bool {
    let rest = base_url.split("://").nth(1).unwrap_or(base_url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(v6),
        None => authority.split(':').next().unwrap_or(authority),
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// The providers `config` names. `data_dir` is keel's data folder, where every
/// keel on this machine waits in one line for a local server.
pub fn providers(config: &KeelConfig, data_dir: &Path) -> anyhow::Result<Providers> {
    keel_anthropic::install_crypto_provider();
    let mut registry = ProviderRegistry::new("anthropic");
    let mut ollamas = BTreeMap::new();
    let mut local = BTreeSet::new();
    let mut configs = config.providers.clone();
    let anthropic_cfg = configs
        .remove("anthropic")
        .unwrap_or(ProviderConfig::Anthropic {
            base_url: None,
            api_key_env: None,
        });
    let api_key_env = match &anthropic_cfg {
        ProviderConfig::Anthropic {
            api_key_env: Some(env),
            ..
        } => env.clone(),
        _ => "ANTHROPIC_API_KEY".to_string(),
    };
    configs.insert("anthropic".to_string(), anthropic_cfg);
    configs
        .entry("ollama".to_string())
        .or_insert(ProviderConfig::Ollama {
            base_url: None,
            num_ctx: None,
            think: None,
            at_once: None,
        });
    for (name, cfg) in &configs {
        let provider: Arc<dyn Provider> = match cfg {
            ProviderConfig::Anthropic { .. } => Arc::new(
                AnthropicProvider::new(name, cfg).with_context(|| format!("provider {name}"))?,
            ),
            ProviderConfig::Ollama { at_once, .. } => {
                let p = Arc::new(
                    OllamaProvider::new(name, cfg).with_context(|| format!("provider {name}"))?,
                );
                ollamas.insert(name.clone(), Arc::clone(&p));
                local.insert(name.clone());
                let url = p.base_url().to_string();
                let places = at_once.unwrap_or(DEFAULT_OLLAMA_AT_ONCE);
                Arc::new(TextCalls::new(with_line(p, &url, places, data_dir)))
            }
            ProviderConfig::OpenAiCompat {
                base_url, at_once, ..
            } => {
                if on_this_machine(base_url) {
                    local.insert(name.clone());
                }
                let p = Arc::new(
                    OpenAiProvider::new(name, cfg).with_context(|| format!("provider {name}"))?,
                );
                let places = at_once.unwrap_or(0);
                Arc::new(TextCalls::new(with_line(p, base_url, places, data_dir)))
            }
        };
        registry.register(provider);
    }
    for (alias, target) in &config.aliases {
        registry.alias(alias, target);
    }
    Ok(Providers {
        registry,
        ollamas,
        api_key_env,
        local,
    })
}

impl Providers {
    /// The model to use when nothing names one, local first: the one Ollama
    /// has loaded, else the first it has that can call tools, else `opus`
    /// when there are Claude credentials.
    pub async fn default_model(&self) -> anyhow::Result<String> {
        let mut why = "no ollama provider is configured".to_string();
        if let Some(ollama) = self.ollamas.get("ollama") {
            let loaded = ollama.loaded().await.unwrap_or_default();
            match ollama.list_models().await {
                Ok(models) => {
                    let known = models.iter().map(|m| m.id.clone());
                    for id in loaded.into_iter().map(|(id, _)| id).chain(known) {
                        if ollama.discover(&id).await.is_ok_and(|m| m.supports_tools) {
                            return Ok(format!("ollama/{id}"));
                        }
                    }
                    why = "Ollama has no model that can call tools".to_string();
                }
                Err(e) => why = e.to_string(),
            }
        }
        if self.has_claude_credentials() {
            return Ok("opus".to_string());
        }
        bail!(
            "no model given and none found: {why}. Name one with --model or `model` in \
             keel's config, pull one with `ollama pull`, or set {}",
            self.api_key_env
        )
    }

    /// Whether a Claude model could be reached at all.
    pub fn has_claude_credentials(&self) -> bool {
        keel_anthropic::has_credential_hint(&self.api_key_env)
    }

    /// Who serves `spec`, without asking the server anything.
    pub fn resolve(&self, spec: &str) -> anyhow::Result<(Arc<dyn Provider>, ModelRef)> {
        Ok(self.registry.resolve(spec)?)
    }

    /// Resolve `spec` and learn what the model can do: from Ollama for its
    /// models, else from the provider's own list.
    pub async fn choose(&self, spec: &str) -> anyhow::Result<Chosen> {
        let (provider, model) = self.resolve(spec)?;
        let listed = || {
            provider
                .model_info(&model.model)
                .unwrap_or_else(|| ModelInfo::unknown(&model.provider, &model.model))
        };
        let info = match self.ollamas.get(&model.provider) {
            Some(ollama) => match ollama.discover(&model.model).await {
                Ok(info) => info,
                Err(e) => {
                    tracing::warn!("cannot discover {model}: {e}");
                    listed()
                }
            },
            None => listed(),
        };
        Ok(Chosen {
            provider,
            model,
            info,
        })
    }

    /// Whether `model` is served by a provider that takes one request at a
    /// time.
    pub fn is_local(&self, model: &ModelRef) -> bool {
        self.local.contains(&model.provider)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_on_this_machine_is_local() {
        assert!(on_this_machine("http://localhost:8080/v1"));
        assert!(on_this_machine("http://127.0.0.1:1234"));
        assert!(on_this_machine("http://[::1]:11434"));
        assert!(!on_this_machine("https://api.example.com/v1"));
        assert!(!on_this_machine("https://localhost.example.com/v1"));
    }

    #[test]
    fn the_two_defaults_are_always_there() {
        let data = tempfile::tempdir().unwrap();
        let all = providers(&KeelConfig::default(), data.path()).unwrap();
        let names: Vec<&str> = all.registry.names().collect();
        assert_eq!(names, ["anthropic", "ollama"]);
        assert!(all.local.contains("ollama"));
        assert!(!all.local.contains("anthropic"));
        assert_eq!(all.api_key_env, "ANTHROPIC_API_KEY");
    }
}
