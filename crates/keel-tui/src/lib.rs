//! keel-tui: what keel shows in a terminal.
//!
//! It prints rows and never takes the whole screen: a prompt that takes long
//! pastes whole ([`editor`]), one shared reader of stdin for the prompt, the
//! permission question and Ctrl-C during a turn ([`console`]), a renderer that
//! draws the session's events as they happen ([`render`]) and the approver
//! that asks at the terminal ([`approve`]).
//!
//! How it looks has one rule over the others: a monkey at a keyboard gets it.
//! At a glance one sees what is going on, whether it needs one, and what to
//! press, and a key pressed by chance allows nothing. Colours are named by
//! their meaning in [`theme`], rows are set in [`layout`], Markdown in
//! [`markdown`], and a tool call gets its words in [`step`]. `tools/look.py`
//! draws pictures of it all; a change to the look comes with them.
#![forbid(unsafe_code)]

pub mod approve;
pub mod console;
pub mod editor;
pub mod layout;
pub mod markdown;
pub mod render;
pub mod step;
pub mod theme;

pub use approve::TerminalApprover;
pub use console::{Answer, Console, TurnWatch, Typed, Watch};
pub use editor::{InputEvent, LineEditor};
pub use render::{
    Renderer, fmt_duration_ms, fmt_tokens, friendly_model, status_line, turn_line, welcome,
};
