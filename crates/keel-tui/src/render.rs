//! Drawing a session's events on the console: what the agent says, set as
//! Markdown; what it does, one quiet line a step; its plan, ticked off; and
//! what is going on right now, in a row that is redrawn in place.
//!
//! Simple first: a run of looks and searches is one line, a file goes by its
//! name, and what a step gave is a few words beside it. The session's log has
//! the rest.

use crate::console::Console;
use crate::layout::{Span, cut, paint, wrap};
use crate::markdown::Markdown;
use crate::step::{Looks, Step, change_rows, plan_rows};
use crate::theme::{Role, clean, mark};
use keel_core::context::ContextBudget;
use keel_core::event::{Event, EventKind, TurnEnd};
use keel_core::hooks::HookEvent;
use keel_core::money::Usd;
use keel_core::provider::Usage;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// The space left of everything.
const MARGIN: &str = "  ";

/// Draws events. In print mode (`keel -p`) the assistant's text goes to
/// stdout as it is and everything else to stderr, so a script gets the answer
/// alone.
pub struct Renderer {
    console: Console,
    show_thinking: bool,
    print_mode: bool,
    state: Mutex<State>,
}

struct State {
    text: Markdown,
    /// What the agent says now has begun and not ended.
    speaking: bool,
    /// A passage of thinking is open.
    thinking: bool,
    last: Block,
    /// The steps that run, oldest first, by their call's id.
    running: Vec<(String, Step)>,
    /// Looks that ended and are not told yet.
    looks: Looks,
    /// What a hook said, until it is known which of it a warning says too.
    hook: Option<HookWords>,
}

/// The lines of a `HookRan` that nothing on the screen says yet.
struct HookWords {
    event: HookEvent,
    lines: Vec<String>,
}

impl HookWords {
    fn new(event: HookEvent, message: &str) -> Option<Self> {
        let lines = message.lines().map(str::trim).filter(|l| !l.is_empty());
        let lines: Vec<String> = lines.map(str::to_string).collect();
        (!lines.is_empty()).then_some(Self { event, lines })
    }

    /// Drop what `warning` says: the line itself, or the line as the reason
    /// for something ("a hook refused this prompt: no secrets").
    fn said_by(&mut self, warning: &str) {
        self.lines.retain(|line| {
            !warning.lines().any(|said| {
                said.trim()
                    .strip_suffix(line.as_str())
                    .is_some_and(|before| before.is_empty() || before.ends_with(": "))
            })
        });
    }
}

/// What stands above, for the space between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    Nothing,
    Text,
    Steps,
    Note,
}

impl Renderer {
    pub fn new(console: Console, show_thinking: bool, print_mode: bool) -> Self {
        let text = Markdown::new(
            console.measure().saturating_sub(MARGIN.len()),
            console.has_color(),
        );
        Self {
            console,
            show_thinking,
            print_mode,
            state: Mutex::new(State {
                text,
                speaking: false,
                thinking: false,
                last: Block::Nothing,
                running: Vec::new(),
                looks: Looks::default(),
                hook: None,
            }),
        }
    }

    /// The sink the agent session calls for every event.
    pub fn into_sink(self) -> Arc<dyn Fn(&Event) + Send + Sync> {
        Arc::new(move |event: &Event| self.render(event))
    }

    /// Drawn for a person at a terminal, not for a script.
    fn is_rich(&self) -> bool {
        self.console.is_tty() && !self.print_mode
    }

    fn row(&self, row: &str) {
        let row = if row.is_empty() {
            "\n".to_string()
        } else {
            format!("{MARGIN}{row}\n")
        };
        if self.print_mode {
            self.console.write_err(&row);
        } else {
            self.console.ensure_line_start();
            self.console.write(&row);
        }
    }

    /// Open a block: an empty line sets it apart from another kind.
    fn begin(&self, state: &mut State, block: Block) {
        if state.last != Block::Nothing && (state.last != block || block == Block::Text) {
            self.row("");
        }
        state.last = block;
    }

    /// A line of a few words, wrapped under its mark.
    fn note(&self, state: &mut State, sign: &str, role: Role, words: &str) {
        self.quiet_down(state);
        self.begin(state, Block::Note);
        let words = [Span::new(role, clean(words))];
        let width = self.console.measure().saturating_sub(4);
        for (i, row) in wrap(&words, width).iter().enumerate() {
            let sign = if i == 0 { sign } else { " " };
            let sign = self.console.paint(role, sign);
            self.row(&format!("{sign} {}", paint(row, self.console.has_color())));
        }
    }

    /// `✓ Run the tests  5.2s`, in one row.
    fn step(&self, state: &mut State, ok: bool, said: &str, detail: &str) {
        self.begin(state, Block::Steps);
        let room = self.console.measure().saturating_sub(4);
        let said = cut(said, room);
        let left = room.saturating_sub(crate::layout::width(&said) + 2);
        let detail = if left > 4 {
            cut(detail, left)
        } else {
            String::new()
        };
        let sign = if ok {
            self.console.paint(Role::Good, mark::DONE)
        } else {
            self.console.paint(Role::Warning, mark::FAILED)
        };
        let gap = if detail.is_empty() { "" } else { "  " };
        let detail = self.console.paint(Role::Quiet, &detail);
        self.row(&format!("{sign} {said}{gap}{detail}"));
    }

    fn tell_looks(&self, state: &mut State) {
        if !state.looks.is_empty() {
            let looks = std::mem::take(&mut state.looks);
            self.step(state, true, &looks.said(), "");
        }
    }

    /// Say what a hook said and no warning repeated: why it refused a call, or
    /// that it changed one.
    fn tell_hook(&self, state: &mut State) {
        if let Some(HookWords { event, lines }) = state.hook.take()
            && !lines.is_empty()
        {
            let words = format!("Hook {event}: {}", lines.join("\n"));
            self.note(state, mark::NOTE, Role::Quiet, &words);
        }
    }

    /// End what is open: thinking, speech, and looks not told yet.
    fn quiet_down(&self, state: &mut State) {
        if std::mem::take(&mut state.thinking) {
            let end = if self.console.has_color() {
                "\x1b[0m\n"
            } else {
                "\n"
            };
            self.console.write(end);
        }
        if std::mem::take(&mut state.speaking) {
            for row in state.text.finish() {
                self.row(&row);
            }
        }
        self.tell_looks(state);
    }

    /// Say what is going on now, in the row that is redrawn.
    fn live(&self, state: &State) {
        if !self.is_rich() {
            return;
        }
        let (words, role) = match state.running.as_slice() {
            [] => ("Thinking".to_string(), Role::Quiet),
            [(_, one)] => (one.now(), Role::Text),
            [.., (_, last)] => (
                format!("{}, and {} more", last.now(), state.running.len() - 1),
                Role::Text,
            ),
        };
        let words = cut(&words, self.console.measure().saturating_sub(6));
        self.console.live(&format!(
            "{MARGIN}{} {}",
            self.console.paint(Role::Accent, mark::WORKING),
            self.console.paint(role, &format!("{words}…"))
        ));
    }

    fn say(&self, state: &mut State, text: &str) {
        if !self.is_rich() {
            self.console.write(text);
            return;
        }
        if !state.speaking {
            if text.trim().is_empty() {
                return;
            }
            self.quiet_down(state);
            self.begin(state, Block::Text);
            state.speaking = true;
        }
        for row in state.text.push(text) {
            self.row(&row);
        }
        let tail = state.text.tail();
        if tail.is_empty() {
            self.console.end_live();
        } else {
            self.console.live(&format!("{MARGIN}{tail}"));
        }
    }

    fn finished(&self, state: &mut State, step: Step, ok: bool, detail: &str) {
        match step {
            Step::Look(_) | Step::Search(_) if ok => {
                state.looks.add(&step);
                return;
            }
            Step::Plan(items) if ok => {
                self.tell_looks(state);
                // Its rows are a block of their own.
                state.last = match state.last {
                    Block::Nothing => Block::Nothing,
                    _ => Block::Text,
                };
                self.begin(state, Block::Note);
                self.row(&self.console.paint(Role::Accent, "Plan"));
                for row in plan_rows(&items) {
                    self.row(&paint(&row, self.console.has_color()));
                }
                return;
            }
            _ => {}
        }
        self.tell_looks(state);
        self.step(
            state,
            ok,
            &step.now().replacen("Changing", "Changed", 1),
            detail,
        );
        if let (Step::Change { lines, .. }, true) = (&step, ok) {
            let width = self.console.measure().saturating_sub(MARGIN.len());
            for row in change_rows(lines, width) {
                self.row(&paint(&row, self.console.has_color()));
            }
        }
    }

    pub fn render(&self, event: &Event) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let state = &mut *guard;
        // The warnings that repeat a hook's words come right after them.
        if let (EventKind::Warning { text }, Some(hook)) = (&event.kind, &mut state.hook) {
            hook.said_by(text);
        } else {
            self.tell_hook(state);
        }
        match &event.kind {
            EventKind::TurnStarted => {
                state.last = Block::Nothing;
                state.running.clear();
                if self.is_rich() {
                    self.console.ensure_line_start();
                    self.console.write("\n");
                }
                self.live(state);
            }
            EventKind::TextDelta { text } => self.say(state, text),
            EventKind::ThinkingDelta { text } => {
                if self.show_thinking && !self.print_mode {
                    if !state.thinking {
                        self.quiet_down(state);
                        self.begin(state, Block::Text);
                        state.thinking = true;
                        if self.console.has_color() {
                            self.console.write("\x1b[2m");
                        }
                    }
                    self.console.write(&clean(text));
                }
            }
            EventKind::AssistantMessage { .. } => {
                if self.is_rich() {
                    let looks = std::mem::take(&mut state.looks);
                    self.quiet_down(state);
                    state.looks = looks;
                } else if !self.print_mode {
                    self.console.ensure_line_start();
                }
            }
            EventKind::ToolStarted {
                call_id,
                name,
                input,
                description,
            } => {
                let step = Step::new(name, input, description);
                state.running.push((call_id.clone(), step));
                self.live(state);
            }
            EventKind::ToolFinished {
                call_id,
                name,
                is_error,
                duration_ms,
                display,
            } => {
                let at = state.running.iter().position(|(id, _)| id == call_id);
                let step = match at {
                    Some(at) => state.running.remove(at).1,
                    None => Step::Do(clean(name)),
                };
                // Of a long answer, the first line says enough.
                let shown = display.as_deref().and_then(|d| d.lines().next());
                let mut detail = clean(shown.unwrap_or_default().trim());
                if detail.is_empty() && *is_error {
                    detail = "it failed".to_string();
                }
                if *duration_ms >= 2_000 {
                    let gap = if detail.is_empty() { "" } else { " · " };
                    detail.push_str(&format!("{gap}{}", fmt_duration_ms(*duration_ms)));
                }
                self.finished(state, step, !*is_error, &detail);
                self.live(state);
            }
            EventKind::ToolResults { .. } => self.live(state),
            EventKind::Status { text } => {
                if self.is_rich() {
                    let words = cut(&clean(text), self.console.measure().saturating_sub(6));
                    self.console.live(&format!(
                        "{MARGIN}{} {}",
                        self.console.paint(Role::Accent, mark::WORKING),
                        self.console.paint(Role::Quiet, &format!("{words}…"))
                    ));
                } else {
                    self.note(state, mark::NOTE, Role::Quiet, text);
                }
            }
            EventKind::Error { message, .. } => {
                self.note(state, mark::FAILED, Role::Needs, message);
            }
            EventKind::Compacted {
                tokens_before,
                tokens_after,
                ..
            } => {
                let words = format!(
                    "Made room: the talk so far is a note now ({} → {} tokens)",
                    fmt_tokens(*tokens_before),
                    fmt_tokens(*tokens_after)
                );
                self.note(state, mark::NOTE, Role::Quiet, &words);
            }
            EventKind::ModeChanged { mode } => {
                self.note(state, mark::NOTE, Role::Quiet, &format!("Mode: {mode}"));
            }
            EventKind::TurnEnded { .. } => {
                state.running.clear();
                if self.print_mode {
                    self.tell_looks(state);
                } else {
                    self.quiet_down(state);
                    self.console.end_live();
                    self.console.ensure_line_start();
                }
                // What stands under a turn is its caller's to space: a note
                // that comes between two turns brings no empty line.
                state.last = Block::Nothing;
            }
            EventKind::Warning { text } => self.note(state, "!", Role::Warning, text),
            EventKind::HookRan { event, message, .. } => {
                state.hook = HookWords::new(*event, message);
            }
            EventKind::Rewound { files, .. } => {
                let words = if *files {
                    "Went back: the talk and the files are as they were"
                } else {
                    "Went back: the talk is as it was, the files are not touched"
                };
                self.note(state, mark::NOTE, Role::Quiet, words);
            }
            EventKind::SessionStarted { .. }
            | EventKind::CheckpointTaken { .. }
            | EventKind::Unknown
            | EventKind::UserMessage { .. }
            | EventKind::SystemNote { .. }
            | EventKind::ToolInputDelta { .. }
            | EventKind::ToolProgress { .. }
            | EventKind::PermissionAsked { .. }
            | EventKind::PermissionAnswered { .. }
            | EventKind::ModelChanged { .. }
            | EventKind::Title { .. } => {}
        }
    }
}

/// A model's name as a person says it: `qwen4 35b`, `Claude Opus 5.6`.
pub fn friendly_model(spec: &str) -> String {
    let name = spec.rsplit('/').next().unwrap_or(spec);
    if let Some(rest) = name.strip_prefix("claude-") {
        let mut words = Vec::new();
        let mut version: Vec<&str> = Vec::new();
        for part in rest.split('-') {
            if part.len() <= 2 && part.chars().all(|c| c.is_ascii_digit()) {
                version.push(part);
            } else if !part.chars().all(|c| c.is_ascii_digit()) {
                let mut letters = part.chars();
                let first = letters.next().map(|c| c.to_ascii_uppercase());
                words.push(first.into_iter().chain(letters).collect::<String>());
            }
        }
        return format!("Claude {} {}", words.join(" "), version.join("."))
            .trim()
            .to_string();
    }
    match name.split_once(':') {
        Some((name, "latest")) => name.to_string(),
        Some((name, tag)) => format!("{name} {}", tag.split('-').next().unwrap_or(tag)),
        None => name.to_string(),
    }
}

/// The first thing keel shows: what this is, what it will do by itself, and
/// what to press.
pub fn welcome(console: &Console, model: &str, folder: &str, promise: &str) {
    let row = |text: String| console.writeln(&format!("{MARGIN}{text}"));
    console.writeln("");
    row(format!(
        "{}  {}",
        console.paint(Role::Accent, "keel"),
        console.paint(
            Role::Quiet,
            &format!("{} · {}", clean(folder), friendly_model(&clean(model)))
        )
    ));
    console.writeln("");
    row("Say what you want done, then press Enter.".to_string());
    row(console.paint(Role::Quiet, promise));
    row(format!(
        "{}{}",
        console.paint(Role::Code, "/help"),
        console.paint(Role::Quiet, " shows what else you can do.")
    ));
    console.writeln("");
}

/// The line under a turn: how it ended, how long it took, how full the
/// model's memory is, and what it cost.
pub fn turn_line(
    console: &Console,
    reason: &TurnEnd,
    took: Duration,
    budget: &ContextBudget,
    cost: Option<Usd>,
) -> String {
    let (sign, role, words) = match reason {
        TurnEnd::Completed => (mark::DONE, Role::Good, "Done"),
        TurnEnd::Interrupted => (mark::NOTE, Role::Warning, "You stopped it"),
        TurnEnd::Error => (mark::FAILED, Role::Needs, "Something went wrong"),
        TurnEnd::MaxTurns => (mark::NOTE, Role::Warning, "Stopped at the turn limit"),
        TurnEnd::Refusal => (mark::NOTE, Role::Warning, "The model said no"),
        TurnEnd::Stuck => (
            mark::NOTE,
            Role::Warning,
            "Stopped: it was going in circles",
        ),
        TurnEnd::Stopped => (mark::NOTE, Role::Warning, "Stopped by a hook"),
    };
    let took = fmt_duration_ms(took.as_millis().try_into().unwrap_or(u64::MAX));
    let took = format!("in {took}");
    let cost = cost.map(|cost| match cost {
        Usd::ZERO => "free".to_string(),
        cost => cost.to_string(),
    });
    let known = budget.window > 0;
    let bar = known.then(|| format!("memory {}", gauge(budget.fraction())));
    let share = known.then(|| format!("memory {:.0}%", budget.fraction() * 100.0));
    // As much as one row holds: the bar goes first, then the rest.
    let room = console.measure().saturating_sub(MARGIN.len() + 2);
    let details = [
        vec![Some(&took), bar.as_ref(), cost.as_ref()],
        vec![Some(&took), share.as_ref(), cost.as_ref()],
        vec![Some(&took), share.as_ref()],
        vec![Some(&took)],
    ]
    .into_iter()
    .map(|parts| {
        let parts: Vec<&str> = parts.into_iter().flatten().map(String::as_str).collect();
        parts.join(" · ")
    })
    .find(|details| crate::layout::width(words) + 1 + crate::layout::width(details) <= room)
    .unwrap_or_else(|| took.clone());
    format!(
        "{MARGIN}{} {} {}",
        console.paint(role, sign),
        console.paint(role, words),
        console.paint(Role::Quiet, &details)
    )
}

/// `▰▰▰▱▱▱▱▱▱▱ 28%`.
fn gauge(fraction: f64) -> String {
    let full = (fraction.clamp(0.0, 1.0) * 10.0).round() as usize;
    format!(
        "{}{} {:.0}%",
        "▰".repeat(full),
        "▱".repeat(10 - full),
        fraction * 100.0
    )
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
    fn a_note_between_two_turns_brings_no_empty_line() {
        let console = Console::recording(80, false);
        let renderer = Renderer::new(console.clone(), false, false);
        let show = |seq, kind| renderer.render(&Event::new(seq, kind));
        show(1, EventKind::TurnStarted);
        show(
            0,
            EventKind::TextDelta {
                text: "All fixed.\n".to_string(),
            },
        );
        show(
            2,
            EventKind::TurnEnded {
                reason: TurnEnd::Completed,
                usage: Usage::default(),
                cost: None,
                model_calls: 1,
            },
        );
        let under_the_turn = console.recorded().len();
        for seq in [3, 4] {
            show(
                seq,
                EventKind::Rewound {
                    to_seq: 1,
                    files: false,
                },
            );
        }
        let note = "  · Went back: the talk is as it was, the files are not touched\n";
        assert_eq!(
            &console.recorded()[under_the_turn..],
            format!("{note}{note}")
        );
    }

    #[test]
    fn the_line_under_a_turn_keeps_to_one_row() {
        let line = |width| {
            turn_line(
                &Console::recording(width, false),
                &TurnEnd::Completed,
                Duration::from_millis(1_300),
                &ContextBudget::new(3_000, 100_000),
                Some(Usd::ZERO),
            )
        };
        assert_eq!(line(80), "  ✓ Done in 1.3s · memory ▱▱▱▱▱▱▱▱▱▱ 3% · free");
        assert_eq!(line(46), "  ✓ Done in 1.3s · memory 3% · free");
        assert_eq!(line(32), "  ✓ Done in 1.3s · memory 3%");
        assert_eq!(line(20), "  ✓ Done in 1.3s");
        for width in 20..90 {
            assert!(crate::layout::width(&line(width)) < width, "{width}");
        }
    }

    #[test]
    fn a_hooks_words_are_shown_once() {
        let shown = |message: &str, warnings: &[&str]| {
            let console = Console::recording(80, false);
            let renderer = Renderer::new(console.clone(), false, false);
            let show = |kind| renderer.render(&Event::new(1, kind));
            show(EventKind::HookRan {
                event: HookEvent::PreToolUse,
                subject: None,
                verdict: None,
                message: message.to_string(),
                duration_ms: 0,
            });
            for text in warnings {
                let text = text.to_string();
                show(EventKind::Warning { text });
            }
            // Any other event, one that draws nothing itself.
            show(EventKind::Unknown);
            console.recorded()
        };
        assert_eq!(
            shown("`x.sh`: broken", &["`x.sh`: broken"]),
            "  ! `x.sh`: broken\n"
        );
        assert_eq!(
            shown("no secrets", &["a hook refused this prompt: no secrets"]),
            "  ! a hook refused this prompt: no secrets\n"
        );
        // Two lines, two warnings, and what only the hook's event says.
        assert_eq!(
            shown("one\ntwo\nchanged the call's input", &["one", "two"]),
            "  ! one\n  ! two\n  · Hook PreToolUse: changed the call's input\n"
        );
        // A warning about something else hides nothing.
        assert_eq!(
            shown("not here", &["the disk is full, but not here"]),
            "  ! the disk is full, but not here\n  · Hook PreToolUse: not here\n"
        );
        assert_eq!(shown("", &[]), "");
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
