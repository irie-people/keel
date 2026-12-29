//! `LS`: list one directory.

use crate::paths::{parse_input, str_field};
use async_trait::async_trait;
use globset::{Glob, GlobSet, GlobSetBuilder};
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Lists the entries of one directory.
#[derive(Clone, Copy, Debug, Default)]
pub struct LsTool;

#[derive(Deserialize)]
struct Input {
    path: String,
    #[serde(default)]
    ignore: Vec<String>,
}

#[async_trait]
impl Tool for LsTool {
    fn name(&self) -> &str {
        "LS"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "LS",
            "Lists the entries of one directory, sorted by name, with a slash after each \
             subdirectory. The first line is the directory's absolute path. It looks one level \
             deep only. Pass ignore globs, such as \"*.o\", to hide entries by name. Use it to \
             learn a project's layout; to find files by pattern use Glob, and to see a file's \
             content use Read.",
            json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The directory to list."},
                    "ignore": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Globs of entry names to leave out."
                    }
                },
                "required": ["path"]
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Read
    }

    fn describe(&self, input: &Value) -> String {
        format!("LS {}", str_field(input, "path").unwrap_or("?"))
    }

    fn paths(&self, input: &Value, cwd: &Path) -> Vec<PathBuf> {
        str_field(input, "path")
            .map(|p| keel_core::util::absolute(cwd, p))
            .into_iter()
            .collect()
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let input: Input = parse_input(input)?;
        let path = ctx.resolve(&input.path);
        if !std::fs::metadata(&path)?.is_dir() {
            return Err(ToolError::InvalidInput(format!(
                "{} is a file, not a directory; use Read to see it",
                path.display()
            )));
        }
        let mut builder = GlobSetBuilder::new();
        for pattern in &input.ignore {
            let glob = Glob::new(pattern).map_err(|e| {
                ToolError::InvalidInput(format!("bad ignore glob {pattern:?}: {e}"))
            })?;
            builder.add(glob);
        }
        let ignore: GlobSet = builder
            .build()
            .map_err(|e| ToolError::InvalidInput(format!("bad ignore globs: {e}")))?;

        let mut entries: Vec<String> = Vec::new();
        for entry in std::fs::read_dir(&path)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if ignore.is_match(&name) || !ctx.guard.readable(&entry.path()) {
                continue;
            }
            let is_dir = entry
                .file_type()
                .map(|t| t.is_dir() || (t.is_symlink() && entry.path().is_dir()))
                .unwrap_or(false);
            entries.push(if is_dir { format!("{name}/") } else { name });
        }
        entries.sort();
        let count = entries.len();
        let mut text = path.display().to_string();
        for e in entries {
            text.push_str("\n  ");
            text.push_str(&e);
        }
        Ok(ToolOutput::text(ctx.limits.fit(&text)).with_display(format!("{count} entries")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::testing::test_tool_context;

    #[tokio::test]
    async fn ls_sorted_dirs_marked_and_ignores() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::create_dir(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("b.txt"), "").unwrap();
        std::fs::write(dir.path().join("a.o"), "").unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        let ctx = test_tool_context(dir.path());
        let out = LsTool.call(json!({"path": "."}), &ctx).await.unwrap();
        assert_eq!(
            out.text_content(),
            format!(
                "{}\n  Cargo.toml\n  a.o\n  b.txt\n  docs/\n  src/",
                dir.path().display()
            )
        );
        let out = LsTool
            .call(json!({"path": ".", "ignore": ["*.o", "docs"]}), &ctx)
            .await
            .unwrap();
        assert!(!out.text_content().contains("a.o") && !out.text_content().contains("docs"));
        assert!(out.text_content().contains("src/"));
        let err = LsTool
            .call(json!({"path": "b.txt"}), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput(m) if m.contains("Read")));
        let err = LsTool
            .call(json!({"path": "nope"}), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::NotFound(_)));
    }
}
