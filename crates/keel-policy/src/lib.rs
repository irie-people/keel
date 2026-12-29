//! keel-policy: which tool calls run, which ask and which are refused.
//!
//! The rules use Claude Code's syntax and come from keel's config and from
//! Claude Code's own settings files. [`RulePolicy`] weighs a call in this
//! order: a deny rule refuses, whatever the mode; an ask rule asks; an allow
//! rule allows, when it covers every command of a line; then the permission
//! mode decides, with commands that only read counted as reads and commands
//! held by the sandbox counted as safe to run in `acceptEdits` and `auto`.
#![forbid(unsafe_code)]

mod hooks;
mod paths;
mod rules;
mod settings;
pub mod shell;

pub use hooks::load_hooks;
pub use paths::{Bases, PathPattern, real_path};
pub use rules::{Rule, RuleError};
pub use settings::{RuleList, Rules, SettingsError, Sources, load};

use keel_core::permission::{Decision, PermissionMode, PermissionPolicy, PolicyCall, decide_call};
use keel_core::tool::{AccessKind, PathGuard};
use std::path::{Path, PathBuf};

/// The rules and the mode, as one policy.
pub struct RulePolicy {
    rules: Rules,
    home: PathBuf,
}

impl RulePolicy {
    pub fn new(rules: Rules, home: PathBuf) -> Self {
        Self { rules, home }
    }

    /// The patterns no command may read, as regular expressions for a sandbox.
    pub fn unreadable(&self) -> Vec<String> {
        let patterns = self.rules.deny.iter().filter_map(Rule::read_pattern);
        patterns.flat_map(|p| p.sources().iter().cloned()).collect()
    }

    /// The patterns no command may change.
    pub fn unwritable(&self) -> Vec<String> {
        let patterns = self.rules.deny.iter().filter_map(Rule::edit_pattern);
        patterns.flat_map(|p| p.sources().iter().cloned()).collect()
    }

    /// Whether an edit of `path` runs unasked: it lies in the working
    /// directory once links are followed (a command may have made one that
    /// leads out), or in a temp folder in `auto`, and it is no file that runs
    /// or grants something later.
    fn may_edit(&self, path: &Path, call: &PolicyCall<'_>) -> bool {
        let path = real_path(path);
        let cwd = real_path(call.cwd);
        // Working in the home folder, or above it, opens none of it.
        let in_project = path.starts_with(&cwd) && !real_path(&self.home).starts_with(&cwd);
        let in_temp = call.mode == PermissionMode::Auto
            && [std::env::temp_dir(), PathBuf::from("/tmp")]
                .iter()
                .any(|t| path.starts_with(real_path(t)));
        (in_project || in_temp) && !grants(&path)
    }

    fn closed(&self, path: &Path) -> Option<&Rule> {
        self.rules
            .deny
            .iter()
            .find(|r| r.read_pattern().is_some_and(|p| p.matches(path)))
    }
}

/// Files that run by themselves later or decide what may: git's hooks and
/// config, and the settings of keel and Claude Code. The sandbox keeps
/// commands from them; an edit asks.
fn grants(path: &Path) -> bool {
    let names: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    names.iter().any(|n| n == ".claude" || n == ".keel")
        || names
            .windows(2)
            .any(|w| w[0] == ".git" && (w[1] == "hooks" || w[1] == "config"))
}

fn refused(rule: &Rule) -> Decision {
    Decision::Deny {
        reason: format!(
            "the user's rule {} forbids this. Do not reach it another way; \
             go on without it, or say what you needed",
            rule.text
        ),
    }
}

impl PermissionPolicy for RulePolicy {
    fn evaluate(&self, call: &PolicyCall<'_>) -> Decision {
        let command = call.input.get("command").and_then(|c| c.as_str());
        let line = (call.tool == "Bash").then(|| shell::analyse(command.unwrap_or("")));
        let line = line.as_ref();

        if let Some(rule) = self.rules.deny.iter().find(|r| r.touches(call, line)) {
            return refused(rule);
        }
        if let Some(line) = line {
            // A closed folder is closed to `cat` as it is to Read. The sandbox
            // holds this for certain; the words of the line give the reason.
            let named = rules::named_paths(line, call.cwd, &self.home);
            if let Some(rule) = named.iter().find_map(|p| self.closed(p)) {
                return refused(rule);
            }
        }
        if self.rules.ask.iter().any(|r| r.touches(call, line)) {
            return Decision::Ask;
        }

        // Outside the sandbox nothing holds a command that only looked like a
        // read, so there it takes the user's word: a rule or a yes.
        let held = !call
            .input
            .get("unsandboxed")
            .is_some_and(|v| v != &serde_json::Value::Bool(false));
        let access = match line {
            Some(line) if held && shell::only_reads(line) => AccessKind::Read,
            _ => call.access,
        };
        if call.mode == PermissionMode::Plan && access != AccessKind::Read {
            return decide_call(call.mode, access, call.paths, call.cwd);
        }
        let allow = &self.rules.allow;
        let allowed = match line {
            // Each command needs a rule that allows it, or to be one that only reads.
            Some(line) => {
                !line.opaque
                    && !line.parts.is_empty()
                    && line.parts.iter().all(|part| {
                        (held && shell::part_reads(part))
                            || allow.iter().any(|r| r.allows_part(part))
                    })
            }
            None => allow.iter().any(|r| r.covers(call)),
        };
        if allowed {
            return Decision::Allow;
        }
        if matches!(
            call.mode,
            PermissionMode::AcceptEdits | PermissionMode::Auto
        ) {
            if call.contained {
                return Decision::Allow;
            }
            if access == AccessKind::Write {
                let runs = call.paths.iter().all(|p| self.may_edit(p, call));
                return if runs { Decision::Allow } else { Decision::Ask };
            }
        }
        decide_call(call.mode, access, call.paths, call.cwd)
    }
}

impl PathGuard for RulePolicy {
    fn readable(&self, path: &Path) -> bool {
        self.closed(path).is_none()
    }
}

#[cfg(test)]
mod tests;
