//! HTML to Markdown in one pass over its tokens. No tree is built and nothing
//! recurses, so time and memory follow the page's length however its tags
//! nest.

use super::fetch::Html;
use super::writer::{CODE, EMPHASIS, STRONG, Writer};
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

/// The most text one page becomes, whatever its size.
const MAX_TEXT: usize = 2 * 1024 * 1024;
/// How much is tokenized between looks at the stop flag.
const PIECE: usize = 4096;

/// Elements that give no text.
const SKIPPED: [&str; 9] = [
    "script", "style", "noscript", "template", "svg", "iframe", "title", "noembed", "noframes",
];
const SVG: usize = 4;
/// What may stand in `<head>`; any other start tag ends it.
const IN_HEAD: &[&str] = &[
    "base", "basefont", "bgsound", "head", "html", "link", "meta", "noframes", "noscript",
    "script", "style", "template", "title",
];
/// HTML start tags that end an open `<svg>` or `<math>`, as in a browser.
const BREAKOUT: &[&str] = &[
    "b",
    "big",
    "blockquote",
    "body",
    "br",
    "center",
    "code",
    "dd",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "hr",
    "i",
    "img",
    "li",
    "listing",
    "menu",
    "meta",
    "nobr",
    "ol",
    "p",
    "pre",
    "ruby",
    "s",
    "small",
    "span",
    "strong",
    "strike",
    "sub",
    "sup",
    "table",
    "tt",
    "u",
    "ul",
    "var",
];

/// `html` as Markdown; `None` when `stop` was set before it was done.
pub(super) fn markdown(html: &Html, stop: &AtomicBool) -> Option<String> {
    let cap = html.len().saturating_mul(4).saturating_add(1024);
    let sink = Sink(RefCell::new(State {
        writer: Writer::new(cap.min(MAX_TEXT)),
        skipped: [0; SKIPPED.len()],
        math: 0,
        head: false,
        body: false,
        xml: html.xml,
    }));
    let tokenizer = Tokenizer::new(sink, TokenizerOpts::default());
    let queue = BufferQueue::default();
    let mut rest: &str = html;
    loop {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        if rest.is_empty() || tokenizer.sink.0.borrow().writer.full {
            break;
        }
        let mut at = PIECE.min(rest.len());
        while !rest.is_char_boundary(at) {
            at += 1;
        }
        queue.push_back(StrTendril::from_slice(&rest[..at]));
        rest = &rest[at..];
        // The sink never pauses the tokenizer, so the piece is used up.
        let _ = tokenizer.feed(&queue);
    }
    if !tokenizer.sink.0.borrow().writer.full {
        tokenizer.end();
    }
    let writer = tokenizer.sink.0.into_inner().writer;
    html.capped.store(writer.full, Ordering::Relaxed);
    html.dropped.store(writer.dropped, Ordering::Relaxed);
    Some(writer.finish())
}

struct State {
    writer: Writer,
    /// How many of each skipped element are open.
    skipped: [usize; SKIPPED.len()],
    math: usize,
    head: bool,
    /// The body has begun, so a `<head>` now means nothing.
    body: bool,
    xml: bool,
}

struct Sink(RefCell<State>);

impl TokenSink for Sink {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        let mut state = self.0.borrow_mut();
        match token {
            Token::CharacterTokens(text) => state.text(&text),
            // The tokenizer hands a NUL over on its own.
            Token::NullCharacterToken if state.shows() => state.writer.count_dropped("\0"),
            Token::TagToken(tag) => match tag.kind {
                TagKind::StartTag => return state.start(&tag),
                TagKind::EndTag => state.end(&tag.name),
            },
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

fn attribute<'a>(tag: &'a Tag, name: &str) -> Option<&'a str> {
    tag.attrs
        .iter()
        .find(|a| &*a.name.local == name)
        .map(|a| &*a.value)
}

fn heading(name: &str) -> Option<usize> {
    let level = name.strip_prefix('h')?.parse().ok()?;
    (1..=6).contains(&level).then_some(level)
}

impl State {
    fn shows(&self) -> bool {
        !self.head && self.skipped.iter().all(|&n| n == 0)
    }

    /// Text outside a skipped element ends the head, as in a browser.
    fn text(&mut self, text: &str) {
        let skipped = self.skipped.iter().any(|&n| n > 0);
        if !skipped && !text.trim_ascii().is_empty() {
            self.head = false;
            self.body = true;
        }
        if self.shows() {
            self.writer.text(text);
        }
    }

    /// A start tag. Without a tree builder, it is for the sink to say when the
    /// tokenizer must read an element's content as plain text.
    fn start(&mut self, tag: &Tag) -> TokenSinkResult<()> {
        let name: &str = &tag.name;
        let mut drawing = self.skipped[SVG] > 0 || self.math > 0;
        if drawing && BREAKOUT.contains(&name) {
            self.skipped[SVG] = 0;
            self.math = 0;
            drawing = false;
        }
        if !IN_HEAD.contains(&name) {
            self.head = false;
            self.body = true;
        }
        // `<x/>` closes itself only in XHTML and in a drawing.
        let closed = tag.self_closing && (self.xml || drawing || name == "svg" || name == "math");
        if let Some(i) = SKIPPED.iter().position(|&s| s == name) {
            self.skipped[i] += usize::from(!closed);
        } else if name == "math" {
            self.math += usize::from(!closed);
        } else if name == "head" {
            self.head = !closed && !self.body;
        } else if self.shows() {
            self.open(name, tag);
            if closed {
                self.end(name);
            }
        }
        if drawing || closed {
            return TokenSinkResult::Continue;
        }
        match name {
            "title" | "textarea" => TokenSinkResult::RawData(RawKind::Rcdata),
            "style" | "xmp" | "iframe" | "noembed" | "noframes" | "noscript" => {
                TokenSinkResult::RawData(RawKind::Rawtext)
            }
            "script" => TokenSinkResult::RawData(RawKind::ScriptData),
            "plaintext" => TokenSinkResult::Plaintext,
            _ => TokenSinkResult::Continue,
        }
    }

    fn open(&mut self, name: &str, tag: &Tag) {
        let w = &mut self.writer;
        if let Some(level) = heading(name) {
            w.heading(level);
            return;
        }
        match name {
            "br" => w.line_break(),
            "hr" => w.rule(),
            "img" => {
                if let Some(alt) = attribute(tag, "alt") {
                    w.text(alt);
                }
            }
            "a" => w.open_link(attribute(tag, "href")),
            "em" | "i" => w.open_mark(EMPHASIS),
            "strong" | "b" => w.open_mark(STRONG),
            "code" => w.open_mark(CODE),
            "pre" | "listing" => w.open_pre(),
            "ul" | "menu" | "dir" => w.list(false),
            "ol" => w.list(true),
            "li" => w.item(),
            "blockquote" => w.quote(true),
            "table" => w.table(),
            "tr" => w.row(),
            "td" | "th" => w.open_cell(),
            "p" | "div" | "section" | "article" | "header" | "footer" | "nav" | "aside"
            | "main" | "figure" | "figcaption" | "dl" | "fieldset" | "form" | "address"
            | "details" | "summary" | "center" => w.block(2),
            "dt" | "dd" | "caption" | "option" | "legend" => w.block(1),
            _ => {}
        }
    }

    fn end(&mut self, name: &str) {
        if let Some(i) = SKIPPED.iter().position(|&s| s == name) {
            self.skipped[i] = self.skipped[i].saturating_sub(1);
            return;
        }
        match name {
            "math" => self.math = self.math.saturating_sub(1),
            "head" | "body" | "html" => self.head = false,
            _ => {}
        }
        if !self.shows() {
            return;
        }
        let w = &mut self.writer;
        if heading(name).is_some() {
            w.end_heading();
            return;
        }
        match name {
            "a" => w.close_link(),
            "em" | "i" => w.close_mark(EMPHASIS),
            "strong" | "b" => w.close_mark(STRONG),
            "code" => w.close_mark(CODE),
            "pre" | "listing" => w.close_pre(),
            "ul" | "menu" | "dir" | "ol" => w.end_list(),
            "li" => w.end_item(),
            "blockquote" => w.quote(false),
            "table" => w.table(),
            "tr" => w.row(),
            "td" | "th" => w.close_cell(),
            "p" | "div" | "section" | "article" | "header" | "footer" | "nav" | "aside"
            | "main" | "figure" | "figcaption" | "dl" | "fieldset" | "form" | "address"
            | "details" | "summary" | "center" => w.block(2),
            "dt" | "dd" | "caption" | "option" | "legend" => w.block(1),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
