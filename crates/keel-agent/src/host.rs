//! A session behind the front-end contract: [`keel_core::SessionHost`] over
//! one [`crate::AgentSession`], so the terminal, ACP, `keel mcp` and the Task
//! tool all drive a session the same way.
//!
//! The lead writes this file; the loop's modules do not depend on it.
