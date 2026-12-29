//! Permissions: which tool calls run unasked, which ask, which are refused.
//!
//! The permission mode alone is [`decide_call`]; a [`PermissionPolicy`] may
//! put rules in front of it (keel-policy does, in Claude Code's syntax).

use crate::tool::AccessKind;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// The permission modes, with Claude Code's names on the wire and the flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionMode {
    /// Reads run; writes and commands ask.
    #[default]
    Default,
    /// Reads and file edits run; commands ask.
    AcceptEdits,
    /// Work without stopping: what stays in the project and the sandbox runs,
    /// what would leave them asks. No model judges a call; where there is no
    /// sandbox, commands ask.
    Auto,
    /// Reads run; everything else is refused, for planning without acting.
    Plan,
    /// Everything runs.
    BypassPermissions,
}

impl PermissionMode {
    /// Accepts Claude Code's camelCase (`acceptEdits`) and the kebab and snake
    /// spellings (`accept-edits`, `accept_edits`), case-insensitively, plus
    /// `bypass` for `bypassPermissions`.
    pub fn parse(s: &str) -> Option<Self> {
        let key: String = s
            .chars()
            .filter(|c| *c != '-' && *c != '_')
            .flat_map(char::to_lowercase)
            .collect();
        match key.as_str() {
            "default" => Some(Self::Default),
            "acceptedits" => Some(Self::AcceptEdits),
            "auto" => Some(Self::Auto),
            "plan" => Some(Self::Plan),
            "bypasspermissions" | "bypass" => Some(Self::BypassPermissions),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Auto => "auto",
            Self::Plan => "plan",
            Self::BypassPermissions => "bypassPermissions",
        }
    }

    /// How much a mode lets run without asking, for comparing two modes:
    /// plan, default, acceptEdits, auto, bypassPermissions, from 0 to 4. A
    /// caller who may not loosen a session is held to its mode's rank.
    pub fn rank(self) -> u8 {
        match self {
            Self::Plan => 0,
            Self::Default => 1,
            Self::AcceptEdits => 2,
            Self::Auto => 3,
            Self::BypassPermissions => 4,
        }
    }
}

impl fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a string is not a permission mode.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown permission mode {0:?} (auto, default, acceptEdits, plan, bypassPermissions)")]
pub struct UnknownMode(pub String);

impl FromStr for PermissionMode {
    type Err = UnknownMode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| UnknownMode(s.to_string()))
    }
}

/// A call waiting for a yes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PermissionRequest {
    /// The tool's name.
    pub tool: String,
    /// The tool's one-line description of the call (`Bash cargo test`).
    pub description: String,
    pub access: AccessKind,
    /// The call's input, for a prompt that wants to show more.
    pub input: Value,
    /// The `tool_use` block's id, for a front end that already shows the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// The rule an "always" would add for the session (`Bash(cargo test:*)`),
    /// when the policy can name one, so the user sees what they would allow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always: Option<String>,
}

impl PermissionRequest {
    /// A request with no call id and no rule on offer.
    pub fn new(
        tool: impl Into<String>,
        description: impl Into<String>,
        access: AccessKind,
        input: Value,
    ) -> Self {
        Self {
            tool: tool.into(),
            description: description.into(),
            access,
            input,
            call_id: None,
            always: None,
        }
    }
}

/// What the policy says about a call before anyone is asked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Ask,
    Deny { reason: String },
}

/// What `mode` says about a call of kind `access`.
pub fn decide(mode: PermissionMode, access: AccessKind) -> Decision {
    match (mode, access) {
        (PermissionMode::BypassPermissions, _) => Decision::Allow,
        (_, AccessKind::Read) => Decision::Allow,
        (PermissionMode::Default, _) => Decision::Ask,
        (PermissionMode::AcceptEdits | PermissionMode::Auto, AccessKind::Write) => Decision::Allow,
        (PermissionMode::AcceptEdits | PermissionMode::Auto, AccessKind::Execute) => Decision::Ask,
        (PermissionMode::Plan, _) => Decision::Deny {
            reason: "plan mode: only reads run; describe the change instead".to_string(),
        },
    }
}

/// [`decide`] with the call's files in view: in `acceptEdits` and `auto` a write to a
/// file outside `cwd` asks, though writes inside run unasked. `paths` are
/// absolute and lexically clean (see [`crate::util::absolute`]), so `..`
/// cannot slip out.
pub fn decide_call(
    mode: PermissionMode,
    access: AccessKind,
    paths: &[PathBuf],
    cwd: &Path,
) -> Decision {
    let decision = decide(mode, access);
    if decision == Decision::Allow
        && matches!(mode, PermissionMode::AcceptEdits | PermissionMode::Auto)
        && access == AccessKind::Write
        && paths.iter().any(|p| !p.starts_with(cwd))
    {
        return Decision::Ask;
    }
    decision
}

/// A call as a policy sees it.
#[derive(Clone, Copy, Debug)]
pub struct PolicyCall<'a> {
    pub tool: &'a str,
    pub input: &'a Value,
    pub access: AccessKind,
    /// The files the call names, absolute and clean.
    pub paths: &'a [PathBuf],
    pub cwd: &'a Path,
    pub mode: PermissionMode,
    /// The call runs in a sandbox that holds its writes and its network.
    pub contained: bool,
}

/// Decides about a call before anyone is asked.
pub trait PermissionPolicy: Send + Sync {
    fn evaluate(&self, call: &PolicyCall<'_>) -> Decision;

    /// The narrowest rule that would allow this call and its like
    /// (`Bash(cargo test:*)`, `Edit(src/**)`), offered to the user as
    /// "always". `None` when the policy keeps no rules or has none to offer.
    fn suggest(&self, _call: &PolicyCall<'_>) -> Option<String> {
        None
    }

    /// Add an allow rule for the rest of this session; nothing is saved.
    /// Deny and ask rules still win over it. The error says why the rule
    /// could not be added, for the user.
    fn allow_for_session(&self, rule: &str) -> Result<(), String> {
        Err(format!(
            "this policy keeps no rules, so it cannot add {rule:?}"
        ))
    }

    /// Whether the rules refuse every call of `tool`, so that it is not
    /// offered to the model at all.
    fn hides(&self, _tool: &str) -> bool {
        false
    }
}

/// The permission mode and nothing else.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModePolicy;

impl PermissionPolicy for ModePolicy {
    fn evaluate(&self, call: &PolicyCall<'_>) -> Decision {
        decide_call(call.mode, call.access, call.paths, call.cwd)
    }
}

/// The user's answer to a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "approval", rename_all = "snake_case")]
pub enum Approval {
    AllowOnce,
    /// Allow this call, and for the rest of the session every call `rule`
    /// matches. With no rule (an answer in a log from before rules, a front
    /// end that was offered none) it allows this call only.
    AllowAlways {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<String>,
    },
    Deny {
        /// What the user said instead, passed to the model.
        #[serde(default)]
        feedback: String,
    },
}

impl Approval {
    pub fn allowed(&self) -> bool {
        matches!(self, Approval::AllowOnce | Approval::AllowAlways { .. })
    }
}

/// Asks the user. The terminal implements it with a prompt; tests answer at once.
#[async_trait]
pub trait Approver: Send + Sync {
    async fn ask(&self, request: &PermissionRequest) -> Approval;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_parse_in_every_spelling() {
        assert_eq!(
            PermissionMode::parse("acceptEdits"),
            Some(PermissionMode::AcceptEdits)
        );
        assert_eq!(
            PermissionMode::parse("accept-edits"),
            Some(PermissionMode::AcceptEdits)
        );
        assert_eq!(
            PermissionMode::parse("ACCEPT_EDITS"),
            Some(PermissionMode::AcceptEdits)
        );
        assert_eq!(
            PermissionMode::parse("bypass"),
            Some(PermissionMode::BypassPermissions)
        );
        assert_eq!("plan".parse(), Ok(PermissionMode::Plan));
        assert_eq!(PermissionMode::parse("Auto"), Some(PermissionMode::Auto));
        assert_eq!(PermissionMode::Auto.to_string(), "auto");
        assert!(PermissionMode::parse("yolo").is_none());
        assert_eq!(PermissionMode::AcceptEdits.to_string(), "acceptEdits");
        let json = serde_json::to_string(&PermissionMode::BypassPermissions).unwrap();
        assert_eq!(json, "\"bypassPermissions\"");
    }

    #[test]
    fn modes_decide_by_access() {
        use AccessKind::*;
        use PermissionMode::*;
        assert_eq!(decide(Default, Read), Decision::Allow);
        assert_eq!(decide(Default, Write), Decision::Ask);
        assert_eq!(decide(Default, Execute), Decision::Ask);
        assert_eq!(decide(AcceptEdits, Write), Decision::Allow);
        assert_eq!(decide(AcceptEdits, Execute), Decision::Ask);
        assert_eq!(decide(BypassPermissions, Execute), Decision::Allow);
        assert_eq!(decide(Plan, Read), Decision::Allow);
        assert!(matches!(decide(Plan, Write), Decision::Deny { .. }));
    }

    #[test]
    fn approvals_know_whether_they_allow() {
        assert!(Approval::AllowOnce.allowed());
        assert!(Approval::AllowAlways { rule: None }.allowed());
        assert!(
            !Approval::Deny {
                feedback: String::new()
            }
            .allowed()
        );
    }

    #[test]
    fn an_always_carries_its_rule_and_old_answers_still_parse() {
        let old: Approval = serde_json::from_str(r#"{"approval":"allow_always"}"#).unwrap();
        assert_eq!(old, Approval::AllowAlways { rule: None });
        assert_eq!(
            serde_json::to_string(&old).unwrap(),
            r#"{"approval":"allow_always"}"#
        );
        let ruled = Approval::AllowAlways {
            rule: Some("Bash(cargo test:*)".into()),
        };
        let json = serde_json::to_string(&ruled).unwrap();
        assert_eq!(serde_json::from_str::<Approval>(&json).unwrap(), ruled);
    }

    #[test]
    fn a_request_from_an_old_log_has_no_rule_on_offer() {
        let old = r#"{"tool":"Bash","description":"Bash ls","access":"execute","input":{"command":"ls"}}"#;
        let request: PermissionRequest = serde_json::from_str(old).unwrap();
        assert_eq!(
            request,
            PermissionRequest::new(
                "Bash",
                "Bash ls",
                AccessKind::Execute,
                serde_json::json!({"command": "ls"})
            )
        );
        assert_eq!(
            serde_json::to_string(&request)
                .unwrap()
                .matches("always")
                .count(),
            0
        );
    }

    #[test]
    fn the_mode_policy_keeps_no_rules() {
        let input = serde_json::json!({});
        let call = PolicyCall {
            tool: "Bash",
            input: &input,
            access: AccessKind::Execute,
            paths: &[],
            cwd: Path::new("/home/alice/project"),
            mode: PermissionMode::Default,
            contained: false,
        };
        assert_eq!(ModePolicy.suggest(&call), None);
        assert!(ModePolicy.allow_for_session("Bash(ls:*)").is_err());
        assert!(!ModePolicy.hides("Bash"));
    }

    #[test]
    fn accept_edits_asks_for_writes_outside_the_working_directory() {
        let cwd = Path::new("/home/alice/project");
        let inside = vec![PathBuf::from("/home/alice/project/src/main.rs")];
        let outside = vec![PathBuf::from("/home/alice/other/notes.md")];
        let escaped = vec![PathBuf::from("/home/alice/projectile/x")];
        assert_eq!(
            decide_call(PermissionMode::AcceptEdits, AccessKind::Write, &inside, cwd),
            Decision::Allow
        );
        assert_eq!(
            decide_call(
                PermissionMode::AcceptEdits,
                AccessKind::Write,
                &outside,
                cwd
            ),
            Decision::Ask
        );
        assert_eq!(
            decide_call(
                PermissionMode::AcceptEdits,
                AccessKind::Write,
                &escaped,
                cwd
            ),
            Decision::Ask
        );
        assert_eq!(
            decide_call(PermissionMode::AcceptEdits, AccessKind::Write, &[], cwd),
            Decision::Allow
        );
        assert_eq!(
            decide_call(
                PermissionMode::BypassPermissions,
                AccessKind::Write,
                &outside,
                cwd
            ),
            Decision::Allow
        );
        assert_eq!(
            decide_call(PermissionMode::AcceptEdits, AccessKind::Read, &outside, cwd),
            Decision::Allow
        );
    }
}
