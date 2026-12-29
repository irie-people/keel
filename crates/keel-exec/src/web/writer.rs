//! The Markdown being written. Everything it remembers is a flag, a counter or
//! a list with a cap, so no page makes it grow, and its text is capped as it
//! is written.

use crate::text::{hidden, worth_counting};

/// How many quote marks and list indents a line starts with, at most.
const MAX_QUOTES: usize = 8;
const MAX_LISTS: usize = 8;
/// A longer address is left out, and its text kept.
const MAX_HREF: usize = 2_000;

/// Inline marks, in the order they are opened before a word.
pub(super) const EMPHASIS: usize = 0;
pub(super) const STRONG: usize = 1;
pub(super) const CODE: usize = 2;
const MARKS: [&str; 3] = ["*", "**", "`"];

#[derive(Clone, Copy, Default)]
struct Mark {
    depth: usize,
    written: bool,
}

struct Link {
    href: String,
    written: bool,
}

fn quote_signs(depth: usize) -> String {
    "> ".repeat(depth.min(MAX_QUOTES))
}

#[derive(Default)]
pub(super) struct Writer {
    out: String,
    cap: usize,
    /// The cap was reached: nothing more is written.
    pub(super) full: bool,
    /// How many hidden characters were left out.
    pub(super) dropped: usize,
    /// Line breaks owed before the next word, two at most.
    breaks: u8,
    space: bool,
    quotes: usize,
    /// The least quote depth since the last word: what the blank line between
    /// two blocks is quoted at.
    gap_quotes: usize,
    /// Each open list: the number of its last item if it is ordered.
    lists: Vec<Option<u32>>,
    /// Lists opened past the cap.
    deeper: usize,
    /// What the next line starts with: a heading's or a list item's sign.
    marker: String,
    marks: [Mark; 3],
    link: Option<Link>,
    pre: usize,
    /// Just inside `<pre>`, where a first line break does not count.
    pre_fresh: bool,
    /// In a table cell, where blocks do not break the row's line.
    cell: bool,
    row_has_cell: bool,
}

impl Writer {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            cap,
            ..Self::default()
        }
    }

    fn push(&mut self, s: &str) {
        if self.full {
            return;
        }
        let mut room = self.cap - self.out.len();
        if s.len() <= room {
            self.out.push_str(s);
            return;
        }
        while !s.is_char_boundary(room) {
            room -= 1;
        }
        self.out.push_str(&s[..room]);
        self.full = true;
    }

    fn prefix(&self, marked: bool) -> String {
        let mut p = quote_signs(self.quotes);
        let depth = self.lists.len().saturating_sub(usize::from(marked));
        p.push_str(&"  ".repeat(depth));
        p
    }

    /// Write what is owed before a word: line breaks, the line's start or a
    /// space, then the signs that open around it.
    fn begin(&mut self) {
        let breaks = if self.out.is_empty() { 0 } else { self.breaks };
        for i in 0..breaks {
            self.push("\n");
            if i + 1 < breaks {
                let quote = quote_signs(self.gap_quotes);
                self.push(quote.trim_end());
            }
        }
        if self.out.is_empty() || self.out.ends_with('\n') {
            let start = self.prefix(!self.marker.is_empty());
            self.push(&start);
        } else if self.space {
            self.push(" ");
        }
        self.breaks = 0;
        self.space = false;
        self.gap_quotes = self.quotes;
        let marker = std::mem::take(&mut self.marker);
        self.push(&marker);
        if self.link.as_ref().is_some_and(|l| !l.written) {
            self.push("[");
            if let Some(link) = &mut self.link {
                link.written = true;
            }
        }
        for (i, sign) in MARKS.iter().enumerate() {
            if self.marks[i].depth > 0 && !self.marks[i].written {
                self.push(sign);
                self.marks[i].written = true;
            }
        }
    }

    pub(super) fn count_dropped(&mut self, text: &str) {
        self.dropped += text.chars().filter(|&c| worth_counting(c)).count();
    }

    fn word(&mut self, word: &str) {
        if word.contains(hidden) {
            self.count_dropped(word);
            let clean: String = word.chars().filter(|&c| !hidden(c)).collect();
            if !clean.is_empty() {
                self.begin();
                self.push(&clean);
            }
        } else if !word.is_empty() {
            self.begin();
            self.push(word);
        }
    }

    pub(super) fn text(&mut self, text: &str) {
        if self.pre > 0 {
            self.preformatted(text);
            return;
        }
        for (i, word) in text.split(|c: char| c.is_ascii_whitespace()).enumerate() {
            self.space |= i > 0;
            self.word(word);
        }
    }

    fn preformatted(&mut self, mut text: &str) {
        if std::mem::take(&mut self.pre_fresh) {
            text = text.strip_prefix('\n').unwrap_or(text);
        }
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                self.new_line();
            }
            self.count_dropped(line);
            let line: String = line.chars().filter(|&c| c == '\t' || !hidden(c)).collect();
            self.push(&line);
        }
    }

    fn new_line(&mut self) {
        let start = self.prefix(false);
        self.push("\n");
        self.push(&start);
    }

    /// End the block: `n` line breaks come before what follows.
    pub(super) fn block(&mut self, n: u8) {
        if self.pre > 0 {
            return;
        }
        if self.cell {
            self.space = true;
            return;
        }
        self.close_inline();
        // A heading or item sign not yet used keeps its line.
        if self.marker.is_empty() {
            self.breaks = self.breaks.max(n);
        }
        self.space = false;
    }

    pub(super) fn line_break(&mut self) {
        if self.pre > 0 {
            self.pre_fresh = false;
            self.new_line();
        } else if self.cell {
            self.space = true;
        } else {
            self.breaks = (self.breaks + 1).min(2);
            self.space = false;
        }
    }

    pub(super) fn rule(&mut self) {
        self.block(2);
        self.word("---");
        self.block(2);
    }

    pub(super) fn heading(&mut self, level: usize) {
        self.block(2);
        self.marker = format!("{} ", "#".repeat(level));
    }

    pub(super) fn end_heading(&mut self) {
        self.marker.clear();
        self.block(2);
    }

    pub(super) fn quote(&mut self, open: bool) {
        self.block(2);
        self.quotes = if open {
            self.quotes + 1
        } else {
            self.quotes.saturating_sub(1)
        };
        self.gap_quotes = self.gap_quotes.min(self.quotes);
    }

    pub(super) fn list(&mut self, ordered: bool) {
        self.block(if self.lists.is_empty() { 2 } else { 1 });
        if self.lists.len() < MAX_LISTS {
            self.lists.push(ordered.then_some(0));
        } else {
            self.deeper += 1;
        }
    }

    pub(super) fn end_list(&mut self) {
        self.marker.clear();
        if self.deeper > 0 {
            self.deeper -= 1;
        } else {
            self.lists.pop();
        }
        self.block(if self.lists.is_empty() { 2 } else { 1 });
    }

    pub(super) fn item(&mut self) {
        self.marker.clear();
        self.block(1);
        self.marker = match self.lists.last_mut() {
            Some(Some(n)) => {
                *n = n.saturating_add(1);
                format!("{n}. ")
            }
            _ => "* ".to_string(),
        };
    }

    pub(super) fn end_item(&mut self) {
        self.marker.clear();
        self.block(1);
    }

    pub(super) fn open_mark(&mut self, mark: usize) {
        if self.pre == 0 {
            self.marks[mark].depth += 1;
        }
    }

    /// Only the outermost of nested marks is written, so they never pile up.
    pub(super) fn close_mark(&mut self, mark: usize) {
        let m = &mut self.marks[mark];
        if m.depth == 0 {
            return;
        }
        m.depth -= 1;
        if m.depth == 0 && std::mem::take(&mut m.written) {
            self.push(MARKS[mark]);
        }
    }

    pub(super) fn open_link(&mut self, href: Option<&str>) {
        self.close_link();
        // Cleaned first: what is judged is what is written.
        let raw = href;
        let clean: Option<String> = raw
            .filter(|h| h.len() <= MAX_HREF)
            .map(|h| h.chars().filter(|&c| !hidden(c)).collect());
        let href = clean.as_deref().map(str::trim).filter(|h| {
            let scheme = h.split(':').next().unwrap_or("").to_ascii_lowercase();
            !h.is_empty() && scheme != "javascript" && scheme != "data"
        });
        // Counted only for a link that stays: one left out loses nothing more.
        if href.is_some() {
            self.count_dropped(raw.unwrap_or(""));
        }
        self.link = href.map(|h| Link {
            href: h
                .replace(' ', "%20")
                .replace('(', "%28")
                .replace(')', "%29"),
            written: false,
        });
    }

    /// A link with no text is left out whole.
    pub(super) fn close_link(&mut self) {
        if let Some(link) = self.link.take().filter(|l| l.written) {
            self.push("](");
            self.push(&link.href);
            self.push(")");
        }
    }

    fn close_inline(&mut self) {
        for mark in [CODE, STRONG, EMPHASIS] {
            if self.marks[mark].written {
                self.push(MARKS[mark]);
            }
            self.marks[mark] = Mark::default();
        }
        // A link with no text yet may still get some: `<a><div>title`.
        if self.link.as_ref().is_some_and(|l| l.written) {
            self.close_link();
        }
    }

    pub(super) fn open_pre(&mut self) {
        if self.pre == 0 {
            self.close_inline();
            self.breaks = 2;
            self.word("```");
            self.new_line();
            self.pre_fresh = true;
        }
        self.pre += 1;
    }

    pub(super) fn close_pre(&mut self) {
        if self.pre == 1 {
            let start = self.prefix(false);
            if !self.out.ends_with(&format!("\n{start}")) {
                self.new_line();
            }
            self.push("```");
            self.breaks = 2;
        }
        self.pre = self.pre.saturating_sub(1);
    }

    pub(super) fn table(&mut self) {
        self.cell = false;
        self.block(2);
    }

    pub(super) fn row(&mut self) {
        self.cell = false;
        self.block(1);
        self.row_has_cell = false;
    }

    pub(super) fn open_cell(&mut self) {
        self.close_inline();
        self.cell = false;
        if self.row_has_cell {
            self.space = true;
            self.word("|");
            self.space = true;
        }
        self.row_has_cell = true;
        self.cell = true;
    }

    pub(super) fn close_cell(&mut self) {
        self.close_inline();
        self.cell = false;
    }

    /// The text, its open blocks closed unless it was cut.
    pub(super) fn finish(mut self) -> String {
        if !self.full {
            while self.pre > 0 {
                self.close_pre();
            }
            self.close_inline();
        }
        let end = self.out.trim_end().len();
        self.out.truncate(end);
        self.out
    }
}
