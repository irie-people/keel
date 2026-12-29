//! Reading the flags, the config and the environment into a running session.

use crate::Cli;
use anyhow::{Context as _, anyhow, bail};
use keel_agent::{AgentDeps, AgentSession, SessionOptions, TodoWriteTool};
use keel_anthropic::AnthropicProvider;
use keel_context::DefaultContextEngine;
use keel_core::permission::{Approval, Approver, PermissionMode, PermissionRequest};
use keel_core::provider::{
    Effort, ModelInfo, Provider, ProviderRegistry, SystemBlock, ThinkingDisplay, ThinkingMode,
};
use keel_core::store::{SessionMeta, SessionStore};
use keel_core::tool::{InMemoryFileTracker, ToolRegistry};
use keel_core::{Event, KeelConfig, ProviderConfig, async_trait, util};
use keel_exec::{ExecOptions, Sandbox};
use keel_ext::ExtOptions;
use keel_openai::{OllamaProvider, OpenAiProvider, TextCalls};
use keel_policy::{RuleList, RulePolicy, Sources};
use keel_store::FileStore;
use keel_tui::{Console, Renderer, TerminalApprover};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Everything the prompt loop needs.
pub struct Prepared {
    pub console: Console,
    pub session: AgentSession,
    /// `provider/model`, for the banner and the status line.
    pub model_spec: String,
    pub mode: PermissionMode,
    pub print: bool,
    pub tty: bool,
}

/// Write logs to `keel.log` in the data directory, never to the terminal:
/// the terminal is in raw mode and belongs to the session.
pub fn init_logging(verbose: bool) {
    use tracing_subscriber::EnvFilter;
    let dir = util::keel_data_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(dir.join("keel.log"))
    else {
        return;
    };
    let default = if verbose { "debug" } else { "warn" };
    let filter = EnvFilter::try_from_env("KEEL_LOG").unwrap_or_else(|_| EnvFilter::new(default));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(file))
        .try_init();
}

/// The providers from the config, the two defaults always present.
pub struct Providers {
    pub registry: ProviderRegistry,
    /// Ollama providers by name, for model discovery.
    pub ollamas: BTreeMap<String, Arc<OllamaProvider>>,
    /// The environment variable the Anthropic provider reads its key from.
    pub api_key_env: String,
}

pub fn providers(config: &KeelConfig) -> anyhow::Result<Providers> {
    keel_anthropic::install_crypto_provider();
    let mut registry = ProviderRegistry::new("anthropic");
    let mut ollamas = BTreeMap::new();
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
        });
    for (name, cfg) in &configs {
        let provider: Arc<dyn Provider> = match cfg {
            ProviderConfig::Anthropic { .. } => Arc::new(
                AnthropicProvider::new(name, cfg).with_context(|| format!("provider {name}"))?,
            ),
            ProviderConfig::Ollama { .. } => {
                let p = Arc::new(
                    OllamaProvider::new(name, cfg).with_context(|| format!("provider {name}"))?,
                );
                ollamas.insert(name.clone(), Arc::clone(&p));
                Arc::new(TextCalls::new(p))
            }
            ProviderConfig::OpenAiCompat { .. } => Arc::new(TextCalls::new(Arc::new(
                OpenAiProvider::new(name, cfg).with_context(|| format!("provider {name}"))?,
            ))),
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
    })
}

/// The model to use when nothing names one, local first: the one Ollama has
/// loaded, else the first it has that can call tools, else `opus` when there
/// are Claude credentials.
async fn default_model(providers: &Providers) -> anyhow::Result<String> {
    let mut why = "no ollama provider is configured".to_string();
    if let Some(ollama) = providers.ollamas.get("ollama") {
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
    if keel_anthropic::has_credential_hint(&providers.api_key_env) {
        return Ok("opus".to_string());
    }
    bail!(
        "no model given and none found: {why}. Name one with --model or `model` in \
         keel's config, pull one with `ollama pull`, or set {}",
        providers.api_key_env
    )
}

/// The user's rules, and the sandbox commands run in. A rule that cannot be
/// read stops keel: it may be the one that closes something.
async fn rules_and_sandbox(
    cli: &Cli,
    config: &KeelConfig,
    cwd: &Path,
    home: &Path,
) -> anyhow::Result<(Arc<RulePolicy>, Option<Sandbox>, Vec<String>)> {
    for file in &cli.settings {
        if !file.is_file() {
            bail!("--settings: there is no file {}", file.display());
        }
    }
    let rules = keel_policy::load(&Sources {
        home: home.to_path_buf(),
        cwd: cwd.to_path_buf(),
        own: RuleList {
            allow: config.permissions.allow.clone(),
            ask: config.permissions.ask.clone(),
            deny: config.permissions.deny.clone(),
        },
        claude: config.permissions.claude_settings,
        extra: cli.settings.clone(),
        trust_project: config.trusts(cwd),
    })
    .context("the permission rules")?;
    let notes = rules.notes.clone();
    let policy = Arc::new(RulePolicy::new(rules, home.to_path_buf()));
    let wanted = config.sandbox.enabled && !cli.no_sandbox;
    if !wanted || !keel_exec::sandbox_available().await {
        return Ok((policy, None, notes));
    }
    // Caches that builds fill, and nothing that runs by itself later.
    let caches = [
        "Library/Caches",
        ".cache",
        ".cargo/registry",
        ".cargo/git",
        "go/pkg",
        ".npm/_cacache",
    ];
    let mut writable: Vec<PathBuf> = caches.iter().map(|c| home.join(c)).collect();
    let more = config.sandbox.writable.iter();
    writable.extend(more.map(|w| util::absolute(cwd, w)));
    let sandbox = Sandbox {
        writable,
        unreadable: policy.unreadable(),
        unwritable: policy.unwritable(),
        network: config.sandbox.network,
        home: home.to_path_buf(),
    };
    Ok((policy, Some(sandbox), notes))
}

/// Denies every question: for print mode and pipes, where nobody can answer.
struct DenyAll;

#[async_trait]
impl Approver for DenyAll {
    async fn ask(&self, _request: &PermissionRequest) -> Approval {
        Approval::Deny {
            feedback: "no one is at the terminal to allow this; do what the permission mode \
                       allows without asking, or say what you would have done"
                .to_string(),
        }
    }
}

/// Build the session from the flags, the config and the environment.
pub async fn prepare(cli: &Cli, console: Console) -> anyhow::Result<Prepared> {
    let cwd = std::env::current_dir().context("the working directory")?;
    let config = KeelConfig::load(&cwd)?;
    let providers = providers(&config)?;
    let data_dir = util::keel_data_dir();
    let store = Arc::new(FileStore::open(data_dir.join("sessions"))?);

    // What to resume, if anything.
    let resume: Option<(SessionMeta, Vec<Event>)> = if let Some(needle) = &cli.resume {
        let meta = store.find(needle).await?;
        Some(store.load(&meta.id).await?)
    } else if cli.continue_last {
        let meta = store
            .latest(&cwd)
            .await?
            .ok_or_else(|| anyhow!("no session has run in {} yet", cwd.display()))?;
        Some(store.load(&meta.id).await?)
    } else {
        None
    };

    let spec = match (&cli.model, &resume, &config.model) {
        (Some(flag), _, _) => flag.clone(),
        (None, Some((meta, _)), _) => meta.model.clone(),
        (None, None, Some(cfg)) => cfg.clone(),
        (None, None, None) => default_model(&providers).await?,
    };
    let (provider, model_ref) = providers.registry.resolve(&spec)?;
    let model_spec = model_ref.to_string();
    let info: ModelInfo = match providers.ollamas.get(&model_ref.provider) {
        Some(ollama) => match ollama.discover(&model_ref.model).await {
            Ok(info) => info,
            Err(e) => {
                tracing::warn!("cannot discover {model_spec}: {e}");
                provider
                    .model_info(&model_ref.model)
                    .unwrap_or_else(|| ModelInfo::unknown(&model_ref.provider, &model_ref.model))
            }
        },
        None => provider
            .model_info(&model_ref.model)
            .unwrap_or_else(|| ModelInfo::unknown(&model_ref.provider, &model_ref.model)),
    };

    let mode = match &cli.permission_mode {
        Some(s) => PermissionMode::parse(s).ok_or_else(|| {
            anyhow!("unknown permission mode {s:?} (auto, default, acceptEdits, plan, bypassPermissions)")
        })?,
        None => config.permission_mode.unwrap_or(PermissionMode::Auto),
    };
    let effort = match &cli.effort {
        Some(s) => Some(
            Effort::parse(s)
                .ok_or_else(|| anyhow!("unknown effort {s:?} (low, medium, high, xhigh, max)"))?,
        ),
        None => config.effort.or(if info.supports_effort {
            Some(Effort::High)
        } else {
            None
        }),
    };
    let show_thinking = cli.show_thinking || config.show_thinking.unwrap_or(false);
    let thinking = if show_thinking && info.supports_thinking && model_ref.provider == "anthropic" {
        ThinkingMode::Adaptive {
            display: ThinkingDisplay::Summarized,
        }
    } else {
        ThinkingMode::Auto
    };
    let max_tokens = cli.max_tokens.or(config.max_tokens).unwrap_or(16_000);

    // The system prompt: keel's own text, the project's instruction files,
    // then the environment. The first two are byte-stable and cached.
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    let (policy, sandbox, notes) = rules_and_sandbox(cli, &config, &cwd, &home).await?;
    if sandbox.is_none() && mode == PermissionMode::Auto {
        console.write_err("keel: no sandbox here, so auto mode asks before each command\n");
    }
    for note in notes {
        console.write_err(&format!("keel: {note}\n"));
    }
    let today = jiff::ZonedDateTime::now().strftime("%Y-%m-%d").to_string();
    let mut system = vec![SystemBlock::cached(keel_agent::base_system_prompt())];
    let ext = ExtOptions {
        home,
        keel_config_dir: util::keel_config_dir(),
        max_chars: 40_000,
    };
    let sources = keel_ext::load_instructions(&cwd, &ext);
    if !sources.is_empty() {
        system.push(SystemBlock::cached(keel_ext::render(&sources)));
    }
    system.push(SystemBlock::new(keel_agent::environment_block(
        &cwd,
        &model_spec,
        mode,
        sandbox.is_some(),
        &today,
    )));

    let spill_dir = data_dir.join("spill");
    let mut tools = ToolRegistry::new();
    keel_tools::register_all(&mut tools);
    let _exec = keel_exec::register_all(
        &mut tools,
        ExecOptions {
            spill_dir: Some(spill_dir.clone()),
            sandbox,
            ..ExecOptions::default()
        },
    );
    tools.register(Arc::new(TodoWriteTool::new()));

    let print = cli.print;
    let tty = console.is_tty();
    let approver: Arc<dyn Approver> = if print || !tty {
        Arc::new(DenyAll)
    } else {
        Arc::new(TerminalApprover::new(console.clone()))
    };
    let sink = Renderer::new(console.clone(), show_thinking, print).into_sink();

    let (meta, events) = match resume {
        Some((meta, events)) => (meta, Some(events)),
        None => (SessionMeta::new(cwd.clone(), model_spec.clone()), None),
    };
    let deps = AgentDeps {
        provider,
        model: info,
        tools: Arc::new(tools),
        policy: policy.clone(),
        guard: policy,
        approver,
        context: Arc::new(DefaultContextEngine::new(config.context.clone())),
        store,
        files: Arc::new(InMemoryFileTracker::new()),
        sink,
        hooks: Arc::new(keel_core::NoHooks),
        checkpoints: Arc::new(keel_core::NoCheckpoints),
        inbox: keel_core::Inbox::new(),
    };
    let opts = SessionOptions {
        meta,
        resume: events,
        system,
        effort,
        thinking,
        max_tokens,
        mode,
        compact_at: config.context.compact_at,
        spill_dir: Some(spill_dir),
        ..SessionOptions::default()
    };
    let session = AgentSession::start(deps, opts).await?;
    Ok(Prepared {
        console,
        session,
        model_spec,
        mode,
        print,
        tty,
    })
}
