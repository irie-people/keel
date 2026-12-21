//! `Write`: create a file or replace one the model has read.

use crate::paths::{atomic_write, parse_input, str_field};
use async_trait::async_trait;
use keel_core::tool::FileSnapshot;
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use similar::{ChangeTag, TextDiff};
use std::path::{Path, PathBuf};

/// Writes a whole file, atomically.
#[derive(Clone, Copy, Debug, Default)]
pub struct WriteTool;

#[derive(Deserialize)]
struct Input {
    file_path: String,
    content: String,
}

#[async_trait]
impl Tool for WriteTool {
    fn name(&self) -> &str {
        "Write"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "Write",
            "Creates a file with the content you give, or replaces a file completely. Missing \
             parent directories are created. A file that already exists must have been read in \
             this session and must not have changed since, or the write is refused. To change \
             part of a file, use Edit instead: it sends less and cannot lose the rest. Give an \
             absolute path when you can.",
            json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "Path of the file to write."},
                    "content": {"type": "string", "description": "The full new content of the file."}
                },
                "required": ["file_path", "content"]
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Write
    }

    fn describe(&self, input: &Value) -> String {
        format!("Write {}", str_field(input, "file_path").unwrap_or("?"))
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
        let old = match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => {
                return Err(ToolError::InvalidInput(format!(
                    "{} is a directory, not a file",
                    path.display()
                )));
            }
            Ok(_) => {
                ctx.files.check_before_edit(&path)?;
                Some(String::from_utf8_lossy(&std::fs::read(&path)?).into_owned())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        atomic_write(&path, input.content.as_bytes())?;
        ctx.files.record_read(&path, FileSnapshot::of(&path)?);

        let lines = input.content.lines().count();
        let summary = if lines > 1 {
            format!("Wrote {lines} lines to {}", path.display())
        } else {
            format!("Wrote {} bytes to {}", input.content.len(), path.display())
        };
        let display = match old {
            None => format!("+{lines} lines"),
            Some(old) => {
                let (mut added, mut removed) = (0, 0);
                for change in TextDiff::from_lines(&old, &input.content).iter_all_changes() {
                    match change.tag() {
                        ChangeTag::Insert => added += 1,
                        ChangeTag::Delete => removed += 1,
                        ChangeTag::Equal => {}
                    }
                }
                format!("+{added} −{removed}")
            }
        };
        Ok(ToolOutput::text(summary).with_display(display))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EditTool, ReadTool};
    use keel_core::testing::test_tool_context;
    use std::fs::File;
    use std::time::{Duration, SystemTime};

    async fn write(ctx: &ToolContext, path: &str, content: &str) -> Result<ToolOutput, ToolError> {
        WriteTool
            .call(json!({"file_path": path, "content": content}), ctx)
            .await
    }

    #[tokio::test]
    async fn write_new_file_creates_parents_and_records() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_tool_context(dir.path());
        let out = write(&ctx, "a/b/c.txt", "one\ntwo\n").await.unwrap();
        let file = dir.path().join("a/b/c.txt");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\ntwo\n");
        assert_eq!(
            out.text_content(),
            format!("Wrote 2 lines to {}", file.display())
        );
        assert_eq!(out.display.as_deref(), Some("+2 lines"));
        assert_eq!(ctx.files.check_before_edit(&file), Ok(()));
        let out = write(&ctx, "one.txt", "x").await.unwrap();
        assert!(out.text_content().starts_with("Wrote 1 bytes to"));
        // No temp files are left behind.
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(names.len(), 2);
    }

    #[tokio::test]
    async fn write_existing_unread_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "old").unwrap();
        let ctx = test_tool_context(dir.path());
        let err = write(&ctx, "a.txt", "new").await.unwrap_err();
        assert!(matches!(err, ToolError::Failed(m) if m.contains("has not been read")));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
    }

    #[tokio::test]
    async fn write_after_external_change_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "old").unwrap();
        let ctx = test_tool_context(dir.path());
        ReadTool
            .call(json!({"file_path": "a.txt"}), &ctx)
            .await
            .unwrap();
        let f = File::options().write(true).open(&file).unwrap();
        f.set_modified(SystemTime::now() + Duration::from_secs(60))
            .unwrap();
        let err = write(&ctx, "a.txt", "new").await.unwrap_err();
        assert!(matches!(err, ToolError::Failed(m) if m.contains("changed since")));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
    }

    #[tokio::test]
    async fn write_then_edit_is_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_tool_context(dir.path());
        write(&ctx, "a.txt", "hello world\n").await.unwrap();
        EditTool
            .call(
                json!({"file_path": "a.txt", "old_string": "world", "new_string": "keel"}),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "hello keel\n"
        );
        // And a second write after the edit also passes.
        let out = write(&ctx, "a.txt", "hello keel\nmore\n").await.unwrap();
        assert_eq!(out.display.as_deref(), Some("+1 −0"));
    }
}
