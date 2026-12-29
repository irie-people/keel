//! keel-policy: which tool calls run, which ask and which are refused.
//!
//! The rules use Claude Code's syntax and come from keel's config and from
//! Claude Code's own settings files. [`RulePolicy`] weighs a call in this
//! order: a deny rule refuses, whatever the mode; an ask rule asks; an allow
//! rule allows, when it covers every command of a line; then the permission
//! mode decides, with commands that only read counted as reads and commands
//! held by the sandbox counted as safe to run in `acceptEdits` and `auto`.
//!
//! Two things sit beside that order. An allow rule the user added with
//! "always" lasts for the session and is narrower than one they wrote. And a
//! file tool that would change a file which grants power (settings, git's
//! hooks) asks, whatever allows it, unless the mode bypasses permissions.
#![forbid(unsafe_code)]

mod closed;
mod fit;
mod hooks;
mod paths;
mod prefixes;
mod rules;
mod session;
mod settings;
pub mod shell;
mod suggest;

pub use fit::{Fit, fit};
pub use hooks::{hooks_disabled, load_hooks};
pub use paths::{Bases, PathPattern, real_path};
pub use rules::{Rule, RuleError};
pub use settings::{RuleList, Rules, SettingsError, Sources, load, project_root};

use keel_core::permission::{Decision, PermissionMode, PermissionPolicy, PolicyCall, decide_call};
use keel_core::tool::{AccessKind, PathGuard};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use closed::grants;
use session::session_covers;

/// The rules and the mode, as one policy.
pub struct RulePolicy {
    rules: Rules,
    home: PathBuf,
    /// What a relative path in a session rule, or a closed file, starts from.
    cwd: PathBuf,
    /// The allow rules "always" added.
    session: Mutex<Vec<Rule>>,
    /// keel's own config folder.
    config_dir: PathBuf,
    /// Files the host named that no edit or command may change.
    closing: Vec<PathBuf>,
}

impl RulePolicy {
    pub fn new(rules: Rules, home: PathBuf) -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| home.clone());
        Self {
            rules,
            home,
            cwd,
            session: Mutex::new(Vec::new()),
            config_dir: keel_core::util::keel_config_dir(),
            closing: Vec::new(),
        }
    }

    /// The patterns no command may read, as regular expressions for a sandbox.
    pub fn unreadable(&self) -> Vec<String> {
        let patterns = self.rules.deny.iter().filter_map(Rule::read_pattern);
        patterns.flat_map(|p| p.sources().iter().cloned()).collect()
    }

    /// The patterns no command may change: what the deny rules name, and
    /// always the files that grant power.
    pub fn unwritable(&self) -> Vec<String> {
        let patterns = self.rules.deny.iter().filter_map(Rule::edit_pattern);
        let mut out: Vec<String> = patterns.flat_map(|p| p.sources().iter().cloned()).collect();
        out.extend(self.closed_sources());
        out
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

fn refused(rule: &Rule) -> Decision {
    Decision::Deny {
        reason: format!(
            "the user's rule {} forbids this. Do not reach it another way; \
             go on without it, or say what you needed",
            rule.text
        ),
    }
}

impl RulePolicy {
    /// What the rules say with `session` as the allow rules "always" added.
    fn judge(&self, call: &PolicyCall<'_>, session: &[Rule]) -> Decision {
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
        if call.access == AccessKind::Write
            && !matches!(
                call.mode,
                PermissionMode::BypassPermissions | PermissionMode::Plan
            )
            && call
                .paths
                .iter()
                .any(|p| self.closed_to_writes(p, call.cwd))
        {
            return Decision::Ask;
        }

        // Outside the sandbox nothing holds a command that only looked like a
        // read, so there it takes the user's word: a rule or a yes. An
        // "always" was answered for the sandbox, so it does not speak there.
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
            // Each command needs a rule that allows it, or, in the sandbox, to
            // be one that only reads.
            Some(line) => {
                let session = if held {
                    self.session_for(session, line, call.cwd)
                } else {
                    &[]
                };
                !line.opaque
                    && !line.parts.is_empty()
                    && line.parts.iter().all(|part| {
                        (held && shell::part_reads(part))
                            || allow.iter().any(|r| r.allows_part(part))
                            || session.iter().any(|r| session::allows(r, part))
                    })
            }
            None => allow.iter().any(|r| r.covers(call)) || session_covers(session, call),
        };
        if allowed {
            return Decision::Allow;
        }
        if matches!(
            call.mode,
            PermissionMode::AcceptEdits | PermissionMode::Auto
        ) {
            if held && call.contained {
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

impl PermissionPolicy for RulePolicy {
    fn evaluate(&self, call: &PolicyCall<'_>) -> Decision {
        self.judge(call, &self.session())
    }

    fn suggest(&self, call: &PolicyCall<'_>) -> Option<String> {
        self.suggestion(call)
    }

    fn allow_for_session(&self, rule: &str) -> Result<(), String> {
        self.add_for_session(rule)
    }

    /// Only a deny rule that names the tool and nothing more hides it.
    fn hides(&self, tool: &str) -> bool {
        self.rules.deny.iter().any(|r| r.whole_tool(tool))
    }
}

impl PathGuard for RulePolicy {
    fn readable(&self, path: &Path) -> bool {
        self.closed(path).is_none()
    }
}

#[cfg(test)]
mod tests;
