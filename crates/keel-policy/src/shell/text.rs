//! The two things done to a line's text without taking it apart.

use super::{Part, unwrap_command};

/// The most words of one command looked for in an opaque line: enough for any
/// rule, and it bounds the work a long line makes.
const FOUND_WORDS: usize = 64;

/// What the shell does before it reads anything: a backslash at a line end
/// goes, with the line end, except between single quotes.
pub(super) fn join_lines(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let (mut single, mut double) = (false, false);
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '\\' if !single => {
                match chars.next() {
                    Some('\n') => {}
                    next => {
                        out.push(c);
                        out.extend(next);
                    }
                }
                continue;
            }
            _ => {}
        }
        out.push(c);
    }
    out
}

/// Every word of the text taken as the start of a command, quoting ignored.
pub(super) fn anywhere(text: &str) -> Vec<Part> {
    let bare: String = text
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect();
    let mut out = Vec::new();
    for piece in bare.split([';', '&', '|', '\n', '(', ')', '`', '<', '>']) {
        let words: Vec<String> = piece.split_whitespace().map(str::to_string).collect();
        for at in 0..words.len() {
            let end = words.len().min(at + FOUND_WORDS);
            out.push(Part {
                words: unwrap_command(&words[at..end]),
                ..Part::default()
            });
        }
    }
    out
}
