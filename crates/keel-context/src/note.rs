//! The note a session leaves behind, read from its log without a model.
//!
//! A summary is what the user waits for, and most of a long one repeats what
//! the log already holds: what the user said, which files were touched, how
//! the todo list stands. [`session_note`] takes those from the log, exactly,
//! so the model writes only what no log can tell: decisions and their reasons,
//! what was tried, what comes next.

use keel_core::event::{Event, EventKind, InputOrigin, in_force};
use keel_core::message::{ContentBlock, Message};
use keel_core::permission::Approval;
use keel_core::util::truncate_middle;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The most characters of one message of the user's.
const MESSAGE_CHARS: usize = 4_000;
/// The most characters of all of them together. The first is always kept, then
/// the newest, for what a session is about and where it stands.
const MESSAGES_CHARS: usize = 24_000;
/// The most files named as changed, and as read.
const CHANGED: usize = 40;
const READ: usize = 20;

/// What the log of a session shows by itself, as Markdown for the next reader.
/// `None` when it shows nothing worth a note.
pub fn session_note(log: &[Event]) -> Option<String> {
    let log = in_force(log);
    let mut note = String::new();
    write_said(&said(&log), &mut note);
    let done = succeeded(&log);
    if let Some(todos) = todos(&log, &done) {
        let _ = write!(note, "## The todo list\n\n{todos}\n");
    }
    write_files(&log, &done, &mut note);
    let note = note.trim_end();
    (!note.is_empty()).then(|| note.to_string())
}

/// Something a person, or the session this one works for, put to the agent.
struct Said {
    who: &'static str,
    text: String,
}

fn said(log: &[&Event]) -> Vec<Said> {
    let mut out = Vec::new();
    for e in log {
        let (who, text) = match &e.kind {
            EventKind::UserMessage { message, origin } => {
                let who = match origin {
                    InputOrigin::Terminal | InputOrigin::Argument => "",
                    InputOrigin::Steer => "while you worked",
                    InputOrigin::Host => "through another program",
                    InputOrigin::Subagent => "the session that started you",
                    // keel's own words and a hook's are not the user's.
                    InputOrigin::Loop | InputOrigin::Hook => continue,
                };
                (who, own_text(message))
            }
            EventKind::PermissionAnswered {
                approval: Approval::Deny { feedback },
                ..
            } => ("refusing a call", feedback.trim().to_string()),
            _ => continue,
        };
        if !text.is_empty() {
            out.push(Said { who, text });
        }
    }
    out
}

/// What was typed. Blocks after the first text are context from hooks.
fn own_text(message: &Message) -> String {
    let images = message
        .content
        .iter()
        .filter(|b| matches!(b, ContentBlock::Image { .. }))
        .count();
    let text = message
        .content
        .iter()
        .find_map(ContentBlock::as_text)
        .unwrap_or("")
        .trim();
    match images {
        0 => text.to_string(),
        n => format!("[{n} image(s), not kept] {text}")
            .trim()
            .to_string(),
    }
}

fn write_said(said: &[Said], note: &mut String) {
    if said.is_empty() {
        return;
    }
    let texts: Vec<String> = said
        .iter()
        .map(|s| truncate_middle(&s.text, MESSAGE_CHARS))
        .collect();
    let mut left = MESSAGES_CHARS.saturating_sub(texts[0].chars().count());
    let mut from = texts.len();
    while from > 1 {
        let n = texts[from - 1].chars().count();
        if n > left {
            break;
        }
        left -= n;
        from -= 1;
    }
    note.push_str("## What the user said, word for word, oldest first\n\n");
    for (i, (s, text)) in said.iter().zip(&texts).enumerate() {
        if i > 0 && i < from {
            if i == 1 {
                let _ = writeln!(note, "- [{} messages left out here]", from - 1);
            }
            continue;
        }
        let who = match s.who {
            "" => String::new(),
            who => format!("({who}) "),
        };
        // Later lines stay inside the list item.
        let _ = writeln!(note, "- {who}{}", text.replace('\n', "\n  "));
    }
    note.push('\n');
}

/// The ids of the calls that ended well.
fn succeeded<'a>(log: &[&'a Event]) -> HashSet<&'a str> {
    log.iter()
        .filter_map(|e| match &e.kind {
            EventKind::ToolFinished {
                call_id,
                is_error: false,
                ..
            } => Some(call_id.as_str()),
            _ => None,
        })
        .collect()
}

/// The calls that ended well, oldest first: the tool and its input.
fn calls<'a>(
    log: &'a [&'a Event],
    done: &'a HashSet<&'a str>,
) -> impl DoubleEndedIterator<Item = (&'a str, &'a Value)> {
    log.iter().filter_map(|e| match &e.kind {
        EventKind::ToolStarted {
            call_id,
            name,
            input,
            ..
        } if done.contains(call_id.as_str()) => Some((name.as_str(), input)),
        _ => None,
    })
}

/// The todo list as last written, unless all of it is done.
fn todos(log: &[&Event], done: &HashSet<&str>) -> Option<String> {
    let (_, input) = calls(log, done).rfind(|(name, _)| *name == "TodoWrite")?;
    let items = input.get("todos")?.as_array()?;
    let mut open = false;
    let mut out = String::new();
    for item in items {
        let mark = match item.get("status").and_then(Value::as_str) {
            Some("completed") => "x",
            Some("in_progress") => {
                open = true;
                "~"
            }
            _ => {
                open = true;
                " "
            }
        };
        let what = item.get("content").and_then(Value::as_str).unwrap_or("?");
        let _ = writeln!(out, "- [{mark}] {what}");
    }
    open.then_some(out)
}

fn write_files(log: &[&Event], done: &HashSet<&str>, note: &mut String) {
    let cwd = log.iter().find_map(|e| match &e.kind {
        EventKind::SessionStarted { meta } => Some(meta.cwd.as_path()),
        _ => None,
    });
    let mut changed = Files::new(cwd);
    let mut read = Files::new(cwd);
    for (name, input) in calls(log, done) {
        let path = || input.get("file_path").and_then(Value::as_str);
        match name {
            "Write" | "Edit" | "MultiEdit" => path().into_iter().for_each(|p| changed.add(p)),
            "Read" => path().into_iter().for_each(|p| read.add(p)),
            "ApplyPatch" => input
                .as_object()
                .into_iter()
                .flat_map(|fields| fields.values())
                .filter_map(Value::as_str)
                .flat_map(patched)
                .for_each(|p| changed.add(p)),
            _ => {}
        }
    }
    read.seen.retain(|path, _| !changed.seen.contains_key(path));
    changed.write(
        "Files changed with the file tools, newest first",
        CHANGED,
        note,
    );
    read.write("Files read, newest first", READ, note);
}

/// The files a patch names.
fn patched(patch: &str) -> impl Iterator<Item = &str> {
    patch.lines().filter_map(|line| {
        ["Add", "Update", "Delete"].iter().find_map(|what| {
            line.strip_prefix("*** ")?
                .strip_prefix(what)?
                .strip_prefix(" File: ")
                .map(str::trim)
        })
    })
}

/// Files with how often each came up, and when last.
struct Files<'a> {
    cwd: Option<&'a Path>,
    seen: BTreeMap<PathBuf, (usize, usize)>,
    clock: usize,
}

impl<'a> Files<'a> {
    fn new(cwd: Option<&'a Path>) -> Self {
        Self {
            cwd,
            seen: BTreeMap::new(),
            clock: 0,
        }
    }

    /// Inside the session's folder a file goes by its path from there, however
    /// the call spelled it.
    fn add(&mut self, path: &str) {
        let path = Path::new(path);
        let path = self
            .cwd
            .and_then(|cwd| path.strip_prefix(cwd).ok())
            .unwrap_or(path);
        let path = path.strip_prefix(".").unwrap_or(path);
        self.clock += 1;
        let (times, last) = self.seen.entry(path.to_path_buf()).or_default();
        *times += 1;
        *last = self.clock;
    }

    fn write(&self, title: &str, most: usize, note: &mut String) {
        if self.seen.is_empty() {
            return;
        }
        let mut files: Vec<_> = self.seen.iter().collect();
        files.sort_by_key(|(_, (_, last))| std::cmp::Reverse(*last));
        let _ = write!(note, "## {title}\n\n");
        for (path, (times, _)) in files.iter().take(most) {
            let often = match times {
                1 => String::new(),
                n => format!(" ({n} times)"),
            };
            let _ = writeln!(note, "- {}{often}", path.display());
        }
        if files.len() > most {
            let _ = writeln!(note, "- and {} more", files.len() - most);
        }
        note.push('\n');
    }
}

#[cfg(test)]
mod tests;
