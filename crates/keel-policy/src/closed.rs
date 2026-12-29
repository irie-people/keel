//! Files that grant power. A command or an edit that can write one can give
//! itself a hook or a rule, so they are closed whatever the rules say.

use crate::RulePolicy;
use crate::paths::{PathPattern, real_path};
use std::path::{Path, PathBuf};

/// The same files [`grants`] names, as expressions a sandbox profile holds.
const GRANTING: &[&str] = &[
    // `.git` itself (a file in a worktree, naming the folder), and what in the
    // repository, or one kept inside it, says what runs or where that is said.
    "/[.]git$",
    "/[.]git/(.*/)?(hooks|config([.][^/]*)?|commondir|gitdir)(/.*)?$",
    "/[.](claude|keel)(/.*)?$",
];

/// The same names under a git folder that is not called `.git`.
const INSIDE_GIT: &str = "/(.*/)?(hooks|config([.][^/]*)?|commondir|gitdir)(/.*)?$";

/// A name as the disk compares it: capitals do not count, and neither do the
/// letters it folds onto others (a long s is an s).
fn folded(path: &Path) -> Vec<String> {
    path.components()
        .map(|c| {
            let name = c.as_os_str().to_string_lossy();
            name.to_uppercase().to_lowercase()
        })
        .collect()
}

/// Files that run by themselves later or decide what may: git's hooks and
/// config, and the settings of keel and Claude Code.
pub(crate) fn grants(path: &Path) -> bool {
    let names = folded(path);
    let runs = |n: &String| {
        matches!(n.as_str(), "hooks" | "config" | "commondir" | "gitdir")
            || n.starts_with("config.")
    };
    names.iter().any(|n| n == ".claude" || n == ".keel")
        || names.iter().position(|n| n == ".git").is_some_and(|at| {
            let below = &names[at + 1..];
            below.is_empty() || below.iter().any(runs)
        })
}

/// The git folders of the repository `cwd` is in: the one its `.git` is or
/// names, and the one that shares with it through `commondir`.
fn git_folders(cwd: &Path) -> Vec<PathBuf> {
    let Some(dot) = cwd.ancestors().map(|d| d.join(".git")).find(|p| p.exists()) else {
        return Vec::new();
    };
    let read = |file: &Path| std::fs::read_to_string(file).ok();
    let own = if dot.is_dir() {
        Some(dot)
    } else {
        read(&dot).and_then(|text| {
            let named = text.trim().strip_prefix("gitdir:")?.trim();
            Some(real_path(&dot.parent()?.join(named)))
        })
    };
    let Some(own) = own else {
        return Vec::new();
    };
    let shared = read(&own.join("commondir")).map(|text| real_path(&own.join(text.trim())));
    std::iter::once(own).chain(shared).collect()
}

impl RulePolicy {
    /// Close `files` too: settings and MCP files the host was given, which
    /// may lie anywhere. A relative one starts from [`RulePolicy::in_dir`]'s
    /// folder. A sandbox takes [`RulePolicy::unwritable`] after this.
    pub fn closing(mut self, files: Vec<PathBuf>) -> Self {
        self.closing.extend(files);
        self
    }

    /// keel's config folder and the host's files, absolute.
    fn closed_paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        std::iter::once(&self.config_dir)
            .chain(&self.closing)
            .map(|p| keel_core::util::absolute(&self.cwd, &p.to_string_lossy()))
    }

    pub(crate) fn closed_sources(&self) -> Vec<String> {
        let mut out: Vec<String> = GRANTING.iter().map(|s| s.to_string()).collect();
        for path in self.closed_paths() {
            // An escaped literal always compiles.
            if let Ok(pattern) = PathPattern::literal(&path) {
                out.extend(pattern.sources().iter().cloned());
            }
        }
        for folder in git_folders(&keel_core::util::absolute(&self.cwd, "")) {
            if let Ok(pattern) = PathPattern::literal(&folder) {
                out.extend(pattern.sources().iter().filter_map(|s| {
                    let folder = s.strip_suffix("(/.*)?$")?;
                    Some(format!("{folder}{INSIDE_GIT}"))
                }));
            }
        }
        out
    }

    /// Whether a change to `path` from work in `cwd` must be asked about: it
    /// grants power, or it is anything at all inside git's own folders.
    pub(crate) fn closed_to_writes(&self, path: &Path, cwd: &Path) -> bool {
        let real = real_path(path);
        let in_git = |p: &Path| folded(p).iter().any(|n| n == ".git");
        self.grants_power(path)
            || in_git(path)
            || in_git(&real)
            || git_folders(cwd)
                .iter()
                .any(|folder| PathPattern::literal(folder).map_or(true, |f| f.matches(path)))
    }

    /// Whether `folder` has one of the closed paths somewhere inside it.
    pub(crate) fn holds_closed(&self, folder: &Path) -> bool {
        let folder = real_path(folder);
        self.closed_paths()
            .any(|c| real_path(&c).starts_with(&folder))
    }

    /// Whether changing `path`, or what it links to, changes what may run.
    pub(crate) fn grants_power(&self, path: &Path) -> bool {
        grants(path)
            || grants(&real_path(path))
            || self
                .closed_paths()
                // One that cannot be judged is treated as closed.
                .any(|c| PathPattern::literal(&c).map_or(true, |p| p.matches(path)))
    }
}
