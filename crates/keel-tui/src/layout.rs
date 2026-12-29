//! Rows of styled text: wrapping and measuring.

use crate::theme::Role;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The widest a line of prose gets: longer ones are hard to follow.
pub const MEASURE: usize = 96;

/// A run of text in one role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub role: Role,
    pub text: String,
}

impl Span {
    pub fn new(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            text: text.into(),
        }
    }
}

/// The columns `text` takes.
pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

pub fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|s| width(&s.text)).sum()
}

pub fn paint(spans: &[Span], color: bool) -> String {
    spans.iter().map(|s| s.role.paint(&s.text, color)).collect()
}

/// `text` cut to `max` columns, with `…` where something is missing.
pub fn cut(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for g in text.graphemes(true) {
        if used + width(g) + 1 > max {
            break;
        }
        used += width(g);
        out.push_str(g);
    }
    out.push('…');
    out
}

/// Break `spans` into rows of at most `max` columns, between words where it
/// can be done and inside a longer word where not. Greedy, so the rows of a
/// text stay as they are when more is added to its end, but for the last.
pub fn wrap(spans: &[Span], max: usize) -> Vec<Vec<Span>> {
    let max = max.max(8);
    let mut rows: Vec<Vec<Span>> = vec![Vec::new()];
    let mut used = 0;
    for word in words(spans) {
        let size = spans_width(&word);
        let blank = word.iter().all(|s| s.text.trim().is_empty());
        if used + size <= max {
            if !(blank && used == 0 && rows.len() > 1) {
                used += size;
                push(&mut rows, word);
            }
            continue;
        }
        if blank {
            // The space at a break is the break.
            rows.push(Vec::new());
            used = 0;
            continue;
        }
        if used > 0 && size <= max {
            rows.push(Vec::new());
            used = size;
            push(&mut rows, word);
            continue;
        }
        for span in word {
            for g in span.text.graphemes(true) {
                if used + width(g) > max {
                    rows.push(Vec::new());
                    used = 0;
                }
                used += width(g);
                push(&mut rows, vec![Span::new(span.role, g)]);
            }
        }
    }
    for row in &mut rows {
        while let Some(last) = row.last_mut() {
            last.text.truncate(last.text.trim_end().len());
            if !last.text.is_empty() {
                break;
            }
            row.pop();
        }
    }
    while rows.len() > 1 && rows.last().is_some_and(Vec::is_empty) {
        rows.pop();
    }
    rows
}

/// Add to the last row, joining runs of one role.
fn push(rows: &mut [Vec<Span>], word: Vec<Span>) {
    let Some(row) = rows.last_mut() else { return };
    for span in word {
        match row.last_mut() {
            Some(last) if last.role == span.role => last.text.push_str(&span.text),
            _ => row.push(span),
        }
    }
}

/// The words and the spaces between them; a word may change its role inside.
fn words(spans: &[Span]) -> Vec<Vec<Span>> {
    let mut out: Vec<Vec<Span>> = Vec::new();
    let mut last_blank = None;
    for span in spans {
        for piece in pieces(&span.text) {
            let blank = piece.starts_with(char::is_whitespace);
            let part = Span::new(span.role, piece);
            match out.last_mut() {
                Some(word) if last_blank == Some(blank) => word.push(part),
                _ => out.push(vec![part]),
            }
            last_blank = Some(blank);
        }
    }
    out
}

/// `text` split where it goes from words to spaces and back.
fn pieces(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut from = 0;
    let mut blank = None;
    for (i, c) in text.char_indices() {
        let now = c.is_whitespace();
        if blank.is_some_and(|b| b != now) {
            out.push(&text[from..i]);
            from = i;
        }
        blank = Some(now);
    }
    if from < text.len() {
        out.push(&text[from..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(spans: &[Span], max: usize) -> Vec<String> {
        wrap(spans, max).iter().map(|r| paint(r, false)).collect()
    }

    #[test]
    fn wraps_between_words() {
        let text = [Span::new(Role::Text, "one two three four")];
        assert_eq!(rows(&text, 9), ["one two", "three", "four"]);
        assert_eq!(rows(&[], 9), [""]);
    }

    #[test]
    fn a_word_keeps_together_across_roles() {
        let text = [
            Span::new(Role::Text, "see the "),
            Span::new(Role::Code, "main.rs"),
            Span::new(Role::Text, "."),
        ];
        assert_eq!(rows(&text, 14), ["see the", "main.rs."]);
    }

    #[test]
    fn a_word_longer_than_the_row_is_broken() {
        let text = [Span::new(Role::Text, "a 1234567890123")];
        assert_eq!(rows(&text, 8), ["a 123456", "7890123"]);
        let wide = [Span::new(Role::Text, "漢字漢字漢字")];
        assert_eq!(rows(&wide, 8), ["漢字漢字", "漢字"]);
    }

    #[test]
    fn more_text_leaves_all_but_the_last_row() {
        let whole = "the quick brown fox jumps over the lazy dog and runs away";
        let all = rows(&[Span::new(Role::Text, whole)], 12);
        for end in 1..whole.len() {
            let part = rows(&[Span::new(Role::Text, &whole[..end])], 12);
            assert_eq!(part[..part.len() - 1], all[..part.len() - 1]);
        }
    }

    #[test]
    fn cut_says_that_something_is_missing() {
        assert_eq!(cut("abcdef", 6), "abcdef");
        assert_eq!(cut("abcdefg", 6), "abcde…");
        assert_eq!(cut("漢字漢字", 5), "漢字…");
    }
}
