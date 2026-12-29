//! `Edit`: replace an exact piece of text in a file the model has read.

use crate::paths::{atomic_write, parse_input, str_field};
use async_trait::async_trait;
use keel_core::tool::FileSnapshot;
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use similar::TextDiff;
use std::path::{Path, PathBuf};

const DIFF_LINES: usize = 40;

/// Replaces exact text in a file.
#[derive(Clone, Copy, Debug, Default)]
pub struct EditTool;

#[derive(Deserialize)]
struct Input {
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

#[async_trait]
impl Tool for EditTool {
    fn name(&self) -> &str {
        "Edit"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "Edit",
            "Changes a file by replacing one exact piece of text with another. Read the file \
             first: an edit to a file that was not read, or that changed since, is refused. \
             old_string must match the file byte for byte, including spaces, tabs and line \
             endings, and must appear exactly once; add surrounding lines until it does, or set \
             replace_all to change every occurrence. Prefer this to Write for any change to an \
             existing file. Give an absolute path when you can.",
            json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "Path of the file to change."},
                    "old_string": {"type": "string", "description": "The exact text to replace."},
                    "new_string": {"type": "string", "description": "The text to put in its place."},
                    "replace_all": {"type": "boolean", "description": "Replace every occurrence, not just a unique one."}
                },
                "required": ["file_path", "old_string", "new_string"]
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Write
    }

    fn describe(&self, input: &Value) -> String {
        format!("Edit {}", str_field(input, "file_path").unwrap_or("?"))
    }

    fn paths(&self, input: &Value, cwd: &Path) -> Vec<PathBuf> {
        str_field(input, "file_path")
            .map(|p| keel_core::util::absolute(cwd, p))
            .into_iter()
            .collect()
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let input: Input = parse_input(input)?;
        let path = ctx.resolve(&input.file_path);
        check_strings(&input.old_string, &input.new_string)?;
        let old = load(ctx, &path)?;
        let (new, count) = replace(
            &old,
            &input.old_string,
            &input.new_string,
            input.replace_all,
            &path,
        )?;
        save(ctx, &path, &old, &new, count)
    }
}

// The steps of an edit, shared with `MultiEdit` so both refuse the same things
// in the same words.

/// Refuse a replacement that could not mean anything.
pub(crate) fn check_strings(old_string: &str, new_string: &str) -> Result<(), ToolError> {
    if old_string == new_string {
        return Err(ToolError::InvalidInput(
            "old_string and new_string are the same; there is nothing to change".to_string(),
        ));
    }
    if old_string.is_empty() {
        return Err(ToolError::InvalidInput(
            "old_string is empty; to create or replace a whole file use Write".to_string(),
        ));
    }
    Ok(())
}

/// The text of a file that may be edited: it exists, was read and is unchanged.
pub(crate) fn load(ctx: &ToolContext, path: &Path) -> Result<String, ToolError> {
    let meta = std::fs::metadata(path)?;
    if meta.is_dir() {
        return Err(ToolError::InvalidInput(format!(
            "{} is a directory, not a file",
            path.display()
        )));
    }
    ctx.files.check_before_edit(path)?;
    String::from_utf8(std::fs::read(path)?)
        .map_err(|_| ToolError::InvalidInput(format!("{} is not valid UTF-8 text", path.display())))
}

/// One exact replacement in `text`, and how many places it changed.
pub(crate) fn replace(
    text: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
    path: &Path,
) -> Result<(String, usize), ToolError> {
    let found = text.matches(old_string).count();
    if found == 0 {
        return Err(ToolError::InvalidInput(format!(
            "old_string was not found in {}; read the file again and copy the text exactly",
            path.display()
        )));
    }
    if found > 1 && !replace_all {
        return Err(ToolError::InvalidInput(format!(
            "old_string matches {found} places; add more context or set replace_all"
        )));
    }
    Ok(if replace_all {
        (text.replace(old_string, new_string), found)
    } else {
        (text.replacen(old_string, new_string, 1), 1)
    })
}

/// Write the edited text, record it as read and report the change.
pub(crate) fn save(
    ctx: &ToolContext,
    path: &Path,
    old: &str,
    new: &str,
    count: usize,
) -> Result<ToolOutput, ToolError> {
    atomic_write(path, new.as_bytes())?;
    ctx.files.record_read(path, FileSnapshot::of(path)?);

    let noun = if count == 1 {
        "replacement"
    } else {
        "replacements"
    };
    let diff = TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(2)
        .to_string();
    let mut shown: Vec<&str> = diff.lines().take(DIFF_LINES).collect();
    if diff.lines().count() > DIFF_LINES {
        shown.push("…");
    }
    Ok(
        ToolOutput::text(format!("Edited {} ({count} {noun})", path.display()))
            .with_display(shown.join("\n")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReadTool;
    use keel_core::testing::test_tool_context;
    use proptest::prelude::*;

    async fn read(ctx: &ToolContext, name: &str) {
        ReadTool
            .call(json!({"file_path": name}), ctx)
            .await
            .unwrap();
    }

    async fn edit(
        ctx: &ToolContext,
        old: &str,
        new: &str,
        all: bool,
    ) -> Result<ToolOutput, ToolError> {
        EditTool
            .call(
                json!({"file_path": "a.txt", "old_string": old, "new_string": new, "replace_all": all}),
                ctx,
            )
            .await
    }

    #[tokio::test]
    async fn edit_unique_replaces_and_reports() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();
        let ctx = test_tool_context(dir.path());
        read(&ctx, "a.txt").await;
        let out = edit(&ctx, "beta", "BETA", false).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "alpha\nBETA\ngamma\n"
        );
        assert_eq!(
            out.text_content(),
            format!("Edited {} (1 replacement)", file.display())
        );
        let diff = out.display.unwrap();
        assert!(diff.contains("-beta") && diff.contains("+BETA"), "{diff}");
        // A second edit works without another read.
        edit(&ctx, "BETA", "beta", false).await.unwrap();
    }

    #[tokio::test]
    async fn edit_zero_matches_and_ambiguous_errors_name_the_problem() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "x\nx\ny\n").unwrap();
        let ctx = test_tool_context(dir.path());
        read(&ctx, "a.txt").await;
        let err = edit(&ctx, "zzz", "q", false).await.unwrap_err();
        assert_eq!(
            err,
            ToolError::InvalidInput(format!(
                "old_string was not found in {}; read the file again and copy the text exactly",
                file.display()
            ))
        );
        let err = edit(&ctx, "x", "q", false).await.unwrap_err();
        assert_eq!(
            err,
            ToolError::InvalidInput(
                "old_string matches 2 places; add more context or set replace_all".to_string()
            )
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "x\nx\ny\n");
    }

    #[tokio::test]
    async fn edit_replace_all() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "x\nx\ny\n").unwrap();
        let ctx = test_tool_context(dir.path());
        read(&ctx, "a.txt").await;
        let out = edit(&ctx, "x", "q", true).await.unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "q\nq\ny\n");
        assert!(out.text_content().ends_with("(2 replacements)"));
    }

    #[tokio::test]
    async fn edit_without_read_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        let ctx = test_tool_context(dir.path());
        let err = edit(&ctx, "x", "y", false).await.unwrap_err();
        assert!(matches!(err, ToolError::Failed(m) if m.contains("has not been read")));
        let err = EditTool
            .call(
                json!({"file_path": "none.txt", "old_string": "a", "new_string": "b"}),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::NotFound(_)));
    }

    #[tokio::test]
    async fn edit_same_text_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        let ctx = test_tool_context(dir.path());
        read(&ctx, "a.txt").await;
        let err = edit(&ctx, "x", "x", false).await.unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput(_)));
    }

    #[tokio::test]
    async fn edit_crlf_file_keeps_crlf() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "one\r\ntwo\r\nthree\r\n").unwrap();
        let ctx = test_tool_context(dir.path());
        read(&ctx, "a.txt").await;
        edit(&ctx, "two\r\n", "2\r\nextra\r\n", false)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"one\r\n2\r\nextra\r\nthree\r\n"
        );
        // An LF-only old_string does not match a CRLF file: exact bytes only.
        let err = edit(&ctx, "one\ntwo", "x", false).await.unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput(_)));
    }

    proptest! {
        #[test]
        fn edit_roundtrip_law(
            prefix in "[a-z \n]{0,30}",
            suffix in "[a-z \n]{0,30}",
            a in "[A-Z]{3,6}",
            b in "[0-9]{3,6}",
        ) {
            // `a` (capitals) and `b` (digits) never occur in the lowercase
            // prefix and suffix, so each is unique in its file.
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("a.txt");
            let original = format!("{prefix}{a}{suffix}");
            std::fs::write(&file, &original).unwrap();
            let ctx = test_tool_context(dir.path());
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            rt.block_on(async {
                read(&ctx, "a.txt").await;
                edit(&ctx, &a, &b, false).await.unwrap();
                assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("{prefix}{b}{suffix}"));
                edit(&ctx, &b, &a, false).await.unwrap();
            });
            prop_assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
        }
    }
}
