//! A small line editor over the bytes a terminal sends in raw mode.
//!
//! keel's prompt runs with the terminal in raw mode, because macOS's cooked
//! line discipline cuts a line at 1024 bytes and a pasted task is often
//! longer. In raw mode nothing is echoed and nothing is edited for us, so this
//! module does both: it takes the raw bytes, keeps the text being typed,
//! handles Enter, Backspace, Ctrl-U, Ctrl-W, Ctrl-C and Ctrl-D, recognises a
//! bracketed paste (`ESC [ 200 ~` ... `ESC [ 201 ~`) and keeps the newlines in
//! it, and says what to echo back. It is pure: no I/O, so it is tested byte by
//! byte.

/// What the user did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputEvent {
    /// Enter on a non-blank line: the text, trailing whitespace removed.
    Line(String),
    /// Ctrl-C. `was_empty` is true when nothing had been typed, which the
    /// console reads as "leave".
    Interrupt { was_empty: bool },
    /// Ctrl-D on an empty line, or the end of the input.
    Eof,
}

/// The result of feeding bytes: the events to act on and what to write back
/// to the terminal so the user sees what they typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Feed {
    pub events: Vec<InputEvent>,
    pub echo: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Esc {
    None,
    /// An ESC byte was seen.
    Started,
    /// Inside `ESC [`, collecting parameter bytes.
    Csi,
    /// Inside `ESC O`, one byte follows.
    Ss3,
}

/// The editor's state for one prompt.
#[derive(Clone, Debug)]
pub struct LineEditor {
    prompt: String,
    continuation: String,
    /// The text so far. Newlines in it come from pastes and from `\` at the
    /// end of a line.
    buf: String,
    /// Bytes of a UTF-8 character that is not complete yet.
    partial: Vec<u8>,
    esc: Esc,
    csi: Vec<u8>,
    /// The bytes of a bracketed paste in progress, or None outside one.
    paste: Option<Vec<u8>>,
}

const PASTE_END: &[u8] = b"\x1b[201~";

impl LineEditor {
    /// `prompt` opens the first line, `continuation` every line after a
    /// newline in the text.
    pub fn new(prompt: impl Into<String>, continuation: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            continuation: continuation.into(),
            buf: String::new(),
            partial: Vec::new(),
            esc: Esc::None,
            csi: Vec::new(),
            paste: None,
        }
    }

    /// What to write before the first byte arrives: the prompt.
    pub fn begin(&self) -> String {
        self.prompt.clone()
    }

    /// The text typed so far.
    pub fn buffer(&self) -> &str {
        &self.buf
    }

    /// True while a bracketed paste is open.
    pub fn in_paste(&self) -> bool {
        self.paste.is_some()
    }

    /// The prompt that opens the line the cursor is on.
    fn line_prompt(&self) -> &str {
        if self.buf.contains('\n') {
            &self.continuation
        } else {
            &self.prompt
        }
    }

    /// The text after the last newline: what is on the terminal's current line.
    fn current_line(&self) -> &str {
        match self.buf.rfind('\n') {
            Some(i) => &self.buf[i + 1..],
            None => &self.buf,
        }
    }

    /// Redraw the current line: carriage return, clear the line, prompt, text.
    fn redraw(&self) -> String {
        format!("\r\x1b[2K{}{}", self.line_prompt(), self.current_line())
    }

    /// Feed bytes read from the terminal.
    pub fn feed(&mut self, bytes: &[u8]) -> Feed {
        let mut feed = Feed::default();
        let mut i = 0;
        while i < bytes.len() {
            if let Some(paste) = self.paste.as_mut() {
                // Inside a paste everything is literal until the end marker.
                paste.push(bytes[i]);
                i += 1;
                if paste.ends_with(PASTE_END) {
                    let mut text = std::mem::take(paste);
                    text.truncate(text.len() - PASTE_END.len());
                    self.paste = None;
                    let text = String::from_utf8_lossy(&text)
                        .replace("\r\n", "\n")
                        .replace('\r', "\n");
                    self.insert(&text, &mut feed.echo);
                }
                continue;
            }
            let b = bytes[i];
            i += 1;
            match self.esc {
                Esc::Started => {
                    self.esc = match b {
                        b'[' => {
                            self.csi.clear();
                            Esc::Csi
                        }
                        b'O' => Esc::Ss3,
                        _ => Esc::None,
                    };
                }
                Esc::Csi => {
                    if (0x20..=0x3f).contains(&b) {
                        self.csi.push(b);
                    } else {
                        // A final byte ends the sequence.
                        self.esc = Esc::None;
                        if b == b'~' && self.csi == b"200" {
                            self.paste = Some(Vec::new());
                        }
                        // Arrows, Home, End, Delete and the rest are ignored.
                    }
                }
                Esc::Ss3 => self.esc = Esc::None,
                Esc::None => self.plain(b, &mut feed),
            }
        }
        feed
    }

    fn plain(&mut self, b: u8, feed: &mut Feed) {
        match b {
            0x1b => {
                self.partial.clear();
                self.esc = Esc::Started;
            }
            0x03 => {
                let was_empty = self.buf.trim().is_empty();
                self.buf.clear();
                self.partial.clear();
                feed.echo.push_str("^C\r\n");
                feed.echo.push_str(&self.prompt);
                feed.events.push(InputEvent::Interrupt { was_empty });
            }
            0x04 => {
                if self.buf.is_empty() {
                    feed.echo.push_str("\r\n");
                    feed.events.push(InputEvent::Eof);
                }
            }
            b'\r' | b'\n' => {
                if let Some(stripped) = self.buf.strip_suffix('\\') {
                    // A backslash at the end of a line continues it.
                    self.buf = stripped.to_string();
                    self.buf.push('\n');
                    feed.echo.push_str("\r\n");
                    feed.echo.push_str(&self.continuation);
                } else {
                    let text = self.buf.trim_end().to_string();
                    self.buf.clear();
                    self.partial.clear();
                    feed.echo.push_str("\r\n");
                    if text.is_empty() {
                        feed.echo.push_str(&self.prompt);
                    } else {
                        feed.events.push(InputEvent::Line(text));
                    }
                }
            }
            0x7f | 0x08 => {
                if !self.current_line().is_empty() {
                    self.buf.pop();
                    feed.echo.push_str(&self.redraw());
                }
            }
            0x15 => {
                // Ctrl-U: clear the current line.
                let keep = self.buf.len() - self.current_line().len();
                self.buf.truncate(keep);
                feed.echo.push_str(&self.redraw());
            }
            0x17 => {
                // Ctrl-W: delete the last word of the current line.
                let line_start = self.buf.len() - self.current_line().len();
                let trimmed = self.buf.trim_end_matches(' ');
                let cut = trimmed
                    .rfind(' ')
                    .map(|i| i + 1)
                    .unwrap_or(0)
                    .max(line_start);
                self.buf.truncate(cut);
                feed.echo.push_str(&self.redraw());
            }
            0x09 => {
                self.insert("    ", &mut feed.echo);
            }
            b if b < 0x20 => {
                // Other control bytes are ignored.
            }
            b => {
                self.partial.push(b);
                match std::str::from_utf8(&self.partial) {
                    Ok(s) => {
                        let s = s.to_string();
                        self.partial.clear();
                        self.insert(&s, &mut feed.echo);
                    }
                    Err(e) if e.error_len().is_none() => {
                        // More bytes of this character are still to come.
                    }
                    Err(_) => {
                        // Not UTF-8: drop the bytes.
                        self.partial.clear();
                    }
                }
            }
        }
    }

    /// Put `text` into the buffer and echo it, newlines as new terminal lines
    /// opened with the continuation prompt.
    fn insert(&mut self, text: &str, echo: &mut String) {
        for ch in text.chars() {
            if ch == '\n' {
                self.buf.push('\n');
                echo.push_str("\r\n");
                echo.push_str(&self.continuation);
            } else if ch == '\t' || !ch.is_control() {
                self.buf.push(ch);
                echo.push(ch);
            }
        }
    }
}

/// Split the bytes of a pipe or file into lines: the editor for a stdin that
/// is not a terminal. Carries a partial line across calls.
#[derive(Clone, Debug, Default)]
pub struct LineSplitter {
    partial: Vec<u8>,
}

impl LineSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// The complete lines in `bytes`, without their newline.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for &b in bytes {
            if b == b'\n' {
                let line = std::mem::take(&mut self.partial);
                out.push(String::from_utf8_lossy(&line).trim_end().to_string());
            } else {
                self.partial.push(b);
            }
        }
        out
    }

    /// The last line when the input ended without a newline.
    pub fn finish(&mut self) -> Option<String> {
        if self.partial.is_empty() {
            return None;
        }
        let line = std::mem::take(&mut self.partial);
        Some(String::from_utf8_lossy(&line).trim_end().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> LineEditor {
        LineEditor::new("> ", ". ")
    }

    #[test]
    fn typed_text_is_echoed_and_submitted_on_enter() {
        let mut ed = editor();
        assert_eq!(ed.begin(), "> ");
        let f = ed.feed(b"hi there\r");
        assert_eq!(f.events, vec![InputEvent::Line("hi there".into())]);
        assert_eq!(f.echo, "hi there\r\n");
        assert_eq!(ed.buffer(), "");
    }

    #[test]
    fn utf8_split_across_feeds_is_kept_whole() {
        let mut ed = editor();
        let bytes = "é".as_bytes();
        let f1 = ed.feed(&bytes[..1]);
        assert_eq!(f1.echo, "");
        let f2 = ed.feed(&bytes[1..]);
        assert_eq!(f2.echo, "é");
        assert_eq!(ed.buffer(), "é");
    }

    #[test]
    fn backspace_removes_a_whole_character_and_redraws() {
        let mut ed = editor();
        ed.feed("aé".as_bytes());
        let f = ed.feed(b"\x7f");
        assert_eq!(ed.buffer(), "a");
        assert_eq!(f.echo, "\r\x1b[2K> a");
        // Nothing left: backspace does nothing.
        ed.feed(b"\x7f");
        let f = ed.feed(b"\x7f");
        assert_eq!(f.echo, "");
        assert_eq!(ed.buffer(), "");
    }

    #[test]
    fn ctrl_u_and_ctrl_w_edit_the_current_line() {
        let mut ed = editor();
        ed.feed(b"fix the  tests now");
        ed.feed(b"\x17");
        assert_eq!(ed.buffer(), "fix the  tests ");
        ed.feed(b"\x17");
        assert_eq!(ed.buffer(), "fix the  ");
        let f = ed.feed(b"\x15");
        assert_eq!(ed.buffer(), "");
        assert_eq!(f.echo, "\r\x1b[2K> ");
    }

    #[test]
    fn blank_enter_reprompts_without_an_event() {
        let mut ed = editor();
        let f = ed.feed(b"   \r");
        assert!(f.events.is_empty());
        assert_eq!(f.echo, "   \r\n> ");
    }

    #[test]
    fn backslash_continues_the_line() {
        let mut ed = editor();
        let f = ed.feed(b"one \\\r");
        assert!(f.events.is_empty());
        assert_eq!(f.echo, "one \\\r\n. ");
        let f = ed.feed(b"two\r");
        assert_eq!(f.events, vec![InputEvent::Line("one \ntwo".into())]);
    }

    #[test]
    fn bracketed_paste_keeps_newlines_and_waits_for_enter() {
        let mut ed = editor();
        let f = ed.feed(b"\x1b[200~line one\nline two\r\n\x1b[201~");
        assert!(f.events.is_empty());
        assert_eq!(f.echo, "line one\r\n. line two\r\n. ");
        assert_eq!(ed.buffer(), "line one\nline two\n");
        let f = ed.feed(b"\r");
        assert_eq!(
            f.events,
            vec![InputEvent::Line("line one\nline two".into())]
        );
    }

    #[test]
    fn paste_split_at_every_byte_boundary_gives_the_same_text() {
        let whole = b"\x1b[200~a\nb\x1b[201~\r".to_vec();
        for cut in 1..whole.len() {
            let mut ed = editor();
            let mut events = Vec::new();
            events.extend(ed.feed(&whole[..cut]).events);
            events.extend(ed.feed(&whole[cut..]).events);
            assert_eq!(
                events,
                vec![InputEvent::Line("a\nb".into())],
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn paste_with_control_bytes_is_literal() {
        let mut ed = editor();
        let f = ed.feed(b"\x1b[200~say \x03 and \x1b[A\x1b[201~\r");
        // Ctrl-C and an arrow inside the paste are not keys: the control
        // bytes are dropped and the printable text stays.
        assert_eq!(f.events, vec![InputEvent::Line("say  and [A".into())]);
    }

    #[test]
    fn paste_text_survives_and_typed_text_around_it_too() {
        let mut ed = editor();
        ed.feed(b"fix: ");
        ed.feed(b"\x1b[200~x = 1\x1b[201~");
        let f = ed.feed(b" please\r");
        assert_eq!(f.events, vec![InputEvent::Line("fix: x = 1 please".into())]);
    }

    #[test]
    fn arrows_and_other_escapes_are_ignored() {
        let mut ed = editor();
        let f = ed.feed(b"a\x1b[A\x1b[1;5C\x1bOHb\x1bx");
        assert_eq!(ed.buffer(), "ab");
        assert_eq!(f.echo, "ab");
    }

    #[test]
    fn ctrl_c_clears_and_reports_whether_the_line_was_empty() {
        let mut ed = editor();
        ed.feed(b"half a line");
        let f = ed.feed(b"\x03");
        assert_eq!(f.events, vec![InputEvent::Interrupt { was_empty: false }]);
        assert_eq!(f.echo, "^C\r\n> ");
        assert_eq!(ed.buffer(), "");
        let f = ed.feed(b"\x03");
        assert_eq!(f.events, vec![InputEvent::Interrupt { was_empty: true }]);
    }

    #[test]
    fn ctrl_d_is_eof_only_on_an_empty_line() {
        let mut ed = editor();
        ed.feed(b"x");
        assert!(ed.feed(b"\x04").events.is_empty());
        ed.feed(b"\x7f");
        assert_eq!(ed.feed(b"\x04").events, vec![InputEvent::Eof]);
    }

    #[test]
    fn splitter_handles_partial_lines() {
        let mut s = LineSplitter::new();
        assert_eq!(s.feed(b"one\ntw"), vec!["one".to_string()]);
        assert_eq!(
            s.feed(b"o\n\nthree"),
            vec!["two".to_string(), String::new()]
        );
        assert_eq!(s.finish(), Some("three".to_string()));
        assert_eq!(s.finish(), None);
    }
}
