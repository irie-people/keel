//! keel's configuration: `~/.config/keel/config.toml`, then
//! `<project>/.keel/config.toml` over it, then the command line over both.
//! `KEEL_HOME` moves the user's files (see [`crate::util::keel_config_dir`]).

use crate::permission::PermissionMode;
use crate::provider::Effort;
use crate::util;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The whole configuration. Every field has a default, so an empty file is
/// valid and a project file need only name what it changes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeelConfig {
    /// The default model spec: an alias (`opus`), `provider/model`, or a bare
    /// model id for the default provider.
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub permission_mode: Option<PermissionMode>,
    /// `max_tokens` for the main model call.
    pub max_tokens: Option<u32>,
    /// Show thinking in the terminal.
    pub show_thinking: Option<bool>,
    /// Providers by registry name. Missing `anthropic` and `ollama` entries
    /// get defaults from the composition root.
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Extra model aliases, over the built-in ones.
    pub aliases: BTreeMap<String, String>,
    pub context: ContextConfig,
}

/// One provider's settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderConfig {
    Anthropic {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_url: Option<String>,
        /// The environment variable holding the key, when not `ANTHROPIC_API_KEY`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_key_env: Option<String>,
    },
    Ollama {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_url: Option<String>,
        /// The context length asked of the server (`options.num_ctx`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        num_ctx: Option<u32>,
        /// Ask the model to think (`think: true`); unset leaves the model's default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        think: Option<bool>,
    },
    OpenAiCompat {
        base_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_key_env: Option<String>,
    },
}

/// When to compact.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextConfig {
    /// Compact once the window is this full (a fraction).
    pub compact_at: f64,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self { compact_at: 0.75 }
    }
}

/// Why the configuration could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} is not valid: {message}")]
    Parse { path: PathBuf, message: String },
}

impl KeelConfig {
    /// Parse one file's text.
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    /// `over`'s set fields replace this one's; its maps are merged, its keys winning.
    pub fn merge(mut self, over: KeelConfig) -> KeelConfig {
        if over.model.is_some() {
            self.model = over.model;
        }
        if over.effort.is_some() {
            self.effort = over.effort;
        }
        if over.permission_mode.is_some() {
            self.permission_mode = over.permission_mode;
        }
        if over.max_tokens.is_some() {
            self.max_tokens = over.max_tokens;
        }
        if over.show_thinking.is_some() {
            self.show_thinking = over.show_thinking;
        }
        self.providers.extend(over.providers);
        self.aliases.extend(over.aliases);
        if over.context != ContextConfig::default() {
            self.context = over.context;
        }
        self
    }

    /// The user's file, then the project's (`<cwd>/.keel/config.toml`, or the
    /// nearest parent's) over it. A missing file is an empty one.
    pub fn load(cwd: &Path) -> Result<Self, ConfigError> {
        let mut cfg = read_optional(&util::keel_config_dir().join("config.toml"))?;
        if let Some(project) = project_file(cwd) {
            cfg = cfg.merge(read_optional(&project)?);
        }
        Ok(cfg)
    }
}

fn read_optional(path: &Path) -> Result<KeelConfig, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => KeelConfig::parse(&text).map_err(|e| ConfigError::Parse {
            path: path.to_path_buf(),
            message: e.message().to_string(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(KeelConfig::default()),
        Err(source) => Err(ConfigError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// `.keel/config.toml` in `cwd` or the nearest parent that has one.
pub fn project_file(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .map(|dir| dir.join(".keel").join("config.toml"))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_is_the_default() {
        assert_eq!(KeelConfig::parse("").unwrap(), KeelConfig::default());
    }

    #[test]
    fn parses_providers_and_merges() {
        let user = KeelConfig::parse(
            r#"
model = "opus"
max_tokens = 8000

[providers.ollama]
kind = "ollama"
base_url = "http://127.0.0.1:11434"
num_ctx = 32768

[aliases]
fast = "anthropic/claude-haiku-5-5"
"#,
        )
        .unwrap();
        let project = KeelConfig::parse(
            r#"
model = "ollama/qwen"
permission_mode = "acceptEdits"

[context]
compact_at = 0.6
"#,
        )
        .unwrap();
        let merged = user.merge(project);
        assert_eq!(merged.model.as_deref(), Some("ollama/qwen"));
        assert_eq!(merged.max_tokens, Some(8000));
        assert_eq!(merged.permission_mode, Some(PermissionMode::AcceptEdits));
        assert_eq!(merged.aliases["fast"], "anthropic/claude-haiku-5-5");
        assert!((merged.context.compact_at - 0.6).abs() < 1e-9);
        match &merged.providers["ollama"] {
            ProviderConfig::Ollama { num_ctx, .. } => assert_eq!(*num_ctx, Some(32768)),
            other => panic!("wrong provider: {other:?}"),
        }
    }

    #[test]
    fn bad_toml_is_an_error() {
        assert!(KeelConfig::parse("model = ").is_err());
    }

    #[test]
    fn project_file_is_found_upward() {
        let dir = std::env::temp_dir().join(format!("keel-core-config-{}", uuid::Uuid::now_v7()));
        let nested = dir.join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(project_file(&nested).is_none());
        std::fs::create_dir_all(dir.join(".keel")).unwrap();
        std::fs::write(dir.join(".keel").join("config.toml"), "model = \"x\"\n").unwrap();
        assert_eq!(
            project_file(&nested),
            Some(dir.join(".keel").join("config.toml"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
