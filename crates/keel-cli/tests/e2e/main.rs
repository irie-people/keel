//! End to end: the built `keel` binary, run as a user's shell runs it, against
//! a scripted model server on this machine. No test reaches a real model.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#![forbid(unsafe_code)]

mod lab;
mod mcp;
mod model;

mod acp;
mod budget;
mod commands;
mod endings;
mod flags;
mod hooks;
mod mcp_client;
mod mcp_server;
mod ollama;
mod output;
mod print;
mod resume;
mod rewind;
mod signals;
mod task;
mod terminal;
mod trust;
