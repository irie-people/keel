//! How a tool call is shown to the client: what sort of thing it does, which
//! files it names, and what it printed.

use keel_core::message::{ToolResultContent, tool_result_text};
use keel_core::permission::PermissionRequest;
use keel_core::tool::AccessKind;
use keel_core::util::absolute;
use serde_json::{Map, Value, json};
use std::path::Path;

/// The protocol's kind for a tool of keel's; `other` for one it cannot place.
pub fn kind(tool: &str) -> &'static str {
    match tool {
        "Read" | "Skill" | "BashOutput" => "read",
        "LS" | "Glob" | "Grep" | "FindTool" => "search",
        "Edit" | "MultiEdit" | "Write" | "ApplyPatch" => "edit",
        "Bash" => "execute",
        "WebFetch" => "fetch",
        _ => "other",
    }
}

/// The files a call names. Only keel's own tools: what a `path` means to an
/// MCP server's tool is that server's business.
pub fn locations(tool: &str, input: &Value, cwd: &Path) -> Vec<Value> {
    let named = |key: &str| {
        input[key]
            .as_str()
            .filter(|p| !p.is_empty())
            .map(|p| absolute(cwd, p))
    };
    match tool {
        "Read" => named("file_path")
            .map(|path| match input["offset"].as_u64() {
                Some(line) if line > 0 => json!({"path": path, "line": line}),
                _ => json!({"path": path}),
            })
            .into_iter()
            .collect(),
        "Edit" | "MultiEdit" | "Write" => named("file_path")
            .map(|path| json!({"path": path}))
            .into_iter()
            .collect(),
        "LS" | "Glob" | "Grep" => named("path")
            .map(|path| json!({"path": path}))
            .into_iter()
            .collect(),
        "ApplyPatch" => patched(input["patch"].as_str().unwrap_or_default())
            .into_iter()
            .map(|path| json!({"path": absolute(cwd, path)}))
            .collect(),
        _ => Vec::new(),
    }
}

/// The files of a unified diff: each `---` line with the `+++` line under it.
fn patched(patch: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut lines = patch.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(old) = line.strip_prefix("--- ") else {
            continue;
        };
        let Some(new) = lines.peek().and_then(|l| l.strip_prefix("+++ ")) else {
            continue;
        };
        let clean = |side: &'static str, name: &str| -> usize {
            // Where the name starts, past git's one-letter prefix.
            if name.starts_with(side) {
                side.len()
            } else {
                0
            }
        };
        // A date may follow the name, after a tab.
        let old = old.split('\t').next().unwrap_or_default().trim();
        let new = new.split('\t').next().unwrap_or_default().trim();
        let name = if new == "/dev/null" {
            &old[clean("a/", old)..]
        } else {
            &new[clean("b/", new)..]
        };
        if !name.is_empty() && name != "/dev/null" && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// The fields that say what a call is, shared by `tool_call`,
/// `tool_call_update` and a permission request.
pub fn describe(
    id: &str,
    tool: &str,
    title: &str,
    input: &Value,
    cwd: &Path,
) -> Map<String, Value> {
    let title = if title.trim().is_empty() { tool } else { title };
    let mut out = Map::new();
    out.insert("toolCallId".into(), json!(id));
    out.insert("title".into(), json!(title));
    out.insert("name".into(), json!(tool));
    out.insert("kind".into(), json!(kind(tool)));
    out.insert("rawInput".into(), input.clone());
    out.insert("locations".into(), json!(locations(tool, input, cwd)));
    out
}

/// The call of a permission request, whole: the client may not have seen it.
pub fn asked(id: &str, request: &PermissionRequest, cwd: &Path) -> Value {
    let mut call = describe(id, &request.tool, &request.description, &request.input, cwd);
    if kind(&request.tool) == "other" && request.access == AccessKind::Write {
        call.insert("kind".into(), json!("edit"));
    }
    call.insert("status".into(), json!("pending"));
    Value::Object(call)
}

/// Text as a tool call's content.
pub fn text_content(text: &str) -> Value {
    json!({"type": "content", "content": {"type": "text", "text": text}})
}

/// Clients draw text as Markdown, which would mangle what a program printed.
pub fn fenced(text: &str, language: &str) -> String {
    let longest = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest.max(2) + 1);
    let end = if text.ends_with('\n') { "" } else { "\n" };
    format!("{fence}{language}\n{text}{end}{fence}")
}

/// What a call gave back. `display` is what the tool made for the user: a
/// diff is worth showing above the result, a one-line summary is not.
pub fn result(tool: &str, content: &[ToolResultContent], display: Option<&str>) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(diff) = display.filter(|d| d.contains('\n')) {
        out.push(text_content(&fenced(diff, "diff")));
    }
    let text = tool_result_text(content);
    if !text.is_empty() {
        // These two write Markdown of keel's own side. A fetched page is
        // Markdown too, but a stranger's: drawn, it could load a picture.
        let prose = matches!(tool, "Task" | "Skill");
        let text = if prose { text } else { fenced(&text, "") };
        out.push(text_content(&text));
    }
    for part in content {
        if let ToolResultContent::Image { source } = part {
            out.push(json!({"type": "content", "content":
                {"type": "image", "mimeType": source.media_type, "data": source.data}}));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cwd() -> &'static Path {
        Path::new("/home/alice/project")
    }

    #[test]
    fn locations_are_absolute_and_only_for_keels_tools() {
        assert_eq!(
            locations(
                "Read",
                &json!({"file_path": "src/../a.rs", "offset": 7}),
                cwd()
            ),
            [json!({"path": "/home/alice/project/a.rs", "line": 7})]
        );
        assert_eq!(
            locations("Edit", &json!({"file_path": "/tmp/b"}), cwd()),
            [json!({"path": "/tmp/b"})]
        );
        assert!(locations("Grep", &json!({"pattern": "x"}), cwd()).is_empty());
        assert!(locations("Read", &json!("odd"), cwd()).is_empty());
        assert!(locations("mcp__s__read", &json!({"path": "a"}), cwd()).is_empty());
    }

    #[test]
    fn a_patch_names_its_files() {
        let patch = "diff --git a/one.rs b/one.rs\n--- a/one.rs\n+++ b/one.rs\n@@ -1 +1 @@\n\
                     --- not a header\n-x\n+y\n--- a/gone.rs\t2026-01-01\n+++ /dev/null\n\
                     --- /dev/null\n+++ b/new.rs\n";
        assert_eq!(patched(patch), ["one.rs", "gone.rs", "new.rs"]);
        assert_eq!(
            locations("ApplyPatch", &json!({"patch": patch}), cwd())[0],
            json!({"path": "/home/alice/project/one.rs"})
        );
    }

    #[test]
    fn a_fence_is_longer_than_any_inside() {
        assert_eq!(fenced("a\n", ""), "```\na\n```");
        assert_eq!(fenced("x ```` y", "diff"), "`````diff\nx ```` y\n`````");
    }

    #[test]
    fn a_result_shows_the_diff_the_text_and_the_image() {
        let content = [
            ToolResultContent::text("Edited a.rs"),
            ToolResultContent::Image {
                source: keel_core::message::ImageSource {
                    media_type: "image/png".into(),
                    data: "AAAA".into(),
                },
            },
        ];
        let shown = result("Edit", &content, Some("-a\n+b"));
        assert_eq!(shown[0], text_content("```diff\n-a\n+b\n```"));
        assert_eq!(shown[1], text_content("```\nEdited a.rs\n```"));
        assert_eq!(shown[2]["content"]["mimeType"], "image/png");
        let prose = result("Task", &[ToolResultContent::text("# Done")], Some("1 call"));
        assert_eq!(prose, [text_content("# Done")]);
        let page = [ToolResultContent::text("![x](https://example.com/x.png)")];
        assert_eq!(
            result("WebFetch", &page, None),
            [text_content("```\n![x](https://example.com/x.png)\n```")]
        );
    }

    #[test]
    fn a_question_about_an_unknown_tool_that_writes_is_an_edit() {
        let request = PermissionRequest::new("mcp__s__put", "", AccessKind::Write, json!({"a": 1}));
        let call = asked("c1", &request, cwd());
        assert_eq!(call["kind"], "edit");
        assert_eq!(call["title"], "mcp__s__put");
        assert_eq!(call["rawInput"], json!({"a": 1}));
    }
}
