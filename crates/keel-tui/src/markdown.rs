//! Markdown as it streams in, set for reading in a terminal.
//!
//! A row is given out once nothing that may still come can change it, so
//! keel never has to go back over what stands on the screen. What is still
//! open, the last row of a paragraph, comes from [`Markdown::tail`], for a
//! line that is redrawn in place.

use crate::layout::{Span, cut, paint, spans_width, width, wrap};
use crate::theme::{Role, clean, mark};

/// Turns pieces of Markdown into finished rows.
pub struct Markdown {
    width: usize,
    color: bool,
    /// The source line being written.
    line: String,
    /// The rows of `line` given out already.
    given: usize,
    /// Inside a fenced block: its language.
    fence: Option<String>,
    /// The rows of a table, until it ends.
    table: Vec<String>,
    /// The last row given out was empty, or there was none.
    blank: bool,
}

/// How a source line starts, and what is left of it.
struct Shape {
    /// Opens the first row; every later one is indented as far.
    first: Vec<Span>,
    rest: Vec<Span>,
    body: String,
    /// The role of text without marks of its own.
    base: Role,
}

impl Markdown {
    /// Rows of at most `width` columns.
    pub fn new(width: usize, color: bool) -> Self {
        Self {
            width: width.max(20),
            color,
            line: String::new(),
            given: 0,
            fence: None,
            table: Vec::new(),
            blank: true,
        }
    }

    /// Add what the model wrote; the rows that are finished by it.
    pub fn push(&mut self, text: &str) -> Vec<String> {
        let mut out = Vec::new();
        for piece in clean(text).split_inclusive('\n') {
            match piece.strip_suffix('\n') {
                Some(end) => {
                    self.line.push_str(end);
                    self.end_line(&mut out);
                }
                None => self.line.push_str(piece),
            }
        }
        self.settled(&mut out);
        out
    }

    /// The text is over: what is left of it.
    pub fn finish(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.line.is_empty() {
            self.end_line(&mut out);
        }
        self.end_table(&mut out);
        self.fence = None;
        while out.last().is_some_and(|row| row.is_empty()) {
            out.pop();
        }
        self.blank = true;
        out
    }

    /// The row being written, as far as it is.
    pub fn tail(&self) -> String {
        if self.line.trim().is_empty() {
            return String::new();
        }
        if let Some(lang) = &self.fence {
            return code_row(&self.line, lang, self.width, self.color);
        }
        if self.line.starts_with(['|', '`', '~']) {
            return Role::Quiet.paint(&cut(&self.line, self.width), self.color);
        }
        self.rows()
            .last()
            .map(|row| paint(row, self.color))
            .unwrap_or_default()
    }

    fn give(&mut self, row: String, out: &mut Vec<String>) {
        // One empty row says as much as three.
        if row.is_empty() && self.blank {
            return;
        }
        self.blank = row.is_empty();
        out.push(row);
    }

    fn rows(&self) -> Vec<Vec<Span>> {
        let shape = shape(&self.line);
        let room = self.width.saturating_sub(spans_width(&shape.first));
        let body = inline(&shape.body, shape.base);
        wrap(&body, room)
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let lead = if i == 0 { &shape.first } else { &shape.rest };
                lead.iter().cloned().chain(row).collect()
            })
            .collect()
    }

    /// Give out the rows of an unfinished line that will stay as they are:
    /// all but the last, while no mark is open that may yet close.
    fn settled(&mut self, out: &mut Vec<String>) {
        if self.fence.is_some()
            || self.line.trim_start().starts_with(['|', '`'])
            || !self.table.is_empty()
            || !is_closed(&self.line)
        {
            return;
        }
        let rows = self.rows();
        let until = rows.len().saturating_sub(1);
        for row in rows.iter().take(until).skip(self.given) {
            let row = paint(row, self.color);
            self.give(row, out);
        }
        self.given = self.given.max(until);
    }

    fn end_line(&mut self, out: &mut Vec<String>) {
        let line = self.line.trim_end().to_string();
        if let Some(lang) = &self.fence {
            if line.trim() == "```" || line.trim() == "~~~" {
                self.fence = None;
            } else {
                let row = code_row(&line, lang, self.width, self.color);
                self.give(row, out);
            }
        } else if line.starts_with('|') {
            self.table.push(line);
        } else {
            self.end_table(out);
            if let Some(lang) = fence(&line) {
                self.fence = Some(lang);
            } else if is_rule(&line) {
                let row = Role::Quiet.paint(&"─".repeat(self.width.min(40)), self.color);
                self.give(row, out);
            } else {
                self.line = line;
                let rows = self.rows();
                for row in rows.iter().skip(self.given) {
                    let row = paint(row, self.color);
                    self.give(row, out);
                }
            }
        }
        self.line.clear();
        self.given = 0;
    }

    fn end_table(&mut self, out: &mut Vec<String>) {
        if self.table.is_empty() {
            return;
        }
        for row in table(&std::mem::take(&mut self.table), self.width, self.color) {
            self.give(row, out);
        }
    }
}

/// The language of the fenced block that `line` opens.
fn fence(line: &str) -> Option<String> {
    let rest = line.trim_start();
    let rest = rest.strip_prefix("```").or(rest.strip_prefix("~~~"))?;
    (!rest.contains('`')).then(|| rest.trim().to_lowercase())
}

fn is_rule(line: &str) -> bool {
    let line = line.trim();
    line.len() >= 3 && (line.chars().all(|c| c == '-') || line.chars().all(|c| c == '*'))
}

/// A row of code. It is cut, never wrapped: a wrapped command reads as two.
fn code_row(line: &str, lang: &str, width: usize, color: bool) -> String {
    let role = match (lang, line.chars().next()) {
        ("diff" | "patch", Some('+')) => Role::Good,
        ("diff" | "patch", Some('-' | '@')) => Role::Quiet,
        _ => Role::Code,
    };
    format!(
        "{} {}",
        Role::Quiet.paint("│", color),
        role.paint(&cut(line, width.saturating_sub(2)), color)
    )
}

fn shape(line: &str) -> Shape {
    let indent = line.len() - line.trim_start().len();
    let text = &line[indent..];
    let plain = |first: Vec<Span>, body: &str, base| {
        let rest = vec![Span::new(Role::Text, " ".repeat(spans_width(&first)))];
        Shape {
            first,
            rest,
            body: body.to_string(),
            base,
        }
    };
    let hashes = text.len() - text.trim_start_matches('#').len();
    if (1..=6).contains(&hashes)
        && let Some(title) = text[hashes..].strip_prefix(' ')
    {
        return plain(Vec::new(), title.trim(), Role::Accent);
    }
    let pad = " ".repeat(indent.min(12));
    if let Some(body) = text.strip_prefix("> ") {
        let bar = vec![Span::new(Role::Quiet, format!("{pad}▎ "))];
        return Shape {
            first: bar.clone(),
            rest: bar,
            body: body.to_string(),
            base: Role::Quiet,
        };
    }
    for bullet in ["- ", "* ", "+ "] {
        if let Some(body) = text.strip_prefix(bullet) {
            for (open, role, sign) in [
                ("[ ] ", Role::Quiet, mark::IDLE),
                ("[x] ", Role::Good, mark::DONE),
                ("[X] ", Role::Good, mark::DONE),
            ] {
                if let Some(body) = body.strip_prefix(open) {
                    let first = vec![
                        Span::new(Role::Text, pad),
                        Span::new(role, sign),
                        Span::new(Role::Text, " "),
                    ];
                    return plain(first, body, Role::Text);
                }
            }
            let first = vec![
                Span::new(Role::Text, pad),
                Span::new(Role::Accent, "•"),
                Span::new(Role::Text, " "),
            ];
            return plain(first, body, Role::Text);
        }
    }
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if (1..=3).contains(&digits)
        && let Some(body) = text[digits..].strip_prefix(". ")
    {
        let first = vec![
            Span::new(Role::Text, pad),
            Span::new(Role::Accent, &text[..=digits]),
            Span::new(Role::Text, " "),
        ];
        return plain(first, body, Role::Text);
    }
    plain(vec![Span::new(Role::Text, pad)], text, Role::Text)
}

/// Whether every mark in `line` that was opened is closed, so that what is
/// added to its end cannot change how it reads.
fn is_closed(line: &str) -> bool {
    let bold = line.matches("**").count();
    let stars = line.matches('*').count() - bold * 2;
    let last_open = line.rfind('[');
    line.matches('`').count().is_multiple_of(2)
        && bold.is_multiple_of(2)
        && stars.is_multiple_of(2)
        && !line.ends_with(['*', '`', ']'])
        && last_open.is_none_or(|at| match line[at..].find("](") {
            Some(target) => line[at + target..].contains(')'),
            None => line[at..].contains(']'),
        })
}

/// The runs of a line: bold, emphasis, code and links.
fn inline(text: &str, base: Role) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let before = plain.chars().next_back();
        if let Some((span, len)) = run(rest, before) {
            if !plain.is_empty() {
                out.push(Span::new(base, std::mem::take(&mut plain)));
            }
            out.extend(span);
            rest = &rest[len..];
            continue;
        }
        let escaped = rest
            .strip_prefix('\\')
            .and_then(|r| r.chars().next())
            .filter(char::is_ascii_punctuation);
        let c = match escaped {
            Some(next) => {
                rest = &rest[1..];
                next
            }
            None => c,
        };
        plain.push(c);
        rest = &rest[c.len_utf8()..];
    }
    if !plain.is_empty() {
        out.push(Span::new(base, plain));
    }
    out
}

/// The run that `text` opens with, and its length in the source.
fn run(text: &str, before: Option<char>) -> Option<(Vec<Span>, usize)> {
    let between = |mark: &str| {
        let inner = text.strip_prefix(mark)?;
        let end = inner.find(mark)?;
        let words = &inner[..end];
        let tight = !words.is_empty()
            && !words.starts_with(char::is_whitespace)
            && !words.ends_with(char::is_whitespace);
        (tight || mark == "`" && !words.is_empty())
            .then(|| (words.to_string(), end + 2 * mark.len()))
    };
    if let Some((words, len)) = between("`") {
        return Some((vec![Span::new(Role::Code, words)], len));
    }
    if let Some((words, len)) = between("**") {
        // Code in bold is code.
        let words = words.replace('`', "");
        return Some((vec![Span::new(Role::Strong, words)], len));
    }
    if text.starts_with("**") {
        return None;
    }
    if let Some((words, len)) = between("*") {
        return Some((vec![Span::new(Role::Emphasis, words)], len));
    }
    // An underscore inside a word is part of a name.
    if before.is_none_or(|c| !c.is_alphanumeric())
        && let Some((words, len)) = between("_")
        && text[len..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric())
    {
        return Some((vec![Span::new(Role::Emphasis, words)], len));
    }
    let inner = text.strip_prefix('[')?;
    let middle = inner.find("](")?;
    let (label, after) = (&inner[..middle], &inner[middle + 2..]);
    let end = after.find(')')?;
    if label.is_empty() || label.contains(['[', ']']) {
        return None;
    }
    let target = &after[..end];
    let mut spans = vec![Span::new(Role::Link, label.replace('`', ""))];
    if target != label {
        // The address shows: a label may say it leads elsewhere.
        spans.push(Span::new(Role::Quiet, format!(" ({target})")));
    }
    Some((spans, middle + end + 4))
}

/// A table with its columns lined up. The widest columns give way when it
/// does not fit, and their cells wrap.
fn table(lines: &[String], room: usize, color: bool) -> Vec<String> {
    let cells = |line: &String| -> Vec<String> {
        line.trim()
            .trim_start_matches('|')
            .trim_end_matches('|')
            .split('|')
            .map(|c| c.trim().to_string())
            .collect()
    };
    let is_divider = |row: &Vec<String>| {
        row.iter()
            .all(|c| !c.is_empty() && c.chars().all(|c| c == '-' || c == ':'))
    };
    let mut rows: Vec<Vec<String>> = lines.iter().map(cells).collect();
    let headed = rows.get(1).is_some_and(is_divider);
    rows.retain(|row| !is_divider(row));
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut widths = vec![0; columns];
    let styled: Vec<Vec<Vec<Span>>> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let base = if headed && i == 0 {
                Role::Strong
            } else {
                Role::Text
            };
            row.iter().map(|cell| inline(cell, base)).collect()
        })
        .collect();
    for row in &styled {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(spans_width(cell));
        }
    }
    let gaps = 2 * columns.saturating_sub(1);
    while widths.iter().sum::<usize>() + gaps > room {
        match widths.iter_mut().max() {
            Some(widest) if *widest > 8 => *widest -= 1,
            _ => break,
        }
    }
    let mut out = Vec::new();
    for (i, row) in styled.iter().enumerate() {
        let wrapped: Vec<Vec<Vec<Span>>> = row
            .iter()
            .zip(&widths)
            .map(|(cell, w)| wrap(cell, *w))
            .collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(0);
        for y in 0..height {
            let mut line = String::new();
            let mut owed = 0;
            for (cell, w) in wrapped.iter().zip(&widths) {
                let spans = cell.get(y).cloned().unwrap_or_default();
                line.push_str(&" ".repeat(owed));
                line.push_str(&paint(&spans, color));
                owed = w.saturating_sub(spans_width(&spans)) + 2;
            }
            out.push(line);
        }
        if headed && i == 0 {
            let rule: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
            let rule = cut(&rule.join("  "), room.max(width("─")));
            out.push(Role::Quiet.paint(&rule, color));
        }
    }
    out
}

#[cfg(test)]
mod tests;
