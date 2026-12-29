#![forbid(unsafe_code)]
//! keel-exec: the tools that reach outside keel. `Bash` runs a command, now or
//! in the background; `BashOutput` reads a background one; `WebFetch` reads a
//! web page.

mod bash;
mod bash_output;
mod output;
mod sandbox;
mod shells;
mod text;
mod web;

use std::path::PathBuf;
use std::sync::Arc;

pub use bash::BashTool;
pub use bash_output::BashOutputTool;
pub use sandbox::{ProjectCopy, Sandbox, available as sandbox_available};
pub use shells::{ShellInfo, Shells};
pub use web::WebFetchTool;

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
    /// Let `WebFetch` reach servers on this machine (loopback only).
    pub web_allow_local: bool,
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
            web_allow_local: false,
        }
    }
}

/// What the caller keeps of the tools this crate registered.
#[derive(Clone, Debug, Default)]
pub struct ExecHandle {
    /// The session's background commands.
    pub shells: Shells,
}

/// Add every tool of this crate to `registry`.
pub fn register_all(registry: &mut keel_core::ToolRegistry, options: ExecOptions) -> ExecHandle {
    let handle = ExecHandle::default();
    let shells = handle.shells.clone();
    registry.register(Arc::new(BashOutputTool::new(
        shells.clone(),
        options.spill_dir.clone(),
    )));
    registry.register(Arc::new(WebFetchTool::new(options.web_allow_local)));
    registry.register(Arc::new(BashTool::new(options).with_shells(shells)));
    handle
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
    fn register_all_adds_the_three_tools() {
        let mut r = keel_core::ToolRegistry::new();
        register_all(&mut r, ExecOptions::default());
        assert_eq!(r.names(), vec!["Bash", "BashOutput", "WebFetch"]);
    }

    #[test]
    fn the_tool_specs_stay_within_their_token_caps() {
        let mut r = keel_core::ToolRegistry::new();
        register_all(&mut r, ExecOptions::default());
        let tokens = |v: &serde_json::Value| keel_core::util::estimate_tokens(&v.to_string());
        let spec = |name: &str| {
            let spec = r.get(name).expect("registered").spec();
            serde_json::to_value(spec).expect("json")
        };
        let bash = spec("Bash");
        let mut without = bash.clone();
        let properties = without["input_schema"]["properties"]
            .as_object_mut()
            .expect("properties");
        assert!(properties.remove("run_in_background").is_some());
        let added = tokens(&bash) - tokens(&without);
        assert!(added <= 40, "run_in_background adds {added}");
        let plain = tokens(&bash);
        let mut boxed = keel_core::ToolRegistry::new();
        let options = ExecOptions {
            sandbox: Some(Sandbox::default()),
            ..ExecOptions::default()
        };
        register_all(&mut boxed, options);
        let boxed = boxed.get("Bash").expect("registered").spec();
        let boxed = tokens(&serde_json::to_value(boxed).expect("json"));
        assert!(
            plain <= 310 && boxed <= 450,
            "Bash is {plain}, and {boxed} in a sandbox"
        );
        let output = tokens(&spec("BashOutput"));
        assert!(output <= 80, "BashOutput is {output}");
        let fetch = tokens(&spec("WebFetch"));
        assert!(fetch <= 90, "WebFetch is {fetch}");
    }
}
