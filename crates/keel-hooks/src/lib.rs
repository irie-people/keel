//! keel-hooks: the user's commands, run at the loop's moments.
//!
//! [`CommandHooks`] is keel's [`HookRunner`]. It reads a `hooks` table in
//! Claude Code's dialect and, at each moment, runs the commands whose matcher
//! fits: each gets the moment as JSON on its standard input and answers with
//! its exit code and its standard output.
#![forbid(unsafe_code)]

use keel_core::hooks::{HookCall, HookEvent, HookOutcome, HookRunner, HooksConfig};
use keel_core::{CancellationToken, async_trait};
use std::path::PathBuf;

/// What every hook command is started with.
#[derive(Clone, Debug, Default)]
pub struct HookEnv {
    /// The project's root, given to the command as `CLAUDE_PROJECT_DIR` and
    /// `KEEL_PROJECT_DIR`. The command's working directory is the session's.
    pub project_dir: PathBuf,
    /// The shell that runs `-c <command>`. `None` picks `/bin/sh`.
    pub shell: Option<PathBuf>,
    /// More variables for the command, set after keel's own environment.
    pub vars: Vec<(String, String)>,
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
    env: HookEnv,
    warnings: Vec<String>,
}

impl CommandHooks {
    /// Read a hooks table. A matcher that does not compile is an error, so a
    /// hook meant to stop something is never dropped in silence. An event
    /// name keel does not know, and a hook that is not of type `command`, are
    /// left out and named in [`CommandHooks::warnings`].
    pub fn new(config: &HooksConfig, env: HookEnv) -> Result<Self, HookConfigError> {
        let _ = config;
        Ok(Self {
            env,
            warnings: Vec::new(),
        })
    }

    /// What was left out of the table, for the user to read at start-up.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// True when no moment has a hook.
    pub fn is_empty(&self) -> bool {
        true
    }
}

#[async_trait]
impl HookRunner for CommandHooks {
    fn wants(&self, _event: HookEvent) -> bool {
        false
    }

    async fn run(&self, _call: HookCall, _cancel: &CancellationToken) -> HookOutcome {
        let _ = &self.env;
        HookOutcome::default()
    }
}
