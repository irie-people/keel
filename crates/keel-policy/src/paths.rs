//! Path patterns in Claude Code's rule syntax, as one regular expression that
//! both this crate and the macOS sandbox understand.

use regex::Regex;
use std::path::{Component, Path, PathBuf};

/// Where the patterns of one settings file start from.
#[derive(Clone, Debug)]
pub struct Bases {
    pub home: PathBuf,
    /// What `/x` is relative to: the project the settings belong to.
    pub root: PathBuf,
    /// What `x` and `./x` are relative to.
    pub cwd: PathBuf,
}

/// A path pattern: it matches the paths it names and everything under them.
#[derive(Clone, Debug)]
pub struct PathPattern {
    regexes: Vec<Regex>,
    sources: Vec<String>,
}

impl PathPattern {
    /// `//abs`, `~/x`, `/x` (from the settings' project), `./x` (from the
    /// working directory) or `x`; one with no slash matches at any depth, as
    /// in a .gitignore. `*` stays within a name, `**` crosses them.
    pub fn new(pattern: &str, bases: &Bases) -> Result<Self, regex::Error> {
        let (base, rest) = if let Some(rest) = pattern.strip_prefix("//") {
            (PathBuf::from("/"), rest.to_string())
        } else if pattern == "~" {
            (bases.home.clone(), String::new())
        } else if let Some(rest) = pattern.strip_prefix("~/") {
            (bases.home.clone(), rest.to_string())
        } else if let Some(rest) = pattern.strip_prefix('/') {
            (bases.root.clone(), rest.to_string())
        } else if let Some(rest) = pattern.strip_prefix("./") {
            (bases.cwd.clone(), rest.to_string())
        } else if pattern.trim_end_matches('/').contains('/') {
            (bases.cwd.clone(), pattern.to_string())
        } else {
            (bases.cwd.clone(), format!("**/{pattern}"))
        };

        // The part before the first wildcard is a real path: match it as it is
        // written and as the disk has it, since a symlink gives it two names.
        let segments: Vec<&str> = rest
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        let fixed = segments.iter().take_while(|s| !is_wild(s)).count();
        let mut prefix = base;
        for s in &segments[..fixed] {
            match *s {
                ".." => {
                    prefix.pop();
                }
                s => prefix.push(s),
            }
        }
        let tail = &segments[fixed..];
        let mut sources = vec![to_regex(&prefix, tail)];
        let real = to_regex(&real_path(&prefix), tail);
        if real != sources[0] {
            sources.push(real);
        }
        Self::compile(sources)
    }

    /// `path` itself and everything under it, whatever characters it holds:
    /// unlike [`PathPattern::new`], nothing in it is a wildcard.
    pub(crate) fn literal(path: &Path) -> Result<Self, regex::Error> {
        let mut sources = vec![to_regex(path, &[])];
        let real = to_regex(&real_path(path), &[]);
        if real != sources[0] {
            sources.push(real);
        }
        Self::compile(sources)
    }

    fn compile(sources: Vec<String>) -> Result<Self, regex::Error> {
        // macOS finds a file under any capitals, so a rule must too.
        let flags = if cfg!(target_os = "macos") {
            "(?i)"
        } else {
            ""
        };
        let regexes = sources
            .iter()
            .map(|s| Regex::new(&format!("{flags}{s}")))
            .collect::<Result<_, _>>()?;
        Ok(Self { regexes, sources })
    }

    /// Whether `path` (absolute and clean) or what it links to is matched.
    pub fn matches(&self, path: &Path) -> bool {
        let real = real_path(path);
        self.regexes
            .iter()
            .any(|r| r.is_match(&path.to_string_lossy()) || r.is_match(&real.to_string_lossy()))
    }

    /// The patterns as regular expressions a sandbox profile can hold.
    pub fn sources(&self) -> &[String] {
        &self.sources
    }
}

fn is_wild(segment: &str) -> bool {
    segment.contains(['*', '?'])
}

fn to_regex(prefix: &Path, tail: &[&str]) -> String {
    let mut out = String::from("^");
    for c in prefix.components() {
        if let Component::Normal(name) = c {
            out.push('/');
            escape(&name.to_string_lossy(), &mut out);
        }
    }
    let mut tail = tail;
    while tail.last() == Some(&"**") {
        tail = &tail[..tail.len() - 1];
    }
    for segment in tail {
        if *segment == "**" {
            out.push_str("(/.*)?");
            continue;
        }
        out.push('/');
        let mut chars = segment.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '*' => {
                    while chars.next_if_eq(&'*').is_some() {}
                    out.push_str("[^/]*");
                }
                '?' => out.push_str("[^/]"),
                c => escape(&c.to_string(), &mut out),
            }
        }
    }
    out.push_str("(/.*)?$");
    out
}

/// Escape for both dialects: a class for punctuation, since `\-` and the like
/// mean different things in each.
fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '\\' | '^' | '"' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_alphanumeric() || matches!(c, '_' | '-' | ' ' | '/' | ',' | '@' | '~') => {
                out.push(c);
            }
            c if c.is_ascii() => {
                out.push('[');
                if c == '[' || c == ']' {
                    out.push('\\');
                }
                out.push(c);
                out.push(']');
            }
            c => out.push(c),
        }
    }
}

/// `path` with every link followed, as far as it exists; the rest is kept.
/// The same answer keel's trust check gets.
pub fn real_path(path: &Path) -> PathBuf {
    keel_core::util::real(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bases() -> Bases {
        Bases {
            home: "/home/alice".into(),
            root: "/home/alice/project".into(),
            cwd: "/home/alice/project/sub".into(),
        }
    }

    fn hits(pattern: &str, path: &str) -> bool {
        PathPattern::new(pattern, &bases())
            .unwrap()
            .matches(Path::new(path))
    }

    #[test]
    fn each_kind_of_start() {
        assert!(hits("//etc/passwd", "/etc/passwd"));
        assert!(hits("~/Private/**", "/home/alice/Private/a/b.txt"));
        assert!(hits("~/Private/**", "/home/alice/Private"));
        assert!(!hits("~/Private/**", "/home/alice/Privateer/a"));
        assert!(hits("/src/**", "/home/alice/project/src/a.rs"));
        assert!(!hits("/src/**", "/home/alice/project/sub/src/a.rs"));
        assert!(hits("./src/*.rs", "/home/alice/project/sub/src/a.rs"));
        assert!(!hits("src/*.rs", "/home/alice/project/sub/src/deep/a.rs"));
    }

    #[test]
    fn a_bare_name_matches_at_any_depth_and_all_under_it() {
        assert!(hits(".env", "/home/alice/project/sub/.env"));
        assert!(hits(".env", "/home/alice/project/sub/a/b/.env"));
        assert!(!hits(".env", "/home/alice/project/sub/xenv"));
        assert!(hits("secrets", "/home/alice/project/sub/a/secrets/key"));
        assert!(hits("*.pem", "/home/alice/project/sub/a/k.pem"));
    }

    #[test]
    fn a_double_star_in_the_middle_crosses_names() {
        assert!(hits("~/a/**/z.txt", "/home/alice/a/z.txt"));
        assert!(hits("~/a/**/z.txt", "/home/alice/a/b/c/z.txt"));
        assert!(!hits("~/a/**/z.txt", "/home/alice/a/b/c/y.txt"));
        assert!(hits("~/tools/kit-*/**", "/home/alice/tools/kit-one/x"));
        assert!(!hits("~/tools/kit-*/**", "/home/alice/tools/other/x"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_cannot_go_round_a_rule() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        std::fs::create_dir(home.join("closed")).unwrap();
        std::fs::write(home.join("closed/x"), "x").unwrap();
        std::os::unix::fs::symlink(home.join("closed"), home.join("door")).unwrap();
        let bases = Bases {
            home: home.clone(),
            root: home.clone(),
            cwd: home.clone(),
        };
        let rule = PathPattern::new("~/closed/**", &bases).unwrap();
        assert!(rule.matches(&home.join("door/x")));
        assert!(rule.matches(&home.join("door/not-there-yet")));
        // And a rule on the link covers the real folder.
        let rule = PathPattern::new("~/door/**", &bases).unwrap();
        assert!(rule.matches(&home.join("closed/x")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn capitals_do_not_go_round_a_rule_on_macos() {
        assert!(hits("~/Private/**", "/home/alice/pRIVATE/x"));
    }
}
