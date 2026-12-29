//! "Always": the narrowest rule that would allow a call and its like.

use crate::RulePolicy;
use crate::closed::grants;
use crate::paths::real_path;
use crate::prefixes::prefix_of;
use crate::rules::{EDITS, READS};
use crate::session::bare;
use crate::shell::{self, Part};
use keel_core::permission::{Decision, PermissionMode, PolicyCall};
use keel_core::tool::AccessKind;
use std::path::PathBuf;

/// The longest command offered word for word: more is no rule a user reads.
const EXACT_MAX: usize = 100;

/// Shells and interpreters: what one runs may come from its input, so it is
/// offered only when the command names the script.
const INTERPRETERS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "ash",
    "fish",
    "csh",
    "tcsh",
    "pwsh",
    "powershell",
    "python",
    "node",
    "nodejs",
    "tsx",
    "ruby",
    "perl",
    "php",
    "lua",
    "tclsh",
    "rscript",
    "julia",
    "osascript",
    "java",
];

impl RulePolicy {
    /// A rule is offered only when, added to the rules in force, it lets this
    /// call run in the default mode: a deny rule, an ask rule or a file that
    /// grants power leaves nothing to offer.
    pub(crate) fn suggestion(&self, call: &PolicyCall<'_>) -> Option<String> {
        let text = self.candidate(call)?;
        let rule = self.parse_for_session(&text).ok()?;
        let mut session = self.session().clone();
        session.push(rule);
        let plain = PolicyCall {
            mode: PermissionMode::Default,
            contained: false,
            ..*call
        };
        (self.judge(&plain, &session) == Decision::Allow).then_some(text)
    }

    fn candidate(&self, call: &PolicyCall<'_>) -> Option<String> {
        if call.tool == "Bash" {
            let command = call.input.get("command").and_then(|c| c.as_str())?;
            return for_line(command);
        }
        if EDITS.contains(&call.tool) {
            if call.paths.iter().any(|p| grants(&real_path(p))) {
                return None;
            }
            return self.for_files("Edit", call.paths);
        }
        if READS.contains(&call.tool) {
            let cwd = real_path(call.cwd);
            // Inside the working folder a read needs no rule.
            if call.paths.iter().all(|p| real_path(p).starts_with(&cwd)) {
                return None;
            }
            return self.for_files("Read", call.paths);
        }
        if let Some(url) = call.input.get("url") {
            let url = url::Url::parse(url.as_str()?).ok()?;
            // No host (`file:`) leaves only the whole tool, which is too much.
            let host = url.host_str()?.to_lowercase();
            return Some(format!("{}(domain:{host})", call.tool));
        }
        // A tool that changes files keel does not know by name.
        if call.access == AccessKind::Write && call.paths.iter().any(|p| self.grants_power(p)) {
            return None;
        }
        Some(call.tool.to_string())
    }

    /// A rule for the one folder the files are in, written from the root so
    /// it means the same everywhere.
    fn for_files(&self, verb: &str, paths: &[PathBuf]) -> Option<String> {
        let home = real_path(&self.home);
        // The folder or file to open, and whether it is a folder.
        let mut targets = paths.iter().map(|p| {
            let path = real_path(p);
            if path.is_dir() {
                return Some((path, true));
            }
            let folder = path.parent()?.to_path_buf();
            // The home folder or one above it is too much to open for one
            // file: name the file.
            Some(if home.starts_with(&folder) {
                (path, false)
            } else {
                (folder, true)
            })
        });
        let first = targets.next()??;
        if targets.any(|t| t.as_ref() != Some(&first)) {
            return None;
        }
        let (target, folder) = first;
        let text = target.to_str()?.trim_start_matches('/');
        // A `*` or `?` in a name would be read as a wildcard.
        if text.is_empty() || text.contains(['*', '?']) {
            return None;
        }
        let all = if folder { "/**" } else { "" };
        Some(format!("{verb}(//{text}{all})"))
    }
}

/// The rule for a command line: for its one command, or for the one command
/// of several that does more than read.
fn for_line(command: &str) -> Option<String> {
    let line = shell::analyse(command);
    if line.opaque {
        return None;
    }
    let part = match line.parts.as_slice() {
        [part] => part,
        parts => {
            let mut rest = parts.iter().filter(|p| !shell::part_reads(p));
            let part = rest.next()?;
            if rest.next().is_some() {
                return None;
            }
            part
        }
    };
    for_part(part)
}

fn for_part(part: &Part) -> Option<String> {
    // A rule cannot name a wrapper, so it would allow the command without it.
    if !bare(part) || part.writes || part.loose {
        return None;
    }
    match prefix_of(&part.words) {
        Some(prefix) => Some(format!("Bash({prefix}:*)")),
        None => exact(part),
    }
}

/// The command itself, when the rule's text can say exactly it: short, no
/// `*`, and no word with a blank or a `~` in it, since the text would not say
/// whether it was quoted. None for one that may take what it does from its
/// input.
fn exact(part: &Part) -> Option<String> {
    let plain = |w: &String| {
        !w.is_empty() && !w.contains(|c: char| matches!(c, '*' | '~') || c.is_whitespace())
    };
    if part.fed || !part.words.iter().all(plain) || reads_script_from_input(&part.words) {
        return None;
    }
    let text = part.text();
    (text.len() <= EXACT_MAX).then(|| format!("Bash({text})"))
}

fn reads_script_from_input(words: &[String]) -> bool {
    let Some(program) = words.first() else {
        return false;
    };
    // `python3.12` is `python`.
    let family = program
        .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
        .to_lowercase();
    let script = words
        .get(1)
        .is_some_and(|a| !a.starts_with('-') && a.contains(['.', '/']));
    INTERPRETERS.contains(&family.as_str()) && (!script || words.iter().any(|w| w == "-"))
}
