//! Characters that hide or reorder what a reader sees.

/// A control character, or one that shows nothing or turns the text around it:
/// direction marks, zero-width characters, line separators and the tags that
/// spell invisible words.
pub(crate) fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{61c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
                | '\u{e0000}'..='\u{e007f}'
        )
}

/// Whether dropping `c` is worth saying: it is hidden, and not the plain white
/// space that pages are laid out with.
pub(crate) fn worth_counting(c: char) -> bool {
    hidden(c) && !c.is_ascii_whitespace()
}

/// `text` without hidden characters but line ends, as `\n`, and tabs; and how
/// many were left out. A byte-order mark at the start only names the encoding.
pub(crate) fn printable(text: &str) -> (String, usize) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut dropped = 0;
    let kept = text
        .replace("\r\n", "\n")
        .chars()
        .map(|c| if c == '\r' { '\n' } else { c })
        .filter(|&c| {
            let keep = c == '\n' || c == '\t' || !hidden(c);
            dropped += usize::from(!keep && worth_counting(c));
            keep
        })
        .collect();
    (kept, dropped)
}
