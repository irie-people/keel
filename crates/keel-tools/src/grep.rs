//! `Grep`: search file contents with a regular expression.

use crate::paths::{mtime, parse_input, relative_display, str_field, walk_files};
use async_trait::async_trait;
use globset::{Glob, GlobMatcher};
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Searches file contents with a regex, over the files a `.gitignore` leaves.
#[derive(Clone, Copy, Debug, Default)]
pub struct GrepTool;

#[derive(Deserialize)]
struct Input {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    output_mode: Option<String>,
    #[serde(rename = "-i", default)]
    case_insensitive: bool,
    #[serde(rename = "-n")]
    line_numbers: Option<bool>,
    #[serde(rename = "-A")]
    after: Option<usize>,
    #[serde(rename = "-B")]
    before: Option<usize>,
    #[serde(rename = "-C")]
    around: Option<usize>,
    head_limit: Option<usize>,
    #[serde(default)]
    multiline: bool,
    #[serde(rename = "type")]
    file_type: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Files,
    Content,
    Count,
}

/// Extensions for a `type` filter: a language name or an extension itself.
fn type_extensions(name: &str) -> Vec<String> {
    let list: &[&str] = match name {
        "rs" | "rust" => &["rs"],
        "go" => &["go"],
        "py" | "python" => &["py", "pyi"],
        "js" | "javascript" => &["js", "jsx", "mjs", "cjs"],
        "ts" | "typescript" => &["ts", "tsx", "mts", "cts"],
        "md" | "markdown" => &["md", "markdown"],
        "toml" => &["toml"],
        "json" => &["json"],
        "yaml" | "yml" => &["yaml", "yml"],
        "sh" | "shell" | "bash" => &["sh", "bash", "zsh"],
        "swift" => &["swift"],
        other => return vec![other.trim_start_matches('.').to_ascii_lowercase()],
    };
    list.iter().map(|s| s.to_string()).collect()
}

/// Collects one file's matches (and context) as output lines.
struct Collector<'a> {
    prefix: &'a str,
    numbers: bool,
    mode: Mode,
    /// Matches seen (count mode) or lines kept (content mode).
    matches: usize,
    lines: Vec<String>,
    /// Stop collecting once this many lines are kept.
    room: usize,
}

impl Collector<'_> {
    fn push(&mut self, number: Option<u64>, text: &[u8], is_match: bool) {
        let text = String::from_utf8_lossy(text);
        let text = text.trim_end_matches(['\n', '\r']);
        let sep = if is_match { ':' } else { '-' };
        self.lines.push(match (self.numbers, number) {
            (true, Some(n)) => format!("{}{sep}{n}{sep}{text}", self.prefix),
            _ => format!("{}{sep}{text}", self.prefix),
        });
    }
}

impl Sink for Collector<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        self.matches += 1;
        match self.mode {
            Mode::Files => return Ok(false),
            Mode::Count => {}
            Mode::Content => {
                let mut number = mat.line_number();
                // A multiline match spans lines: one output line for each.
                for line in mat.bytes().split_inclusive(|&b| b == b'\n') {
                    self.push(number, line, true);
                    number = number.map(|n| n + 1);
                }
            }
        }
        Ok(self.lines.len() < self.room)
    }

    fn context(&mut self, _: &Searcher, ctx: &SinkContext<'_>) -> Result<bool, Self::Error> {
        self.push(ctx.line_number(), ctx.bytes(), false);
        Ok(self.lines.len() < self.room)
    }

    fn context_break(&mut self, _: &Searcher) -> Result<bool, Self::Error> {
        if !self.lines.is_empty() {
            self.lines.push("--".to_string());
        }
        Ok(true)
    }
}

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "Grep"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "Grep",
            "Searches the text of files for a regular expression and reports where it occurs. \
             By default it lists the files that contain a match, newest first; set output_mode \
             to \"content\" to see the matching lines (with -A, -B or -C lines of context) or \
             to \"count\" for the number of matches per file. Limit the search with path, with \
             glob (such as \"*.rs\") or with type (such as \"py\"). Files hidden by .gitignore \
             and binary files are skipped. Use it to find where something is used; to find a \
             file by its name use Glob.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "The regular expression to look for."},
                    "path": {"type": "string", "description": "File or directory to search; the working directory by default."},
                    "glob": {"type": "string", "description": "Only search files whose path matches this glob, such as *.rs."},
                    "type": {"type": "string", "description": "Only search this kind of file: a language (rs, go, py, js, ts, md, toml, json, yaml, sh, swift) or an extension."},
                    "output_mode": {"type": "string", "enum": ["files_with_matches", "content", "count"], "description": "What to report; files_with_matches by default."},
                    "-i": {"type": "boolean", "description": "Ignore case."},
                    "-n": {"type": "boolean", "description": "Show line numbers in content mode; on by default."},
                    "-A": {"type": "integer", "description": "Lines of context after each match (content mode)."},
                    "-B": {"type": "integer", "description": "Lines of context before each match (content mode)."},
                    "-C": {"type": "integer", "description": "Lines of context before and after each match (content mode)."},
                    "head_limit": {"type": "integer", "description": "Show only the first N lines of output."},
                    "multiline": {"type": "boolean", "description": "Let the pattern match across line breaks, with . matching a newline."}
                },
                "required": ["pattern"]
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Read
    }

    fn describe(&self, input: &Value) -> String {
        let pattern = str_field(input, "pattern").unwrap_or("?");
        match str_field(input, "path") {
            Some(p) => format!("Grep \"{pattern}\" {p}"),
            None => format!("Grep \"{pattern}\""),
        }
    }

    fn paths(&self, input: &Value, cwd: &Path) -> Vec<PathBuf> {
        vec![match str_field(input, "path") {
            Some(p) => keel_core::util::absolute(cwd, p),
            None => cwd.to_path_buf(),
        }]
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let input: Input = parse_input(input)?;
        let mode = match input.output_mode.as_deref() {
            None | Some("files_with_matches") => Mode::Files,
            Some("content") => Mode::Content,
            Some("count") => Mode::Count,
            Some(other) => {
                return Err(ToolError::InvalidInput(format!(
                    "output_mode {other:?} is not one of files_with_matches, content, count"
                )));
            }
        };
        let root = match &input.path {
            Some(p) => ctx.resolve(p),
            None => ctx.cwd.clone(),
        };
        std::fs::metadata(&root)?;

        let matcher = RegexMatcherBuilder::new()
            .case_insensitive(input.case_insensitive)
            .multi_line(true)
            .dot_matches_new_line(input.multiline)
            .build(&input.pattern)
            .map_err(|e| ToolError::InvalidInput(format!("invalid regex: {e}")))?;
        let glob: Option<GlobMatcher> = match &input.glob {
            Some(g) => Some(
                Glob::new(g)
                    .map_err(|e| ToolError::InvalidInput(format!("bad glob {g:?}: {e}")))?
                    .compile_matcher(),
            ),
            None => None,
        };
        let extensions: Option<Vec<String>> = input.file_type.as_deref().map(type_extensions);
        let (before, after) = match mode {
            Mode::Content => (
                input.before.or(input.around).unwrap_or(0),
                input.after.or(input.around).unwrap_or(0),
            ),
            _ => (0, 0),
        };
        let numbers = input.line_numbers.unwrap_or(true);
        let multiline = input.multiline;
        let head_limit = input.head_limit;
        let cancel = ctx.cancel.clone();
        let walk_root = root.clone();
        let guard = ctx.guard.clone();

        let lines = tokio::task::spawn_blocking(move || -> Vec<String> {
            let mut files: Vec<(SystemTime, PathBuf)> = Vec::new();
            let accept = |p: &Path| -> bool {
                if let Some(exts) = &extensions {
                    let ext = p
                        .extension()
                        .map(|e| e.to_string_lossy().to_ascii_lowercase())
                        .unwrap_or_default();
                    if !exts.contains(&ext) {
                        return false;
                    }
                }
                if let Some(g) = &glob {
                    let rel = relative_display(&walk_root, p);
                    let name = p.file_name().map(Path::new).unwrap_or(p);
                    if !g.is_match(&rel) && !g.is_match(name) {
                        return false;
                    }
                }
                true
            };
            if walk_root.is_file() {
                files.push((mtime(&walk_root), walk_root.clone()));
            } else {
                walk_files(&walk_root, &cancel, |p| {
                    if accept(p) && guard.readable(p) {
                        files.push((mtime(p), p.to_path_buf()));
                    }
                    true
                });
            }
            if mode == Mode::Files {
                files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            } else {
                files.sort_by(|a, b| a.1.cmp(&b.1));
            }

            let mut searcher = SearcherBuilder::new()
                .line_number(true)
                .before_context(before)
                .after_context(after)
                .multi_line(multiline)
                .binary_detection(BinaryDetection::quit(0))
                .build();
            let room = head_limit.unwrap_or(usize::MAX);
            let mut out: Vec<String> = Vec::new();
            for (_, path) in files {
                if cancel.is_cancelled() || out.len() >= room {
                    break;
                }
                let prefix = path.display().to_string();
                let mut sink = Collector {
                    prefix: &prefix,
                    numbers,
                    mode,
                    matches: 0,
                    lines: Vec::new(),
                    room: room - out.len(),
                };
                if searcher.search_path(&matcher, &path, &mut sink).is_err() || sink.matches == 0 {
                    continue;
                }
                match mode {
                    Mode::Files => out.push(prefix),
                    Mode::Count => out.push(format!("{prefix}:{}", sink.matches)),
                    Mode::Content => {
                        if !out.is_empty() && before + after > 0 {
                            out.push("--".to_string());
                        }
                        out.extend(sink.lines);
                    }
                }
            }
            if let Some(n) = head_limit {
                out.truncate(n);
            }
            out
        })
        .await
        .map_err(|e| ToolError::Failed(e.to_string()))?;
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        if lines.is_empty() {
            return Ok(ToolOutput::text("No matches found").with_display("0 matches"));
        }
        let display = format!("{} lines", lines.len());
        Ok(ToolOutput::text(ctx.limits.fit(&lines.join("\n"))).with_display(display))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::testing::test_tool_context;
    use std::fs::File;
    use std::time::Duration;

    fn put(dir: &Path, name: &str, body: &str, age: u64) {
        let p = dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
        File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(age))
            .unwrap();
    }

    async fn grep(ctx: &ToolContext, input: Value) -> Result<String, ToolError> {
        Ok(GrepTool.call(input, ctx).await?.text_content())
    }

    fn rel(dir: &Path, text: &str) -> String {
        text.replace(&format!("{}/", dir.display()), "")
    }

    #[tokio::test]
    async fn grep_modes_and_context() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "old.txt", "alpha\nneedle one\nomega\n", 100);
        put(
            dir.path(),
            "new.txt",
            "a\nb\nc\nneedle two\nd\ne\nf\nneedle three\n",
            10,
        );
        put(dir.path(), "none.txt", "nothing\n", 5);
        let ctx = test_tool_context(dir.path());
        let out = grep(&ctx, json!({"pattern": "needle"})).await.unwrap();
        assert_eq!(rel(dir.path(), &out), "new.txt\nold.txt");
        let out = grep(&ctx, json!({"pattern": "needle", "output_mode": "count"}))
            .await
            .unwrap();
        assert_eq!(rel(dir.path(), &out), "new.txt:2\nold.txt:1");
        let out = grep(&ctx, json!({"pattern": "needle", "output_mode": "content"}))
            .await
            .unwrap();
        assert_eq!(
            rel(dir.path(), &out),
            "new.txt:4:needle two\nnew.txt:8:needle three\nold.txt:2:needle one"
        );
        let out = grep(
            &ctx,
            json!({"pattern": "needle", "output_mode": "content", "-n": false, "path": "old.txt"}),
        )
        .await
        .unwrap();
        assert_eq!(rel(dir.path(), &out), "old.txt:needle one");
        let out = grep(
            &ctx,
            json!({"pattern": "needle", "output_mode": "content", "-B": 1, "-A": 1}),
        )
        .await
        .unwrap();
        assert_eq!(
            rel(dir.path(), &out),
            "new.txt-3-c\nnew.txt:4:needle two\nnew.txt-5-d\n--\nnew.txt-7-f\nnew.txt:8:needle three\n--\nold.txt-1-alpha\nold.txt:2:needle one\nold.txt-3-omega"
        );
        let out = grep(&ctx, json!({"pattern": "nomatch"})).await.unwrap();
        assert_eq!(out, "No matches found");
    }

    #[tokio::test]
    async fn grep_head_limit_and_case_insensitive() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "a.txt", "Hello\nhello\nHELLO\n", 10);
        put(dir.path(), "b.txt", "hello\n", 20);
        let ctx = test_tool_context(dir.path());
        let out = grep(&ctx, json!({"pattern": "hello", "output_mode": "content"}))
            .await
            .unwrap();
        assert_eq!(out.lines().count(), 2);
        let out = grep(
            &ctx,
            json!({"pattern": "hello", "-i": true, "output_mode": "content"}),
        )
        .await
        .unwrap();
        assert_eq!(out.lines().count(), 4);
        let out = grep(
            &ctx,
            json!({"pattern": "hello", "-i": true, "output_mode": "content", "head_limit": 3}),
        )
        .await
        .unwrap();
        assert_eq!(out.lines().count(), 3);
        let out = grep(
            &ctx,
            json!({"pattern": "hello", "-i": true, "head_limit": 1}),
        )
        .await
        .unwrap();
        assert_eq!(rel(dir.path(), &out), "a.txt");
        let out = grep(&ctx, json!({"pattern": "a\\nb", "multiline": true}))
            .await
            .unwrap();
        assert_eq!(out, "No matches found");
    }

    #[tokio::test]
    async fn grep_glob_and_type_filters() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "src/a.rs", "fn main() {}\n", 10);
        put(dir.path(), "src/b.py", "def main(): pass\n", 10);
        put(dir.path(), "notes.md", "main\n", 10);
        put(dir.path(), "ignored.txt", "main\n", 10);
        put(dir.path(), ".gitignore", "ignored.txt\n", 10);
        put(dir.path(), "bin.dat", "main\u{0}\u{0}", 10);
        let ctx = test_tool_context(dir.path());
        let all = rel(
            dir.path(),
            &grep(&ctx, json!({"pattern": "main"})).await.unwrap(),
        );
        let mut got: Vec<&str> = all.lines().collect();
        got.sort();
        assert_eq!(got, ["notes.md", "src/a.rs", "src/b.py"]);
        let out = grep(&ctx, json!({"pattern": "main", "glob": "*.rs"}))
            .await
            .unwrap();
        assert_eq!(rel(dir.path(), &out), "src/a.rs");
        let out = grep(&ctx, json!({"pattern": "main", "type": "py"}))
            .await
            .unwrap();
        assert_eq!(rel(dir.path(), &out), "src/b.py");
        let out = grep(
            &ctx,
            json!({"pattern": "main", "type": "markdown", "path": "."}),
        )
        .await
        .unwrap();
        assert_eq!(rel(dir.path(), &out), "notes.md");
        let out = grep(
            &ctx,
            json!({"pattern": "main", "path": "src/a.rs", "output_mode": "count"}),
        )
        .await
        .unwrap();
        assert_eq!(rel(dir.path(), &out), "src/a.rs:1");
    }

    #[tokio::test]
    async fn grep_invalid_regex_is_invalid_input() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = test_tool_context(dir.path());
        let err = grep(&ctx, json!({"pattern": "(unclosed"}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput(m) if m.starts_with("invalid regex")));
        let err = grep(&ctx, json!({"pattern": "x", "output_mode": "loud"}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput(_)));
    }

    /// Closes every file named `closed.txt`.
    struct Closed;
    impl keel_core::PathGuard for Closed {
        fn readable(&self, path: &Path) -> bool {
            !path.ends_with("closed.txt")
        }
    }

    #[tokio::test]
    async fn searches_leave_out_what_the_guard_closes() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "open.txt", "needle", 1);
        put(dir.path(), "sub/closed.txt", "needle", 1);
        let mut ctx = test_tool_context(dir.path());
        ctx.guard = std::sync::Arc::new(Closed);
        let grep = GrepTool
            .call(json!({"pattern": "needle"}), &ctx)
            .await
            .unwrap();
        let glob = crate::GlobTool
            .call(json!({"pattern": "**/*.txt"}), &ctx)
            .await
            .unwrap();
        let sub = dir.path().join("sub");
        let ls = crate::LsTool
            .call(json!({"path": sub}), &ctx)
            .await
            .unwrap();
        for out in [&grep, &glob, &ls] {
            assert!(
                !out.text_content().contains("closed.txt"),
                "{}",
                out.text_content()
            );
        }
        assert!(
            grep.text_content().contains("open.txt") && glob.text_content().contains("open.txt")
        );
    }
}
