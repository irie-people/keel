//! Reading the `hooks` table into what can run.

use crate::matcher::Matcher;
use crate::pick::about_a_tool;
use crate::{HookConfigError, HookEnv, IfFit};
use keel_core::hooks::{HookCall, HookEvent, HookSpec, HooksConfig};
use keel_core::{PermissionMode, SessionId};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

/// One command that can run.
#[derive(Clone, Debug)]
pub(crate) struct Hook {
    pub(crate) command: String,
    /// Given, the command is a program started with these and no shell.
    pub(crate) args: Option<Vec<String>>,
    pub(crate) timeout: Option<u64>,
    /// `onFailure: "block"`: a hook that breaks refuses.
    pub(crate) block_on_failure: bool,
    /// `async`: it may say things but never hold anything back.
    pub(crate) background: bool,
    /// The rule of its `if`; `Some(None)` when that is not text.
    pub(crate) condition: Option<Option<String>>,
    /// Set for one call: its `allow` and `updatedInput` do not count.
    pub(crate) narrow: bool,
}

impl Hook {
    pub(crate) fn same_command(&self, other: &Self) -> bool {
        self.command == other.command && self.args == other.args
    }

    /// Keep the stricter reading of two entries for one command.
    pub(crate) fn absorb(&mut self, other: &Self, event: HookEvent) {
        if other.limit(event) > self.limit(event) {
            self.timeout = other.timeout;
        }
        self.narrow &= other.narrow;
        self.block_on_failure |= other.block_on_failure;
        self.background &= other.background;
    }

    /// How long this hook may run at `event`.
    pub(crate) fn limit(&self, event: HookEvent) -> Duration {
        let given = self.timeout.filter(|&s| s > 0).map(Duration::from_secs);
        match event {
            // Leaving must stay quick.
            HookEvent::SessionEnd => given.map_or(Duration::from_millis(1500), |d| {
                d.min(Duration::from_secs(60))
            }),
            HookEvent::UserPromptSubmit | HookEvent::Interrupt => {
                given.unwrap_or(Duration::from_secs(30))
            }
            _ => given.unwrap_or(Duration::from_secs(600)),
        }
    }

    /// The name of this hook in lines the user or the model reads.
    pub(crate) fn label(&self) -> String {
        let line = self.command.lines().next().unwrap_or_default();
        format!("hook `{}`", keel_core::util::truncate_middle(line, 80))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Group {
    pub(crate) matcher: Matcher,
    pub(crate) hooks: Vec<Hook>,
}

type Table = BTreeMap<HookEvent, Vec<Group>>;

pub(crate) fn read(
    config: &HooksConfig,
    env: &HookEnv,
) -> Result<(Table, Vec<String>), HookConfigError> {
    let mut table = Table::new();
    let mut warnings = Vec::new();
    for (name, groups) in config {
        let Some(event) = HookEvent::parse(name) else {
            warnings.push(format!(
                "hooks: keel has no {name:?} event; its hooks do not run"
            ));
            continue;
        };
        for group in groups {
            // These moments have no subject to match, so a matcher says nothing.
            let text = match event {
                HookEvent::UserPromptSubmit | HookEvent::Stop => None,
                _ => group.matcher.as_deref(),
            };
            let matcher = Matcher::parse(text).map_err(|e| HookConfigError::BadMatcher {
                event: name.clone(),
                matcher: text.unwrap_or_default().to_string(),
                reason: e.to_string(),
            })?;
            let hooks: Vec<Hook> = group
                .hooks
                .iter()
                .filter_map(|spec| hook(event, spec, &mut warnings))
                .collect();
            for hook in &hooks {
                warnings.extend(unread_if(event, hook, env));
            }
            if !hooks.is_empty() {
                let group = Group { matcher, hooks };
                table.entry(event).or_default().push(group);
            }
        }
    }
    Ok((table, warnings))
}

/// A warning when a hook's `if` cannot be judged, so the user knows its yes
/// is not heard.
fn unread_if(event: HookEvent, hook: &Hook, env: &HookEnv) -> Option<String> {
    let rule = hook.condition.as_ref()?;
    let why = match (rule, &env.fits) {
        (_, None) => "keel was given no way to judge it",
        (None, _) => "it is not text",
        (Some(rule), Some(check)) => {
            // A rule that cannot be read is unreadable for any call.
            let probe = HookCall {
                event,
                session_id: SessionId::new(),
                cwd: env.project_dir.clone(),
                mode: PermissionMode::default(),
                transcript_path: None,
                agent: None,
                subject: None,
                fields: serde_json::Map::new(),
            };
            if check(rule, &probe) != IfFit::Unknown {
                return None;
            }
            "the rule cannot be read"
        }
    };
    Some(format!(
        "hooks: {} has an \"if\" and {why}; it runs for every call its matcher \
         fits, and its allow and updatedInput are ignored",
        hook.label()
    ))
}

/// One entry, or a warning saying why it is left out or only half honoured.
fn hook(event: HookEvent, spec: &HookSpec, warnings: &mut Vec<String>) -> Option<Hook> {
    let kind = &spec.kind;
    let mut skip = |why: &str| {
        warnings.push(format!("hooks: a {event} hook of type {kind:?} {why}"));
        None
    };
    if kind != "command" {
        return skip("is left out: only \"command\" hooks run");
    }
    if spec.command.trim().is_empty() {
        return skip("is left out: it has no command");
    }
    // With `args` there is no shell, so which one is named does not matter.
    if !spec.other.contains_key("args") && spec.other.get("shell").is_some_and(|s| s != "bash") {
        return skip("is left out: keel runs no other shell");
    }
    let args = match spec.other.get("args") {
        None => None,
        Some(value) => match serde_json::from_value(value.clone()) {
            Ok(args) => Some(args),
            Err(_) => return skip("is left out: \"args\" is not a list of strings"),
        },
    };
    if spec.other.contains_key("if") && !about_a_tool(event) {
        return skip("is left out: \"if\" only fits tool events");
    }

    let mut hook = Hook {
        command: spec.command.clone(),
        args,
        timeout: spec.timeout,
        block_on_failure: false,
        background: false,
        condition: spec.other.get("if").map(|v| v.as_str().map(String::from)),
        narrow: false,
    };
    for (key, value) in &spec.other {
        let note = match key.as_str() {
            "args" | "shell" | "statusMessage" | "once" | "if" => continue,
            "onFailure" if value == "continue" => continue,
            "onFailure" if value == "block" => {
                hook.block_on_failure = true;
                continue;
            }
            "async" | "asyncRewake" if *value == Value::Bool(false) => continue,
            "async" | "asyncRewake" => {
                hook.background = true;
                "keel waits for it and it cannot block"
            }
            _ => "keel does not know it",
        };
        warnings.push(format!("hooks: {} has {key:?}; {note}", hook.label()));
    }
    Some(hook)
}
