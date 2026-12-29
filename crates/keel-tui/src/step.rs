//! What a tool call is called, in words for a person: `Changed main.rs`, not
//! `Edit /home/alice/app/src/main.rs`.

use crate::layout::{Span, cut};
use crate::theme::{Role, clean, mark};
use keel_core::util::truncate_middle;
use serde_json::Value;
use similar::{ChangeTag, TextDiff};
use std::path::Path;

/// The most lines of a change shown under it.
const CHANGE_LINES: usize = 8;
/// The most columns of what a step is about.
const ABOUT: usize = 72;

/// One tool call, as it is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// It read a file or listed a folder: one of many, told together.
    Look(String),
    /// It searched, told together with the looks.
    Search(String),
    /// It changed a file; the lines that differ.
    Change {
        said: String,
        lines: Vec<(ChangeTag, String)>,
    },
    /// It wrote its plan down: each step and how it stands.
    Plan(Vec<(PlanMark, String)>),
    /// Anything else, in its own words.
    Do(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanMark {
    Done,
    Now,
    Later,
}

impl Step {
    pub fn new(tool: &str, input: &Value, description: &str) -> Self {
        let field = |name: &str| input.get(name).and_then(Value::as_str);
        let file = || short_path(field("file_path").unwrap_or("a file"));
        match tool {
            "Read" => Step::Look(file()),
            "LS" => Step::Look(short_path(field("path").unwrap_or("the folder"))),
            "Grep" | "Glob" => Step::Search(line(field("pattern").unwrap_or("?"))),
            "Edit" => Step::Change {
                said: format!("Changed {}", file()),
                lines: changes(
                    field("old_string").unwrap_or_default(),
                    field("new_string").unwrap_or_default(),
                ),
            },
            "Write" => {
                let n = field("content").unwrap_or_default().lines().count();
                let lines = if n == 1 { "line" } else { "lines" };
                Step::Do(format!("Wrote {}, {n} {lines}", file()))
            }
            "MultiEdit" => Step::Do(format!("Changed {} in several places", file())),
            "ApplyPatch" => Step::Do(line(&description.replacen("ApplyPatch", "Changed", 1))),
            "TodoWrite" => plan(input).map_or_else(|| Step::Do(line(description)), Step::Plan),
            "WebFetch" => Step::Do(format!("Opened {}", line(field("url").unwrap_or("a page")))),
            "Recall" => Step::Do("Looked back at past sessions".to_string()),
            "Task" => Step::Do(format!(
                "Sent a helper: {}",
                line(field("prompt").unwrap_or("?"))
            )),
            // The agent says in a few words what its command is for.
            _ => {
                let own = description.strip_prefix(tool).unwrap_or(description).trim();
                Step::Do(line(if own.is_empty() { description } else { own }))
            }
        }
    }

    /// What is shown while it runs.
    pub fn now(&self) -> String {
        match self {
            Step::Look(what) => format!("Looking at {what}"),
            Step::Search(what) => format!("Searching for {what}"),
            Step::Change { said, .. } => said.replacen("Changed", "Changing", 1),
            Step::Plan(_) => "Planning".to_string(),
            Step::Do(what) => what.clone(),
        }
    }
}

/// One line of it, clean and not too long.
fn line(text: &str) -> String {
    let words = clean(text).split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_middle(&words, ABOUT)
}

/// A file by its name; its folders are a detail.
fn short_path(path: &str) -> String {
    let name = Path::new(path).file_name().and_then(|n| n.to_str());
    line(name.unwrap_or(path))
}

fn changes(old: &str, new: &str) -> Vec<(ChangeTag, String)> {
    TextDiff::from_lines(old, new)
        .iter_all_changes()
        .filter(|c| c.tag() != ChangeTag::Equal && !c.value().trim().is_empty())
        .map(|c| (c.tag(), clean(c.value()).trim_end().to_string()))
        .collect()
}

fn plan(input: &Value) -> Option<Vec<(PlanMark, String)>> {
    let todos = input.get("todos")?.as_array()?;
    let items = todos.iter().filter_map(|t| {
        let what = line(t.get("content")?.as_str()?);
        let mark = match t.get("status").and_then(Value::as_str) {
            Some("completed") => PlanMark::Done,
            Some("in_progress") => PlanMark::Now,
            _ => PlanMark::Later,
        };
        Some((mark, what))
    });
    Some(items.collect())
}

/// The rows of a change: what went, then what came, at most a few.
pub fn change_rows(lines: &[(ChangeTag, String)], width: usize) -> Vec<Vec<Span>> {
    // The indentation all of them share says nothing.
    let indent = lines
        .iter()
        .map(|(_, l)| l.len() - l.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);
    let mut rows: Vec<Vec<Span>> = lines
        .iter()
        .take(CHANGE_LINES)
        .map(|(tag, text)| {
            let (sign, role) = match tag {
                ChangeTag::Insert => ("+", Role::Good),
                _ => ("−", Role::Quiet),
            };
            let text = cut(&text[indent..], width.saturating_sub(4));
            vec![Span::new(role, format!("  {sign} {text}"))]
        })
        .collect();
    if lines.len() > CHANGE_LINES {
        let more = format!("    and {} more lines", lines.len() - CHANGE_LINES);
        rows.push(vec![Span::new(Role::Quiet, more)]);
    }
    rows
}

pub fn plan_rows(items: &[(PlanMark, String)]) -> Vec<Vec<Span>> {
    items
        .iter()
        .map(|(how, what)| {
            let (sign, sign_role, role) = match how {
                PlanMark::Done => (mark::DONE, Role::Good, Role::Quiet),
                PlanMark::Now => (mark::WORKING, Role::Accent, Role::Strong),
                PlanMark::Later => (mark::IDLE, Role::Quiet, Role::Text),
            };
            vec![
                Span::new(sign_role, sign),
                Span::new(Role::Text, " "),
                Span::new(role, what.as_str()),
            ]
        })
        .collect()
}

/// Looks and searches that came one after another, told in one line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Looks {
    files: Vec<String>,
    searches: usize,
}

impl Looks {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.searches == 0
    }

    pub fn add(&mut self, step: &Step) {
        match step {
            Step::Look(file) => {
                // A file read in parts is one file.
                self.files.retain(|f| f != file);
                self.files.push(file.clone());
            }
            Step::Search(_) => self.searches += 1,
            _ => {}
        }
    }

    /// `Looked at main.rs, lib.rs and 4 more, and searched 3 times`.
    pub fn said(&self) -> String {
        let times = match self.searches {
            1 => "once".to_string(),
            2 => "twice".to_string(),
            n => format!("{n} times"),
        };
        let files = match self.files.as_slice() {
            [] => return format!("Searched {times}"),
            [one] => one.clone(),
            [one, two] => format!("{one} and {two}"),
            [one, two, rest @ ..] => format!("{one}, {two} and {} more", rest.len()),
        };
        match self.searches {
            0 => format!("Looked at {files}"),
            _ => format!("Looked at {files}, and searched {times}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn said(tool: &str, input: Value, description: &str) -> String {
        Step::new(tool, &input, description).now()
    }

    #[test]
    fn steps_speak_plainly() {
        let path = json!({"file_path": "/home/alice/app/src/main.rs", "content": "a\nb"});
        assert_eq!(said("Read", path.clone(), ""), "Looking at main.rs");
        assert_eq!(said("Write", path, ""), "Wrote main.rs, 2 lines");
        assert_eq!(
            said("Bash", json!({"command": "x"}), "Bash Run the tests"),
            "Run the tests"
        );
        assert_eq!(said("Other", json!({}), "Other"), "Other");
        assert_eq!(said("Bash", json!({}), "Bash a\x1b[2K\nb"), "a␛[2K b");
    }

    #[test]
    fn a_change_shows_what_went_and_what_came() {
        let input = json!({
            "file_path": "a.rs",
            "old_string": "    a\n    b\n    c\n",
            "new_string": "    a\n    B\n    c\n",
        });
        let Step::Change { said, lines } = Step::new("Edit", &input, "") else {
            panic!("a change");
        };
        assert_eq!(said, "Changed a.rs");
        let rows: Vec<String> = change_rows(&lines, 40)
            .iter()
            .map(|r| crate::layout::paint(r, false))
            .collect();
        assert_eq!(rows, ["  − b", "  + B"]);

        let many: Vec<_> = (0..12)
            .map(|i| (ChangeTag::Insert, i.to_string()))
            .collect();
        let rows = change_rows(&many, 40);
        assert_eq!(rows.len(), CHANGE_LINES + 1);
        assert_eq!(rows[CHANGE_LINES][0].text, "    and 4 more lines");
    }

    #[test]
    fn looks_are_told_together() {
        let mut looks = Looks::default();
        looks.add(&Step::Search("x".into()));
        assert_eq!(looks.said(), "Searched once");
        for file in ["a", "b", "a", "c", "d"] {
            looks.add(&Step::Look(file.into()));
        }
        looks.add(&Step::Search("y".into()));
        assert_eq!(
            looks.said(),
            "Looked at b, a and 2 more, and searched twice"
        );
    }
}
