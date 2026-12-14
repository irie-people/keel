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
//! - `testing` (feature `testing`): test doubles shared by all crates. So far the
//!   [`testing::ScriptedProvider`].
//!
//! Planned, with their shapes in docs/HANDOFF.md §3: `tool` (the `Tool` trait,
//! its context, outputs and the registry), `event` (the event-sourced session
//! log), `permission` (requests, modes, rules, the policy and approver traits),
//! `hooks` (Claude-Code-compatible hook configuration), `store` (the session
//! store trait), `context` (the context engine trait), `subagent` (spawning
//! child agents), `host` (the frontend-facing session API), `ext` (data loaded
//! from CLAUDE.md, AGENTS.md, skills, commands and agents), `config` and `util`.

#![forbid(unsafe_code)]

pub mod ids;
pub mod message;
pub mod money;
pub mod provider;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use async_trait::async_trait;
pub use tokio_util::sync::CancellationToken;

pub use ids::{CheckpointId, InvalidId, Seq, SessionId};
pub use message::{ContentBlock, ImageSource, Message, Role, ToolResultContent};
pub use money::{Pricing, Usd};
pub use provider::{
    ModelInfo, ModelRequest, ModelResponse, Provider, ProviderError, ProviderRegistry, StopReason,
    StreamEvent, ToolSpec, Usage,
};

/// keel's version, as recorded in session logs.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
