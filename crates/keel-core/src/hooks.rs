//! Hooks: programs the user names to run at fixed moments of a session.
//!
//! The moments, their names and what a hook is told follow Claude Code's
//! hooks, so one settings file serves both harnesses and a host that already
//! watches Claude Code through hooks can watch keel the same way. keel-core
//! holds the contract; keel-hooks runs the programs; the loop in keel-agent
//! decides when.

use crate::CancellationToken;
use crate::ids::SessionId;
use crate::permission::PermissionMode;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The moments a hook can run at. The names are Claude Code's, letter for
/// letter, and are what a settings file uses as keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum HookEvent {
    /// A session starts or is resumed.
    SessionStart,
    /// The user sent a prompt; nothing has gone to the model yet.
    UserPromptSubmit,
    /// A tool call is about to be judged.
    PreToolUse,
    /// The user is about to be asked about a tool call.
    PermissionRequest,
    /// A tool call ran.
    PostToolUse,
    /// A tool call failed.
    PostToolUseFailure,
    /// keel waits for the user (a permission question, an idle prompt).
    Notification,
    /// The conversation is about to be compacted.
    PreCompact,
    /// The model answered and the turn is about to end.
    Stop,
    /// The turn gave up: the model could not be reached, declined, or ran
    /// into one of keel's limits.
    StopFailure,
    /// The turn was cut short, by the user or by a hook.
    Interrupt,
    /// A subagent starts.
    SubagentStart,
    /// A subagent's turn is about to end.
    SubagentStop,
    /// The session ends.
    SessionEnd,
}

impl HookEvent {
    /// Every moment, in the order a session meets them.
    pub const ALL: [HookEvent; 14] = [
        HookEvent::SessionStart,
        HookEvent::UserPromptSubmit,
        HookEvent::PreToolUse,
        HookEvent::PermissionRequest,
        HookEvent::PostToolUse,
        HookEvent::PostToolUseFailure,
        HookEvent::Notification,
        HookEvent::PreCompact,
        HookEvent::Stop,
        HookEvent::StopFailure,
        HookEvent::Interrupt,
        HookEvent::SubagentStart,
        HookEvent::SubagentStop,
        HookEvent::SessionEnd,
    ];

    /// The name as a settings file writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            HookEvent::SessionStart => "SessionStart",
            HookEvent::UserPromptSubmit => "UserPromptSubmit",
            HookEvent::PreToolUse => "PreToolUse",
            HookEvent::PermissionRequest => "PermissionRequest",
            HookEvent::PostToolUse => "PostToolUse",
            HookEvent::PostToolUseFailure => "PostToolUseFailure",
            HookEvent::Notification => "Notification",
            HookEvent::PreCompact => "PreCompact",
            HookEvent::Stop => "Stop",
            HookEvent::StopFailure => "StopFailure",
            HookEvent::Interrupt => "Interrupt",
            HookEvent::SubagentStart => "SubagentStart",
            HookEvent::SubagentStop => "SubagentStop",
            HookEvent::SessionEnd => "SessionEnd",
        }
    }

    /// The moment a settings key names, if keel knows it.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.as_str() == name)
    }
}

/// Why a session ends, as its `SessionEnd` hooks are told.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EndReason {
    /// The user cleared the conversation.
    Clear,
    /// The user went on with another session.
    Resume,
    /// The user left at the prompt.
    PromptInputExit,
    /// Anything else.
    #[default]
    Other,
}

impl EndReason {
    /// Claude Code's name for it.
    pub fn as_str(self) -> &'static str {
        match self {
            EndReason::Clear => "clear",
            EndReason::Resume => "resume",
            EndReason::PromptInputExit => "prompt_input_exit",
            EndReason::Other => "other",
        }
    }
}

impl std::fmt::Display for HookEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The subagent a moment belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookAgent {
    /// The subagent's session id.
    pub id: String,
    /// The agent definition it runs as (`explore`).
    pub kind: String,
}

/// One moment, as the loop describes it. The runner adds the fields every
/// hook is told (`session_id`, `cwd`, `hook_event_name` and the like).
#[derive(Clone, Debug, PartialEq)]
pub struct HookCall {
    pub event: HookEvent,
    pub session_id: SessionId,
    pub cwd: PathBuf,
    pub mode: PermissionMode,
    /// The session's log, when it lives in a file.
    pub transcript_path: Option<PathBuf>,
    /// Set inside a subagent.
    pub agent: Option<HookAgent>,
    /// What a matcher is compared with: the tool's name for the tool moments,
    /// the source or trigger for the others. `None` runs every hook of the
    /// moment, matcher or not.
    pub subject: Option<String>,
    /// The moment's own fields, already under Claude Code's names
    /// (`tool_name`, `tool_input`, `tool_use_id`, `prompt`, ...).
    pub fields: Map<String, Value>,
}

/// A hook's word on a tool call, weakest first, so that `max` over several
/// hooks picks the strictest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookVerdict {
    Allow,
    Ask,
    Deny,
}

/// What every hook that matched a moment said, merged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HookOutcome {
    /// The strictest word on a tool call. A rule that denies still wins over
    /// an `Allow` here; an `Allow` answers a question the user would have got.
    pub verdict: Option<HookVerdict>,
    /// A hook refused: the prompt is not sent, the call does not run, or (at
    /// `Stop`) the turn goes on. `reason` says why.
    pub blocked: bool,
    /// Why, for the model.
    pub reason: String,
    /// Replaces the call's whole input. The gate validates and judges it again.
    pub updated_input: Option<Value>,
    /// Replaces what the model reads of a tool's result.
    pub updated_output: Option<String>,
    /// Text added for the model.
    pub context: Option<String>,
    /// Lines for the user only.
    pub messages: Vec<String>,
    /// A hook asked for the turn to end, with this reason.
    pub stop: Option<String>,
}

impl HookOutcome {
    /// Nothing ran, or nothing that ran had anything to say.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Runs the hooks configured for a moment. It never fails: a hook that breaks
/// becomes a line in `messages`, and the session goes on.
#[async_trait]
pub trait HookRunner: Send + Sync {
    /// Whether any hook is configured for `event`. Cheap, so the loop builds
    /// no [`HookCall`] for nothing.
    fn wants(&self, event: HookEvent) -> bool;

    /// Run every hook that matches `call` and merge what they say.
    async fn run(&self, call: HookCall, cancel: &CancellationToken) -> HookOutcome;
}

/// Runs nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoHooks;

#[async_trait]
impl HookRunner for NoHooks {
    fn wants(&self, _event: HookEvent) -> bool {
        false
    }

    async fn run(&self, _call: HookCall, _cancel: &CancellationToken) -> HookOutcome {
        HookOutcome::default()
    }
}

/// The `hooks` table of a settings or config file: a moment's name to its
/// groups. The key is a string, so a name this keel does not know is a
/// warning at start and not a file that fails to load.
pub type HooksConfig = BTreeMap<String, Vec<HookGroup>>;

/// Hooks that share a matcher.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HookGroup {
    /// Which subjects the group is for; absent, empty or `*` means all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    #[serde(default)]
    pub hooks: Vec<HookSpec>,
}

/// One hook.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HookSpec {
    /// Only `command` runs; a runner reports any other type at start.
    #[serde(rename = "type")]
    pub kind: String,
    /// The command line, run by the shell.
    #[serde(default)]
    pub command: String,
    /// Seconds before the hook is stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Every other field of the entry, kept so that a runner can honour the
    /// ones it knows and name the ones it does not.
    #[serde(flatten)]
    pub other: BTreeMap<String, Value>,
}

/// Add `more` after `into`, moment by moment: hooks from a later file run
/// beside the earlier file's, in file order.
pub fn merge_hooks(into: &mut HooksConfig, more: HooksConfig) {
    for (event, groups) in more {
        into.entry(event).or_default().extend(groups);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_names_are_claude_codes() {
        for event in HookEvent::ALL {
            let json = serde_json::to_string(&event).unwrap();
            assert_eq!(json, format!("\"{}\"", event.as_str()));
            assert_eq!(HookEvent::parse(event.as_str()), Some(event));
        }
        assert_eq!(HookEvent::parse("pretooluse"), None);
    }

    #[test]
    fn the_strictest_verdict_is_the_greatest() {
        let all = [HookVerdict::Allow, HookVerdict::Deny, HookVerdict::Ask];
        assert_eq!(all.into_iter().max(), Some(HookVerdict::Deny));
        assert!(HookVerdict::Ask > HookVerdict::Allow);
    }

    #[test]
    fn a_settings_file_parses_with_unknown_fields_kept() {
        let json = r#"{
            "PreToolUse": [
                {"matcher": "Bash", "hooks": [
                    {"type": "command", "command": "guard.sh", "timeout": 5, "async": true}
                ]}
            ],
            "SomeLaterMoment": [{"hooks": [{"type": "prompt"}]}]
        }"#;
        let config: HooksConfig = serde_json::from_str(json).unwrap();
        let spec = &config["PreToolUse"][0].hooks[0];
        assert_eq!(config["PreToolUse"][0].matcher.as_deref(), Some("Bash"));
        assert_eq!(spec.kind, "command");
        assert_eq!(spec.timeout, Some(5));
        assert_eq!(spec.other["async"], Value::Bool(true));
        assert_eq!(config["SomeLaterMoment"][0].hooks[0].command, "");
    }

    #[test]
    fn the_same_table_parses_from_toml() {
        let toml = r#"
            [[PreToolUse]]
            matcher = "Bash"
            hooks = [{ type = "command", command = "guard.sh" }]
        "#;
        let config: HooksConfig = toml::from_str(toml).unwrap();
        assert_eq!(config["PreToolUse"][0].hooks[0].command, "guard.sh");
    }

    #[test]
    fn merging_keeps_file_order() {
        let group = |command: &str| HookGroup {
            matcher: None,
            hooks: vec![HookSpec {
                kind: "command".into(),
                command: command.into(),
                timeout: None,
                other: BTreeMap::new(),
            }],
        };
        let mut first: HooksConfig = BTreeMap::from([("Stop".to_string(), vec![group("a")])]);
        let second: HooksConfig = BTreeMap::from([
            ("Stop".to_string(), vec![group("b")]),
            ("SessionEnd".to_string(), vec![group("c")]),
        ]);
        merge_hooks(&mut first, second);
        let commands: Vec<&str> = first["Stop"]
            .iter()
            .map(|g| g.hooks[0].command.as_str())
            .collect();
        assert_eq!(commands, ["a", "b"]);
        assert_eq!(first["SessionEnd"].len(), 1);
    }

    #[tokio::test]
    async fn no_hooks_wants_nothing() {
        let hooks = NoHooks;
        assert!(!hooks.wants(HookEvent::PreToolUse));
        let call = HookCall {
            event: HookEvent::Stop,
            session_id: SessionId::new(),
            cwd: "/home/alice/project".into(),
            mode: PermissionMode::Default,
            transcript_path: None,
            agent: None,
            subject: None,
            fields: Map::new(),
        };
        assert!(hooks.run(call, &CancellationToken::new()).await.is_empty());
    }
}
