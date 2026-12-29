#![forbid(unsafe_code)]
//! keel-exec: process tools for keel. Today that is the `Bash` tool; the
//! background-shell tools and `WebFetch` are not written yet
//! (docs/HANDOFF.md §4, row 4).

mod bash;
mod output;
mod sandbox;

use std::path::PathBuf;
use std::sync::Arc;

pub use bash::BashTool;
pub use sandbox::{Sandbox, available as sandbox_available};

/// How the shell tools run commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecOptions {
    /// The shell that runs `-c <command>`. `None` picks `/bin/bash` when it
    /// exists, else `/bin/sh`.
    pub shell: Option<PathBuf>,
    /// Environment variables whose names start with one of these are removed
    /// from what a command sees, so a stray `env` or `printenv` cannot leak a
    /// credential into the transcript.
    pub scrub_env_prefixes: Vec<String>,
    /// Where an output too long for the model is written whole, as
    /// `<call id>.txt`. `None` keeps no copy.
    pub spill_dir: Option<PathBuf>,
    /// The sandbox commands run in. `None` runs them with all the user's
    /// powers, so a policy asks before each.
    pub sandbox: Option<Sandbox>,
}

impl Default for ExecOptions {
    fn default() -> Self {
        Self {
            shell: None,
            scrub_env_prefixes: [
                "ANTHROPIC_",
                "OPENAI_",
                "AWS_SECRET",
                "AWS_SESSION",
                "GITHUB_TOKEN",
                "GH_TOKEN",
                "NPM_TOKEN",
                "KEEL_",
            ]
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
            spill_dir: None,
            sandbox: None,
        }
    }
}

/// The background commands of one session. A clone is the same set.
#[derive(Clone, Debug, Default)]
pub struct Shells {
    _private: (),
}

impl Shells {
    /// How many background commands are still running.
    pub fn running(&self) -> usize {
        0
    }

    /// Stop every background command still running, each with its whole
    /// process group. A session calls this when it closes.
    pub async fn kill_all(&self) {}
}

/// What the caller keeps of the tools this crate registered.
#[derive(Clone, Debug, Default)]
pub struct ExecHandle {
    /// The session's background commands.
    pub shells: Shells,
}

/// Add every tool of this crate to `registry`.
pub fn register_all(registry: &mut keel_core::ToolRegistry, options: ExecOptions) -> ExecHandle {
    registry.register(Arc::new(BashTool::new(options)));
    ExecHandle::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_scrubs_credential_prefixes() {
        let o = ExecOptions::default();
        assert!(o.scrub_env_prefixes.iter().any(|p| p == "ANTHROPIC_"));
        assert!(o.scrub_env_prefixes.iter().any(|p| p == "KEEL_"));
        assert!(o.shell.is_none() && o.spill_dir.is_none());
    }

    #[test]
    fn register_all_adds_bash() {
        let mut r = keel_core::ToolRegistry::new();
        register_all(&mut r, ExecOptions::default());
        assert_eq!(r.names(), vec!["Bash"]);
    }
}
