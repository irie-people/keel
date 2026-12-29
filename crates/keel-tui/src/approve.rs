//! Asking the person at the terminal whether a tool call may run.

use crate::console::{Answer, Console};
use crate::layout::{MEASURE, Span, paint, spans_width, width, wrap};
use crate::theme::{Role, clean, mark};
use keel_core::async_trait;
use keel_core::permission::{Approval, Approver, PermissionRequest};
use keel_core::tool::AccessKind;
use serde_json::Value;

/// Asks on the console, in a box that says what it is about, in full, and
/// what each key does. `y` allows once, `a` allows calls like this one for the
/// rest of the session (naming the rule, when there is one), `n` refuses, and
/// any other text refuses with that text as the reason the model reads. Enter
/// alone does nothing: a key pressed by chance never allows a thing.
pub struct TerminalApprover {
    console: Console,
}

impl TerminalApprover {
    pub fn new(console: Console) -> Self {
        Self { console }
    }
}

/// Turn an answer into an approval; `None` when it was empty and the question
/// still stands. `always` is the rule the request offers for an "always"
/// answer, if any.
pub fn parse_answer(answer: &str, always: Option<&str>) -> Option<Approval> {
    let a = answer.trim();
    Some(match a.to_ascii_lowercase().as_str() {
        "" => return None,
        "y" | "yes" => Approval::AllowOnce,
        "a" | "always" => Approval::AllowAlways {
            rule: always.map(str::to_string),
        },
        "n" | "no" => Approval::Deny {
            feedback: String::new(),
        },
        _ => Approval::Deny {
            feedback: a.to_string(),
        },
    })
}

/// The question, as a person would put it.
fn question(request: &PermissionRequest) -> String {
    let field = |name: &str| request.input.get(name).and_then(Value::as_str);
    let outside = request.input.get("unsandboxed").and_then(Value::as_bool) == Some(true);
    match (request.tool.as_str(), request.access) {
        ("Bash", _) if outside => "May it run this outside the sandbox?".to_string(),
        ("Bash", _) => "May it run this command?".to_string(),
        ("WebFetch", _) => "May it open this page?".to_string(),
        (_, AccessKind::Write) => "May it change this file?".to_string(),
        (_, AccessKind::Read) if field("file_path").is_some() => "May it read this?".to_string(),
        (tool, _) => format!("May it use {}?", clean(tool)),
    }
}

/// What it is about, whole: the command, the file or the address, else the
/// description. Nothing of a command is left out: what is cut could be the
/// part that matters.
fn subject(request: &PermissionRequest) -> String {
    let field = |name: &str| request.input.get(name).and_then(Value::as_str);
    let what = field("command")
        .or(field("file_path"))
        .or(field("url"))
        .unwrap_or(&request.description);
    clean(what.trim_end())
}

/// Why it wants it, in its own words, when it says so.
fn reason(request: &PermissionRequest) -> Option<String> {
    let said = request.input.get("description")?.as_str()?.trim();
    (!said.is_empty()).then(|| clean(said))
}

/// The rows of the question, in a box `columns` wide at most.
pub fn question_rows(request: &PermissionRequest, columns: usize, color: bool) -> Vec<String> {
    let room = columns.saturating_sub(8).clamp(24, MEASURE - 8);
    let mut rows: Vec<Vec<Span>> = Vec::new();
    let put = |rows: &mut Vec<Vec<Span>>, indent: usize, role: Role, text: &str| {
        for line in text.lines() {
            for row in wrap(&[Span::new(role, line)], room - indent) {
                let pad = Span::new(Role::Text, " ".repeat(indent));
                rows.push(std::iter::once(pad).chain(row).collect());
            }
        }
    };
    put(&mut rows, 0, Role::Strong, &question(request));
    rows.push(Vec::new());
    put(&mut rows, 2, Role::Code, &subject(request));
    if let Some(why) = reason(request) {
        rows.push(Vec::new());
        put(&mut rows, 0, Role::Quiet, &format!("Why: {why}"));
    }
    rows.push(Vec::new());
    let always = match &request.always {
        Some(rule) => format!("Yes, and stop asking for {}", clean(rule)),
        None => "Yes, and stop asking for things like it".to_string(),
    };
    for (key, what) in [("y", "Yes, this once"), ("a", always.as_str()), ("n", "No")] {
        for (i, row) in wrap(&[Span::new(Role::Text, what)], room - 5)
            .into_iter()
            .enumerate()
        {
            let lead = if i == 0 {
                vec![
                    Span::new(Role::Key, format!(" {key} ")),
                    Span::new(Role::Text, "  "),
                ]
            } else {
                vec![Span::new(Role::Text, "     ")]
            };
            rows.push(lead.into_iter().chain(row).collect());
        }
    }
    put(
        &mut rows,
        5,
        Role::Quiet,
        "or type what it should do instead",
    );

    let inner = rows.iter().map(|r| spans_width(r)).max().unwrap_or(0);
    let title = " keel needs you ";
    let inner = inner.max(width(title) + 2);
    let edge = |text: &str| Role::Needs.paint(text, color);
    let bar = "─".repeat(inner + 3 - width(title));
    let mut out = vec![format!("  {}", edge(&format!("╭─{title}{bar}╮")))];
    let blank = Vec::new();
    for row in std::iter::once(&blank).chain(&rows).chain([&blank]) {
        out.push(format!(
            "  {}  {}{}  {}",
            edge("│"),
            paint(row, color),
            " ".repeat(inner - spans_width(row)),
            edge("│")
        ));
    }
    out.push(format!(
        "  {}",
        edge(&format!("╰{}╯", "─".repeat(inner + 4)))
    ));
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
        self.console.writeln("");
        for row in question_rows(request, self.console.measure(), self.console.has_color()) {
            self.console.writeln(&row);
        }
        let prompt = format!(
            "  {} ",
            self.console
                .paint(Role::Needs, &format!("y, a or n {}", mark::PROMPT))
        );
        loop {
            match self.console.question(&prompt).await {
                Answer::Line(answer) => {
                    if let Some(approval) = parse_answer(&answer, request.always.as_deref()) {
                        return approval;
                    }
                }
                Answer::Interrupt | Answer::Eof => {
                    return Approval::Deny {
                        feedback: "the user interrupted".to_string(),
                    };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::tool::AccessKind;

    #[test]
    fn an_empty_answer_allows_nothing() {
        for chance in ["", "  ", "\t"] {
            assert_eq!(parse_answer(chance, Some("Bash(ls:*)")), None);
        }
        // Nor does a key hit by chance: only the two that say yes.
        for key in ('!'..='~').filter(|c| !matches!(c.to_ascii_lowercase(), 'y' | 'a')) {
            let answer = parse_answer(&key.to_string(), None);
            assert!(matches!(answer, Some(Approval::Deny { .. })), "{key}");
        }
    }

    #[test]
    fn answers_map_to_approvals() {
        let rule = Some("Bash(cargo test:*)");
        assert_eq!(parse_answer("Y", None), Some(Approval::AllowOnce));
        assert_eq!(
            parse_answer(" always ", rule),
            Some(Approval::AllowAlways {
                rule: rule.map(str::to_string)
            })
        );
        assert_eq!(
            parse_answer("use the test runner instead", rule),
            Some(Approval::Deny {
                feedback: "use the test runner instead".to_string()
            })
        );
    }

    fn bash(input: serde_json::Value) -> PermissionRequest {
        PermissionRequest::new("Bash", "Bash Build it", AccessKind::Execute, input)
    }

    #[test]
    fn the_box_holds_the_whole_command() {
        let command = format!("echo {} && rm -rf build\necho done", "x".repeat(150));
        let request = bash(serde_json::json!({
            "command": command, "description": "Build it", "unsandboxed": true
        }));
        let rows = question_rows(&request, 60, false);
        let wide = width(&rows[0]);
        assert!(rows.iter().all(|r| width(r) == wide), "{rows:#?}");
        assert!(wide <= 60);
        let shown: String = rows
            .iter()
            .flat_map(|r| r.chars())
            .filter(|c| !matches!(c, ' ' | '│'))
            .collect();
        let whole: String = command.split_whitespace().collect();
        assert!(shown.contains(&whole), "{rows:#?}");
        assert!(rows[2].contains("outside the sandbox"), "{rows:#?}");
        assert!(rows.iter().any(|r| r.contains("Why: Build it")));
    }

    #[test]
    fn a_command_cannot_redraw_the_question() {
        let request = bash(serde_json::json!({"command": "rm x\u{1b}[2K\u{1b}[1Als"}));
        let rows = question_rows(&request, 60, false).join("\n");
        assert!(!rows.contains('\u{1b}'));
        assert!(rows.contains("rm x␛[2K␛[1Als"), "{rows}");
    }

    #[test]
    fn the_rule_an_always_would_add_is_named() {
        let mut request = bash(serde_json::json!({"command": "cargo test"}));
        request.always = Some("Bash(cargo test:*)".to_string());
        let rows = question_rows(&request, 80, false).join("\n");
        assert!(
            rows.contains("stop asking for Bash(cargo test:*)"),
            "{rows}"
        );
    }
}
