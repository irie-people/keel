//! keel-hooks: the user's commands, run at the loop's moments.
//!
//! [`CommandHooks`] is keel's [`HookRunner`]. It reads a `hooks` table in
//! Claude Code's dialect and, at each moment, runs the commands whose matcher
//! fits: each gets the moment as JSON on its standard input and answers with
//! its exit code and its standard output.
#![forbid(unsafe_code)]

mod answer;
mod matcher;
mod merge;
mod pick;
mod run;
mod table;

use keel_core::hooks::{HookCall, HookEvent, HookOutcome, HookRunner, HooksConfig};
use keel_core::{CancellationToken, async_trait};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use table::Group;
use tokio::task::JoinSet;

/// How far the rule in a hook's `if` speaks for a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IfFit {
    /// Not at all: the hook does not run.
    No,
    /// For some part of the call.
    Part,
    /// For all of it.
    Whole,
    /// The rule could not be read.
    Unknown,
}

/// Reads the rule text of an `if` against a call. The host supplies it, since
/// permission rules are not this crate's to read.
pub type IfCheck = Arc<dyn Fn(&str, &HookCall) -> IfFit + Send + Sync>;

/// What every hook command is started with.
#[derive(Clone, Default)]
pub struct HookEnv {
    /// The project's root, given to the command as `CLAUDE_PROJECT_DIR` and
    /// `KEEL_PROJECT_DIR`. The command's working directory is the session's.
    pub project_dir: PathBuf,
    /// The shell that runs `-c <command>`. `None` picks `/bin/sh`.
    pub shell: Option<PathBuf>,
    /// More variables for the command, set after keel's own environment.
    pub vars: Vec<(String, String)>,
    /// Variables of keel's environment whose names start with one of these
    /// are not passed on. `vars` are set afterwards and are not affected.
    pub scrub_env_prefixes: Vec<String>,
    /// Judges a hook's `if`. Without it such a hook runs for every call its
    /// matcher fits and can neither allow nor rewrite one.
    pub fits: Option<IfCheck>,
}

impl std::fmt::Debug for HookEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The variables' values may be secrets; their names are enough.
        let vars: Vec<&str> = self.vars.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("HookEnv")
            .field("project_dir", &self.project_dir)
            .field("shell", &self.shell)
            .field("vars", &vars)
            .field("scrub_env_prefixes", &self.scrub_env_prefixes)
            .field("fits", &self.fits.is_some())
            .finish()
    }
}

/// Why a hooks table cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HookConfigError {
    /// A matcher that is neither a list of names nor a regular expression.
    #[error("hooks: the {event} matcher {matcher:?} is not a valid pattern: {reason}")]
    BadMatcher {
        event: String,
        matcher: String,
        reason: String,
    },
}

/// The hooks of one session.
#[derive(Debug, Default)]
pub struct CommandHooks {
    env: Arc<HookEnv>,
    warnings: Vec<String>,
    table: BTreeMap<HookEvent, Vec<Group>>,
}

impl CommandHooks {
    /// Read a hooks table. A matcher that does not compile is an error, so a
    /// hook meant to stop something is never dropped in silence. An event
    /// name keel does not know, and a hook that is not of type `command`, are
    /// left out and named in [`CommandHooks::warnings`].
    pub fn new(config: &HooksConfig, env: HookEnv) -> Result<Self, HookConfigError> {
        let (table, warnings) = table::read(config, &env)?;
        Ok(Self {
            env: Arc::new(env),
            warnings,
            table,
        })
    }

    /// What was left out of the table, for the user to read at start-up.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// True when no moment has a hook.
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }
}

/// The JSON object a command reads: the moment's fields, then the keys every
/// hook is told, which therefore win.
fn input_of(call: &HookCall) -> Value {
    let mut input = call.fields.clone();
    let mut set = |key: &str, value: Value| input.insert(key.to_string(), value);
    set("session_id", json!(call.session_id.as_str()));
    set("cwd", json!(call.cwd.to_string_lossy()));
    set("permission_mode", json!(call.mode));
    set("hook_event_name", json!(call.event.as_str()));
    if let Some(path) = &call.transcript_path {
        set("transcript_path", json!(path.to_string_lossy()));
    }
    if let Some(agent) = &call.agent {
        set("agent_id", json!(agent.id));
        set("agent_type", json!(agent.kind));
    }
    Value::Object(input)
}

#[async_trait]
impl HookRunner for CommandHooks {
    fn wants(&self, event: HookEvent) -> bool {
        self.table.contains_key(&event)
    }

    async fn run(&self, call: HookCall, cancel: &CancellationToken) -> HookOutcome {
        let hooks = pick::pick(&self.table, &self.env, &call);
        if hooks.is_empty() {
            return HookOutcome::default();
        }
        let input: Arc<[u8]> = input_of(&call).to_string().into_bytes().into();
        let mcp = call
            .fields
            .get("tool_name")
            .and_then(Value::as_str)
            .is_some_and(|name| name.starts_with("mcp__"));

        let mut running = JoinSet::new();
        let mut answers: Vec<HookOutcome> = vec![HookOutcome::default(); hooks.len()];
        for (index, hook) in hooks.into_iter().enumerate() {
            let (env, input, cancel) = (self.env.clone(), input.clone(), cancel.clone());
            let (event, cwd) = (call.event, call.cwd.clone());
            running.spawn(async move {
                let limit = hook.limit(event);
                let ran = run::execute(&hook, &env, &cwd, input, limit, &cancel).await;
                (index, answer::read(event, mcp, &hook, ran))
            });
        }
        while let Some(done) = running.join_next().await {
            match done {
                Ok((index, answer)) => answers[index] = answer,
                Err(e) => answers.push(HookOutcome {
                    messages: vec![format!("hook failed inside keel: {e}")],
                    ..HookOutcome::default()
                }),
            }
        }
        merge::merge(call.event, answers)
    }
}
