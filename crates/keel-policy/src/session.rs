//! Rules for the session: what "always" added. Nothing is written to disk.
//!
//! A rule the user wrote means what they wrote. One added at a prompt answers
//! one command, so it is held to that command as it stands.

use crate::RulePolicy;
use crate::paths::{Bases, real_path};
use crate::prefixes::{self, prefix_of};
use crate::rules::{self, Rule};
use crate::shell::{Line, Part};
use keel_core::permission::PolicyCall;
use std::path::{Component, Path, PathBuf};
use std::sync::{MutexGuard, PoisonError};

impl RulePolicy {
    /// Read relative paths in session rules from `cwd`.
    pub fn in_dir(mut self, cwd: PathBuf) -> Self {
        self.cwd = cwd;
        self
    }

    /// What "always" added so far, as written, oldest first.
    pub fn session_rules(&self) -> Vec<String> {
        self.session().iter().map(|r| r.text.clone()).collect()
    }

    /// The rules of the config and the settings files, as they were written,
    /// for a person to read.
    pub fn written(&self) -> crate::RuleList {
        let texts = |rules: &[Rule]| rules.iter().map(|r| r.text.clone()).collect();
        crate::RuleList {
            allow: texts(&self.rules.allow),
            ask: texts(&self.rules.ask),
            deny: texts(&self.rules.deny),
        }
    }

    pub(crate) fn session(&self) -> MutexGuard<'_, Vec<Rule>> {
        // A list of rules is whole after any push, so a poisoned lock is too.
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn parse_for_session(&self, rule: &str) -> Result<Rule, rules::RuleError> {
        let bases = Bases {
            home: self.home.clone(),
            root: self.cwd.clone(),
            cwd: self.cwd.clone(),
        };
        Rule::parse(rule, &bases)
    }

    pub(crate) fn add_for_session(&self, rule: &str) -> Result<(), String> {
        let rule = self.parse_for_session(rule).map_err(|e| e.to_string())?;
        if let Some(why) = rule.too_wide_to_allow() {
            return Err(why.to_string());
        }
        let mut session = self.session();
        if !session.iter().any(|r| r.text == rule.text) {
            session.push(rule);
        }
        Ok(())
    }

    /// The session rules that may speak for this line. None when it may run
    /// outside the working folder, where the same words name other files, or
    /// names a file that grants power, since `always cp` was not a yes to that.
    pub(crate) fn session_for<'a>(
        &self,
        session: &'a [Rule],
        line: &Line,
        cwd: &Path,
    ) -> &'a [Rule] {
        if session.is_empty() || leaves(line, cwd) || self.names_granting(line, cwd) {
            &[]
        } else {
            session
        }
    }

    /// Whether a word of the line names a file that grants power, or, for a
    /// command not listed as safe under a prefix, a folder that holds a closed
    /// one. Every word counts, there or not: a command may be about to make it.
    fn names_granting(&self, line: &Line, cwd: &Path) -> bool {
        let mut here = cwd.to_path_buf();
        line.parts.iter().any(|part| {
            let listed = prefix_of(&part.words).is_some();
            let named = part
                .all_words
                .iter()
                .flat_map(|word| values(word))
                .any(|v| {
                    // By its text, and as the system follows `link/..`.
                    let written = rules::resolve(&here, &self.home, v);
                    let followed = real_path(&here.join(v));
                    [written, followed]
                        .iter()
                        .any(|p| self.closed_to_writes(p, cwd) || !listed && self.holds_closed(p))
                });
            let to = part.words.iter().skip(1);
            if part.words.first().is_some_and(|w| w == "cd")
                && let Some(to) = { to }.find(|w| !matches!(w.as_str(), "--" | "-L" | "-P"))
            {
                here = keel_core::util::absolute(&here, to);
            }
            named
        })
    }
}

/// What in one word may name a file: the word, what follows a `=`, and for a
/// short option whatever may be its value (`-t.claude`).
fn values(word: &str) -> Vec<&str> {
    let after = word.split_once('=').map(|(_, v)| v);
    if !word.starts_with('-') {
        return std::iter::once(word).chain(after).collect();
    }
    if word.starts_with("--") {
        return after.into_iter().collect();
    }
    let ends = word.char_indices().skip(2);
    ends.map(|(at, _)| &word[at..]).collect()
}

/// Whether part of the line may run outside `cwd`. One `cd` is followed: the
/// first command, joined to the rest by `&&`, going down with no `..`. Any
/// other can fail, be undone or go anywhere.
fn leaves(line: &Line, cwd: &Path) -> bool {
    let home = real_path(cwd);
    line.parts
        .iter()
        .enumerate()
        .any(|(at, part)| match part.words.first().map(String::as_str) {
            Some("pushd" | "popd" | "chdir") => true,
            Some("cd") => {
                let mut to = part.words[1..].iter().filter(|w| *w != "-L" && *w != "-P");
                let (Some(to), None) = (to.next(), to.next()) else {
                    return true;
                };
                at != 0
                    || !part.and_next
                    || part.loose
                    || to.starts_with(['-', '~'])
                    || Path::new(to)
                        .components()
                        .any(|c| c == Component::ParentDir)
                    || !real_path(&cwd.join(to)).starts_with(&home)
            }
            _ => false,
        })
}

/// Whether nothing stands before or around the command: no `sudo`, `xargs` or
/// `NAME=value`, and no path such as `./git` that only shares the name.
pub(crate) fn bare(part: &Part) -> bool {
    part.all_words.first() == part.words.first()
}

/// Whether a session rule allows one command of a line. A rule for the whole
/// tool allows any. A rule about a command allows that command only bare and
/// spelled out: a prefix only with the words it is listed as covering, an
/// exact one only as typed, with nothing fed to it.
pub(crate) fn allows(rule: &Rule, part: &Part) -> bool {
    if rule.is_any() {
        return rule.allows_part(part);
    }
    let blank = |w: &String| w.contains(char::is_whitespace);
    let as_given = if rule.is_prefix() {
        // The words the rule names must be words here too, not one quoted.
        !part.words.iter().take(rule.named_words()).any(blank) && prefixes::covers(part)
    } else {
        !part.fed && !part.words.iter().any(|w| blank(w) || w.contains('~'))
    };
    bare(part) && !part.loose && as_given && rule.allows_part(part)
}

/// Whether a session rule covers a call of a tool other than Bash. Paths are
/// held to where they really lead, so a link does not carry a rule outside.
pub(crate) fn session_covers(session: &[Rule], call: &PolicyCall<'_>) -> bool {
    if session.is_empty() {
        return false;
    }
    let paths: Vec<PathBuf> = call.paths.iter().map(|p| real_path(p)).collect();
    let real = PolicyCall {
        paths: &paths,
        ..*call
    };
    session.iter().any(|r| r.covers(&real))
}
