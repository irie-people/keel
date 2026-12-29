//! keel's own repository: its lock, its layout, and the chain of commits that
//! are the checkpoints.

use crate::GitCheckpoints;
use crate::capture::State;
use crate::error::Error;
use crate::files::{Rel, cover, nul_list};
use crate::folder::{Folder, Reader, is_repository_name, may_be_made, parts, split};
use crate::git::{Answer, Call};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{DirBuilder, TryLockError};
use std::io::Read;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// The one ref. Each checkpoint is a commit on it, the last one's child, so
/// their order is the chain's and needs no clock.
const REF: &str = "refs/keel/checkpoints";
/// The index a tree is made in. It is empty before and removed after.
pub(crate) const INDEX: &str = "index";
const LOCK: &str = "keel.lock";
/// How long to wait for another session, and how often to ask.
const LOCK_LIMIT: Duration = Duration::from_secs(30);
const LOCK_PAUSE: Duration = Duration::from_millis(25);
/// A file for each checkpoint, with what the project ignored then. Not in the
/// commit: a checkpoint given again for an unchanged work tree adds to it.
const IGNORED: &str = "ignored";

/// Turns off every attribute that makes git store or write something other
/// than a file's own bytes, or hide a change from a diff. This file outranks any `.gitattributes`.
const ATTRIBUTES: &str = "* -text !eol !crlf !ident !filter !working-tree-encoding !diff\n";

/// What a commit's message holds after its first line, which is the label.
/// Paths are in hex, since a file name need not be text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Note {
    /// What was there and could not be copied. A rewind must not take it for
    /// files made later.
    left_out: Vec<String>,
    /// The permissions most files, most programs and most folders had. git
    /// itself keeps only whether a file can be run.
    usual: [u32; 3],
    /// Those that had others.
    odd: BTreeMap<String, u32>,
    /// Empty folders that stood where the rewind puts a file.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    folders: Vec<String>,
    /// Where no file stood and the rewind puts one. Stronger than a folder in
    /// `left_out` that the place is in: undoing the rewind takes that file away.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    free: Vec<String>,
}

fn paths(hex: &[String]) -> BTreeSet<Rel> {
    hex.iter().filter_map(|p| hex::decode(p).ok()).collect()
}

/// Which of the usual permissions a path goes by.
fn kind(path: &[u8], can_run: bool) -> usize {
    match (path.ends_with(b"/"), can_run) {
        (true, _) => 2,
        (false, true) => 1,
        (false, false) => 0,
    }
}

impl Note {
    pub fn new(
        left_out: &BTreeSet<Rel>,
        folders: &BTreeSet<Rel>,
        free: &BTreeSet<Rel>,
        modes: BTreeMap<Rel, u32>,
    ) -> Self {
        let mut counts: [BTreeMap<u32, usize>; 3] = Default::default();
        let kind = |path: &Rel, mode: u32| kind(path, mode & 0o100 != 0);
        for (path, mode) in &modes {
            *counts[kind(path, *mode)].entry(*mode).or_default() += 1;
        }
        let usual = counts.map(|c| c.into_iter().max_by_key(|(_, n)| *n).map_or(0, |(m, _)| m));
        Self {
            left_out: left_out.iter().map(hex::encode).collect(),
            odd: modes
                .into_iter()
                .filter(|(path, mode)| usual[kind(path, *mode)] != *mode)
                .map(|(path, mode)| (hex::encode(path), mode))
                .collect(),
            usual,
            folders: folders.iter().map(hex::encode).collect(),
            free: free.iter().map(hex::encode).collect(),
        }
    }

    pub fn left_out(&self) -> BTreeSet<Rel> {
        paths(&self.left_out)
    }

    pub fn folders(&self) -> BTreeSet<Rel> {
        paths(&self.folders)
    }

    pub fn free(&self) -> BTreeSet<Rel> {
        paths(&self.free)
    }

    /// Whether every path in it is one that keel would have written there.
    /// Repositories are among what is left out, and a rewind makes none of that.
    pub fn is_plain(&self) -> bool {
        let mut made = self.folders().into_iter().chain(self.free());
        made.all(|p| may_be_made(&p)) && self.left_out().iter().all(|p| parts(p).is_ok())
    }

    /// The permissions `path` had.
    pub fn mode(&self, path: &[u8], can_run: bool) -> u32 {
        let kind = kind(path, can_run);
        let known = self.odd.get(&hex::encode(path)).copied();
        match known.unwrap_or(self.usual[kind]) {
            0 if known.is_none() => [0o644, 0o755, 0o755][kind],
            mode => mode,
        }
    }
}

/// One checkpoint.
#[derive(Clone, Debug)]
pub(crate) struct Commit {
    pub id: String,
    pub tree: String,
    pub label: String,
}

/// Find a checkpoint by its whole id.
pub(crate) fn find<'a>(history: &'a [Commit], id: &str) -> Result<&'a Commit, Error> {
    history
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| Error::NotFound(id.to_string()))
}

impl GitCheckpoints {
    /// This, holding the lock: it is let go when the answer is dropped and no
    /// git it started runs any more, however this process ends. Makes the
    /// repository when it is not there yet.
    pub(crate) async fn locked(&self) -> Result<Self, Error> {
        if !self.real_root.is_dir() {
            return Err(Error::Io(format!(
                "{} is not a folder",
                self.root.display()
            )));
        }
        if !self.exists() {
            // Before anything is made: without git nothing should be. There is
            // no folder of keel's yet, and the project's is none of git's.
            self.git.probe(Path::new("/")).await?;
        }
        // The copies hold whatever the project holds: for this user only.
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.repo)?;
        let repo = Folder::open(&self.repo)?;
        let lock = repo.lock_file(LOCK)?;
        let deadline = Instant::now() + LOCK_LIMIT;
        // Asked for again and again rather than waited for: a thread that
        // waits cannot be told to stop, and would keep keel from ending.
        while let Err(e) = lock.try_lock() {
            match e {
                TryLockError::WouldBlock if Instant::now() < deadline => {
                    tokio::time::sleep(LOCK_PAUSE).await;
                }
                TryLockError::WouldBlock => {
                    return Err(Error::Io(
                        "another session is still at work on this folder's checkpoints".into(),
                    ));
                }
                TryLockError::Error(e) => return Err(e.into()),
            }
        }
        // Whoever holds keel's lock is alone here, so a lock of git's own was
        // left by one that was killed.
        for stale in ["config.lock".to_string(), format!("{REF}.lock")] {
            repo.clear(&stale)?;
        }
        if !self.exists() {
            self.git.settle()?;
            self.git.init().await?;
        }
        self.write_own("info", "attributes", ATTRIBUTES.as_bytes())?;
        let mut held = self.clone();
        held.git.lock = Some(Arc::new(lock));
        let top = Folder::open(&self.real_root)?;
        // Only a guess when no name there can tell.
        held.folds_case = folds_case(&top)?.unwrap_or_else(|| repo.look(b"CoNfIg").is_ok());
        held.top = Some(Arc::new(top));
        Ok(held)
    }

    /// The project's folder, held open since the lock was taken.
    pub(crate) fn top(&self) -> Result<Arc<Folder>, Error> {
        let top = self.top.clone();
        top.ok_or_else(|| Error::Io("the work tree is not open".into()))
    }

    pub(crate) fn reader(&self) -> Result<Reader, Error> {
        Ok(Reader::new(self.top()?))
    }

    /// Write a file in a folder of keel's repository, whole or not at all.
    pub(crate) fn write_own(&self, folder: &str, name: &str, content: &[u8]) -> Result<(), Error> {
        let repo = Folder::open(&self.repo)?;
        let folder = match repo.enter(folder.as_bytes()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => repo.make(folder.as_bytes())?,
            other => other?,
        };
        Ok(folder.write_if_other(name, content)?)
    }

    /// Read a file of keel's own; `None` when there is none.
    pub(crate) fn read_own(&self, rel: &str) -> Result<Option<Vec<u8>>, Error> {
        let (folder, name) = split(rel.as_bytes());
        match Folder::open(&self.repo)?.reach(folder)?.read(name) {
            Ok(mut file) => {
                let mut all = Vec::new();
                file.read_to_end(&mut all)?;
                Ok(Some(all))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub(crate) fn clear_own(&self, rel: &str) -> Result<(), Error> {
        Ok(Folder::open(&self.repo)?.clear(rel)?)
    }

    /// Whether the repository was made, wholly.
    pub(crate) fn exists(&self) -> bool {
        ["HEAD", "config", "objects", "refs"]
            .iter()
            .all(|part| self.repo.join(part).exists())
    }

    /// Run git in keel's own repository, away from the project.
    pub(crate) async fn git(&self, args: &[&str], stdin: Vec<u8>) -> Result<Answer, Error> {
        self.git.run(self.call(args, stdin)).await
    }

    pub(crate) fn call<'a>(&'a self, args: &[&'a str], stdin: Vec<u8>) -> Call<'a> {
        Call {
            index: INDEX,
            args: args.iter().copied().map(OsStr::new).collect(),
            stdin,
        }
    }

    /// The checkpoints, newest first; at most `limit` of them.
    pub(crate) async fn history(&self, limit: Option<usize>) -> Result<Vec<Commit>, Error> {
        if !self.exists() || !self.real_root.is_dir() {
            return Ok(Vec::new());
        }
        let known = self
            .git
            .ask(self.call(&["rev-parse", "--quiet", "--verify", REF], Vec::new()))
            .await?;
        if !known.ok() {
            if self.repo.join(REF).exists() {
                tracing::warn!("the list of checkpoints is damaged; a new one is started");
            }
            return Ok(Vec::new());
        }
        let count = limit.map_or_else(|| "-1".to_string(), |n| n.to_string());
        let said = self
            .git(
                &[
                    "log",
                    "-z",
                    "--format=%H%x00%T%x00%s",
                    "--max-count",
                    &count,
                    REF,
                    "--",
                ],
                Vec::new(),
            )
            .await?;
        let parts: Vec<&[u8]> = said.stdout.split(|b| *b == 0).collect();
        Ok(parts
            .as_chunks::<3>()
            .0
            .iter()
            .map(|[id, tree, label]| Commit {
                id: String::from_utf8_lossy(id).into_owned(),
                tree: String::from_utf8_lossy(tree).into_owned(),
                label: serde_json::from_slice(label).unwrap_or_default(),
            })
            .collect())
    }

    /// What a checkpoint says beside its tree.
    pub(crate) async fn note(&self, id: &str) -> Result<Note, Error> {
        let args = ["log", "--max-count=1", "--format=%b", id, "--"];
        let said = self.git(&args, Vec::new()).await?;
        serde_json::from_slice(&said.stdout)
            .map_err(|e| Error::Git(format!("the note of checkpoint {id} is damaged: {e}")))
    }

    /// Everything that was there at a checkpoint and is not in its tree.
    pub(crate) async fn was_there(&self, id: &str) -> Result<BTreeSet<Rel>, Error> {
        let mut all = self.note(id).await?.left_out();
        all.extend(self.ignored_at(id)?);
        Ok(all)
    }

    /// The folders a checkpoint has nothing of although the project does not
    /// ignore them. A rewind to it names each, or it would seem that all in
    /// them was put back. Not those of a version control's own name: no one
    /// takes what is in them for the project's.
    pub(crate) fn set_apart(&self, id: &str, note: &Note) -> Result<BTreeSet<Rel>, Error> {
        let ignored = self.ignored_at(id)?;
        let mut all = note.left_out();
        all.retain(|p| {
            p.ends_with(b"/") && !is_repository_name(split(p).1) && cover(&ignored, p).is_none()
        });
        Ok(all)
    }

    fn ignored_at(&self, id: &str) -> Result<BTreeSet<Rel>, Error> {
        let text = self
            .read_own(&format!("{IGNORED}/{id}"))?
            .ok_or_else(|| Error::Io(format!("what checkpoint {id} ignored is not known")))?;
        let paths = text.split(|b| *b == 0).filter(|p| !p.is_empty());
        Ok(paths.map(<[u8]>::to_vec).collect())
    }

    /// Make a checkpoint of `state`, or give the last one again when nothing
    /// changed since. Needs the lock.
    pub(crate) async fn commit(&self, label: &str, state: &State) -> Result<Commit, Error> {
        let last = self.history(Some(1)).await?.pop();
        if let Some(last) = &last
            && last.tree == state.tree
            && self.note(&last.id).await? == state.note
        {
            let mut all = self.ignored_at(&last.id)?;
            all.extend(state.ignored.iter().cloned());
            self.write_own(IGNORED, &last.id, &nul_list(&all))?;
            return Ok(last.clone());
        }
        // In JSON the label is one line, whatever it holds.
        let json = |e: serde_json::Error| Error::Io(e.to_string());
        let mut message = serde_json::to_vec(label).map_err(json)?;
        message.extend_from_slice(b"\n\n");
        message.extend(serde_json::to_vec(&state.note).map_err(json)?);
        if last.is_none() {
            // Either there is none, or a crash left it unreadable.
            self.clear_own(REF)?;
        }
        let parent = last.map(|c| c.id).unwrap_or_default();
        let mut args = vec!["commit-tree", state.tree.as_str()];
        if !parent.is_empty() {
            args.extend(["-p", parent.as_str()]);
        }
        let id = self.git(&args, message).await?.line();
        self.write_own(IGNORED, &id, &nul_list(&state.ignored))?;
        // An empty old value means the ref must not exist yet.
        self.git(&["update-ref", REF, &id, &parent], Vec::new())
            .await?;
        Ok(Commit {
            id,
            tree: state.tree.clone(),
            label: label.to_string(),
        })
    }

    /// The changes from one tree to another, for a person to read.
    pub(crate) async fn patch(&self, from: &str, to: &str) -> Result<String, Error> {
        let said = self
            .git(
                &[
                    "diff-tree",
                    "-r",
                    "-M",
                    "--stat=100",
                    "--summary",
                    "--patch",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    from,
                    to,
                ],
                Vec::new(),
            )
            .await?;
        Ok(String::from_utf8_lossy(&said.stdout).into_owned())
    }
}

/// Run file work off the async threads.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|e| Err(Error::Io(e.to_string())))
}

/// Whether two names of the project that differ only in case are one, as its
/// own names tell; `None` when there is no name to tell by.
fn folds_case(top: &Folder) -> Result<Option<bool>, Error> {
    let names: BTreeSet<Rel> = top.names()?.into_iter().map(|(name, _)| name).collect();
    for name in &names {
        let other: Rel = name
            .iter()
            .map(|b| match b {
                b'a'..=b'z' => b.to_ascii_uppercase(),
                _ => b.to_ascii_lowercase(),
            })
            .collect();
        if other != *name {
            return Ok(Some(!names.contains(&other) && top.look(&other).is_ok()));
        }
    }
    Ok(None)
}
