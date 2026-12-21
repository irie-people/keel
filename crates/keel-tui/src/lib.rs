//! keel-tui: what keel shows in a terminal.
//!
//! This round it is a line-mode console, not a full-screen ratatui app: a
//! prompt that takes long pastes whole (raw mode and a small line editor,
//! [`editor`]), one shared reader of stdin for the prompt, the permission
//! question and Ctrl-C during a turn ([`console`]), a renderer that draws the
//! session's events as they happen ([`render`]) and the approver that asks
//! at the terminal ([`approve`]). The full-screen UI is a later round
//! (docs/HANDOFF.md §4, row 12).
#![forbid(unsafe_code)]

pub mod approve;
pub mod console;
pub mod editor;
pub mod render;

pub use approve::TerminalApprover;
pub use console::{Answer, Console, Watch};
pub use editor::{InputEvent, LineEditor};
pub use render::{Renderer, fmt_duration_ms, fmt_tokens, status_line};
