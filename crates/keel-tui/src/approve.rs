//! Asking the person at the terminal whether a tool call may run.

use crate::console::{Answer, Console};
use keel_core::async_trait;
use keel_core::permission::{Approval, Approver, PermissionRequest};

/// Asks on the console: `y` or Enter allows once, `a` allows calls like this
/// one for the rest of the session (the question names the rule that would
/// be added, when there is one), `n` refuses, and any other text refuses with
/// that text as the reason the model reads.
pub struct TerminalApprover {
    console: Console,
}

impl TerminalApprover {
    pub fn new(console: Console) -> Self {
        Self { console }
    }
}

/// Turn an answer into an approval. `always` is the rule the request offers
/// for an "always" answer, if any.
pub fn parse_answer(answer: &str, always: Option<&str>) -> Approval {
    let a = answer.trim();
    match a.to_ascii_lowercase().as_str() {
        "" | "y" | "yes" => Approval::AllowOnce,
        "a" | "always" => Approval::AllowAlways {
            rule: always.map(str::to_string),
        },
        "n" | "no" => Approval::Deny {
            feedback: String::new(),
        },
        _ => Approval::Deny {
            feedback: a.to_string(),
        },
    }
}

/// The lines shown under the question: the whole command for `Bash`, the
/// file for the file tools, nothing for the rest (their description says it).
pub fn detail_lines(request: &PermissionRequest) -> Vec<String> {
    let mut out = Vec::new();
    if request.tool == "Bash"
        && let Some(cmd) = request.input.get("command").and_then(|v| v.as_str())
        && !request.description.ends_with(cmd)
    {
        out.extend(cmd.lines().map(|l| format!("    {l}")));
    }
    out
}

#[async_trait]
impl Approver for TerminalApprover {
    async fn ask(&self, request: &PermissionRequest) -> Approval {
        if !self.console.is_tty() {
            return Approval::Deny {
                feedback: "there is no terminal to ask; do what is allowed without asking"
                    .to_string(),
            };
        }
        self.console.ensure_line_start();
        self.console.writeln(&format!(
            "{} {}",
            self.console.yellow("?"),
            self.console.bold(&request.description)
        ));
        for line in detail_lines(request) {
            self.console.writeln(&self.console.dim(&line));
        }
        let choices = match &request.always {
            Some(rule) => format!("[y]es / [a]lways allow {rule} / [n]o, or say why not:"),
            None => "[y]es / [a]lways / [n]o, or say why not:".to_string(),
        };
        let prompt = format!("  allow? {} ", self.console.dim(&choices));
        match self.console.question(&prompt).await {
            Answer::Line(answer) => parse_answer(&answer, request.always.as_deref()),
            Answer::Interrupt | Answer::Eof => Approval::Deny {
                feedback: "the user interrupted".to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::tool::AccessKind;

    #[test]
    fn answers_map_to_approvals() {
        assert_eq!(parse_answer("", None), Approval::AllowOnce);
        assert_eq!(parse_answer("Y", None), Approval::AllowOnce);
        assert_eq!(
            parse_answer(" always ", None),
            Approval::AllowAlways { rule: None }
        );
        assert_eq!(
            parse_answer("a", Some("Bash(cargo test:*)")),
            Approval::AllowAlways {
                rule: Some("Bash(cargo test:*)".to_string())
            }
        );
        assert_eq!(
            parse_answer("n", Some("Bash(cargo test:*)")),
            Approval::Deny {
                feedback: String::new()
            }
        );
        assert_eq!(
            parse_answer("use the test runner instead", None),
            Approval::Deny {
                feedback: "use the test runner instead".to_string()
            }
        );
    }

    #[test]
    fn bash_shows_the_command_when_the_description_cut_it() {
        let long = "x".repeat(200);
        let req = PermissionRequest::new(
            "Bash",
            "Bash list files",
            AccessKind::Execute,
            serde_json::json!({"command": long}),
        );
        let lines = detail_lines(&req);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with(&"x".repeat(200)));
        let short = PermissionRequest::new(
            "Bash",
            "Bash ls",
            AccessKind::Execute,
            serde_json::json!({"command": "ls"}),
        );
        assert!(detail_lines(&short).is_empty());
    }
}
