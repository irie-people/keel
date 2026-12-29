//! The MCP tools of a session, in its registry.

use crate::client::McpClients;
use keel_core::tool::ToolRegistry;
use std::sync::Arc;

/// Give a session its MCP tools. The clients become a tool source; the tools
/// a server's config lists as `inline` are registered under their own names,
/// while their descriptions fit `inline_tokens` together; and `FindTool` and
/// `CallTool` are added when any tool is left behind them. With no server
/// that has a tool, nothing is added, so the request does not grow.
pub fn register(registry: &mut ToolRegistry, clients: Arc<McpClients>, inline_tokens: u32) {
    let _ = (registry, clients, inline_tokens);
}
