//! A git worktree for one subagent: made from the parent's present commit,
//! and removed afterwards only when nothing at all was done in it.

use crate::git::{CHECKOUT, Git, GitError, Guarded, Place, QUICK, args, entries, line, path};
use crate::made::{Changed, Folder, Made};
use crate::traces::Before;
use keel_core::{CancellationToken, SessionId};
use std::io;
use std::path::{Component, Path, PathBuf};

/// A worktree a subagent works in.
#[derive(Debug)]
pub(crate) struct Worktree {
    git: Git,
    /// Its top folder.
    pub(crate) path: PathBuf,
    /// The folder in it that matches the parent's.
    pub(crate) cwd: PathBuf,
    /// The top folder of the tree it was made from.
    pub(crate) origin: PathBuf,
    /// The commit it was made from.
    pub(crate) base: String,
    /// The parent's tree had changes that no commit holds, so neither does this.
    pub(crate) parent_dirty: bool,
    /// How many files are as stored because their filter was off.
    pub(crate) unfiltered: usize,
    /// git's own folder for this worktree.
    pub(crate) git_dir: PathBuf,
    /// The folder all worktrees of the repository share.
    common_dir: PathBuf,
    made: Made,
    before: Before,
}

/// What became of a worktree.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Settled {
    /// Why it stays; `None` when it is gone.
    pub(crate) kept: Option<Kept>,
    /// Entries of the shared stash that were not there before.
    pub(crate) stashed: Vec<String>,
    /// What happened to refs all worktrees share.
    pub(crate) refs: Vec<String>,
}

impl Settled {
    /// Nothing is left of the subagent's work anywhere.
    pub(crate) fn left_nothing(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Kept {
    pub(crate) why: String,
    pub(crate) look: Look,
}

/// How to look at a worktree that stays.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Look {
    /// From its folder.
    Folder,
    /// By its git folder: the `.git` file is not the one that was made.
    GitDir,
    /// Not with git: it is not certain where that would lead.
    Nothing,
}

/// Where a worktree is to come from, and where it is to go.
struct Plan<'a> {
    git: &'a Git,
    at_origin: &'a Guarded,
    origin: PathBuf,
    common_dir: PathBuf,
    base: String,
    prefix: PathBuf,
    parent_dirty: bool,
    top: Folder,
    path: PathBuf,
}

impl Worktree {
    /// Make one under `<state_dir>/worktrees`, from the commit the parent's
    /// folder `cwd` is on. When `cwd` is not in the project's repository, the
    /// project's own folder is used instead.
    pub(crate) async fn create(
        git: &Git,
        project_root: &Path,
        cwd: &Path,
        state_dir: &Path,
        cancel: &CancellationToken,
    ) -> Result<Self, GitError> {
        // A subagent may itself sit in a worktree of the project. Its own
        // subagent starts from there, not from the project's first tree.
        let (at_project, common_dir) = repository(git, project_root, cancel).await?;
        let from = match repository(git, cwd, cancel).await {
            Ok((at_cwd, dir)) if dir == common_dir => at_cwd,
            Err(GitError::Cancelled) => return Err(GitError::Cancelled),
            _ => at_project,
        };
        let ask = async |what: &str| from.run(args!["rev-parse", what], QUICK, cancel).await;
        let origin = path(ask("--show-toplevel").await?);
        let prefix = path(ask("--show-prefix").await?);
        let base = from
            .run(
                args!["rev-parse", "--verify", "HEAD^{commit}"],
                QUICK,
                cancel,
            )
            .await
            .map_err(|e| match e {
                GitError::Failed { .. } => GitError::NoCommit,
                other => other,
            })?;
        let at_origin = git
            .guarded(Place::folder(&origin).sharing(&common_dir), cancel)
            .await?;
        let dirty = at_origin
            .run(
                args![
                    "status",
                    "--porcelain",
                    "--untracked-files=normal",
                    "--ignore-submodules=dirty",
                ],
                QUICK,
                cancel,
            )
            .await?;

        let (path, top) = new_folder(state_dir, &origin)
            .await
            .map_err(GitError::Folder)?;
        let plan = Plan {
            git,
            at_origin: &at_origin,
            origin,
            common_dir,
            base: line(&base),
            prefix,
            parent_dirty: !dirty.is_empty(),
            top,
            path,
        };
        match plan.check_out(cancel).await {
            Ok(tree) => Ok(tree),
            Err(e) => {
                plan.clear_away().await;
                Err(e)
            }
        }
    }

    /// Remove the worktree if the subagent left it exactly as it found it,
    /// else keep it. Whatever cannot be told is kept. This runs to its end
    /// even after the call was cancelled.
    pub(crate) async fn settle(&self) -> Settled {
        let kept = |why: String, look: Look| Settled {
            kept: Some(Kept { why, look }),
            ..Settled::default()
        };
        // Before any git, for this decides what git would read and remove.
        match self.made.changed().await {
            None => {}
            Some(Changed::Link(why)) => return kept(why, Look::GitDir),
            Some(Changed::Lead(why)) => return kept(why, Look::Nothing),
        }

        let never = CancellationToken::new();
        let inside = Place::tree(&self.path, &self.git_dir).sharing(&self.common_dir);
        let found = async {
            let inside = self.git.guarded(inside, &never).await?;
            let traces = self.before.compare(&inside, &self.path, &never).await?;
            Ok::<_, GitError>((inside, traces))
        };
        let (inside, traces) = match found.await {
            Ok(found) => found,
            Err(e) => return kept(format!("it could not be checked: {e}"), Look::Folder),
        };
        let why = match traces.work {
            Some(work) => Some(work),
            None => match self.remove(&inside, &never).await {
                Ok(()) => None,
                Err(e) => Some(format!("it could not be removed: {e}")),
            },
        };
        Settled {
            kept: why.map(|why| Kept {
                why,
                look: Look::Folder,
            }),
            stashed: traces.stashed,
            refs: traces.refs,
        }
    }

    async fn remove(&self, inside: &Guarded, cancel: &CancellationToken) -> Result<(), GitError> {
        let origin = Place::folder(&self.origin).sharing(&self.common_dir);
        // Without --force git looks once more, from inside the worktree, and
        // refuses if it finds work.
        self.git
            .guarded(origin, cancel)
            .await?
            .and(inside)
            .run(args!["worktree", "remove", &self.path], QUICK, cancel)
            .await?;
        Ok(())
    }
}

impl Plan<'_> {
    async fn check_out(&self, cancel: &CancellationToken) -> Result<Worktree, GitError> {
        // Detached: a branch would show up among the user's own. Empty at
        // first: a config can hold for this worktree alone, so the filters
        // that would run on its files are only known once it is there.
        self.at_origin
            .run(
                args![
                    "worktree",
                    "add",
                    "--quiet",
                    "--detach",
                    "--no-checkout",
                    &self.path,
                    &self.base,
                ],
                CHECKOUT,
                cancel,
            )
            .await?;
        let by_link = Place::folder(&self.path).sharing(&self.common_dir);
        let git_dir = self
            .git
            .guarded(by_link, cancel)
            .await?
            .run(args!["rev-parse", "--absolute-git-dir"], QUICK, cancel)
            .await?;
        let git_dir = path(git_dir);
        let inside = Place::tree(&self.path, &git_dir).sharing(&self.common_dir);
        let inside = self.git.guarded(inside, cancel).await?;
        inside
            .run(args!["reset", "--hard", "--quiet"], CHECKOUT, cancel)
            .await?;
        let unfiltered = if inside.has_filters() {
            let filtered = args!["ls-files", "-z", "--", ":(exclude,attr:!filter)"];
            entries(&inside.run(filtered, QUICK, cancel).await?).count()
        } else {
            0
        };

        let cwd = enter(&self.path, &self.prefix)
            .await
            .map_err(GitError::Folder)?;
        Ok(Worktree {
            git: self.git.clone(),
            made: Made::note(&self.top, &git_dir).await?,
            before: Before::note(&inside, &self.path, &self.base, cancel).await?,
            path: self.path.clone(),
            cwd,
            origin: self.origin.clone(),
            base: self.base.clone(),
            parent_dirty: self.parent_dirty,
            unfiltered,
            git_dir,
            common_dir: self.common_dir.clone(),
        })
    }

    /// Clear away a worktree that no subagent has seen.
    async fn clear_away(&self) {
        if !self.top.is_same().await {
            return;
        }
        // Twice --force: one that is half made is still locked.
        let remove = args!["worktree", "remove", "--force", "--force", &self.path];
        let _ = self
            .at_origin
            .run(remove, QUICK, &CancellationToken::new())
            .await;
        let _ = tokio::fs::remove_dir_all(&self.path).await;
    }
}

/// git at `dir`, and the folder all worktrees of its repository share.
async fn repository(
    git: &Git,
    dir: &Path,
    cancel: &CancellationToken,
) -> Result<(Guarded, PathBuf), GitError> {
    let git = git.guarded(Place::folder(dir), cancel).await?;
    let common = args!["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let common = path(git.run(common, QUICK, cancel).await?);
    Ok((git, common))
}

/// An empty folder under `<state_dir>/worktrees`. Made here and not by git:
/// one that was there already is somebody else's, and must not be cleared
/// away when git refuses it.
async fn new_folder(state_dir: &Path, origin: &Path) -> io::Result<(PathBuf, Folder)> {
    let parent = state_dir.join("worktrees");
    tokio::fs::create_dir_all(&parent).await?;
    let top = tokio::fs::canonicalize(&parent)
        .await?
        .join(folder_name(origin));
    tokio::fs::create_dir(&top).await?;
    let noted = Folder::note(&top).await?;
    Ok((top, noted))
}

/// The folder at `prefix` under `top`, making what no commit holds yet. A
/// link on the way would lead the subagent out: then it is the top.
async fn enter(top: &Path, prefix: &Path) -> io::Result<PathBuf> {
    let mut dir = top.to_path_buf();
    for part in prefix.components() {
        let Component::Normal(name) = part else {
            return Ok(top.to_path_buf());
        };
        dir.push(name);
        match tokio::fs::symlink_metadata(&dir).await {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Ok(top.to_path_buf()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                tokio::fs::create_dir(&dir).await?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(dir)
}

/// The project's name, to find it by, and something no other worktree has.
fn folder_name(origin: &Path) -> String {
    let project: String = origin
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(40)
        .collect();
    // Never a leading dash: git would read it as an option.
    let project = project.trim_matches('-');
    let project = if project.is_empty() { "tree" } else { project };
    format!("{project}-{}", SessionId::new().short())
}
