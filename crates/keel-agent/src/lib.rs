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
//! Modules: `session` (start, resume, status), `turn` (the
//! loop), `stream` (one model call), `gate` (judges a call before it runs),
//! `tools` (runs the calls of a reply), `hooks` (runs the user's hooks),
//! `inbox` (what arrives while a turn runs), `compact` (the summary in place
//! of a long conversation), `rewind` (checkpoints and going back), `guard`
//! (notices a model that repeats itself), `repair` (answers calls that were cut
//! off), `log` (the event log), `prompt` (the base system prompt and the
//! environment block), `todo` (the `TodoWrite` tool) and `host` (a
//! session behind the front-end contract, [`keel_core::SessionHost`]).
#![forbid(unsafe_code)]

mod compact;
mod gate;
mod guard;
mod hooks;
pub mod host;
mod inbox;
mod log;
mod prompt;
mod repair;
mod rewind;
mod session;
mod stream;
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
