//! `Read`: show a file with numbered lines, or an image as an image block.

use crate::paths::{image_media_type, parse_input, str_field};
use async_trait::async_trait;
use base64::Engine;
use keel_core::message::{ImageSource, ToolResultContent};
use keel_core::tool::FileSnapshot;
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const DEFAULT_LIMIT: usize = 2000;
const BINARY_PROBE: usize = 8 * 1024;

/// Reads a file: numbered text, or an image block for png, jpg, gif and webp.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReadTool;

#[derive(Deserialize)]
struct Input {
    file_path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &str {
        "Read"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "Read",
            "Reads a file from disk and returns its lines, each starting with its line number. \
             Use it to look at a file before you change it: Edit and Write refuse a file that \
             has not been read in this session. Give an absolute path when you can. A long file \
             comes back in pieces of up to 2000 lines; the last line of a piece says which \
             offset to ask for next, and offset and limit let you jump to a part. Very long \
             lines are cut. Image files (png, jpg, gif, webp) are shown as pictures. It cannot \
             read directories (use LS) or binary files.",
            json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "Path of the file to read."},
                    "offset": {"type": "integer", "description": "First line to show, counting from 1."},
                    "limit": {"type": "integer", "description": "How many lines to show; 2000 at most by default."}
                },
                "required": ["file_path"]
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Read
    }

    fn describe(&self, input: &Value) -> String {
        format!("Read {}", str_field(input, "file_path").unwrap_or("?"))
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
        let meta = std::fs::metadata(&path)?;
        if meta.is_dir() {
            return Err(ToolError::InvalidInput(format!(
                "{} is a directory; use LS to list it",
                path.display()
            )));
        }
        let bytes = std::fs::read(&path)?;
        let snapshot = FileSnapshot::of(&path)?;

        if let Some(media_type) = image_media_type(&path) {
            ctx.files.record_read(&path, snapshot);
            let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
            return Ok(ToolOutput {
                content: vec![ToolResultContent::Image {
                    source: ImageSource {
                        media_type: media_type.to_string(),
                        data,
                    },
                }],
                is_error: false,
                display: Some(format!("image, {} bytes", bytes.len())),
            });
        }
        if bytes.iter().take(BINARY_PROBE).any(|&b| b == 0) {
            return Err(ToolError::InvalidInput(
                "binary file; not shown".to_string(),
            ));
        }
        ctx.files.record_read(&path, snapshot);
        if bytes.is_empty() {
            return Ok(ToolOutput::text("(empty file)").with_display("0 lines"));
        }

        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let total = lines.len();
        let start = input.offset.unwrap_or(1).max(1);
        if start > total {
            return Err(ToolError::InvalidInput(format!(
                "offset {start} is past the end of {}, which has {total} lines",
                path.display()
            )));
        }
        // Keep the window inside what `fit` allows, so it never has to elide
        // the middle and the continue-footer always survives.
        let line_cap = ctx.limits.max_lines.saturating_sub(1).max(1);
        let max_lines = input.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, line_cap);
        let byte_budget = ctx.limits.max_output_bytes.saturating_sub(200);

        let mut out = String::new();
        let mut shown = 0usize;
        for (i, line) in lines.iter().enumerate().skip(start - 1) {
            if shown >= max_lines {
                break;
            }
            let cost = line.len().min(ctx.limits.max_line_chars + 20) + 8;
            if shown > 0 && byte_budget > 0 && out.len() + cost > byte_budget {
                break;
            }
            out.push_str(&format!("{:>6}\t{}\n", i + 1, line));
            shown += 1;
        }
        let next = start + shown;
        let mut out = out.trim_end_matches('\n').to_string();
        if next <= total {
            out.push_str(&format!(
                "\n({} more lines; continue with offset={next})",
                total + 1 - next
            ));
        }
        Ok(ToolOutput::text(ctx.limits.fit(&out)).with_display(format!("{shown} lines")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::testing::test_tool_context;

    fn run(dir: &Path, input: Value) -> Result<ToolOutput, ToolError> {
        let ctx = test_tool_context(dir);
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(ReadTool.call(input, &ctx))
    }

    fn numbered(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\n")).collect()
    }

    #[test]
    fn read_numbers_lines_and_honours_offset_limit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), numbered(10)).unwrap();
        let out = run(dir.path(), json!({"file_path": "a.txt"})).unwrap();
        let text = out.text_content();
        assert!(text.starts_with("     1\tline 1\n     2\tline 2"));
        assert!(text.ends_with("    10\tline 10"));
        let out = run(
            dir.path(),
            json!({"file_path": "a.txt", "offset": 3, "limit": 2}),
        )
        .unwrap();
        assert_eq!(
            out.text_content(),
            "     3\tline 3\n     4\tline 4\n(6 more lines; continue with offset=5)"
        );
    }

    #[test]
    fn read_long_file_footer_tells_how_to_continue() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("big.txt"), numbered(2500)).unwrap();
        let out = run(dir.path(), json!({"file_path": "big.txt"})).unwrap();
        let text = out.text_content();
        assert!(!text.contains("lines left out"));
        let first = text.lines().next().unwrap();
        assert!(first.ends_with("line 1"));
        let last = text.lines().last().unwrap();
        let shown = text.lines().count() - 1;
        assert!(shown > 1000 && shown <= 2000);
        assert_eq!(
            last,
            format!(
                "({} more lines; continue with offset={})",
                2500 - shown,
                shown + 1
            )
        );
        let next = run(
            dir.path(),
            json!({"file_path": "big.txt", "offset": shown + 1}),
        )
        .unwrap();
        assert!(next.text_content().ends_with("  2500\tline 2500"));
    }

    #[test]
    fn read_cuts_long_lines() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("w.txt"), format!("{}\n", "x".repeat(5000))).unwrap();
        let out = run(dir.path(), json!({"file_path": "w.txt"})).unwrap();
        let text = out.text_content();
        assert!(
            text.contains("… [") && text.contains("more chars]"),
            "{text}"
        );
        assert!(text.len() < 2200);
    }

    #[test]
    fn read_binary_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.bin"), [1u8, 0, 2, 3]).unwrap();
        let err = run(dir.path(), json!({"file_path": "b.bin"})).unwrap_err();
        assert_eq!(
            err,
            ToolError::InvalidInput("binary file; not shown".to_string())
        );
    }

    #[test]
    fn read_image_returns_image_block() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("p.PNG"), [137u8, 80, 78, 71]).unwrap();
        let out = run(dir.path(), json!({"file_path": "p.PNG"})).unwrap();
        match &out.content[..] {
            [ToolResultContent::Image { source }] => {
                assert_eq!(source.media_type, "image/png");
                assert_eq!(source.data, "iVBORw==");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn read_directory_points_at_ls() {
        let dir = tempfile::tempdir().unwrap();
        let err = run(dir.path(), json!({"file_path": "."})).unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput(m) if m.contains("LS")));
    }

    #[test]
    fn read_missing_and_empty() {
        let dir = tempfile::tempdir().unwrap();
        let err = run(dir.path(), json!({"file_path": "nope"})).unwrap_err();
        assert!(matches!(err, ToolError::NotFound(_)));
        std::fs::write(dir.path().join("e.txt"), "").unwrap();
        let out = run(dir.path(), json!({"file_path": "e.txt"})).unwrap();
        assert_eq!(out.text_content(), "(empty file)");
    }

    #[test]
    fn read_records_the_file_for_edit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "hello\n").unwrap();
        let ctx = test_tool_context(dir.path());
        assert!(ctx.files.check_before_edit(&file).is_err());
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(ReadTool.call(json!({"file_path": "a.txt", "limit": 1}), &ctx))
            .unwrap();
        assert_eq!(ctx.files.check_before_edit(&file), Ok(()));
    }

    #[test]
    fn read_describe_and_paths() {
        let input = json!({"file_path": "src/main.rs"});
        assert_eq!(ReadTool.describe(&input), "Read src/main.rs");
        assert_eq!(
            ReadTool.paths(&input, Path::new("/home/alice")),
            vec![PathBuf::from("/home/alice/src/main.rs")]
        );
        assert_eq!(ReadTool.access(&input), AccessKind::Read);
    }
}
