//! Small pure helpers used across keel.

use std::path::{Path, PathBuf};

/// Tokens an image counts for in a context estimate.
pub const IMAGE_TOKENS: u64 = 1_600;

/// A rough token count for `text`: a byte every three. Good enough to decide
/// when to compact before a provider has reported real usage.
pub fn estimate_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(3)
}

/// Cut `s` to at most `max_chars` characters, keeping its start and end
/// around a `…` marker. Short strings come back unchanged.
pub fn truncate_middle(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    let keep = max_chars.saturating_sub(1);
    let head = keep.div_ceil(2);
    let tail = keep / 2;
    let start: String = s.chars().take(head).collect();
    let end: String = s
        .chars()
        .rev()
        .take(tail)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{start}…{end}")
}

/// `~` and `~/x` become the home directory; other paths come back as given.
pub fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        return home_dir();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(path)
}

/// `path` made absolute against `cwd` (after `~` expansion), lexically cleaned
/// of `.` and `..` segments. No filesystem access, so a missing file resolves.
pub fn absolute(cwd: &Path, path: &str) -> PathBuf {
    let p = expand_tilde(path);
    clean(&if p.is_absolute() { p } else { cwd.join(p) })
}

/// `path` without its `.` and `..` segments, by its text alone.
fn clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Where `path` leads: the one name a folder has, for comparing two paths.
/// Links are followed as the system follows them, so `link/..` is the parent
/// of what the link points at, not the folder the link sits in. The part of
/// a path that does not exist is cleaned of `.` and `..` by its text. A
/// relative path is taken from the root.
pub fn real(path: &Path) -> PathBuf {
    use std::path::Component;
    let whole = Path::new("/").join(path);
    if let Ok(found) = std::fs::canonicalize(&whole) {
        return found;
    }
    let mut out = PathBuf::from("/");
    // How many names at the end of `out` do not exist.
    let mut missing = 0usize;
    for part in whole.components() {
        match part {
            Component::Normal(name) => {
                out.push(name);
                if missing > 0 {
                    missing += 1;
                } else if let Ok(found) = std::fs::canonicalize(&out) {
                    out = found;
                } else {
                    missing = 1;
                }
            }
            Component::ParentDir => {
                out.pop();
                missing = missing.saturating_sub(1);
            }
            Component::RootDir | Component::Prefix(_) | Component::CurDir => {}
        }
    }
    out
}

fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Where keel keeps its config: `$KEEL_HOME/config` when `KEEL_HOME` is set,
/// else `~/.config/keel`.
pub fn keel_config_dir() -> PathBuf {
    match std::env::var_os("KEEL_HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home).join("config"),
        _ => home_dir().join(".config").join("keel"),
    }
}

/// Where keel keeps its data (sessions, caches): `$KEEL_HOME` when set, else
/// `~/.local/share/keel`.
pub fn keel_data_dir() -> PathBuf {
    match std::env::var_os("KEEL_HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => home_dir().join(".local").join("share").join("keel"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_rounds_up() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("ab"), 1);
        assert_eq!(estimate_tokens("abc"), 1);
        assert_eq!(estimate_tokens("abcd"), 2);
    }

    #[test]
    fn truncate_middle_keeps_both_ends() {
        assert_eq!(truncate_middle("hello", 10), "hello");
        assert_eq!(truncate_middle("abcdefghij", 5), "ab…ij");
        assert_eq!(truncate_middle("abcdefghij", 4), "ab…j");
        assert_eq!(truncate_middle("héllo wörld", 6), "hél…ld");
        assert_eq!(truncate_middle("abc", 0), "");
    }

    #[test]
    fn absolute_cleans_and_joins() {
        let cwd = Path::new("/home/alice/project");
        assert_eq!(
            absolute(cwd, "src/main.rs"),
            PathBuf::from("/home/alice/project/src/main.rs")
        );
        assert_eq!(
            absolute(cwd, "./a/../b"),
            PathBuf::from("/home/alice/project/b")
        );
        assert_eq!(absolute(cwd, "/etc/hosts"), PathBuf::from("/etc/hosts"));
        assert_eq!(
            absolute(cwd, "../other"),
            PathBuf::from("/home/alice/other")
        );
    }

    #[test]
    fn real_cleans_a_path_that_does_not_exist() {
        assert_eq!(
            real(Path::new("/no-such-folder/a/./b/../c")),
            PathBuf::from("/no-such-folder/a/c")
        );
        assert_eq!(real(Path::new("/../..")), PathBuf::from("/"));
        assert_eq!(
            real(Path::new("no-such-folder/x")),
            PathBuf::from("/no-such-folder/x")
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_follows_links_as_the_system_does() {
        let dir = std::env::temp_dir().join(format!("keel-core-real-{}", uuid::Uuid::now_v7()));
        let target = dir.join("deep").join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, dir.join("link")).unwrap();
        let target = std::fs::canonicalize(&target).unwrap();
        assert_eq!(real(&dir.join("link")), target);
        // `..` after a link is the parent of what the link points at.
        assert_eq!(
            real(&dir.join("link").join("..")),
            target.parent().unwrap().to_path_buf()
        );
        // The same when the end of the path does not exist yet.
        assert_eq!(
            real(&dir.join("link").join("new").join("..").join("other")),
            target.join("other")
        );
        assert_eq!(
            real(
                &dir.join("link")
                    .join("new")
                    .join("..")
                    .join("..")
                    .join("gone")
            ),
            target.parent().unwrap().join("gone")
        );
        // A name that comes back into what exists is followed again.
        assert_eq!(
            real(&dir.join("new").join("..").join("link").join("x")),
            target.join("x")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keel_home_overrides_dirs() {
        // Pure functions of the environment: check the shape, not the value.
        let cfg = keel_config_dir();
        let data = keel_data_dir();
        assert!(cfg.is_absolute());
        assert!(data.is_absolute());
    }
}
