//! What the parent's model reads when a subagent is done.

use crate::traces::{count, short};
use crate::worktree::{Look, Settled, Worktree};
use keel_core::util::truncate_middle;
use keel_core::{HostError, SessionId, ToolOutput, TurnEnd, TurnReport};
use std::path::Path;

/// The most refs named in a result: a fetch may move hundreds.
const MAX_REFS: usize = 5;

/// How a child's one turn went.
pub(crate) enum Outcome {
    /// It ended, well or badly. `error` is what the session last reported
    /// going wrong.
    Ended {
        report: TurnReport,
        error: Option<String>,
    },
    /// There is no report to give.
    Failed(HostError),
}

/// The result of a task: who did it and what it cost, the last answer cut to
/// `max_chars`, then `notes`. Anything but a completed turn is an error.
pub(crate) fn output(
    agent: &str,
    session: &SessionId,
    outcome: Outcome,
    max_chars: usize,
    notes: &[String],
) -> ToolOutput {
    let (report, error) = match outcome {
        Outcome::Ended { report, error } => (report, error),
        Outcome::Failed(e) => {
            let mut parts = vec![format!("{agent}, session {session}: failed: {e}")];
            parts.extend_from_slice(notes);
            return ToolOutput::error(parts.join("\n\n")).with_display("failed");
        }
    };
    let calls = count(report.model_calls as usize, "model call");
    let cost = report
        .cost
        .map_or_else(|| "cost unknown".to_string(), |c| c.to_string());
    let mut parts = vec![format!("{agent}, session {session}: {calls}, {cost}")];

    let unfinished = unfinished(&report.reason, error.as_deref());
    if let Some(why) = &unfinished {
        parts.push(format!("The task is not done: {why}."));
    }
    let text = report.text.trim();
    if text.is_empty() {
        parts.push("(it gave no answer)".to_string());
    } else {
        parts.push(truncate_middle(text, max_chars));
        let length = text.chars().count();
        if length > max_chars {
            parts.push(format!(
                "[the answer had {length} characters; its middle is left out]"
            ));
        }
    }
    parts.extend_from_slice(notes);

    let text = parts.join("\n\n");
    if unfinished.is_some() {
        ToolOutput::error(text).with_display(format!("not done, {calls}"))
    } else {
        ToolOutput::text(text).with_display(calls)
    }
}

/// Why a turn that ended this way did not finish the task.
fn unfinished(reason: &TurnEnd, error: Option<&str>) -> Option<String> {
    let why = match reason {
        TurnEnd::Completed => return None,
        TurnEnd::Interrupted => "the subagent was interrupted",
        TurnEnd::Error => {
            return Some(match error {
                Some(e) => format!("an error ended it ({})", truncate_middle(e.trim(), 300)),
                None => "an error ended it".to_string(),
            });
        }
        TurnEnd::MaxTurns => "the subagent ran out of turns, its cap on model calls",
        TurnEnd::Refusal => "the model declined it",
        TurnEnd::Stuck => "the subagent got stuck repeating one call",
        TurnEnd::Stopped => "a hook stopped it",
    };
    Some(why.to_string())
}

/// What the parent should know about the worktree a task had.
pub(crate) fn worktree_note(tree: &Worktree, settled: &Settled) -> String {
    let commit = short(&tree.base);
    let mut note = match &settled.kept {
        None if settled.left_nothing() => {
            format!("It changed nothing in its worktree (from commit {commit}), which is removed.")
        }
        None => {
            format!("Its worktree (from commit {commit}) held no other changes and is removed.")
        }
        Some(kept) => {
            let (path, why) = (tree.path.display(), &kept.why);
            let git = match kept.look {
                Look::Folder => Some(format!("git -C {}", quoted(&tree.path))),
                Look::GitDir => Some(format!(
                    "git --git-dir={} --work-tree={}",
                    quoted(&tree.git_dir),
                    quoted(&tree.path)
                )),
                Look::Nothing => None,
            };
            let how = match git {
                Some(git) => format!("To look: `{git} status` and `{git} diff {commit}`."),
                None => format!(
                    "keel ran no git, removed nothing and does not know what was done: \
                     this may no longer be what keel made. Until someone has looked at it \
                     and at {}, git should not be run there.",
                    tree.git_dir.display()
                ),
            };
            format!("Its worktree is kept at {path} ({why}). Nothing is merged. {how}")
        }
    };
    for stash in &settled.stashed {
        note.push_str(&format!(
            " While it ran, {} was added to the project's stash, which all its worktrees \
             share: `git stash show -p {}`.",
            short(stash),
            short(stash)
        ));
    }
    if !settled.refs.is_empty() {
        let named = settled.refs.iter().take(MAX_REFS).cloned();
        let mut named = named.collect::<Vec<_>>().join("; ");
        if settled.refs.len() > MAX_REFS {
            named.push_str(&format!("; and {} more", settled.refs.len() - MAX_REFS));
        }
        note.push_str(&format!(
            " Refs of the project's repository changed while it ran: {named}."
        ));
    }
    if tree.parent_dirty {
        note.push_str(&format!(
            " The worktree was made from commit {commit}: it does not hold the changes \
             in your tree that are not yet committed."
        ));
    }
    if tree.unfiltered > 0 {
        note.push_str(&format!(
            "\nGit filters (such as LFS) were off: {} in the worktree as stored in git.",
            match tree.unfiltered {
                1 => "1 file is".to_string(),
                n => format!("{n} files are"),
            }
        ));
    }
    note
}

/// A path as a shell takes it.
fn quoted(path: &Path) -> String {
    let path = path.display().to_string();
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+@".contains(c);
    if path.chars().all(plain) {
        path
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}
