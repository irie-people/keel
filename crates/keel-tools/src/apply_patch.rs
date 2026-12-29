//! `ApplyPatch`: apply a unified diff to one or more files, all or nothing.

mod fit;
mod parse;
mod write;

use crate::paths::{parse_input, str_field};
use async_trait::async_trait;
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use parse::{Section, Tag};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::{Metadata, Permissions};
use std::path::{Component, Path, PathBuf};

/// Applies a unified diff.
#[derive(Clone, Copy, Debug, Default)]
pub struct ApplyPatchTool;

#[derive(Deserialize)]
struct Input {
    patch: String,
}

/// What will happen to one file.
struct Change {
    path: PathBuf,
    /// `None` when the file is new.
    before: Option<(Vec<u8>, Permissions)>,
    /// `None` when the file is to be deleted.
    after: Option<String>,
    added: usize,
    removed: usize,
}

/// Every file a patch names, resolved, in order and without repeats.
fn named(input: &Value, cwd: &Path) -> Vec<PathBuf> {
    let sections = str_field(input, "patch")
        .and_then(|p| parse::parse(p).ok())
        .unwrap_or_default();
    let mut paths = Vec::new();
    for name in sections.iter().flat_map(|s| [&s.old, &s.new]).flatten() {
        let path = keel_core::util::absolute(cwd, name);
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// How long the names at a permission prompt may get before the rest of those
/// inside the folder are only counted.
const PROMPT_CHARS: usize = 120;

/// The files of a patch for the permission prompt, each as the patch writes
/// it: resolving one here would hide a `..`. Those that may lie outside the
/// working folder come first and are never left out.
fn prompt_names(input: &Value) -> String {
    let sections = str_field(input, "patch")
        .and_then(|p| parse::parse(p).ok())
        .unwrap_or_default();
    let mut names: Vec<&str> = Vec::new();
    for name in sections.iter().flat_map(|s| [&s.old, &s.new]).flatten() {
        if !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    let outside = |name: &str| {
        name.starts_with(['/', '~'])
            || Path::new(name)
                .components()
                .any(|c| c == Component::ParentDir)
    };
    let total = names.len();
    match names.as_slice() {
        [] => return "?".to_string(),
        [only] => return (*only).to_string(),
        _ => {}
    }
    // A stable sort: each group keeps the order of the patch.
    names.sort_by_key(|name| !outside(name));
    let mut line = format!("{total} files: ");
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            if !outside(name) && line.len() + name.len() > PROMPT_CHARS {
                line.push_str(&format!(", and {} more", total - i));
                break;
            }
            line.push_str(", ");
        }
        line.push_str(name);
    }
    line
}

/// `path` with the links of its nearest existing folder followed, so that one
/// file named two ways is seen as one even before it exists.
fn real_path(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let (Ok(real), Ok(rest)) = (std::fs::canonicalize(ancestor), path.strip_prefix(ancestor))
        {
            // Joining an empty rest would add a trailing separator.
            return if rest.as_os_str().is_empty() {
                real
            } else {
                real.join(rest)
            };
        }
    }
    path.to_path_buf()
}

/// The metadata of a file, `None` when there is nothing there.
fn look(path: &Path) -> Result<Option<Metadata>, ToolError> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Err(ToolError::InvalidInput(format!(
            "{} is a directory, not a file",
            path.display()
        ))),
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ToolError::Io(format!("{}: {e}", path.display()))),
    }
}

/// The file one part of a patch changes. Plain `diff -u` may name two, as in
/// `x.orig` and `x`: then only one of them may be there.
fn target(section: &Section, ctx: &ToolContext) -> Result<PathBuf, ToolError> {
    let old = section.old.as_deref().map(|p| ctx.resolve(p));
    let new = section.new.as_deref().map(|p| ctx.resolve(p));
    match (old, new) {
        (Some(old), Some(new)) if old != new => match (old.exists(), new.exists()) {
            (true, false) => Ok(old),
            (false, true) => Ok(new),
            _ => Err(ToolError::InvalidInput(format!(
                "--- names {} and +++ names {}: name the same file on both",
                old.display(),
                new.display()
            ))),
        },
        (old, new) => new
            .or(old)
            .ok_or_else(|| ToolError::InvalidInput("the patch names no file".to_string())),
    }
}

/// Check one part against its file and say what it would do, writing nothing.
fn plan(section: &Section, path: PathBuf, ctx: &ToolContext) -> Result<Change, ToolError> {
    let shown = path.display().to_string();
    let invalid = |m: String| ToolError::InvalidInput(format!("{shown}: {m}"));
    let count = |tag: Tag| {
        section
            .hunks
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| l.tag == tag)
            .count()
    };
    let (added, removed) = (count(Tag::Add), count(Tag::Remove));

    let meta = look(&path)?;
    let only_adds = !section.hunks.is_empty()
        && section
            .hunks
            .iter()
            .all(|h| h.old_start == 0 && h.lines.iter().all(|l| l.tag == Tag::Add));
    // `diff -N` names a new file on both sides and counts nothing before it.
    let creates = section.creates || (meta.is_none() && only_adds && !section.deletes);

    let (before, after) = if creates {
        if meta.is_some() {
            return Err(invalid(
                "the patch says this file is new, but it already exists".to_string(),
            ));
        }
        (None, Some(fit::apply("", &section.hunks).map_err(invalid)?))
    } else {
        let Some(meta) = meta else {
            return Err(ToolError::NotFound(format!("{shown} does not exist")));
        };
        ctx.files.check_before_edit(&path)?;
        let text = String::from_utf8(std::fs::read(&path)?)
            .map_err(|_| invalid("not valid UTF-8 text".to_string()))?;
        let new = fit::apply(&text, &section.hunks).map_err(invalid)?;
        let deletes = section.deletes || (section.new_is_epoch && new.is_empty());
        if deletes && !new.is_empty() {
            return Err(invalid(
                "the patch deletes this file but does not remove all of its lines".to_string(),
            ));
        }
        (
            Some((text.into_bytes(), meta.permissions())),
            (!deletes).then_some(new),
        )
    };
    Ok(Change {
        path,
        before,
        after,
        added,
        removed,
    })
}

#[async_trait]
impl Tool for ApplyPatchTool {
    fn name(&self) -> &str {
        "ApplyPatch"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "ApplyPatch",
            "Applies a unified diff (git diff format) to change, create (--- /dev/null) or delete \
             files, all or nothing. Read files before changing them.",
            json!({
                "type": "object",
                "properties": {"patch": {"type": "string"}},
                "required": ["patch"]
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Write
    }

    fn describe(&self, input: &Value) -> String {
        format!("ApplyPatch {}", prompt_names(input))
    }

    fn paths(&self, input: &Value, cwd: &Path) -> Vec<PathBuf> {
        named(input, cwd)
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        // Every name is checked before any file is looked at, so a patch that
        // reaches a closed file says nothing about the others.
        if let Some(closed) = named(&input, &ctx.cwd)
            .iter()
            .find(|p| !ctx.guard.readable(p))
        {
            return Err(ToolError::PermissionDenied(format!(
                "{} is closed to this session; nothing was changed",
                closed.display()
            )));
        }
        let input: Input = parse_input(input)?;
        let sections = parse::parse(&input.patch).map_err(ToolError::InvalidInput)?;

        let mut changes: Vec<Change> = Vec::new();
        let mut seen: Vec<PathBuf> = Vec::new();
        for section in &sections {
            let path = target(section, ctx)?;
            // Two parts for one file would each start from the same text.
            let real = real_path(&path);
            if seen.contains(&real) {
                return Err(ToolError::InvalidInput(format!(
                    "{} appears twice: put all its hunks under one --- and +++ pair",
                    path.display()
                )));
            }
            seen.push(real);
            changes.push(plan(section, path, ctx)?);
        }
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        write::write_all(&changes, ctx)?;

        let (mut report, mut added, mut removed) = (Vec::new(), 0, 0);
        for change in &changes {
            let verb = match (&change.before, &change.after) {
                (None, _) => "Created",
                (_, None) => "Deleted",
                _ => "Edited",
            };
            report.push(format!(
                "{verb} {} +{} −{}",
                change.path.display(),
                change.added,
                change.removed
            ));
            added += change.added;
            removed += change.removed;
        }
        Ok(ToolOutput::text(report.join("\n")).with_display(format!("+{added} −{removed}")))
    }
}

#[cfg(test)]
mod safety_tests;
#[cfg(test)]
mod tests;
