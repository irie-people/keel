//! keel-mcp: the Model Context Protocol, both ways.
//!
//! [`client`] connects keel to MCP servers and offers their tools to the
//! model as one [`keel_core::ToolSource`]; [`toolbox`] puts them in a
//! session's registry, behind the two tools the model reaches them through;
//! [`server`] is `keel mcp`: keel itself as an MCP server, through which
//! another agent starts keel sessions and follows them.
#![forbid(unsafe_code)]

pub mod client;
pub mod server;
pub mod toolbox;

pub use client::{ClientOptions, McpClients, ServerState, ServerStatus};
pub use server::{McpServeError, ServeOptions, serve};
