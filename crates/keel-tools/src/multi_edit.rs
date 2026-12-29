//! `MultiEdit`: several exact replacements in one file, all or nothing.

use crate::edit::{check_strings, load, replace, save};
use crate::paths::{parse_input, str_field};
use async_trait::async_trait;
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Replaces several pieces of text in one file, in order.
#[derive(Clone, Copy, Debug, Default)]
pub struct MultiEditTool;

#[derive(Deserialize)]
struct Input {
    file_path: String,
    edits: Vec<Value>,
}

#[derive(Deserialize)]
struct Change {
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

#[async_trait]
impl Tool for MultiEditTool {
    fn name(&self) -> &str {
        "MultiEdit"
    }

    fn spec(&self) -> ToolSpec {
        // The shape of an edit is in the description: a nested schema would not
        // fit the token cap.
        ToolSpec::new(
            "MultiEdit",
            "Several Edits to one file, applied in order, all or nothing. \
             Each edit: {old_string, new_string, replace_all?}.",
            json!({
                "type": "object",
                "properties": {
                    "file_path": {"type": "string"},
                    "edits": {"type": "array", "items": {"type": "object"}}
                },
                "required": ["file_path", "edits"]
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Write
    }

    fn describe(&self, input: &Value) -> String {
        format!("MultiEdit {}", str_field(input, "file_path").unwrap_or("?"))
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
        let total = input.edits.len();
        if total == 0 {
            return Err(ToolError::InvalidInput(
                "edits is empty; there is nothing to change".to_string(),
            ));
        }
        // Say which edit failed, in front of the words Edit would use.
        let at = |i: usize, e: ToolError| match e {
            ToolError::InvalidInput(m) => {
                ToolError::InvalidInput(format!("edit {} of {total}: {m}", i + 1))
            }
            other => other,
        };

        let mut changes = Vec::with_capacity(total);
        for (i, edit) in input.edits.into_iter().enumerate() {
            let change: Change = parse_input(edit).map_err(|e| at(i, e))?;
            check_strings(&change.old_string, &change.new_string).map_err(|e| at(i, e))?;
            changes.push(change);
        }

        let old = load(ctx, &path)?;
        let mut text = old.clone();
        let mut count = 0;
        for (i, change) in changes.iter().enumerate() {
            let (next, n) = replace(
                &text,
                &change.old_string,
                &change.new_string,
                change.replace_all,
                &path,
            )
            .map_err(|e| at(i, e))?;
            text = next;
            count += n;
        }
        save(ctx, &path, &old, &text, count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EditTool, ReadTool};
    use keel_core::testing::test_tool_context;
    use proptest::prelude::*;

    async fn read(ctx: &ToolContext) {
        ReadTool
            .call(json!({"file_path": "a.txt"}), ctx)
            .await
            .unwrap();
    }

    async fn multi(ctx: &ToolContext, edits: Value) -> Result<ToolOutput, ToolError> {
        MultiEditTool
            .call(json!({"file_path": "a.txt", "edits": edits}), ctx)
            .await
    }

    fn setup(content: &str) -> (tempfile::TempDir, PathBuf, ToolContext) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, content).unwrap();
        let ctx = test_tool_context(dir.path());
        (dir, file, ctx)
    }

    fn e(old: &str, new: &str) -> Value {
        json!({"old_string": old, "new_string": new})
    }

    #[tokio::test]
    async fn a_later_edit_works_on_the_result_of_an_earlier_one() {
        let (_dir, file, ctx) = setup("alpha\nbeta\n");
        read(&ctx).await;
        let out = multi(&ctx, json!([e("beta", "gamma"), e("gamma\n", "delta\n")]))
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "alpha\ndelta\n");
        assert_eq!(
            out.text_content(),
            format!("Edited {} (2 replacements)", file.display())
        );
        let diff = out.display.unwrap();
        assert!(diff.contains("-beta") && diff.contains("+delta"), "{diff}");
        // The result counts as read.
        multi(&ctx, json!([e("delta", "beta")])).await.unwrap();
    }

    #[tokio::test]
    async fn a_failing_third_edit_leaves_the_file_untouched() {
        let (_dir, file, ctx) = setup("one two three x x\n");
        read(&ctx).await;
        let cases = [
            (
                e("zzz", "q"),
                format!(
                    "edit 3 of 3: old_string was not found in {}; read the file again and copy \
                     the text exactly",
                    file.display()
                ),
            ),
            (
                e("x", "q"),
                "edit 3 of 3: old_string matches 2 places; add more context or set replace_all"
                    .to_string(),
            ),
            (
                e("same", "same"),
                "edit 3 of 3: old_string and new_string are the same; there is nothing to change"
                    .to_string(),
            ),
            (
                e("", "q"),
                "edit 3 of 3: old_string is empty; to create or replace a whole file use Write"
                    .to_string(),
            ),
        ];
        for (third, message) in cases {
            let err = multi(&ctx, json!([e("one", "1"), e("two", "2"), third]))
                .await
                .unwrap_err();
            assert_eq!(err, ToolError::InvalidInput(message));
            assert_eq!(
                std::fs::read_to_string(&file).unwrap(),
                "one two three x x\n"
            );
        }
        let err = multi(&ctx, json!([{"old_string": "one"}]))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, ToolError::InvalidInput(m) if m.starts_with("edit 1 of 1: ") && m.contains("new_string")),
            "{err:?}"
        );
        let err = multi(&ctx, json!([])).await.unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput(_)));
    }

    #[tokio::test]
    async fn replace_all_counts_every_place() {
        let (_dir, file, ctx) = setup("x\nx\ny\n");
        read(&ctx).await;
        let edits = json!([
            {"old_string": "x", "new_string": "q", "replace_all": true},
            e("y", "z"),
        ]);
        let out = multi(&ctx, edits).await.unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "q\nq\nz\n");
        assert!(out.text_content().ends_with("(3 replacements)"));
    }

    #[tokio::test]
    async fn an_unread_or_changed_file_is_refused_as_edit_refuses_it() {
        let (_dir, file, ctx) = setup("x\n");
        let edit = EditTool
            .call(
                json!({"file_path": "a.txt", "old_string": "x", "new_string": "y"}),
                &ctx,
            )
            .await
            .unwrap_err();
        assert_eq!(multi(&ctx, json!([e("x", "y")])).await.unwrap_err(), edit);
        read(&ctx).await;
        std::fs::write(&file, "x and more\n").unwrap();
        let err = multi(&ctx, json!([e("x", "y")])).await.unwrap_err();
        assert!(matches!(err, ToolError::Failed(m) if m.contains("changed since")));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "x and more\n");
    }

    #[tokio::test]
    async fn crlf_line_endings_are_kept() {
        let (_dir, file, ctx) = setup("one\r\ntwo\r\nthree\r\n");
        read(&ctx).await;
        multi(&ctx, json!([e("one", "1"), e("two\r\n", "2\r\n")]))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"1\r\n2\r\nthree\r\n");
    }

    #[test]
    fn paths_and_description_name_the_file() {
        let input = json!({"file_path": "src/a.rs", "edits": []});
        assert_eq!(
            MultiEditTool.paths(&input, Path::new("/home/alice")),
            [PathBuf::from("/home/alice/src/a.rs")]
        );
        assert_eq!(MultiEditTool.describe(&input), "MultiEdit src/a.rs");
    }

    proptest! {
        #[test]
        fn multi_edit_is_edit_applied_one_at_a_time(
            start in "[abc\n]{1,30}",
            picks in proptest::collection::vec((0usize..64, 1usize..5, "[abc\n]{0,4}", any::<bool>()), 1..6),
        ) {
            // Grow a list of edits that each apply to the text left by the
            // ones before, checking each with Edit itself.
            let (_one, one_file, one_ctx) = setup(&start);
            let (_all, all_file, all_ctx) = setup(&start);
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            let edits = rt.block_on(async {
                read(&one_ctx).await;
                let mut edits = Vec::new();
                for (from, len, new, all) in picks {
                    let text = std::fs::read_to_string(&one_file).unwrap();
                    if text.is_empty() {
                        break;
                    }
                    let from = from % text.len();
                    let old = &text[from..text.len().min(from + len)];
                    let all = all || text.matches(old).count() > 1;
                    if old == new {
                        continue;
                    }
                    let edit = json!({"file_path": "a.txt", "old_string": old, "new_string": new, "replace_all": all});
                    EditTool.call(edit.clone(), &one_ctx).await.unwrap();
                    edits.push(edit);
                }
                edits
            });
            prop_assume!(!edits.is_empty());
            rt.block_on(async {
                read(&all_ctx).await;
                multi(&all_ctx, Value::Array(edits)).await.unwrap();
            });
            prop_assert_eq!(std::fs::read(&all_file).unwrap(), std::fs::read(&one_file).unwrap());
        }
    }
}
