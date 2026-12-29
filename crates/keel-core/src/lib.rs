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
//!   tracker and the [`tool::ToolRegistry`].
//! - [`event`]: the event-sourced session log and [`event::transcript`].
//! - [`permission`]: modes, requests, the mode's decision and the [`permission::Approver`].
//! - [`store`]: [`store::SessionMeta`] and the [`store::SessionStore`] trait.
//! - [`context`]: the [`context::ContextEngine`] trait and the budget.
//! - [`config`]: [`config::KeelConfig`], read from the user's and the project's files.
//! - [`util`]: token estimates, path helpers and keel's directories.
//! - `testing` (feature `testing`): test doubles shared by all crates:
//!   [`testing::ScriptedProvider`], [`testing::MemoryStore`],
//!   [`testing::AutoApprover`], [`testing::EchoTool`].
//!
//! Planned, with their shapes in docs/HANDOFF.md §3: `hooks` (Claude-Code-
//! compatible hook configuration), permission rules in Claude Code's syntax
//! (keel-policy), `subagent` (spawning child agents), `host` (the
//! frontend-facing session API) and `ext` (skills, commands and agents).

#![forbid(unsafe_code)]

pub mod config;
pub mod context;
pub mod event;
pub mod ids;
pub mod message;
pub mod money;
pub mod permission;
pub mod provider;
pub mod store;
pub mod tool;
pub mod util;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use async_trait::async_trait;
pub use tokio_util::sync::CancellationToken;

pub use config::{KeelConfig, ProviderConfig};
pub use context::{Compaction, ContextBudget, ContextEngine};
pub use event::{Event, EventKind, InputOrigin, TurnEnd};
pub use ids::{CheckpointId, InvalidId, Seq, SessionId};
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
pub use store::{SessionMeta, SessionStore, StoreError};
pub use tool::{
    AccessKind, FileTracker, OpenGuard, PathGuard, ProgressSink, Tool, ToolContext, ToolError,
    ToolLimits, ToolOutput, ToolRegistry, ToolSpec,
};

/// keel's version, as recorded in session logs.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
