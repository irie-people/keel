//! Drawing a session's events on the console, line by line: streamed text as
//! it comes, one line per tool call with a short result under it, notes in
//! dim, errors in red, and the status line after each turn.

use crate::console::Console;
use keel_core::context::ContextBudget;
use keel_core::event::{Event, EventKind};
use keel_core::money::Usd;
use keel_core::provider::Usage;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Draws events. In print mode (`keel -p`) the assistant's text goes to
/// stdout and everything else to stderr, so a script gets the answer alone.
pub struct Renderer {
    console: Console,
    show_thinking: bool,
    print_mode: bool,
    /// A dim thinking passage is open and must be closed before other text.
    thinking_open: AtomicBool,
}

impl Renderer {
    pub fn new(console: Console, show_thinking: bool, print_mode: bool) -> Self {
        Self {
            console,
            show_thinking,
            print_mode,
            thinking_open: AtomicBool::new(false),
        }
    }

    /// The sink the agent session calls for every event.
    pub fn into_sink(self) -> Arc<dyn Fn(&Event) + Send + Sync> {
        Arc::new(move |event: &Event| self.render(event))
    }

    /// Where the notes go: stderr in print mode, stdout otherwise.
    fn note(&self, text: &str) {
        if self.print_mode {
            self.console.write_err(text);
        } else {
            self.console.ensure_line_start();
            self.console.write(text);
        }
    }

    fn close_thinking(&self) {
        if self.thinking_open.swap(false, Ordering::SeqCst) {
            self.console.write("\x1b[0m\n");
        }
    }

    pub fn render(&self, event: &Event) {
        match &event.kind {
            EventKind::TextDelta { text } => {
                self.close_thinking();
                self.console.write(text);
            }
            EventKind::ThinkingDelta { text } => {
                if self.show_thinking && !self.print_mode {
                    if !self.thinking_open.swap(true, Ordering::SeqCst) {
                        self.console.ensure_line_start();
                        self.console.write("\x1b[2m");
                    }
                    self.console.write(text);
                }
            }
            EventKind::AssistantMessage { .. } => {
                self.close_thinking();
                if !self.print_mode {
                    self.console.ensure_line_start();
                }
            }
            EventKind::ToolStarted { description, .. } => {
                self.close_thinking();
                let line = format!("{} {}\n", self.console.bold("●"), description);
                self.note(&line);
            }
            EventKind::ToolFinished {
                is_error,
                duration_ms,
                display,
                ..
            } => {
                let mut what = match display {
                    Some(d) if !d.is_empty() => d.clone(),
                    _ if *is_error => "error".to_string(),
                    _ => "done".to_string(),
                };
                if *duration_ms >= 2_000 {
                    what.push_str(&format!(" ({})", fmt_duration_ms(*duration_ms)));
                }
                let what = if *is_error {
                    self.console.red(&what)
                } else {
                    self.console.dim(&what)
                };
                self.note(&format!("  ⎿  {what}\n"));
            }
            EventKind::Status { text } => {
                self.note(&format!("{}\n", self.console.dim(&format!("· {text}"))));
            }
            EventKind::Error { message, .. } => {
                self.close_thinking();
                self.note(&format!("{}\n", self.console.red(&format!("✗ {message}"))));
            }
            EventKind::Compacted {
                messages_before,
                tokens_before,
                tokens_after,
                ..
            } => {
                let text = format!(
                    "· compacted {messages_before} messages: {} → {} tokens",
                    fmt_tokens(*tokens_before),
                    fmt_tokens(*tokens_after)
                );
                self.note(&format!("{}\n", self.console.dim(&text)));
            }
            EventKind::ModeChanged { mode } => {
                self.note(&format!(
                    "{}\n",
                    self.console.dim(&format!("· mode: {mode}"))
                ));
            }
            EventKind::TurnEnded { .. } => {
                self.close_thinking();
                if !self.print_mode {
                    self.console.ensure_line_start();
                }
            }
            EventKind::Warning { text } => {
                self.close_thinking();
                self.note(&format!("{}\n", self.console.yellow(&format!("! {text}"))));
            }
            EventKind::HookRan { event, message, .. } => {
                if !message.is_empty() {
                    let text = format!("· hook {event}: {message}");
                    self.note(&format!("{}\n", self.console.dim(&text)));
                }
            }
            EventKind::Rewound { to_seq, files } => {
                let what = if *files {
                    "the conversation and the files"
                } else {
                    "the conversation"
                };
                let text = format!("· rewound {what} to before event {to_seq}");
                self.note(&format!("{}\n", self.console.dim(&text)));
            }
            EventKind::SessionStarted { .. }
            | EventKind::CheckpointTaken { .. }
            | EventKind::Unknown
            | EventKind::UserMessage { .. }
            | EventKind::SystemNote { .. }
            | EventKind::ToolResults { .. }
            | EventKind::ToolInputDelta { .. }
            | EventKind::ToolProgress { .. }
            | EventKind::PermissionAsked { .. }
            | EventKind::PermissionAnswered { .. }
            | EventKind::TurnStarted
            | EventKind::ModelChanged { .. }
            | EventKind::Title { .. } => {}
        }
    }
}

/// `1.2k`, `345`, `2.0M`.
pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// `3.2s`, `450ms`, `2m05s`.
pub fn fmt_duration_ms(ms: u64) -> String {
    if ms >= 60_000 {
        format!("{}m{:02}s", ms / 60_000, (ms % 60_000) / 1_000)
    } else if ms >= 1_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        format!("{ms}ms")
    }
}

/// The line under a turn: model, tokens in with the cache share, tokens out,
/// how full the context is, the turn's cost and the session's.
pub fn status_line(
    model: &str,
    usage: &Usage,
    cost: Option<Usd>,
    budget: &ContextBudget,
    session_cost: Option<Usd>,
) -> String {
    let mut parts = vec![model.to_string()];
    let context = usage.context_tokens();
    let mut input = format!("in {}", fmt_tokens(context));
    if usage.cache_read_tokens > 0 {
        input.push_str(&format!(" (cache {:.0}%)", usage.cache_hit_ratio() * 100.0));
    }
    parts.push(input);
    parts.push(format!("out {}", fmt_tokens(usage.output_tokens)));
    if budget.window > 0 {
        parts.push(format!("ctx {:.0}%", budget.fraction() * 100.0));
    }
    match (cost, session_cost) {
        (Some(c), Some(s)) if c != s => parts.push(format!("{c} (session {s})")),
        (Some(c), _) => parts.push(c.to_string()),
        (None, Some(s)) => parts.push(format!("session {s}")),
        (None, None) => {}
    }
    format!("── {}", parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_durations_read_well() {
        assert_eq!(fmt_tokens(999), "999");
        assert_eq!(fmt_tokens(1_234), "1.2k");
        assert_eq!(fmt_tokens(2_000_000), "2.0M");
        assert_eq!(fmt_duration_ms(450), "450ms");
        assert_eq!(fmt_duration_ms(3_210), "3.2s");
        assert_eq!(fmt_duration_ms(125_000), "2m05s");
    }

    #[test]
    fn status_line_shows_cache_share_and_costs() {
        let usage = Usage {
            input_tokens: 2_000,
            output_tokens: 500,
            cache_read_tokens: 8_000,
            cache_write_tokens: 0,
        };
        let line = status_line(
            "anthropic/claude-opus-5-5",
            &usage,
            Some(Usd::from_micros(12_300)),
            &ContextBudget::new(10_500, 1_000_000),
            Some(Usd::from_micros(1_250_000)),
        );
        assert_eq!(
            line,
            "── anthropic/claude-opus-5-5 · in 10.0k (cache 80%) · out 500 · ctx 1% · $0.0123 (session $1.25)"
        );
        let free = status_line(
            "ollama/qwen",
            &Usage::default(),
            Some(Usd::ZERO),
            &ContextBudget::new(0, 0),
            Some(Usd::ZERO),
        );
        assert_eq!(free, "── ollama/qwen · in 0 · out 0 · $0.00");
    }
}
