//! What a subagent left behind. git's status alone does not tell: it passes
//! over a repository inside a tracked folder, files it was told to overlook,
//! and refs. So everything is noted before the subagent starts and compared
//! afterwards.

use crate::git::{GitError, Guarded, QUICK, args, entries, line};
use keel_core::CancellationToken;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Refs that live in the worktree's own git folder and go with it.
const OWN_REFS: [&str; 3] = ["refs/worktree/", "refs/bisect/", "refs/rewritten/"];

/// How things were when the subagent started.
#[derive(Debug)]
pub(crate) struct Before {
    /// The commit the worktree was made from.
    base: String,
    /// Every file with its mode and size.
    files: BTreeMap<PathBuf, (u32, u64)>,
    /// Entries git does not look at (a sparse checkout has some).
    overlooked: BTreeSet<Vec<u8>>,
    /// The stash, which all worktrees of a repository share.
    stashes: Vec<String>,
    refs: BTreeMap<String, String>,
}

/// What is different now.
#[derive(Debug, Default)]
pub(crate) struct Traces {
    /// The work the worktree holds, in a few words; `None` for nothing.
    pub(crate) work: Option<String>,
    /// Entries of the shared stash that were not there before.
    pub(crate) stashed: Vec<String>,
    /// What happened to the refs all worktrees share, one phrase each.
    pub(crate) refs: Vec<String>,
}

impl Before {
    pub(crate) async fn note(
        git: &Guarded,
        top: &Path,
        base: &str,
        cancel: &CancellationToken,
    ) -> Result<Self, GitError> {
        Ok(Self {
            base: base.to_string(),
            files: files(top).await?,
            overlooked: overlooked(git, cancel).await?,
            stashes: stashes(git, cancel).await?,
            refs: refs(git, cancel).await?,
        })
    }

    /// Compare with the worktree at `top` as it is now.
    pub(crate) async fn compare(
        &self,
        git: &Guarded,
        top: &Path,
        cancel: &CancellationToken,
    ) -> Result<Traces, GitError> {
        let mut found = Vec::new();

        let head = line(&git.run(args!["rev-parse", "HEAD"], QUICK, cancel).await?);
        // The log of HEAD also shows a commit made and then left again, which
        // nothing but this worktree may still hold.
        let been = git
            .run(
                args!["reflog", "show", "--format=%H", "HEAD"],
                QUICK,
                cancel,
            )
            .await?;
        let been = String::from_utf8_lossy(&been);
        let been: BTreeSet<&str> = been.lines().chain([head.as_str()]).collect();
        if been.iter().any(|sha| *sha != self.base) {
            found.push("new commits".to_string());
        }
        let (own, shared) = self.moved_refs(&refs(git, cancel).await?, &been);
        if !own.is_empty() {
            found.push(format!("commits under {}", own.join(" and ")));
        }

        let status = git
            .run(
                args![
                    "status",
                    "--porcelain",
                    "-z",
                    "--no-renames",
                    "--untracked-files=normal",
                    "--ignored=traditional",
                    "--ignore-submodules=dirty",
                ],
                QUICK,
                cancel,
            )
            .await?;
        let (ignored, changed): (Vec<&[u8]>, Vec<&[u8]>) =
            entries(&status).partition(|entry| entry.starts_with(b"!!"));
        if !changed.is_empty() {
            found.push(format!("{} changed", count(changed.len(), "path")));
        }
        if !ignored.is_empty() {
            found.push(format!("{} git ignores", count(ignored.len(), "path")));
        }

        let mut hidden = 0;
        for entry in overlooked(git, cancel).await? {
            let there = tokio::fs::symlink_metadata(top.join(os(&entry))).await;
            if there.is_ok() || !self.overlooked.contains(&entry) {
                hidden += 1;
            }
        }
        if hidden > 0 {
            found.push(format!(
                "{} git was told to overlook",
                count(hidden, "path")
            ));
        }
        let mut filled = 0;
        for folder in submodules(git, top, cancel).await? {
            if holds_something(&folder).await {
                filled += 1;
            }
        }
        if filled > 0 {
            found.push(format!("files in {}", count(filled, "submodule")));
        }

        // Last, and only when git saw nothing at all: whatever the reason, a
        // tree with other files in it than before is not as it was.
        if found.is_empty() {
            let now = files(top).await?;
            let gone = self.files.iter().filter(|(k, v)| now.get(*k) != Some(*v));
            let new = now.keys().filter(|k| !self.files.contains_key(*k));
            let differ = gone.count() + new.count();
            if differ > 0 {
                found.push(format!(
                    "{} changed that git does not show",
                    count(differ, "path")
                ));
            }
        }

        let mut stashed = stashes(git, cancel).await?;
        stashed.retain(|sha| !self.stashes.contains(sha));
        Ok(Traces {
            work: (!found.is_empty()).then(|| found.join(", ")),
            stashed,
            refs: shared,
        })
    }

    /// The refs of the worktree's own that now hold a commit HEAD was never
    /// at, by name, and what became of the shared ones.
    fn moved_refs(
        &self,
        now: &BTreeMap<String, String>,
        been: &BTreeSet<&str>,
    ) -> (Vec<String>, Vec<String>) {
        let (mut own, mut shared) = (Vec::new(), Vec::new());
        let names: BTreeSet<&String> = self.refs.keys().chain(now.keys()).collect();
        for name in names {
            let (old, new) = (self.refs.get(name), now.get(name));
            // HEAD and the stash are looked at by themselves.
            if old == new || name == "HEAD" || name == "refs/stash" {
                continue;
            }
            // A name like ORIG_HEAD is the worktree's own as well.
            if !name.starts_with("refs/") || OWN_REFS.iter().any(|own| name.starts_with(own)) {
                if new.is_some_and(|sha| *sha != self.base && !been.contains(sha.as_str())) {
                    own.push(name.clone());
                }
                continue;
            }
            shared.push(match (old, new) {
                (None, Some(new)) => format!("{name} is new ({})", short(new)),
                (Some(old), Some(new)) => {
                    format!("{name} moved from {} to {}", short(old), short(new))
                }
                (old, _) => format!("{name} is gone (was {})", old.map_or("", |sha| short(sha))),
            });
        }
        (own, shared)
    }
}

/// `1 path`, `2 paths`.
pub(crate) fn count(n: usize, thing: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{n} {thing}{s}")
}

/// Enough of a commit's id to name it.
pub(crate) fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

fn os(bytes: &[u8]) -> &OsStr {
    OsStr::from_bytes(bytes)
}

/// The entries marked so that git skips them or assumes them unchanged.
async fn overlooked(
    git: &Guarded,
    cancel: &CancellationToken,
) -> Result<BTreeSet<Vec<u8>>, GitError> {
    let out = git
        .run(args!["ls-files", "-v", "-z"], QUICK, cancel)
        .await?;
    // `H path`: the tag is `S` for skipped, and in lower case for assumed.
    Ok(entries(&out)
        .filter(|entry| entry[0] == b'S' || entry[0].is_ascii_lowercase())
        .filter_map(|entry| entry.get(2..).map(<[u8]>::to_vec))
        .collect())
}

/// The folders of submodules. A new worktree has them empty.
async fn submodules(
    git: &Guarded,
    top: &Path,
    cancel: &CancellationToken,
) -> Result<Vec<PathBuf>, GitError> {
    let out = git
        .run(args!["ls-files", "--stage", "-z"], QUICK, cancel)
        .await?;
    // `160000 <commit> <stage>\t<path>`
    Ok(entries(&out)
        .filter(|entry| entry.starts_with(b"160000 "))
        .filter_map(|entry| entry.splitn(2, |b| *b == b'\t').nth(1))
        .map(|name| top.join(os(name)))
        .collect())
}

async fn stashes(git: &Guarded, cancel: &CancellationToken) -> Result<Vec<String>, GitError> {
    let out = git
        .run(args!["stash", "list", "--format=%H"], QUICK, cancel)
        .await?;
    let out = String::from_utf8_lossy(&out);
    Ok(out.lines().map(str::to_string).collect())
}

/// Every ref by name, those with no folder (`ORIG_HEAD`) too.
async fn refs(
    git: &Guarded,
    cancel: &CancellationToken,
) -> Result<BTreeMap<String, String>, GitError> {
    const FORMAT: &str = "--format=%(objectname) %(refname)";
    let all = args!["for-each-ref", "--include-root-refs", FORMAT];
    let out = match git.run(all, QUICK, cancel).await {
        // The code for an option it does not know: a git before 2.45.
        Err(GitError::Failed {
            code: Some(129), ..
        }) => {
            git.run(args!["for-each-ref", FORMAT], QUICK, cancel)
                .await?
        }
        out => out?,
    };
    Ok(String::from_utf8_lossy(&out)
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(sha, name)| (name.to_string(), sha.to_string()))
        .collect())
}

/// Whether a folder has anything in it. One that is gone has not; one that
/// cannot be read might.
async fn holds_something(folder: &Path) -> bool {
    match tokio::fs::read_dir(folder).await {
        Ok(mut dir) => !matches!(dir.next_entry().await, Ok(None)),
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    }
}

/// Every file under `top` with its mode and size, but for the `.git` at the
/// top. Folders count only by what is in them; no link is followed.
async fn files(top: &Path) -> Result<BTreeMap<PathBuf, (u32, u64)>, GitError> {
    let top = top.to_path_buf();
    let walk = move || {
        let mut found = BTreeMap::new();
        let mut folders = vec![top.clone()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder)? {
                let entry = entry?;
                let path = entry.path();
                let meta = entry.metadata()?;
                if meta.is_dir() {
                    // Even with nothing in it yet, a repository is something.
                    if entry.file_name() == ".git" && folder != top {
                        found.insert(path, (meta.mode(), 0));
                    } else {
                        folders.push(path);
                    }
                } else if folder != top || entry.file_name() != ".git" {
                    found.insert(path, (meta.mode(), meta.size()));
                }
            }
        }
        Ok(found)
    };
    tokio::task::spawn_blocking(walk)
        .await
        .unwrap_or_else(|e| Err(io::Error::other(e)))
        .map_err(GitError::Look)
}
