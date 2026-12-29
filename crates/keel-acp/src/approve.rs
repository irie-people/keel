//! A permission question, put to the client.

use crate::calls;
use crate::link::Link;
use crate::updates::unique;
use keel_core::async_trait;
use keel_core::permission::{Approval, Approver, PermissionRequest};
use serde_json::{Value, json};
use std::sync::Arc;

const ALLOW_ONCE: &str = "allow_once";
const ALLOW_ALWAYS: &str = "allow_always";
const REJECT_ONCE: &str = "reject_once";

/// The longest rule offered as "always", in characters.
const RULE_MAX: usize = 120;
const CLOSED: &str = "the session is closed";

pub struct ClientApprover {
    link: Arc<Link>,
}

impl ClientApprover {
    pub fn new(link: Arc<Link>) -> Self {
        Self { link }
    }
}

fn deny(feedback: &str) -> Approval {
    Approval::Deny {
        feedback: feedback.to_string(),
    }
}

/// The answers on offer. "Always" only with a rule, and its name says which:
/// the user must see what they would allow.
fn options(always: Option<&str>) -> Value {
    let mut out = vec![json!({"optionId": ALLOW_ONCE, "name": "Allow once", "kind": ALLOW_ONCE})];
    if let Some(rule) = always {
        out.push(json!({
            "optionId": ALLOW_ALWAYS,
            "name": format!("Allow {rule} for this session"),
            "kind": ALLOW_ALWAYS,
        }));
    }
    out.push(json!({"optionId": REJECT_ONCE, "name": "Reject", "kind": REJECT_ONCE}));
    Value::Array(out)
}

/// The rule as an option can show it. The user must see all of what they
/// would allow, so one too long for a button, or that would break its line,
/// is not offered at all.
fn showable(rule: &str) -> bool {
    !rule.trim().is_empty()
        && rule.chars().count() <= RULE_MAX
        && !rule.chars().any(char::is_control)
}

#[async_trait]
impl Approver for ClientApprover {
    async fn ask(&self, request: &PermissionRequest) -> Approval {
        let Some(session) = self.link.id() else {
            return deny("the session is still opening, so nobody can be asked");
        };
        // The client must know the session before it is asked about it.
        if !self.link.live().await {
            return deny(CLOSED);
        }
        let call_id = match &request.call_id {
            Some(id) => self.link.call_id(id),
            None => format!("question-{}", unique()),
        };
        let always = request.always.as_deref().filter(|rule| showable(rule));
        let params = json!({
            "sessionId": session,
            "toolCall": calls::asked(&call_id, request, self.link.cwd()),
            "options": options(always),
        });
        let Some(question) = self.link.question(params) else {
            return deny(CLOSED);
        };
        // A background subagent asks with no turn under way.
        let turn = question.turn.clone();
        let cancelled = async {
            match &turn {
                Some(turn) => turn.cancel.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let answer = tokio::select! {
            biased;
            () = self.link.closing() => return deny(CLOSED),
            () = cancelled => return deny(""),
            answer = question.answer() => answer,
        };
        let outcome = match answer {
            Ok(answer) => answer["outcome"].clone(),
            Err(error) => {
                tracing::warn!(%error, "acp: the client could not ask the user");
                return deny("the client could not ask the user");
            }
        };
        match (outcome["outcome"].as_str(), outcome["optionId"].as_str()) {
            (Some("selected"), Some(ALLOW_ONCE)) => Approval::AllowOnce,
            (Some("selected"), Some(ALLOW_ALWAYS)) if always.is_some() => Approval::AllowAlways {
                rule: always.map(str::to_string),
            },
            (Some("cancelled"), _) => {
                // The protocol gives this answer one meaning: the turn was
                // cancelled. It may overtake the `session/cancel` before it.
                if let Some(turn) = turn {
                    turn.cancel.cancel();
                }
                deny("")
            }
            // A no, and whatever is not a yes keel knows.
            _ => deny(""),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_is_offered_whole_or_not_at_all() {
        assert!(showable("Bash(cargo test:*)"));
        assert!(!showable(""));
        assert!(!showable("Bash(ls\nrm -rf /)"));
        assert!(!showable(&"x".repeat(RULE_MAX + 1)));
    }
}
