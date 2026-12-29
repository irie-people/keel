//! The repeat guard: notices a model that keeps making the same call and
//! getting the same result.

use keel_core::tool::ToolOutput;
use serde_json::Value;
use std::hash::{DefaultHasher, Hash, Hasher};

/// At this many identical calls in a row the model is told.
const TELL_AT: u32 = 3;
/// At this many the turn ends.
const STOP_AT: u32 = 5;

/// What the model reads beside the result of the third identical call.
pub(crate) const REPEATING: &str = "[keel] You have made this same call three times in a row and \
got the same result each time. Do not make it again: try something else.";

/// What the user reads when the turn ends.
pub(crate) const STUCK: &str =
    "the model made the same call five times in a row with the same result, so keel ended the turn";

/// A call and its result, as one number to compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Print(u64);

impl Print {
    /// `output` is what the tool itself gave, before a hook or the output
    /// limit touched it: those may add text that differs from call to call.
    pub(crate) fn of(tool: &str, input: &Value, output: &ToolOutput) -> Self {
        let mut hasher = DefaultHasher::new();
        tool.hash(&mut hasher);
        input.to_string().hash(&mut hasher);
        output.is_error.hash(&mut hasher);
        serde_json::to_string(&output.content)
            .unwrap_or_default()
            .hash(&mut hasher);
        Self(hasher.finish())
    }
}

/// What to do about a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Repeat {
    Fine,
    /// Tell the model it repeats itself.
    Tell,
    /// End the turn.
    Stop,
}

/// Counts identical calls in a row, within one turn.
#[derive(Debug, Default)]
pub(crate) struct RepeatGuard {
    last: Option<Print>,
    count: u32,
    /// The reply the last call was counted in.
    reply: u32,
}

impl RepeatGuard {
    /// Take note of a finished call of the turn's `reply`th reply. Copies of
    /// a call within one reply count once: the model wrote them before it
    /// could read the first result.
    pub(crate) fn note(&mut self, reply: u32, print: Print) -> Repeat {
        if self.last != Some(print) {
            self.last = Some(print);
            self.count = 1;
            self.reply = reply;
            return Repeat::Fine;
        }
        if self.reply == reply {
            return Repeat::Fine;
        }
        self.reply = reply;
        self.count += 1;
        match self.count {
            TELL_AT => Repeat::Tell,
            n if n >= STOP_AT => Repeat::Stop,
            _ => Repeat::Fine,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn print(text: &str) -> Print {
        Print::of("Read", &json!({"path": "a"}), &ToolOutput::text(text))
    }

    #[test]
    fn tells_at_three_and_stops_at_five() {
        let mut guard = RepeatGuard::default();
        let said: Vec<Repeat> = (1..=5).map(|r| guard.note(r, print("x"))).collect();
        assert_eq!(
            said,
            [
                Repeat::Fine,
                Repeat::Fine,
                Repeat::Tell,
                Repeat::Fine,
                Repeat::Stop
            ]
        );
    }

    #[test]
    fn another_call_or_another_result_starts_over() {
        let mut guard = RepeatGuard::default();
        guard.note(1, print("x"));
        guard.note(2, print("x"));
        assert_eq!(guard.note(3, print("y")), Repeat::Fine);
        assert_eq!(guard.note(4, print("x")), Repeat::Fine);
        assert_eq!(guard.note(5, print("x")), Repeat::Fine);
        assert_eq!(guard.note(6, print("x")), Repeat::Tell);
    }

    #[test]
    fn copies_within_one_reply_count_once() {
        let mut guard = RepeatGuard::default();
        for _ in 0..6 {
            assert_eq!(guard.note(1, print("x")), Repeat::Fine);
        }
        assert_eq!(guard.note(2, print("x")), Repeat::Fine);
        assert_eq!(guard.note(3, print("x")), Repeat::Tell);
    }

    #[test]
    fn the_print_covers_the_tool_the_input_and_the_outcome() {
        let base = print("x");
        let input = json!({"path": "a"});
        assert_eq!(
            base,
            Print::of(
                "Read",
                &input,
                &ToolOutput::text("x").with_display("1 line")
            )
        );
        assert_ne!(base, Print::of("Grep", &input, &ToolOutput::text("x")));
        assert_ne!(
            base,
            Print::of("Read", &json!({"path": "b"}), &ToolOutput::text("x"))
        );
        assert_ne!(base, Print::of("Read", &input, &ToolOutput::error("x")));
    }
}
