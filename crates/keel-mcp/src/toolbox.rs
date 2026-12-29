//! The MCP tools of a session, in its registry.

use crate::client::McpClients;
use keel_core::tool::{
    AccessKind, CALL_TOOL, FIND_TOOL, Tool, ToolContext, ToolError, ToolOutput, ToolRegistry,
    ToolSource, ToolSpec, validate_input,
};
use keel_core::{async_trait, util};
use serde_json::{Value, json};
use std::sync::Arc;

/// How many tools `FindTool` gives when the call names no limit, and at most.
const FIND_DEFAULT: u64 = 5;
const FIND_MAX: u64 = 20;
/// The longest tool name every provider takes. A longer one in the tool list
/// would fail every request.
const MAX_LISTED_NAME: usize = 64;

/// Give a session its MCP tools. The clients become a tool source; the tools
/// a server's config lists as `inline` are registered under their own names,
/// while their descriptions fit `inline_tokens` together; and `FindTool` and
/// `CallTool` are added when any tool is left behind them. With no server
/// that has a tool, nothing is added, so the request does not grow.
///
/// Returns notes for the user: each tool asked for inline that is not.
pub fn register(
    registry: &mut ToolRegistry,
    clients: Arc<McpClients>,
    inline_tokens: u32,
) -> Vec<String> {
    let mut notes: Vec<String> = clients
        .missing_inline()
        .into_iter()
        .map(|(server, tool)| format!("MCP server {server:?} has no tool {tool:?} to show inline"))
        .collect();
    let count = clients.tool_count();
    if count == 0 {
        return notes;
    }
    let mut listed = 0;
    let mut spent = 0;
    for tool in clients.inline() {
        let name = tool.name().to_string();
        if name.len() > MAX_LISTED_NAME {
            notes.push(format!(
                "{name} is found with {FIND_TOOL}: its name is too long to show inline"
            ));
            continue;
        }
        let cost = tokens(&tool.spec());
        if spent + cost > u64::from(inline_tokens) {
            notes.push(format!(
                "{name} is found with {FIND_TOOL}: its {cost} tokens do not fit the \
                 {inline_tokens} that inline tools may take"
            ));
            continue;
        }
        spent += cost;
        listed += 1;
        registry.register(tool);
    }
    registry.add_source(clients);
    if listed < count {
        let sources = registry.sources().to_vec();
        registry.register(Arc::new(FindTool {
            sources: sources.clone(),
        }));
        registry.register(Arc::new(CallTool { sources }));
    }
    notes
}

fn tokens(spec: &ToolSpec) -> u64 {
    util::estimate_tokens(&json!(spec).to_string())
}

/// Searches the registry's sources.
struct FindTool {
    sources: Vec<Arc<dyn ToolSource>>,
}

#[async_trait]
impl Tool for FindTool {
    fn name(&self) -> &str {
        FIND_TOOL
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            FIND_TOOL,
            "Find more tools by keyword.",
            json!({
                "type": "object",
                "properties": {"query": {"type": "string"}, "limit": {"type": "integer"}},
                "required": ["query"],
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Read
    }

    fn describe(&self, input: &Value) -> String {
        let query = input.get("query").and_then(Value::as_str).unwrap_or("");
        format!("{FIND_TOOL} {}", util::truncate_middle(query, 120))
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        validate_input(&self.spec().input_schema, &input).map_err(ToolError::InvalidInput)?;
        let query = input.get("query").and_then(Value::as_str).unwrap_or("");
        let limit = input
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(FIND_DEFAULT)
            .clamp(1, FIND_MAX) as usize;
        let mut found = Vec::new();
        for source in &self.sources {
            found.extend(source.find(query, limit - found.len()).await);
            if found.len() >= limit {
                break;
            }
        }
        if found.is_empty() {
            return Ok(ToolOutput::text(format!(
                "No tool matches {:?}. An empty query lists what there is.",
                util::truncate_middle(query, 200)
            ))
            .with_display("no tools"));
        }
        let shown = format!("{} tools", found.len());
        Ok(ToolOutput::text(listing(&found, ctx.limits.max_output_bytes)).with_display(shown))
    }
}

/// The specs, one JSON object a line, in at most `max_bytes` (0 is no limit).
/// A schema cut in half is worse than none, so a spec that does not fit is
/// named instead, and one whose name does not fit either is counted.
fn listing(found: &[ToolSpec], max_bytes: usize) -> String {
    let max_bytes = if max_bytes == 0 {
        usize::MAX
    } else {
        max_bytes
    };
    // The names and the count need some of the room.
    let for_specs = max_bytes - max_bytes / 8;
    let for_names = max_bytes.saturating_sub(60);
    let mut text = format!("Call one with {CALL_TOOL}.");
    let mut unshown = Vec::new();
    for spec in found {
        let line = json!(spec).to_string();
        if text.len() + line.len() < for_specs {
            text.push('\n');
            text.push_str(&line);
        } else {
            unshown.push(spec.name.as_str());
        }
    }
    let mut unnamed = 0;
    let mut before = "\nToo long to show here: ";
    for name in unshown {
        if text.len() + before.len() + name.len() < for_names {
            text.push_str(before);
            text.push_str(name);
            before = ", ";
        } else {
            unnamed += 1;
        }
    }
    if unnamed > 0 {
        text.push_str(&format!("\n{unnamed} more do not fit here."));
    }
    text
}

/// Calls a tool found with [`FindTool`]. [`ToolRegistry::resolve`] turns a
/// call to it into the tool it names before the loop runs anything; this is
/// for a caller that did not resolve.
struct CallTool {
    sources: Vec<Arc<dyn ToolSource>>,
}

#[async_trait]
impl Tool for CallTool {
    fn name(&self) -> &str {
        CALL_TOOL
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            CALL_TOOL,
            "Call a tool found with FindTool.",
            json!({
                "type": "object",
                "properties": {"name": {"type": "string"}, "input": {"type": "object"}},
                "required": ["name", "input"],
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Execute
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        // The same reading of the input as every other call gets.
        let mut registry = ToolRegistry::new();
        for source in &self.sources {
            registry.add_source(source.clone());
        }
        let (tool, input) = registry.resolve(CALL_TOOL, input).await?;
        validate_input(&tool.spec().input_schema, &input).map_err(ToolError::InvalidInput)?;
        tool.call(input, ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{clients_with, plain_tool};
    use keel_core::testing::test_tool_context;
    use std::path::Path;

    fn names(registry: &ToolRegistry) -> Vec<String> {
        registry.names().into_iter().map(str::to_string).collect()
    }

    #[tokio::test]
    async fn a_hundred_tools_cost_the_request_two_small_ones() {
        let tools = (0..100)
            .map(|n| plain_tool(&format!("tool_{n}"), "Does one of a hundred things."))
            .collect();
        let mut registry = ToolRegistry::new();
        let notes = register(&mut registry, clients_with(tools, &[]).await, 300);
        assert!(notes.is_empty());
        assert_eq!(names(&registry), [CALL_TOOL, FIND_TOOL]);
        let cost = util::estimate_tokens(&json!(registry.specs()).to_string());
        assert!(cost <= 130, "{cost} tokens");
    }

    #[tokio::test]
    async fn without_a_tool_nothing_is_registered() {
        let mut registry = ToolRegistry::new();
        register(&mut registry, Arc::default(), 300);
        register(&mut registry, clients_with(Vec::new(), &[]).await, 300);
        assert!(registry.is_empty() && registry.sources().is_empty());
    }

    #[tokio::test]
    async fn inline_tools_are_listed_while_they_fit() {
        let tools = || {
            vec![
                plain_tool("a", "Small."),
                plain_tool("b", &"Long. ".repeat(40)),
                plain_tool("c", "Small."),
            ]
        };
        let a = "mcp__git_hub__a";
        let c = "mcp__git_hub__c";

        let clients = clients_with(tools(), &["c", "b", "a", "gone"]).await;
        let mut registry = ToolRegistry::new();
        let notes = register(&mut registry, clients, 120);
        assert_eq!(names(&registry), [CALL_TOOL, FIND_TOOL, a, c]);
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("\"gone\""));
        assert!(notes[1].contains("mcp__git_hub__b") && notes[1].contains("120"));

        // With every tool in the list there is nothing left to find.
        let clients = clients_with(tools(), &["a", "b", "c"]).await;
        let mut registry = ToolRegistry::new();
        assert!(register(&mut registry, clients, 10_000).is_empty());
        assert_eq!(registry.len(), 3);
        assert_eq!(registry.sources().len(), 1);
    }

    #[tokio::test]
    async fn a_found_tool_is_called_through_resolve_and_without_it() {
        let tools = vec![plain_tool("search", "Searches the code.")];
        let mut registry = ToolRegistry::new();
        register(&mut registry, clients_with(tools, &[]).await, 300);
        let ctx = test_tool_context(Path::new("/"));

        let find = registry.get(FIND_TOOL).unwrap();
        assert_eq!(find.access(&json!({})), AccessKind::Read);
        let found = find.call(json!({"query": "code"}), &ctx).await.unwrap();
        let text = found.text_content();
        let spec: ToolSpec = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
        assert_eq!(spec.name, "mcp__git_hub__search");
        assert_eq!(spec.input_schema["type"], "object");
        let none = find.call(json!({"query": "boat"}), &ctx).await.unwrap();
        assert!(none.text_content().contains("No tool matches"));
        assert!(find.call(json!({}), &ctx).await.is_err());

        let wrapped = json!({"name": spec.name, "input": {"q": "x"}});
        let (tool, input) = registry.resolve(CALL_TOOL, wrapped.clone()).await.unwrap();
        assert_eq!(tool.name(), "mcp__git_hub__search");
        let resolved = tool.call(input, &ctx).await.unwrap();
        assert_eq!(resolved.text_content(), r#"{"q":"x"}"#);

        let call = registry.get(CALL_TOOL).unwrap();
        assert_eq!(call.access(&wrapped), AccessKind::Execute);
        assert_eq!(call.call(wrapped, &ctx).await.unwrap(), resolved);
        let wrong = json!({"name": spec.name, "input": {"q": 1}});
        let wrong = call.call(wrong, &ctx).await;
        assert!(
            matches!(wrong, Err(ToolError::InvalidInput(_))),
            "{wrong:?}"
        );
    }

    #[test]
    fn a_spec_that_does_not_fit_is_named_and_never_cut() {
        let spec = |name: &str, size| ToolSpec::new(name, "x".repeat(size), json!({}));
        let text = listing(&[spec("big", 500), spec("small", 5)], 200);
        assert!(text.contains(r#""name":"small""#));
        assert!(text.ends_with("Too long to show here: big"));
        // Nor is a name; what is left over is counted.
        let long = "n".repeat(500);
        let text = listing(&[spec(&long, 5), spec("big", 500), spec(&long, 5)], 200);
        assert!(
            text.ends_with("here: big\n2 more do not fit here."),
            "{text}"
        );
        assert!(text.len() <= 200);
    }
}
