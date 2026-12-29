//! Writing a checked patch, and putting everything back if a write fails.

use super::Change;
use crate::paths::atomic_write;
use keel_core::tool::FileSnapshot;
use keel_core::{ToolContext, ToolError};
use std::path::{Path, PathBuf};

pub(super) fn write_all(changes: &[Change], ctx: &ToolContext) -> Result<(), ToolError> {
    // What each path links to, noted before any write replaces or removes it.
    let links: Vec<Option<PathBuf>> = changes
        .iter()
        .map(|c| std::fs::read_link(&c.path).ok())
        .collect();
    // The folders each write has to make, deepest first, so they can go again.
    let mut made: Vec<Vec<PathBuf>> = Vec::with_capacity(changes.len());
    for (i, change) in changes.iter().enumerate() {
        made.push(
            change
                .path
                .ancestors()
                .skip(1)
                .take_while(|dir| !dir.as_os_str().is_empty() && !dir.exists())
                .map(Path::to_path_buf)
                .collect(),
        );
        let written = match &change.after {
            Some(text) => atomic_write(&change.path, text.as_bytes()),
            None => std::fs::remove_file(&change.path).map_err(ToolError::from),
        };
        if let Err(e) = written {
            let stuck = undo(&changes[..i], &links, &made, ctx);
            let state = if stuck.is_empty() {
                "nothing was changed".to_string()
            } else {
                format!("these could not be put back: {}", stuck.join(", "))
            };
            // The reason alone: the error around it says what kind it is.
            let reason = match e {
                ToolError::Io(m) | ToolError::NotFound(m) | ToolError::PermissionDenied(m) => m,
                other => other.to_string(),
            };
            return Err(ToolError::Io(format!(
                "{}: {reason}; {state}",
                change.path.display()
            )));
        }
    }
    for change in changes {
        if change.after.is_some() {
            ctx.files
                .record_read(&change.path, FileSnapshot::of(&change.path)?);
        } else {
            ctx.files.forget(&change.path);
        }
    }
    Ok(())
}

/// Undo the writes done so far, last first; the files that could not be put
/// back. `made` also holds the folders of the write that failed.
fn undo(
    done: &[Change],
    links: &[Option<PathBuf>],
    made: &[Vec<PathBuf>],
    ctx: &ToolContext,
) -> Vec<String> {
    let remove_dirs = |dirs: &[PathBuf]| {
        for dir in dirs {
            // Only an empty folder goes; one that holds anything else stays.
            let _ = std::fs::remove_dir(dir);
        }
    };
    if let Some(failed) = made.get(done.len()) {
        remove_dirs(failed);
    }
    let mut stuck = Vec::new();
    for ((change, link), dirs) in done.iter().zip(links).zip(made).rev() {
        let restored = match (link, &change.before) {
            // A write never goes through a link, so what it pointed at is
            // untouched and the link alone has to come back.
            (Some(target), _) => relink(target, &change.path).and_then(|()| {
                if change.before.is_some() {
                    ctx.files
                        .record_read(&change.path, FileSnapshot::of(&change.path)?);
                }
                Ok(())
            }),
            (None, Some((bytes, permissions))) => {
                atomic_write(&change.path, bytes).and_then(|()| {
                    std::fs::set_permissions(&change.path, permissions.clone())?;
                    // It was read before, and is that text again.
                    ctx.files
                        .record_read(&change.path, FileSnapshot::of(&change.path)?);
                    Ok(())
                })
            }
            (None, None) => std::fs::remove_file(&change.path).map_err(ToolError::from),
        };
        match restored {
            Ok(()) => remove_dirs(dirs),
            Err(_) => stuck.push(change.path.display().to_string()),
        }
    }
    stuck
}

/// Put a link to `target` at `path`, in place of whatever was written there.
fn relink(target: &Path, path: &Path) -> Result<(), ToolError> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, path)?;
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(target, path)?;
    Ok(())
}
