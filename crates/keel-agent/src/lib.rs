//! keel-agent: the turn loop of keel.
//!
//! An [`AgentSession`] holds one conversation. [`AgentSession::run_turn`]
//! takes a prompt and drives the model until it is done: it streams each
//! reply, runs the tool calls the reply asks for (gated by the permission
//! mode and the user's answers), sends their results back, continues a reply
//! that the output limit cut, and compacts the conversation when the context
//! window fills. Everything that happens is an [`keel_core::Event`]: persisted
//! ones go to the session store and to the sink, ephemeral ones to the sink
//! only.
//!
//! Modules: `session` (start, resume, status, the event log), `turn` (the
//! loop), `tools` (gating and running calls), `prompt` (the base system prompt
//! and the environment block), `todo` (the `TodoWrite` tool) and `host` (a
//! session behind the front-end contract, [`keel_core::SessionHost`]).
#![forbid(unsafe_code)]

pub mod host;
mod prompt;
mod session;
mod todo;
mod tools;
mod turn;

#[cfg(test)]
mod tests;

pub use prompt::{base_system_prompt, environment_block};
pub use session::{
    AgentDeps, AgentError, AgentSession, EventSink, ModeSwitch, SessionOptions, SessionStatus,
    TurnOutcome,
};
pub use todo::TodoWriteTool;
