//! What each kind of text looks like, by its meaning. This is the only file
//! that knows a colour.
//!
//! The meanings are those of Roots, Irie People's design library
//! (<https://github.com/irie-people/roots>): calm, few colours, and red only
//! for what needs the user or went wrong. The colours are the terminal's own
//! sixteen, not fixed ones, so they are readable on its background, light or
//! dark, and inside Irie they are Irie's. A mark or a word always says what a
//! colour says, so nothing is lost without colours.

/// What a piece of text is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Role {
    /// What the agent says.
    #[default]
    Text,
    /// A heading, a name, a word that matters.
    Strong,
    Emphasis,
    /// Details, for who looks for them.
    Quiet,
    /// keel's own mark, headings and the prompt.
    Accent,
    /// Code, a file, a command.
    Code,
    Link,
    Good,
    /// It needs the user, or it failed.
    Needs,
    Warning,
    /// A key to press.
    Key,
}

impl Role {
    /// The parameters of the escape sequence that starts it: Roots' list for a
    /// terminal (its tokens.json, `terminal.codes`), and a weight. No two of
    /// its meanings share a colour, so green only ever says "done".
    fn code(self) -> &'static str {
        match self {
            Role::Text => "",
            Role::Strong => "1",
            Role::Emphasis => "3",
            Role::Quiet => "2",
            Role::Accent => "1;35",
            Role::Code => "36",
            Role::Link => "4;35",
            Role::Good => "32",
            Role::Needs => "1;31",
            Role::Warning => "33",
            Role::Key => "1;7",
        }
    }

    /// `text` in this role, or as it is without colours.
    pub fn paint(self, text: &str, color: bool) -> String {
        if !color || text.is_empty() || self == Role::Text {
            return text.to_string();
        }
        format!("\x1b[{}m{text}\x1b[0m", self.code())
    }
}

/// The marks that open a line. Those that say how a thing stands are Roots'
/// state marks (its components.md, 2.1), so a sign means the same in Irie.
pub mod mark {
    pub const PROMPT: &str = "›";
    pub const WORKING: &str = "◐";
    /// Not begun.
    pub const IDLE: &str = "○";
    pub const DONE: &str = "✓";
    pub const FAILED: &str = "✕";
    pub const NOTE: &str = "·";
}

/// Text from a model, a file or a command, made safe to print: a control
/// character in it could move the cursor, hide a part of a command or answer
/// for the user, so each is shown as a mark. Tabs become spaces.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push(c),
            '\t' => out.push_str("    "),
            '\r' => {}
            // The pictures of the control characters, ESC as ␛.
            c if (c as u32) < 0x20 => out.push(char::from_u32(0x2400 + c as u32).unwrap_or('�')),
            // The other controls, and the marks that turn the reading order.
            '\u{7f}'..='\u{9f}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => out.push('�'),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paint_leaves_plain_text_alone() {
        assert_eq!(Role::Good.paint("ok", false), "ok");
        assert_eq!(Role::Text.paint("ok", true), "ok");
        assert_eq!(Role::Good.paint("", true), "");
        assert_eq!(Role::Good.paint("ok", true), "\x1b[32mok\x1b[0m");
    }

    #[test]
    fn clean_shows_what_would_have_acted() {
        assert_eq!(clean("a\tb\r\nc"), "a    b\nc");
        assert_eq!(clean("rm\x1b[2K ls\x07"), "rm␛[2K ls␇");
        assert_eq!(clean("a\u{202e}b\u{9b}c"), "a�b�c");
    }
}
