//! Making the work tree match a checkpoint.
//!
//! One rule decides every case: a file is overwritten or removed only when the
//! copy taken just before holds it as it is, so that a rewind can always be
//! taken back. What stays because of that is named in the report.

use crate::GitCheckpoints;
use crate::capture::{Captured, State, Target};
use crate::error::Error;
use crate::files::{Rel, cover, path_of};
use crate::folder::{Spot, may_be_made, would_be_repository};
use crate::project::is_project;
use crate::put::{Done, Make, Plan};
use crate::repo::{Commit, Note, blocking, find};
use crate::store::{Blobs, FromChannel};
use crate::walk::Walked;
use keel_core::checkpoint::RewindReport;
use keel_core::ids::CheckpointId;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// One file that differs between the work tree and the checkpoint.
#[derive(Clone, Debug)]
struct Change {
    path: Rel,
    /// git's mode at the checkpoint; `000000` where there was no file.
    then: String,
    object: String,
}

impl GitCheckpoints {
    pub(crate) async fn rewind(&self, id: &str) -> Result<RewindReport, Error> {
        // Looked up before the lock, which would make a repository.
        let target = find(&self.history(None).await?, id)?.clone();
        let this = self.locked().await?;
        let held_then = this.paths_in(&target.tree).await?;
        let note = this.note(&target.id).await?;
        let folders_then = note.folders();
        // keel makes no such copy. Before the undo, so nothing has changed yet.
        if !held_then.iter().all(|p| may_be_made(p)) || !note.is_plain() {
            return Err(Error::Git(
                "the checkpoint's copy is damaged: it has a path that leads elsewhere, into a repository, or further down than keel goes".into(),
            ));
        }
        let made = held_then.iter().chain(&folders_then);
        // In the root itself it is no harm beside a `.git`: git takes that.
        if would_be_repository(made, this.folds_case)
            .is_some_and(|at| !at.is_empty() || !is_project(&this.real_root))
        {
            return Err(Error::Git(
                "the checkpoint's copy is damaged: it would make a repository".into(),
            ));
        }
        let was_there = this.was_there(&target.id).await?;
        let apart = this.set_apart(&target.id, &note)?;
        // What stands now where nothing did goes, so the copy must have it.
        let asked = held_then.union(&note.free()).cloned().collect();
        let now = this.capture_all(&asked, &was_there).await?;
        let short: String = id.chars().take(8).collect();
        let undo = this
            .commit(&format!("before rewind to {short}"), &now)
            .await?;
        let mut done = this
            .put_back(&undo, &target, &now, &was_there, note)
            .await?;
        done.skipped.extend(apart);
        // The files are back: from here on nothing may turn that into an error.
        // What took too long once would again.
        let left = if now.blind {
            this.unseen().await.map(Walked::Done)
        } else {
            this.walk(None).await
        };
        match left {
            Ok(Walked::Done(left)) => {
                done.skipped.extend(
                    left.files
                        .iter()
                        .chain(&left.apart)
                        .chain(&left.unseen)
                        .filter(|p| !held_then.contains(*p) && cover(&was_there, p).is_none())
                        // One line for a folder that was ignored as a whole.
                        .map(|p| cover(&now.ignored, p).unwrap_or(p).clone()),
                );
            }
            Ok(why) => tracing::warn!(?why, "could not look for files the rewind left"),
            Err(e) => tracing::warn!(error = %e, "could not look for files the rewind left"),
        }
        this.forget_refusal();
        let paths = |all: &mut dyn Iterator<Item = &Rel>| -> Vec<PathBuf> {
            all.map(|p| path_of(p)).collect()
        };
        Ok(RewindReport {
            restored: paths(&mut done.restored.iter()),
            removed: paths(&mut done.removed.iter()),
            skipped: paths(&mut done.skipped.iter()),
            undo: Some(CheckpointId(undo.id)),
        })
    }

    async fn put_back(
        &self,
        undo: &Commit,
        target: &Commit,
        now: &State,
        was_there: &BTreeSet<Rel>,
        note: Note,
    ) -> Result<Done, Error> {
        let mut free = note.free();
        let (write, extra): (Vec<Change>, Vec<Change>) = self
            .changes(&undo.tree, &target.tree)
            .await?
            .into_iter()
            .partition(|c| c.then != "000000");
        let mut objects = String::new();
        let mut files = Vec::new();
        for change in write {
            let make = match change.then.as_str() {
                "100644" => Make::File,
                "100755" => Make::Program,
                "120000" => Make::Link,
                other => return Err(Error::Git(format!("a file of mode {other}"))),
            };
            objects.push_str(&change.object);
            objects.push('\n');
            files.push((change.path, make, change.object));
        }
        // A damaged copy shows before any file of the user's is touched.
        let all = objects.clone().into_bytes();
        let said = self.git(&["cat-file", "--batch-check"], all).await?;
        let there = said.stdout.split(|b| *b == b'\n');
        if there
            .filter(|l| l.windows(6).any(|w| w == b" blob "))
            .count()
            != files.len()
        {
            return Err(Error::Git("the checkpoint's copy is damaged".into()));
        }
        let folders = note.folders();
        let plan = Plan {
            root: self.top()?,
            held: now.held.clone(),
            remove: extra
                .into_iter()
                .map(|c| c.path)
                .filter(|p| free.contains(p) || cover(was_there, p).is_none())
                .collect(),
            write: files,
            note,
        };
        let (to, from) = FromChannel::new();
        let work = tokio::task::spawn_blocking(move || plan.carry_out(Blobs::new(from)));
        let call = self.call(&["cat-file", "--batch"], objects.into_bytes());
        // What did not come by the end is named in the report.
        if let Err(e) = self.git.pour(call, to).await {
            tracing::warn!(error = %e, "not all files could be put back");
        }
        let mut done = work.await.map_err(|e| Error::Io(e.to_string()))?;
        // Not the empty folders that were just put back there.
        free.retain(|p| {
            !folders
                .iter()
                .any(|f| f.starts_with(&[p, &b"/"[..]].concat()))
        });
        let mut reader = self.reader()?;
        blocking(move || {
            let left = free
                .into_iter()
                .filter(|p| !matches!(reader.spot(p), Spot::Free));
            done.skipped.extend(left);
            Ok(done)
        })
        .await
    }

    /// The work tree as it is, with every file of `held` in it that is there.
    pub(crate) async fn capture_all(
        &self,
        held: &BTreeSet<Rel>,
        was_there: &BTreeSet<Rel>,
    ) -> Result<State, Error> {
        match self.capture(Some(Target { held, was_there })).await? {
            Captured::Done(state) => Ok(state),
            Captured::Past(limit) => Err(Error::Git(format!(
                "the work tree could not be copied: {limit}"
            ))),
        }
    }

    /// Every path a checkpoint's tree holds.
    pub(crate) async fn paths_in(&self, tree: &str) -> Result<BTreeSet<Rel>, Error> {
        let said = self
            .git(&["ls-tree", "-r", "-z", "--name-only", tree], Vec::new())
            .await?;
        Ok(said.parts().map(<[u8]>::to_vec).collect())
    }

    async fn changes(&self, now: &str, then: &str) -> Result<Vec<Change>, Error> {
        let said = self
            .git(
                &["diff-tree", "-r", "-z", "--raw", "--no-renames", now, then],
                Vec::new(),
            )
            .await?;
        let mut out = Vec::new();
        let mut parts = said.parts();
        // `:mode mode object object status`, then the path.
        while let (Some(head), Some(path)) = (parts.next(), parts.next()) {
            let head = String::from_utf8_lossy(head).into_owned();
            let words: Vec<&str> = head.split(' ').collect();
            let [_, then, _, object, _] = words.as_slice() else {
                return Err(Error::Git(format!("diff-tree printed {head:?}")));
            };
            out.push(Change {
                path: path.to_vec(),
                then: (*then).to_string(),
                object: (*object).to_string(),
            });
        }
        Ok(out)
    }
}
