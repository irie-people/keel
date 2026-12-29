//! keel-core: the shared vocabulary of the keel coding-agent harness.
//!
//! Every other crate depends on this one and on nothing else of keel's, except
//! the `keel` binary (keel-cli), which is the composition root that wires the
//! concrete implementations together. Keep this crate free of I/O-heavy
//! dependencies: it holds data types, traits and small pure helpers.
//!
//! What exists:
//!
//! - [`ids`]: session and checkpoint ids, event sequence numbers.
//! - [`message`]: the provider-neutral conversation (messages and content blocks).
//! - [`provider`]: talking to a model ([`provider::Provider`]), requests, stream events,
//!   usage, tool specs, model catalog entries and the [`provider::ProviderRegistry`].
//! - [`money`]: integer micro-dollar amounts and pricing.
//! - [`tool`]: the [`tool::Tool`] trait, its context, outputs, limits, the file
//!   tracker, the [`tool::ToolRegistry`] and [`tool::ToolSource`], for tools
//!   that are found on demand.
//! - [`event`]: the event-sourced session log, [`event::transcript`] and
//!   [`event::in_force`], which is how a rewind is read.
//! - [`permission`]: modes, requests, the mode's decision, the
//!   [`permission::PermissionPolicy`] and the [`permission::Approver`].
//! - [`store`]: [`store::SessionMeta`] and the [`store::SessionStore`] trait.
//! - [`context`]: the [`context::ContextEngine`] trait and the budget.
//! - [`config`]: [`config::KeelConfig`], read from the user's and the project's files.
//! - [`hooks`]: the moments a user's program can run at, what it is told and
//!   what it may answer ([`hooks::HookRunner`]), in Claude Code's dialect.
//! - [`ext`]: skills, slash commands and subagent definitions ([`ext::Catalog`]).
//! - [`checkpoint`]: copies of the work tree to rewind to ([`checkpoint::Checkpointer`]).
//! - [`inbox`]: what arrives for the model while a turn runs.
//! - [`host`]: [`host::SessionHost`] and [`host::HostFactory`], the one way
//!   the terminal, an editor, another agent or a parent session drives a session.
//! - [`rpc`]: JSON-RPC 2.0 a line at a time, shared by MCP and ACP.
//! - [`util`]: token estimates, path helpers and keel's directories.
//! - `testing` (feature `testing`): test doubles shared by all crates:
//!   [`testing::ScriptedProvider`], [`testing::MemoryStore`],
//!   [`testing::AutoApprover`], [`testing::EchoTool`], [`testing::FakeHooks`],
//!   [`testing::FakeCheckpoints`], [`testing::ScriptedHosts`].

#![forbid(unsafe_code)]

pub mod checkpoint;
pub mod config;
pub mod context;
pub mod event;
pub mod ext;
pub mod hooks;
pub mod host;
pub mod ids;
pub mod inbox;
pub mod message;
pub mod money;
pub mod permission;
pub mod provider;
pub mod rpc;
pub mod store;
pub mod tool;
pub mod util;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use async_trait::async_trait;
pub use tokio_util::sync::CancellationToken;

pub use checkpoint::{CheckpointError, Checkpointer, NoCheckpoints, RewindReport};
pub use config::{
    CheckpointConfig, ExtensionsConfig, KeelConfig, McpServerConfig, ProviderConfig,
    SubagentConfig, ToolsConfig,
};
pub use context::{Compaction, ContextBudget, ContextEngine};
pub use event::{Event, EventKind, InputOrigin, TurnEnd, in_force, transcript};
pub use ext::{AgentDef, Catalog, CommandInfo, EmptyCatalog, ExtError, SkillInfo};
pub use hooks::{
    EndReason, HookAgent, HookCall, HookEvent, HookGroup, HookOutcome, HookRunner, HookSpec,
    HookVerdict, HooksConfig, NoHooks, merge_hooks,
};
pub use host::{
    ChildSpec, EventSink, HostError, HostFactory, HostStatus, OpenFrom, OpenRequest, SessionHost,
    TurnReport, UserInput,
};
pub use ids::{CheckpointId, InvalidId, Seq, SessionId};
pub use inbox::{Inbox, InboxItem};
pub use message::{ContentBlock, ImageSource, Message, Role, ToolResultContent, check_transcript};
pub use money::{Pricing, Usd};
pub use permission::{
    Approval, Approver, Decision, ModePolicy, PermissionMode, PermissionPolicy, PermissionRequest,
    PolicyCall, decide, decide_call,
};
pub use provider::{
    ModelInfo, ModelRequest, ModelResponse, Provider, ProviderError, ProviderRegistry, StopReason,
    StreamEvent, Usage,
};
pub use rpc::{Frame, Incoming, Peer, RpcError, Sent};
pub use store::{SearchHit, SessionMeta, SessionStore, StoreError};
pub use tool::{
    AccessKind, CALL_TOOL, FIND_TOOL, FileTracker, OpenGuard, PathGuard, ProgressSink, Tool,
    ToolContext, ToolError, ToolLimits, ToolOutput, ToolRegistry, ToolSource, ToolSpec,
};

/// keel's version, as recorded in session logs.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
