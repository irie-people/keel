//! `Glob`: find files by name pattern, newest first.

use crate::paths::{mtime, parse_input, relative_display, str_field, walk_files};
use async_trait::async_trait;
use globset::GlobBuilder;
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const MAX_RESULTS: usize = 100;

/// Finds files whose path under a directory matches a glob.
#[derive(Clone, Copy, Debug, Default)]
pub struct GlobTool;

#[derive(Deserialize)]
struct Input {
    pattern: String,
    path: Option<String>,
}

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str {
        "Glob"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "Glob",
            "Finds files by name pattern, such as \"**/*.rs\" or \"src/**/test_*.py\", and \
             lists them newest first, up to 100. The pattern is matched against each file's \
             path below the search directory, so \"*.rs\" means only the top level and \
             \"**/*.rs\" means every level. Files hidden by .gitignore are skipped. Use it when \
             you know part of a file's name; to search inside files use Grep, and to see one \
             directory use LS.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "The glob to match, relative to the search directory."},
                    "path": {"type": "string", "description": "Directory to search; the working directory by default."}
                },
                "required": ["pattern"]
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Read
    }

    fn describe(&self, input: &Value) -> String {
        format!("Glob {}", str_field(input, "pattern").unwrap_or("?"))
    }

    fn paths(&self, input: &Value, cwd: &Path) -> Vec<PathBuf> {
        vec![match str_field(input, "path") {
            Some(p) => keel_core::util::absolute(cwd, p),
            None => cwd.to_path_buf(),
        }]
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let input: Input = parse_input(input)?;
        let root = match &input.path {
            Some(p) => ctx.resolve(p),
            None => ctx.cwd.clone(),
        };
        if !std::fs::metadata(&root)?.is_dir() {
            return Err(ToolError::InvalidInput(format!(
                "{} is not a directory",
                root.display()
            )));
        }
        let matcher = GlobBuilder::new(&input.pattern)
            .literal_separator(true)
            .build()
            .map_err(|e| ToolError::InvalidInput(format!("bad glob pattern: {e}")))?
            .compile_matcher();
        let cancel = ctx.cancel.clone();
        let walk_root = root.clone();
        let guard = ctx.guard.clone();
        let mut found = tokio::task::spawn_blocking(move || {
            let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
            walk_files(&walk_root, &cancel, |p| {
                if matcher.is_match(relative_display(&walk_root, p)) && guard.readable(p) {
                    found.push((mtime(p), p.to_path_buf()));
                }
                true
            });
            found
        })
        .await
        .map_err(|e| ToolError::Failed(e.to_string()))?;
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        if found.is_empty() {
            return Ok(ToolOutput::text("No files matched").with_display("0 files"));
        }
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let total = found.len();
        let mut lines: Vec<String> = found
            .iter()
            .take(MAX_RESULTS)
            .map(|(_, p)| p.display().to_string())
            .collect();
        if total > MAX_RESULTS {
            lines.push(format!("({} more)", total - MAX_RESULTS));
        }
        Ok(ToolOutput::text(ctx.limits.fit(&lines.join("\n")))
            .with_display(format!("{total} files")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::testing::test_tool_context;
    use std::fs::File;
    use std::time::{Duration, SystemTime};

    fn touch(path: &Path, age_secs: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let f = File::create(path).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(age_secs))
            .unwrap();
    }

    #[tokio::test]
    async fn glob_orders_newest_first_and_caps_at_100() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..105u64 {
            touch(&dir.path().join(format!("src/f{i:03}.rs")), 1000 - i);
        }
        touch(&dir.path().join("other.txt"), 1);
        let ctx = test_tool_context(dir.path());
        let out = GlobTool
            .call(json!({"pattern": "**/*.rs"}), &ctx)
            .await
            .unwrap();
        let lines: Vec<String> = out.text_content().lines().map(String::from).collect();
        assert_eq!(lines.len(), 101);
        assert_eq!(
            lines[0],
            dir.path().join("src/f104.rs").display().to_string()
        );
        assert_eq!(
            lines[99],
            dir.path().join("src/f005.rs").display().to_string()
        );
        assert_eq!(lines[100], "(5 more)");
        let out = GlobTool
            .call(json!({"pattern": "*.txt"}), &ctx)
            .await
            .unwrap();
        assert_eq!(
            out.text_content(),
            dir.path().join("other.txt").display().to_string()
        );
        let out = GlobTool
            .call(json!({"pattern": "*.rs"}), &ctx)
            .await
            .unwrap();
        assert_eq!(out.text_content(), "No files matched");
    }

    #[tokio::test]
    async fn glob_respects_gitignore() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".gitignore"), "target/\n*.log\n").unwrap();
        touch(&dir.path().join("target/x.rs"), 5);
        touch(&dir.path().join("a.log"), 5);
        touch(&dir.path().join("keep.rs"), 5);
        touch(&dir.path().join(".hidden/h.rs"), 5);
        touch(&dir.path().join(".git/objects/o.rs"), 5);
        let ctx = test_tool_context(dir.path());
        let out = GlobTool
            .call(json!({"pattern": "**/*.rs"}), &ctx)
            .await
            .unwrap();
        let text = out.text_content();
        assert!(text.contains("keep.rs") && text.contains("h.rs"), "{text}");
        assert!(
            !text.contains("target") && !text.contains(".git/"),
            "{text}"
        );
        let out = GlobTool
            .call(json!({"pattern": "*.log"}), &ctx)
            .await
            .unwrap();
        assert_eq!(out.text_content(), "No files matched");
    }
}
