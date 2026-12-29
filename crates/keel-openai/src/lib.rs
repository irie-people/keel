//! keel-openai: providers for local and OpenAI-style chat models.
//!
//! - [`OllamaProvider`] speaks Ollama's native `/api/chat` (NDJSON streaming),
//!   which is what keel's first real sessions run on. It always sends the
//!   context length, because Ollama's small default silently cuts a long
//!   prompt from the front.
//! - [`OpenAiProvider`] speaks the OpenAI-compatible `chat/completions` API
//!   (server-sent events), for hosted and self-hosted servers that offer it.
//!
//! - [`TextCalls`] wraps either, and turns a reply that is only a tool call
//!   written as text into the call.
//!
//! Both providers turn keel's provider-neutral conversation into their wire format and
//! stream back [`keel_core::StreamEvent`]s that end in one `Completed`.
#![forbid(unsafe_code)]

pub mod ollama;
mod openai;
#[cfg(test)]
mod testutil;
pub mod textcalls;
mod wire;

pub use ollama::OllamaProvider;
pub use openai::OpenAiProvider;
pub use textcalls::TextCalls;
pub use wire::RetryPolicy;

/// Install rustls's default crypto provider (aws-lc-rs) for the process.
/// Call it once at start-up, before any HTTPS client is built. Calling it
/// again, or after another provider was installed, does nothing.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}
