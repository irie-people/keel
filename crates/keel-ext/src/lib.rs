//! keel-ext: what keel loads from the user's and the project's files.
//!
//! This part reads instruction files (`CLAUDE.md`, `AGENTS.md`, `KEEL.md`,
//! `CLAUDE.local.md`), follows their `@path` imports and renders them as one
//! block for the system prompt. Nothing here reads credentials or any path
//! other than the ones named in [`load_instructions`] and the files they import.
#![forbid(unsafe_code)]

mod catalog;

pub use catalog::{builtin_agents, discover, listing, register};

use keel_core::util::expand_tilde;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Imports may nest this deep (a file importing a file importing...).
const MAX_IMPORT_DEPTH: usize = 5;

/// Whose instructions a file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The user's own files, valid in every project.
    User,
    /// A file from the project's directories.
    Project,
}

/// One instruction file, with its imports already expanded in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionSource {
    /// Where the file was found.
    pub path: PathBuf,
    /// Whether it is the user's or the project's.
    pub scope: Scope,
    /// The file's text with every import replaced by what it imports.
    pub content: String,
}

/// Where to look for the user's files, and how much of one to keep.
#[derive(Clone, Debug)]
pub struct ExtOptions {
    /// The user's home directory (`~`).
    pub home: PathBuf,
    /// keel's config directory, holding the user's `KEEL.md`.
    pub keel_config_dir: PathBuf,
    /// The most characters kept of one file (40_000 is a good value).
    pub max_chars: usize,
}

/// Reads the instruction files that apply to `cwd`.
///
/// User files come first: `<home>/.claude/CLAUDE.md`, then
/// `<keel_config_dir>/KEEL.md`. Then project files from the filesystem root
/// down to `cwd`, in each directory `CLAUDE.md`, then `AGENTS.md`, then
/// `CLAUDE.local.md`. Missing files are skipped. A file already included, as a
/// file or by an import, is not included again.
pub fn load_instructions(cwd: &Path, opts: &ExtOptions) -> Vec<InstructionSource> {
    let mut candidates: Vec<(PathBuf, Scope)> = vec![
        (opts.home.join(".claude").join("CLAUDE.md"), Scope::User),
        (opts.keel_config_dir.join("KEEL.md"), Scope::User),
    ];
    let mut dirs: Vec<&Path> = cwd.ancestors().collect();
    dirs.reverse();
    for dir in dirs {
        for name in ["CLAUDE.md", "AGENTS.md", "CLAUDE.local.md"] {
            candidates.push((dir.join(name), Scope::Project));
        }
    }

    let mut included: HashSet<PathBuf> = HashSet::new();
    let mut out = Vec::new();
    for (path, scope) in candidates {
        let Ok(canon) = std::fs::canonicalize(&path) else {
            continue;
        };
        if included.contains(&canon) || !canon.is_file() {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&canon) else {
            tracing::warn!("cannot read {}", path.display());
            continue;
        };
        included.insert(canon.clone());
        let mut stack = vec![canon.clone()];
        let content = expand(&text, &canon, &opts.home, &mut stack, &mut included);
        out.push(InstructionSource {
            path,
            scope,
            content: cap(content.trim_end(), opts.max_chars),
        });
    }
    out
}

/// One text block for the system prompt: for each source, a heading line
/// `Instructions from <path>:` (`~` stands for the home directory) and then
/// the content.
pub fn render(sources: &[InstructionSource]) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    sources
        .iter()
        .map(|s| {
            format!(
                "Instructions from {}:\n\n{}",
                shorten_home(&s.path, home.as_deref()),
                s.content
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn shorten_home(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home
        && !home.as_os_str().is_empty()
        && let Ok(rest) = path.strip_prefix(home)
    {
        return if rest.as_os_str().is_empty() {
            "~".to_string()
        } else {
            format!("~/{}", rest.display())
        };
    }
    path.display().to_string()
}

fn cap(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(max_chars).collect();
    format!("{kept}… [{} chars left out]", count - max_chars)
}

/// Replaces each import token in `text` (the content of `file`) by the
/// imported file's expanded content.
fn expand(
    text: &str,
    file: &Path,
    home: &Path,
    stack: &mut Vec<PathBuf>,
    included: &mut HashSet<PathBuf>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for (i, line) in text.lines().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence || !line.contains('@') {
            out.push_str(line);
            continue;
        }
        expand_line(line, file, home, stack, included, &mut out);
    }
    out
}

fn expand_line(
    line: &str,
    file: &Path,
    home: &Path,
    stack: &mut Vec<PathBuf>,
    included: &mut HashSet<PathBuf>,
    out: &mut String,
) {
    let mut in_code = false;
    let mut prev_space = true;
    let mut iter = line.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if ch == '`' {
            in_code = !in_code;
        }
        if ch == '@' && !in_code && prev_space {
            let rest = &line[idx + 1..];
            let token_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let token = rest[..token_len].trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
            if looks_like_path(token) && !token.contains('`') {
                out.push_str(&import(token, file, home, stack, included));
                // Skip the token (and any punctuation we trimmed off is kept).
                let consumed = 1 + token.len();
                let end = idx + consumed;
                while let Some(&(j, _)) = iter.peek() {
                    if j < end {
                        iter.next();
                    } else {
                        break;
                    }
                }
                prev_space = false;
                continue;
            }
        }
        prev_space = ch.is_whitespace();
        out.push(ch);
    }
}

/// An `@word` is an import only when it names a path: a mention like `@alice`
/// stays prose.
fn looks_like_path(token: &str) -> bool {
    !token.is_empty() && (token.contains('/') || token.contains('.') || token.starts_with('~'))
}

fn import(
    token: &str,
    file: &Path,
    home: &Path,
    stack: &mut Vec<PathBuf>,
    included: &mut HashSet<PathBuf>,
) -> String {
    let target = if token == "~" || token.starts_with("~/") {
        home.join(token.trim_start_matches('~').trim_start_matches('/'))
    } else {
        let p = expand_tilde(token);
        if p.is_absolute() {
            p
        } else {
            file.parent().unwrap_or_else(|| Path::new("/")).join(p)
        }
    };
    let Ok(canon) = std::fs::canonicalize(&target) else {
        return format!("(import {token} not found)");
    };
    if stack.contains(&canon) {
        return format!("(import {token} skipped: cycle)");
    }
    if included.contains(&canon) {
        return String::new();
    }
    if stack.len() > MAX_IMPORT_DEPTH {
        return format!("(import {token} skipped: too deep)");
    }
    let Ok(text) = std::fs::read_to_string(&canon) else {
        return format!("(import {token} not found)");
    };
    included.insert(canon.clone());
    stack.push(canon.clone());
    let body = expand(&text, &canon, home, stack, included);
    stack.pop();
    body.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Env {
        _tmp: tempfile::TempDir,
        root: PathBuf,
    }

    impl Env {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(tmp.path()).unwrap();
            fs::create_dir_all(root.join("home/.claude")).unwrap();
            fs::create_dir_all(root.join("cfg")).unwrap();
            fs::create_dir_all(root.join("home/proj/sub")).unwrap();
            Self { _tmp: tmp, root }
        }
        fn write(&self, rel: &str, text: &str) {
            let p = self.root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        fn opts(&self, max_chars: usize) -> ExtOptions {
            ExtOptions {
                home: self.root.join("home"),
                keel_config_dir: self.root.join("cfg"),
                max_chars,
            }
        }
        fn cwd(&self) -> PathBuf {
            self.root.join("home/proj/sub")
        }
        /// Sources found inside the temp dir (ancestors outside it are not ours).
        fn load(&self, max_chars: usize) -> Vec<InstructionSource> {
            load_instructions(&self.cwd(), &self.opts(max_chars))
                .into_iter()
                .filter(|s| s.path.starts_with(&self.root))
                .collect()
        }
    }

    #[test]
    fn finds_user_then_root_down_to_cwd_in_order() {
        let e = Env::new();
        e.write("home/.claude/CLAUDE.md", "user claude");
        e.write("cfg/KEEL.md", "user keel");
        e.write("home/CLAUDE.md", "top claude");
        e.write("home/proj/AGENTS.md", "proj agents");
        e.write("home/proj/CLAUDE.md", "proj claude");
        e.write("home/proj/CLAUDE.local.md", "proj local");
        e.write("home/proj/sub/AGENTS.md", "sub agents");
        let got = e.load(40_000);
        let seen: Vec<(&str, Scope)> = got.iter().map(|s| (s.content.as_str(), s.scope)).collect();
        assert_eq!(
            seen,
            vec![
                ("user claude", Scope::User),
                ("user keel", Scope::User),
                ("top claude", Scope::Project),
                ("proj claude", Scope::Project),
                ("proj agents", Scope::Project),
                ("proj local", Scope::Project),
                ("sub agents", Scope::Project),
            ]
        );
    }

    #[test]
    fn import_resolves_relative_and_tilde() {
        let e = Env::new();
        e.write("home/notes.md", "from home");
        e.write("home/proj/docs/rules.md", "relative rules");
        e.write(
            "home/proj/CLAUDE.md",
            "before\n@docs/rules.md\nmid @~/notes.md end\nmail bob@example.com and @alice stay",
        );
        let got = e.load(40_000);
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].content,
            "before\nrelative rules\nmid from home end\nmail bob@example.com and @alice stay"
        );
    }

    #[test]
    fn import_cycle_terminates_with_note() {
        let e = Env::new();
        e.write("home/proj/CLAUDE.md", "a\n@b.md");
        e.write("home/proj/b.md", "b\n@CLAUDE.md");
        let got = e.load(40_000);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].content, "a\nb\n(import CLAUDE.md skipped: cycle)");
    }

    #[test]
    fn missing_import_gets_a_note() {
        let e = Env::new();
        e.write("home/proj/CLAUDE.md", "x\n@gone.md");
        assert_eq!(e.load(40_000)[0].content, "x\n(import gone.md not found)");
    }

    #[test]
    fn import_in_code_fence_and_backticks_ignored() {
        let e = Env::new();
        e.write("home/proj/other.md", "SECRET");
        e.write(
            "home/proj/CLAUDE.md",
            "```\n@other.md\n```\nuse `@other.md` literally\n",
        );
        let got = e.load(40_000);
        assert_eq!(
            got[0].content,
            "```\n@other.md\n```\nuse `@other.md` literally"
        );
    }

    #[test]
    fn import_depth_is_limited() {
        let e = Env::new();
        e.write("home/proj/CLAUDE.md", "l0\n@c1.md");
        for i in 1..8 {
            e.write(
                &format!("home/proj/c{i}.md"),
                &format!("l{i}\n@c{}.md", i + 1),
            );
        }
        e.write("home/proj/c8.md", "l8");
        let got = e.load(40_000);
        let c = &got[0].content;
        assert!(c.contains("l5"), "{c}");
        assert!(c.contains("(import c6.md skipped: too deep)"), "{c}");
        assert!(!c.contains("l6"), "{c}");
    }

    #[test]
    fn dedupes_claude_importing_agents() {
        let e = Env::new();
        e.write("home/proj/CLAUDE.md", "@AGENTS.md");
        e.write("home/proj/AGENTS.md", "the rules");
        let got = e.load(40_000);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].content, "the rules");
        assert!(got[0].path.ends_with("CLAUDE.md"));
    }

    #[test]
    fn caps_large_file() {
        let e = Env::new();
        e.write("home/proj/CLAUDE.md", &"x".repeat(100));
        let got = e.load(40);
        assert_eq!(
            got[0].content,
            format!("{}… [60 chars left out]", "x".repeat(40))
        );
    }

    #[test]
    fn missing_files_are_skipped() {
        let e = Env::new();
        assert!(e.load(40_000).is_empty());
    }

    #[test]
    fn render_has_one_heading_per_source() {
        let sources = vec![
            InstructionSource {
                path: PathBuf::from("/home/alice/.claude/CLAUDE.md"),
                scope: Scope::User,
                content: "one".into(),
            },
            InstructionSource {
                path: PathBuf::from("/srv/proj/AGENTS.md"),
                scope: Scope::Project,
                content: "two".into(),
            },
        ];
        let text = render(&sources);
        assert_eq!(text.matches("Instructions from ").count(), 2);
        assert!(text.contains("Instructions from /srv/proj/AGENTS.md:\n\ntwo"));
        assert!(text.contains(":\n\none"));
        assert!(render(&[]).is_empty());
    }

    #[test]
    fn home_prefix_shows_as_tilde() {
        let home = Path::new("/home/alice");
        assert_eq!(
            shorten_home(Path::new("/home/alice/.claude/CLAUDE.md"), Some(home)),
            "~/.claude/CLAUDE.md"
        );
        assert_eq!(
            shorten_home(Path::new("/srv/a.md"), Some(home)),
            "/srv/a.md"
        );
        assert_eq!(shorten_home(Path::new("/srv/a.md"), None), "/srv/a.md");
    }
}
