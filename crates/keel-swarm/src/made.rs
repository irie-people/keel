//! What keel made, noted so that it can be told from what is there later.
//!
//! A subagent can move its worktree away, put a link or another folder in its
//! place, and write in its git folder. So before keel runs git on the way
//! out, or removes anything, all of this must be as it was.

use crate::git::GitError;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The files in a worktree's git folder that say where its files, its refs
/// and its config are.
const LEADS: [&str; 3] = ["gitdir", "commondir", "config.worktree"];

/// A folder by its identity, not just its name.
#[derive(Clone, Debug)]
pub(crate) struct Folder {
    path: PathBuf,
    /// Where the path led, links followed.
    real: PathBuf,
    id: (u64, u64),
}

impl Folder {
    pub(crate) async fn note(path: &Path) -> io::Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
            real: tokio::fs::canonicalize(path).await?,
            id: identity(path).await?,
        })
    }

    /// Whether the very same folder is there, reached the same way.
    pub(crate) async fn is_same(&self) -> bool {
        let real = tokio::fs::canonicalize(&self.path).await;
        let id = identity(&self.path).await;
        real.is_ok_and(|real| real == self.real) && id.is_ok_and(|id| id == self.id)
    }
}

/// The device and number of a real folder; an error for a link to one.
async fn identity(path: &Path) -> io::Result<(u64, u64)> {
    let meta = tokio::fs::symlink_metadata(path).await?;
    if meta.is_dir() {
        Ok((meta.dev(), meta.ino()))
    } else {
        Err(io::Error::other("not a folder"))
    }
}

/// A finished worktree.
#[derive(Debug)]
pub(crate) struct Made {
    top: Folder,
    git_dir: Folder,
    link: Option<Vec<u8>>,
    leads: Vec<Option<Vec<u8>>>,
}

/// What is not as keel made it, in words for the parent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Changed {
    /// Only the `.git` file in the worktree. Its git folder can be trusted.
    Link(String),
    /// Something that decides which folder is meant, or which config is read.
    Lead(String),
}

impl Made {
    pub(crate) async fn note(top: &Folder, git_dir: &Path) -> Result<Self, GitError> {
        let note = async {
            let git_dir = Folder::note(git_dir).await?;
            Ok::<_, io::Error>(Self {
                link: contents(&top.path.join(".git")).await?,
                leads: leads(&git_dir.path).await?,
                top: top.clone(),
                git_dir,
            })
        };
        note.await.map_err(GitError::Folder)
    }

    /// The first thing that is not as it was; `None` when all is.
    pub(crate) async fn changed(&self) -> Option<Changed> {
        let lead = |what: String| Some(Changed::Lead(what));
        if !self.top.is_same().await {
            return lead("its folder is not the one keel made".to_string());
        }
        if !self.git_dir.is_same().await {
            return lead("its git folder is not the one keel made".to_string());
        }
        match leads(&self.git_dir.path).await {
            Ok(now) if now == self.leads => {}
            Ok(now) => {
                let changed: Vec<&str> = LEADS
                    .into_iter()
                    .zip(now.iter().zip(&self.leads))
                    .filter(|(_, (now, before))| now != before)
                    .map(|(name, _)| name)
                    .collect();
                return lead(format!(
                    "{} was changed in its git folder",
                    changed.join(" and ")
                ));
            }
            Err(e) => return lead(format!("its git folder could not be read: {e}")),
        }
        match contents(&self.top.path.join(".git")).await {
            Ok(link) if link == self.link => None,
            _ => Some(Changed::Link(
                "its .git file was changed, so keel did not check what is in it".to_string(),
            )),
        }
    }
}

async fn leads(git_dir: &Path) -> io::Result<Vec<Option<Vec<u8>>>> {
    let mut all = Vec::new();
    for name in LEADS {
        all.push(contents(&git_dir.join(name)).await?);
    }
    Ok(all)
}

/// A file's bytes; `None` when there is no such file. Anything but a plain
/// file is an error.
async fn contents(file: &Path) -> io::Result<Option<Vec<u8>>> {
    match tokio::fs::symlink_metadata(file).await {
        Ok(meta) if meta.is_file() => tokio::fs::read(file).await.map(Some),
        Ok(_) => Err(io::Error::other(format!(
            "{} is not a plain file",
            file.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
