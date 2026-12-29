//! What the project's folder is part of: whose project it is, and where that
//! keeps its repository. Only looked at.

use crate::error::Error;
use crate::files::{is_git_dir, path_of, read_small};
use crate::folder::is_repository_name;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// keel's state folder, or only its checkpoints when the root lies in the
/// state folder itself.
pub(crate) fn own_folder(root: &Path, state: &Path) -> Option<(u64, u64)> {
    let state = std::fs::canonicalize(state).ok()?;
    let own = if root.starts_with(&state) {
        state.join("checkpoints")
    } else {
        state
    };
    std::fs::metadata(own).ok().map(|m| (m.dev(), m.ino()))
}

/// The top of the user's git project that `root` lies in, if there is one.
///
/// One rule: a `.git` that git itself could not work with ends nothing, and the
/// rules from above it go on counting. Only where no other is found does one
/// that at least looks like it count, for rules too many do less harm than
/// rules too few.
pub(crate) fn top_of(root: &Path) -> Option<&Path> {
    let mut all = root.ancestors();
    all.clone()
        .find(|dir| is_project(dir))
        .or_else(|| all.find(|dir| is_almost_project(dir)))
}

/// Whether git can work with the `.git` in `dir`. One that keel may not read
/// counts: what it says of the rules is then an error.
pub(crate) fn is_project(dir: &Path) -> bool {
    let Ok(dirs) = git_dirs(dir) else {
        return true;
    };
    let (Some(own), Some(shared)) = (dirs.first(), dirs.last()) else {
        return false;
    };
    has_head(own) && shared.join("objects").is_dir() && shared.join("refs").is_dir()
}

/// Whether `dir` has a `.git` with a `HEAD`, or one that leads to a folder.
fn is_almost_project(dir: &Path) -> bool {
    let has_head = dir.join(".git/HEAD").symlink_metadata().is_ok();
    has_head
        || git_dirs(dir).is_ok_and(|all| all.first().is_some_and(|git| git.is_dir()))
            && dir.join(".git").is_file()
}

/// Whether `HEAD` there is what git takes for one: a link is not followed, for
/// the branch it names may be packed away.
fn has_head(git: &Path) -> bool {
    let head = git.join("HEAD");
    if let Ok(to) = std::fs::read_link(&head) {
        return to.as_os_str().as_bytes().starts_with(b"refs/");
    }
    let text = read_small(&head).ok().flatten().unwrap_or_default();
    match text.strip_prefix(b"ref:") {
        Some(name) => name.trim_ascii_start().starts_with(b"refs/"),
        None => text.len() >= 40 && text[..40].iter().all(u8::is_ascii_hexdigit),
    }
}

/// Whether the root is itself among a repository's own files, where nothing
/// may be copied from or put back.
pub(crate) fn is_inside_git_dir(root: &Path) -> bool {
    root.ancestors()
        .take_while(|dir| !is_project(dir))
        .any(|dir| {
            is_git_dir(dir)
                || dir
                    .file_name()
                    .is_some_and(|n| is_repository_name(n.as_bytes()))
        })
}

/// Where the work tree at `top` keeps its repository: one folder, or for a
/// linked work tree its own and then the one it shares.
pub(crate) fn git_dirs(top: &Path) -> Result<Vec<PathBuf>, Error> {
    let git = top.join(".git");
    let dir = if git.is_dir() {
        git
    } else {
        let text = said_by(&git)?.unwrap_or_default();
        match text.strip_prefix(b"gitdir: ") {
            Some(dir) if !dir.is_empty() => top.join(path_of(dir)),
            _ => return Ok(Vec::new()),
        }
    };
    let shared = said_by(&dir.join("commondir"))?.map(|to| dir.join(path_of(&to)));
    Ok([Some(dir), shared].into_iter().flatten().collect())
}

/// What a file holds that has one path in it, as git reads it: to the first
/// NUL, and without the ends of lines after it.
fn said_by(file: &Path) -> Result<Option<Vec<u8>>, Error> {
    Ok(read_small(file)?.map(|mut text| {
        text.truncate(text.iter().position(|b| *b == 0).unwrap_or(text.len()));
        while text.pop_if(|b| matches!(b, b'\n' | b'\r')).is_some() {}
        text
    }))
}
