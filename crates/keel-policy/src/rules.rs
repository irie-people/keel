//! Permission rules in Claude Code's syntax: `Bash(git push:*)`, `Read(~/x/**)`.

use crate::paths::{Bases, PathPattern};
use crate::shell::{Line, Part};
use keel_core::permission::PolicyCall;
use regex::Regex;
use std::path::{Path, PathBuf};

/// Why a rule cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the permission rule {rule:?} is not valid: {why}")]
pub struct RuleError {
    pub rule: String,
    pub why: String,
}

#[derive(Clone, Debug)]
enum Matcher {
    /// Every call of the tool.
    Any,
    Command(CommandPattern),
    Path(PathPattern),
    /// `WebFetch(domain:example.com)`: the host and its subdomains.
    Domain(String),
}

/// One rule, ready to match.
#[derive(Clone, Debug)]
pub struct Rule {
    /// As it was written, for messages.
    pub text: String,
    tool: String,
    matcher: Matcher,
}

const READS: &[&str] = &["Read", "Grep", "Glob", "LS"];
const EDITS: &[&str] = &["Edit", "Write", "MultiEdit", "ApplyPatch", "NotebookEdit"];

impl Rule {
    pub fn parse(text: &str, bases: &Bases) -> Result<Self, RuleError> {
        let bad = |why: &str| RuleError {
            rule: text.to_string(),
            why: why.to_string(),
        };
        let t = text.trim();
        let (tool, spec) = match t.split_once('(') {
            None => (t, None),
            Some((tool, rest)) => {
                let spec = rest
                    .strip_suffix(')')
                    .ok_or_else(|| bad("no closing bracket"))?;
                (tool.trim(), Some(spec.trim()))
            }
        };
        if tool.is_empty()
            || !tool
                .chars()
                .all(|c| c.is_alphanumeric() || "_-*.:".contains(c))
        {
            return Err(bad("it does not start with a tool's name"));
        }
        let matcher = match spec {
            None | Some("" | "*") => Matcher::Any,
            Some(spec) if tool == "Bash" => {
                Matcher::Command(CommandPattern::new(spec).map_err(|e| bad(&e.to_string()))?)
            }
            Some(spec) if READS.contains(&tool) || EDITS.contains(&tool) => {
                Matcher::Path(PathPattern::new(spec, bases).map_err(|e| bad(&e.to_string()))?)
            }
            Some(spec) => match spec.strip_prefix("domain:") {
                Some(domain) => Matcher::Domain(domain.trim_start_matches("*.").to_lowercase()),
                None => return Err(bad("keel does not know this kind of rule for that tool")),
            },
        };
        Ok(Self {
            text: t.to_string(),
            tool: tool.to_string(),
            matcher,
        })
    }

    /// The pattern of a rule about reading files.
    pub fn read_pattern(&self) -> Option<&PathPattern> {
        match &self.matcher {
            Matcher::Path(p) if self.tool == "Read" => Some(p),
            _ => None,
        }
    }

    /// The pattern of a rule about changing files.
    pub fn edit_pattern(&self) -> Option<&PathPattern> {
        match &self.matcher {
            Matcher::Path(p) if self.tool == "Edit" => Some(p),
            _ => None,
        }
    }

    fn names(&self, tool: &str) -> bool {
        // A Read rule covers every tool that reads files, an Edit rule every
        // tool that changes them, `mcp__server` every tool of that server.
        self.tool == tool
            || (self.tool == "Read" && READS.contains(&tool))
            || (self.tool == "Edit" && EDITS.contains(&tool))
            || (self.tool.starts_with("mcp__")
                && tool
                    .strip_prefix(self.tool.trim_end_matches('*').trim_end_matches("__"))
                    .is_some_and(|rest| rest.starts_with("__")))
    }

    /// Whether the rule speaks about any part of this call. `line` is the
    /// call's command taken apart, for Bash.
    pub fn touches(&self, call: &PolicyCall<'_>, line: Option<&Line>) -> bool {
        self.names(call.tool)
            && match &self.matcher {
                Matcher::Any => true,
                Matcher::Command(p) => {
                    line.is_some_and(|line| line.parts.iter().any(|part| p.matches(part)))
                }
                Matcher::Path(p) => call.paths.iter().any(|path| p.matches(path)),
                Matcher::Domain(domain) => on_domain(call, domain),
            }
    }

    /// Whether the rule covers all of this call, for tools other than Bash.
    pub fn covers(&self, call: &PolicyCall<'_>) -> bool {
        self.names(call.tool)
            && match &self.matcher {
                Matcher::Any => true,
                Matcher::Command(_) => false,
                Matcher::Path(p) => {
                    !call.paths.is_empty() && call.paths.iter().all(|path| p.matches(path))
                }
                Matcher::Domain(domain) => on_domain(call, domain),
            }
    }

    /// Whether the rule allows one command of a line.
    pub fn allows_part(&self, part: &Part) -> bool {
        self.tool == "Bash"
            && match &self.matcher {
                Matcher::Any => true,
                Matcher::Command(p) => !part.writes && p.matches(part),
                _ => false,
            }
    }
}

fn on_domain(call: &PolicyCall<'_>, domain: &str) -> bool {
    let url = call.input.get("url").and_then(|u| u.as_str());
    url.and_then(|u| url::Url::parse(u).ok())
        .and_then(|u| u.host_str().map(str::to_lowercase))
        .is_some_and(|host| {
            host == domain || host.strip_suffix(domain).is_some_and(|h| h.ends_with('.'))
        })
}

/// `git push:*` (that command, alone or with more words), `npm run *` (a `*`
/// stands for anything) or an exact command.
#[derive(Clone, Debug)]
struct CommandPattern(Regex);

impl CommandPattern {
    fn new(spec: &str) -> Result<Self, regex::Error> {
        // Spacing does not count: a part's words are joined with one space.
        let words = spec.split_whitespace().collect::<Vec<_>>().join(" ");
        let open = words
            .strip_suffix(":*")
            .or_else(|| words.strip_suffix(" *"))
            .map(str::trim_end);
        let body = open.unwrap_or(&words);
        let body = body
            .split('*')
            .map(regex::escape)
            .collect::<Vec<_>>()
            .join(".*");
        let end = if open.is_some() { "( .*)?" } else { "" };
        Regex::new(&format!("(?s)^{body}{end}$")).map(Self)
    }

    fn matches(&self, part: &Part) -> bool {
        self.0.is_match(&part.text())
    }
}

/// The files a command names, as far as its words show: every word, and what
/// follows a `=` in one, that looks like a path or names a file that exists.
pub fn named_paths(line: &Line, cwd: &Path, home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut here = cwd.to_path_buf();
    for part in &line.parts {
        for word in &part.all_words {
            let value = word.split_once('=').map(|(_, v)| v);
            for text in std::iter::once(word.as_str()).chain(value) {
                if text.is_empty() || (text.starts_with('-') && !text.contains('/')) {
                    continue;
                }
                let path = resolve(&here, home, text);
                if text.contains('/') || text.starts_with(['.', '~', '$']) || path.exists() {
                    out.push(path);
                }
            }
        }
        // `cd there && cat file`: later words are relative to there.
        if part.words.first().is_some_and(|w| w == "cd")
            && let Some(to) = part.words.get(1)
        {
            here = resolve(&here, home, to);
        }
    }
    out
}

fn resolve(here: &Path, home: &Path, text: &str) -> PathBuf {
    for mark in ["~", "$HOME", "${HOME}"] {
        match text.strip_prefix(mark) {
            Some("") => return home.to_path_buf(),
            Some(rest) if rest.starts_with('/') => {
                return keel_core::util::absolute(home, rest.trim_start_matches('/'));
            }
            _ => {}
        }
    }
    keel_core::util::absolute(here, text)
}
