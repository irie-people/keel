//! keel-checkpoint: the files as they were, so a turn can be undone.
//!
//! [`GitCheckpoints`] is keel's [`Checkpointer`]. It keeps copies of a work
//! tree in a git repository of keel's own, under keel's state directory and
//! never inside the project: the user's own `.git`, index, branches and stash
//! are never changed. keel lists the project's files itself; git never reads the
//! project, and only stores what keel gives it.
//!
//! - `git` runs the program, shut off from the machine's and the user's git.
//! - `repo` is keel's repository: its lock, its layout and its commits.
//! - `folder` is every way keel reaches a file: from an open folder, never
//!   through a link.
//! - `project` finds the project the work tree is part of, `rules` reads its
//!   ignore rules, and `walk` lists the work tree by them.
//! - `capture` turns the work tree as it stands into a git tree; `store` passes
//!   what the files hold to git and back.
//! - `rewind` decides how to make it match an earlier one; `put` does it.
#![forbid(unsafe_code)]

#[cfg(test)]
mod as_git;
mod capture;
mod error;
mod files;
mod folder;
mod git;
mod project;
mod put;
mod repo;
mod rewind;
mod rules;
mod store;
mod walk;

use capture::Captured;
use error::Error;
use folder::Folder;
use git::Git;
use keel_core::async_trait;
use keel_core::checkpoint::{CheckpointError, Checkpointer, RewindReport};
use keel_core::config::CheckpointConfig;
use keel_core::ids::CheckpointId;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

/// The checkpoints of one work tree.
#[derive(Clone, Debug)]
pub struct GitCheckpoints {
    /// keel's repository for this work tree.
    repo: PathBuf,
    /// The work tree as the caller named it.
    root: PathBuf,
    /// The same folder with its links followed, which every session agrees on.
    real_root: PathBuf,
    state_dir: PathBuf,
    config: CheckpointConfig,
    git: Git,
    /// The work tree's folder, held open for as long as the lock is held.
    top: Option<Arc<Folder>>,
    /// Whether names in it differ by more than case. Known with the lock too.
    folds_case: bool,
    /// How long listing the work tree may take.
    walk_limit: Duration,
    /// Whether the missing `git` program was already reported.
    warned: Arc<AtomicBool>,
}

impl GitCheckpoints {
    /// The checkpoints of the work tree `root`, kept under
    /// `<state_dir>/checkpoints/<a hash of root>`. Nothing is created until
    /// the first checkpoint is taken.
    pub fn new(state_dir: &Path, root: &Path, config: &CheckpointConfig) -> Self {
        let real_root = keel_core::util::real(root);
        let state_dir = absolute(state_dir);
        let hash = hex::encode(Sha256::digest(real_root.as_os_str().as_bytes()));
        let repo = state_dir.join("checkpoints").join(&hash[..32]);
        Self {
            git: Git::new(OsStr::new("git"), &repo),
            repo,
            root: root.to_path_buf(),
            real_root,
            state_dir,
            config: config.clone(),
            top: None,
            folds_case: false,
            walk_limit: walk::WALK_LIMIT,
            warned: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Where this work tree's checkpoints are kept.
    pub fn repo(&self) -> &Path {
        &self.repo
    }

    /// The work tree these checkpoints cover.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The checkpoints taken so far, oldest first, each with its label.
    pub async fn list(&self) -> Result<Vec<(CheckpointId, String)>, CheckpointError> {
        let mut all = self.history(None).await?;
        all.reverse();
        Ok(all
            .into_iter()
            .map(|c| (CheckpointId(c.id), c.label))
            .collect())
    }

    async fn take_now(&self, label: &str) -> Result<Option<CheckpointId>, Error> {
        if self.is_refused() {
            return Ok(None);
        }
        if project::is_inside_git_dir(&self.real_root) {
            self.refuse("it holds a repository's own files", Duration::ZERO);
            return Ok(None);
        }
        let this = self.locked().await?;
        let state = match this.capture(None).await? {
            Captured::Done(state) => state,
            Captured::Past(limit) => {
                self.refuse(&limit.to_string(), limit.pause());
                return Ok(None);
            }
        };
        this.forget_refusal();
        let taken = this.commit(label, &state).await?;
        Ok(Some(CheckpointId(taken.id)))
    }

    async fn diff_now(&self, from: &str, to: Option<&str>) -> Result<String, Error> {
        let history = self.history(None).await?;
        let from = repo::find(&history, from)?;
        if let Some(to) = to {
            return self
                .patch(&from.tree, &repo::find(&history, to)?.tree)
                .await;
        }
        let this = self.locked().await?;
        let mut held = this.paths_in(&from.tree).await?;
        held.extend(this.note(&from.id).await?.free());
        let was_there = this.was_there(&from.id).await?;
        let now = this.capture_all(&held, &was_there).await?;
        let patch = this.patch(&from.tree, &now.tree).await?;
        let left_out = now.note.left_out();
        let mut unseen = left_out
            .iter()
            .filter(|p| files::cover(&was_there, p).is_none())
            .peekable();
        if unseen.peek().is_none() {
            return Ok(patch);
        }
        Ok(format!("Not compared: {}\n\n{patch}", files::names(unseen)))
    }

    /// What a refusal holds for: this folder under these limits.
    fn refusal(&self) -> Refusal {
        let c = &self.config;
        (self.repo.clone(), c.max_files, c.max_total_mb)
    }

    /// Remember that this folder cannot be covered, and look no more for so
    /// long. No refusal is for good: what was too much may be ignored by then,
    /// or gone. The same reason is given only once.
    fn refuse(&self, why: &str, pause: Duration) {
        let now = (why.to_string(), Instant::now() + pause);
        let before = refused().insert(self.refusal(), now);
        if before.is_none_or(|(said, _)| said != why) {
            tracing::warn!("this folder is not checkpointed: {why}");
        }
    }

    fn is_refused(&self) -> bool {
        let all = refused();
        let known = all.get(&self.refusal());
        known.is_some_and(|(_, until)| Instant::now() < *until)
    }

    fn forget_refusal(&self) {
        refused().remove(&self.refusal());
    }
}

type Refusal = (PathBuf, usize, u64);
type Refused = BTreeMap<Refusal, (String, Instant)>;

/// The folders that are not covered: why, and until when nobody looks again.
fn refused() -> MutexGuard<'static, Refused> {
    static REFUSED: Mutex<Refused> = Mutex::new(BTreeMap::new());
    REFUSED.lock().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait]
impl Checkpointer for GitCheckpoints {
    fn enabled(&self) -> bool {
        self.config.enabled
    }

    async fn take(&self, label: &str) -> Result<Option<CheckpointId>, CheckpointError> {
        if !self.config.enabled {
            return Ok(None);
        }
        let (this, label) = (self.clone(), label.to_string());
        match to_the_end(async move { this.take_now(&label).await }).await {
            Err(Error::NoGit) => {
                if !self.warned.swap(true, Ordering::Relaxed) {
                    tracing::warn!("no git program found: this session keeps no checkpoints");
                }
                Ok(None)
            }
            other => Ok(other?),
        }
    }

    async fn restore(&self, id: &CheckpointId) -> Result<RewindReport, CheckpointError> {
        let (this, id) = (self.clone(), id.0.clone());
        Ok(to_the_end(async move { this.rewind(&id).await }).await?)
    }

    async fn diff(
        &self,
        from: &CheckpointId,
        to: Option<&CheckpointId>,
    ) -> Result<String, CheckpointError> {
        Ok(self.diff_now(&from.0, to.map(|t| t.0.as_str())).await?)
    }
}

/// Run `work` as a task of its own, so that a caller that stops waiting (the
/// user pressed Escape) cannot leave a work tree half put back.
async fn to_the_end<T: Send + 'static>(
    work: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> Result<T, Error> {
    tokio::spawn(work)
        .await
        .unwrap_or_else(|e| Err(Error::Io(e.to_string())))
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use capture::Limit;

    fn without_git(state: &Path, root: &Path) -> GitCheckpoints {
        let mut cp = GitCheckpoints::new(state, root, &CheckpointConfig::default());
        cp.git = Git::new(OsStr::new("keel-test-no-such-program"), &cp.repo);
        cp
    }

    #[test]
    fn a_folder_made_later_behind_a_link_keeps_its_repository() {
        let dir = tempfile::tempdir().unwrap();
        let (state, real) = (dir.path().join("state"), dir.path().join("real"));
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, dir.path().join("link")).unwrap();
        let root = dir.path().join("link/work");
        let config = CheckpointConfig::default();
        let before = GitCheckpoints::new(&state, &root, &config);
        std::fs::create_dir(&root).unwrap();
        let after = GitCheckpoints::new(&state, &root, &config);
        assert_eq!(before.repo(), after.repo());
    }

    #[tokio::test]
    async fn without_a_git_program_there_are_no_checkpoints_and_no_error() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = (dir.path().join("state"), dir.path().join("work"));
        std::fs::create_dir(&root).unwrap();
        let cp = without_git(&state, &root);
        assert_eq!(cp.take("one").await, Ok(None));
        assert!(cp.warned.load(Ordering::Relaxed), "it said so");
        assert_eq!(cp.take("two").await, Ok(None));
        assert!(!state.exists(), "and left nothing behind");
    }

    /// A busy machine is enough for that, so it is tried again later.
    #[tokio::test]
    async fn a_listing_that_takes_too_long_is_not_held_against_the_folder_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = (dir.path().join("state"), dir.path().join("work"));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a"), "a").unwrap();
        let cp = GitCheckpoints::new(&state, &root, &CheckpointConfig::default());
        let one = cp.take("one").await.unwrap().unwrap();
        let mut slow = cp.clone();
        slow.walk_limit = Duration::ZERO;
        assert_eq!(slow.take("two").await, Ok(None));
        tokio::time::pause();
        assert!(cp.is_refused(), "not again before the next write");
        tokio::time::advance(capture::AGAIN).await;
        tokio::time::resume();
        assert_eq!(cp.take("three").await, Ok(Some(one)));
    }

    /// Neither is a size, which is found out only once every file was looked at.
    #[tokio::test]
    async fn no_refusal_is_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = (dir.path().join("state"), dir.path().join("work"));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("large"), vec![0; 700 * 1024]).unwrap();
        std::fs::write(root.join("other"), vec![0; 700 * 1024]).unwrap();
        let config = CheckpointConfig {
            max_total_mb: 1,
            ..CheckpointConfig::default()
        };
        let cp = GitCheckpoints::new(&state, &root, &config);
        assert_eq!(cp.take("one").await, Ok(None));
        std::fs::remove_file(root.join("large")).unwrap();
        assert_eq!(cp.take("two").await, Ok(None), "not yet");
        tokio::time::pause();
        tokio::time::advance(capture::AGAIN).await;
        tokio::time::resume();
        assert!(cp.take("three").await.unwrap().is_some());
        for limit in [Limit::Files(1), Limit::LeftOut] {
            cp.refuse(&limit.to_string(), limit.pause());
            assert!(!cp.is_refused(), "{limit:?}");
        }
    }

    /// Whatever holds the listing up, the files a checkpoint holds can be put back.
    #[tokio::test]
    async fn a_listing_that_takes_too_long_does_not_stop_a_rewind() {
        let dir = tempfile::tempdir().unwrap();
        let (state, root) = (dir.path().join("state"), dir.path().join("work"));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        for file in ["edited", "sub/gone"] {
            std::fs::write(root.join(file), "before").unwrap();
        }
        let cp = GitCheckpoints::new(&state, &root, &CheckpointConfig::default());
        let one = cp.take("one").await.unwrap().unwrap();
        std::fs::write(root.join("edited"), "after").unwrap();
        std::fs::remove_file(root.join("sub/gone")).unwrap();
        std::fs::write(root.join("new"), "the turn's").unwrap();
        let mut slow = cp.clone();
        slow.walk_limit = Duration::ZERO;
        let report = slow.restore(&one).await.unwrap();
        let read = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
        assert_eq!(
            (read("edited"), read("sub/gone")),
            ("before".into(), "before".into())
        );
        assert_eq!(report.restored.len(), 2, "{report:?}");
        // Nobody could say whether it should have been ignored.
        assert_eq!(read("new"), "the turn's");
        assert!(report.skipped.contains(&PathBuf::from("new")), "{report:?}");
        let undo = slow.restore(&report.undo.unwrap()).await.unwrap();
        assert_eq!(read("edited"), "after", "{undo:?}");
        assert!(
            slow.diff(&one, None)
                .await
                .unwrap()
                .starts_with("Not compared: ")
        );
    }

    /// A program stands in for git and writes down where it was started, with
    /// what words, and what it was told by its environment.
    #[tokio::test]
    async fn no_git_is_ever_told_of_the_project() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let top = base.join("project");
        let write = |path: &str, text: &str| {
            let path = top.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(".git/HEAD", "ref: refs/heads/main\n");
        write(".git/info/exclude", "private\n");
        write(".gitignore", "*.log\n");
        for file in [
            "k",
            "a.log",
            "private",
            "sub/f",
            "inner/f",
            "inner/.git/HEAD",
        ] {
            write(&format!("pkg/{file}"), "before");
        }
        let (log, program) = (base.join("log"), base.join("stand-in"));
        let script = format!(
            "#!/bin/sh\n{{ pwd -P; printf '%s\\n' \"$@\"; env | grep '^GIT_'; }} >> '{}'\nexec git \"$@\"\n",
            log.display()
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        for root in [top.join("pkg"), top.clone()] {
            let config = CheckpointConfig::default();
            let mut cp = GitCheckpoints::new(&base.join("state"), &root, &config);
            cp.git = Git::new(program.as_os_str(), &cp.repo);
            let one = cp.take("one").await.unwrap().unwrap();
            write("pkg/k", "after");
            write("pkg/new", "new");
            std::fs::remove_file(top.join("pkg/sub/f")).unwrap();
            assert!(cp.diff(&one, None).await.unwrap().contains("new"));
            let report = cp.restore(&one).await.unwrap();
            assert_eq!((report.restored.len(), report.removed.len()), (2, 1));
            cp.restore(&report.undo.unwrap()).await.unwrap();
            cp.restore(&one).await.unwrap();
        }
        let said = std::fs::read_to_string(log).unwrap();
        for word in [
            "update-index",
            "fast-import",
            "cat-file",
            "diff-tree",
            "--version",
            "GIT_",
        ] {
            assert!(said.contains(word), "{word} was not seen");
        }
        for (name, line) in said.lines().map(|l| (l.split('=').next(), l)) {
            assert!(!line.contains(top.to_str().unwrap()), "{line}");
            assert!(
                name != Some("--work-tree") && name != Some("GIT_WORK_TREE"),
                "{line}"
            );
        }
    }

    #[test]
    fn a_refusal_names_the_limit_that_was_passed() {
        let all = [
            Limit::Files(7),
            Limit::Megabytes(8),
            Limit::Time,
            Limit::LeftOut,
        ];
        let said = all.map(|l| l.to_string());
        assert!(said[0].contains("7 files (checkpoints.max_files)"));
        assert!(said[1].contains("8 MB (checkpoints.max_total_mb)"));
        assert!(said[2].contains("60 seconds"));
        assert!(said[3].contains("too many repositories"));
    }

    /// macOS has a `git` that only says it needs the developer tools.
    #[tokio::test]
    async fn a_git_that_cannot_run_is_no_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("work");
        std::fs::create_dir(&root).unwrap();
        let mut cp = without_git(&dir.path().join("state"), &root);
        cp.git = Git::new(OsStr::new("false"), &cp.repo);
        assert_eq!(cp.take("one").await, Ok(None));
    }

    #[tokio::test]
    async fn a_missing_work_tree_is_not_taken_for_a_missing_git() {
        let dir = tempfile::tempdir().unwrap();
        let cp = GitCheckpoints::new(
            &dir.path().join("state"),
            &dir.path().join("gone"),
            &CheckpointConfig::default(),
        );
        assert!(matches!(cp.take("one").await, Err(CheckpointError::Io(_))));
    }

    #[tokio::test]
    async fn work_goes_on_to_the_end_when_the_caller_gives_up() {
        use tokio::sync::oneshot;
        let (started, has_started) = oneshot::channel();
        let (go, may_go) = oneshot::channel::<()>();
        let (finished, has_finished) = oneshot::channel();
        let call = tokio::spawn(to_the_end(async move {
            let _ = started.send(());
            let _ = may_go.await;
            let _ = finished.send("whole");
            Ok(())
        }));
        has_started.await.unwrap();
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
        go.send(()).unwrap();
        assert_eq!(has_finished.await, Ok("whole"));
    }

    #[test]
    fn the_same_folder_by_another_name_has_the_same_repository() {
        let dir = tempfile::tempdir().unwrap();
        let (work, link) = (dir.path().join("work"), dir.path().join("link"));
        std::fs::create_dir(&work).unwrap();
        std::os::unix::fs::symlink(&work, &link).unwrap();
        let config = CheckpointConfig::default();
        let state = dir.path().join("state");
        let a = GitCheckpoints::new(&state, &work, &config);
        let b = GitCheckpoints::new(&state, &link, &config);
        let other = GitCheckpoints::new(&state, dir.path(), &config);
        assert_eq!(a.repo(), b.repo());
        assert_ne!(a.repo(), other.repo());
        assert!(a.repo().starts_with(state.join("checkpoints")));
        assert_eq!(b.root(), link);
    }
}
