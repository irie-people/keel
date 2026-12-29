//! The terminal as keel's line-mode frontend: one reader of stdin shared by
//! the prompt, the permission question and the interrupt watcher; raw mode
//! while a terminal is attached; bracketed paste switched on at each prompt
//! and off while a turn runs, which is how a host such as Irie tells that
//! keel is ready for a message; and every write to the terminal, so the
//! streamed output, the tool lines and the prompt never interleave badly.
//!
//! Raw mode is kept for the whole run once the first prompt is shown: in raw
//! mode a newline does not return the carriage, so every write goes through
//! [`Console::write`], which puts the `\r` back. When stdin or stdout is not
//! a terminal nothing of this happens: lines are read as they come and
//! written as they are.

use crate::editor::{InputEvent, LineEditor, LineSplitter};
use crate::layout::MEASURE;
use crate::theme::Role;
use std::collections::VecDeque;
use std::io::{IsTerminal, Read as _, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

const PASTE_ON: &str = "\x1b[?2004h";
const PASTE_OFF: &str = "\x1b[?2004l";

/// A piece of stdin.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Chunk {
    Bytes(Vec<u8>),
    Eof,
}

/// Who is reading stdin right now. The newest registered reader gets the
/// bytes; when it is dropped the one below gets them again.
struct Reader {
    id: u64,
    tx: mpsc::UnboundedSender<Chunk>,
}

struct Inner {
    tty: bool,
    color: bool,
    raw: AtomicBool,
    /// True when the last byte written was a newline.
    at_line_start: AtomicBool,
    /// A row that says what is going on now stands on the last line. Whatever
    /// is written next takes its place.
    live: AtomicBool,
    /// Where a recording console keeps what is written, and its width.
    record: Option<(Mutex<String>, usize)>,
    /// Locked before `backlog` wherever both are held, and held by a reader
    /// for as long as it comes or goes, so that what the pump delivers
    /// meanwhile finds either the reader or the backlog it will look in.
    readers: Mutex<Vec<Reader>>,
    /// Bytes that arrived while nobody was reading, or that a reader set
    /// aside for the next prompt (text typed during a turn, or after the line
    /// a prompt took), oldest first. Never the end of the input: that is
    /// `eof`, so that bytes set aside later cannot come to stand after it.
    backlog: Mutex<VecDeque<Vec<u8>>>,
    next_reader: AtomicU64,
    pump_started: AtomicBool,
    /// Set once stdin ended: every later read answers EOF, after the backlog.
    eof: AtomicBool,
    out: Mutex<()>,
}

/// What a prompt or a question got back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Line(String),
    /// Ctrl-C with nothing typed (the user wants to leave).
    Interrupt,
    /// Ctrl-D or the end of the input.
    Eof,
}

/// What ended a turn's watch of the keyboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Watch {
    Interrupt,
    Eof,
}

/// What the keyboard brought while a turn ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Typed {
    /// A whole line, typed by the user or sent by a host.
    Line(String),
    /// Ctrl-C.
    Interrupt,
    /// The input ended.
    Eof,
}

/// Where the watch of a turn is inside an escape sequence. The keys that
/// send one (arrows, function keys, a paste's marks) mean nothing while a
/// turn runs, so their bytes are dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Escape {
    None,
    /// After ESC.
    Began,
    /// After ESC `[`, until a final byte.
    Csi,
    /// After ESC `O`: one more byte.
    Ss3,
}

/// The keyboard during a turn. Each whole line is handed over when it is
/// entered, so that the session can pass it to the model before its next
/// request. Nothing is echoed: the turn's output owns the screen, and the
/// caller shows a line once it has it. What is typed but not entered when
/// the watch is dropped waits for the next prompt.
pub struct TurnWatch {
    /// The bytes of the line being typed.
    pending: Vec<u8>,
    /// Whole lines and key presses read but not handed over yet.
    ready: VecDeque<Typed>,
    escape: Escape,
    // Last, so that `pending` reaches the backlog before what this leaves.
    reader: ReaderGuard,
}

impl TurnWatch {
    /// The next thing typed. Dropping the future loses nothing.
    pub async fn next(&mut self) -> Typed {
        loop {
            if let Some(typed) = self.ready.pop_front() {
                return typed;
            }
            match self.reader.rx.recv().await {
                None | Some(Chunk::Eof) => return Typed::Eof,
                Some(Chunk::Bytes(bytes)) => self.take(&bytes),
            }
        }
    }

    /// End the watch: the whole lines that were entered and not handed over,
    /// oldest first. A line still being typed waits for the next prompt.
    pub fn finish(mut self) -> Vec<String> {
        while let Ok(chunk) = self.reader.rx.try_recv() {
            if let Chunk::Bytes(bytes) = chunk {
                self.take(&bytes);
            }
        }
        std::mem::take(&mut self.ready)
            .into_iter()
            .filter_map(|typed| match typed {
                Typed::Line(line) => Some(line),
                Typed::Interrupt | Typed::Eof => None,
            })
            .collect()
    }

    fn take(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            match self.escape {
                Escape::Began => {
                    self.escape = match byte {
                        b'[' => Escape::Csi,
                        b'O' => Escape::Ss3,
                        _ => Escape::None,
                    };
                    continue;
                }
                Escape::Csi => {
                    if (0x40..=0x7e).contains(&byte) {
                        self.escape = Escape::None;
                    }
                    continue;
                }
                Escape::Ss3 => {
                    self.escape = Escape::None;
                    continue;
                }
                Escape::None => {}
            }
            match byte {
                0x03 => {
                    self.pending.clear();
                    self.ready.push_back(Typed::Interrupt);
                }
                b'\r' | b'\n' => {
                    let line = String::from_utf8_lossy(&self.pending).trim().to_string();
                    self.pending.clear();
                    if !line.is_empty() {
                        self.ready.push_back(Typed::Line(line));
                    }
                }
                // Backspace: one character, which may be several bytes.
                0x7f | 0x08 => {
                    while let Some(last) = self.pending.pop() {
                        if last & 0xc0 != 0x80 {
                            break;
                        }
                    }
                }
                // Ctrl-U empties the line.
                0x15 => self.pending.clear(),
                0x1b => self.escape = Escape::Began,
                b'\t' => self.pending.push(b' '),
                byte if byte < 0x20 => {}
                byte => self.pending.push(byte),
            }
        }
    }
}

impl Drop for TurnWatch {
    fn drop(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let typed = std::mem::take(&mut self.pending);
        self.reader.keep(&typed);
    }
}

/// A handle on the terminal; cheap to clone, safe to share.
#[derive(Clone)]
pub struct Console {
    inner: Arc<Inner>,
}

impl Default for Console {
    fn default() -> Self {
        Self::new()
    }
}

impl Console {
    /// Looks at stdin and stdout: a terminal on both means the full prompt
    /// (raw mode, bracketed paste, colours); anything else means plain lines.
    pub fn new() -> Self {
        let tty = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        let color = tty
            && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
            && std::env::var("TERM").map(|t| t != "dumb").unwrap_or(true);
        Self::with(tty, color, None)
    }

    /// A console that writes to memory, as if to a terminal of `width`
    /// columns: for tests, and for pictures of what keel shows.
    pub fn recording(width: usize, color: bool) -> Self {
        Self::with(true, color, Some((Mutex::new(String::new()), width)))
    }

    /// What a recording console was sent so far.
    pub fn recorded(&self) -> String {
        match &self.inner.record {
            Some((text, _)) => text.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            None => String::new(),
        }
    }

    fn with(tty: bool, color: bool, record: Option<(Mutex<String>, usize)>) -> Self {
        Self {
            inner: Arc::new(Inner {
                tty,
                color,
                live: AtomicBool::new(false),
                record,
                raw: AtomicBool::new(false),
                at_line_start: AtomicBool::new(true),
                readers: Mutex::new(Vec::new()),
                backlog: Mutex::new(VecDeque::new()),
                next_reader: AtomicU64::new(1),
                pump_started: AtomicBool::new(false),
                eof: AtomicBool::new(false),
                out: Mutex::new(()),
            }),
        }
    }

    /// True when keel talks to a person at a terminal.
    pub fn is_tty(&self) -> bool {
        self.inner.tty
    }

    /// The columns of the terminal.
    pub fn width(&self) -> usize {
        if let Some((_, width)) = &self.inner.record {
            return *width;
        }
        match crossterm::terminal::size() {
            Ok((columns, _)) if self.inner.tty && columns > 0 => usize::from(columns),
            _ => 80,
        }
    }

    /// The columns to set text in: the terminal's, up to a readable line.
    pub fn measure(&self) -> usize {
        self.width().saturating_sub(1).min(MEASURE)
    }

    /// Whether colours are on.
    pub fn has_color(&self) -> bool {
        self.inner.color
    }

    pub fn paint(&self, role: Role, text: &str) -> String {
        role.paint(text, self.inner.color)
    }

    // ---- output ----

    /// Show `row` as what is going on now, on a line of its own that the next
    /// output takes back. It must fit one row. Only at a terminal; nothing is
    /// shown while a line is half written.
    pub fn live(&self, row: &str) {
        let shown = self.inner.live.load(Ordering::SeqCst);
        if !self.inner.tty || (!shown && !self.inner.at_line_start.load(Ordering::SeqCst)) {
            return;
        }
        if row.is_empty() {
            self.end_live();
            return;
        }
        self.write(row);
        self.inner.live.store(true, Ordering::SeqCst);
    }

    /// Take the live row away.
    pub fn end_live(&self) {
        if self.inner.live.load(Ordering::SeqCst) {
            self.send(&mut std::io::stdout().lock(), "");
        }
    }

    /// Write to stdout, `\n` as `\r\n` while the terminal is in raw mode.
    pub fn write(&self, text: &str) {
        self.write_to(&mut std::io::stdout().lock(), text);
    }

    /// Write to stderr, the same way.
    pub fn write_err(&self, text: &str) {
        self.write_to(&mut std::io::stderr().lock(), text);
    }

    fn write_to(&self, w: &mut dyn Write, text: &str) {
        if !text.is_empty() {
            self.send(w, text);
        }
    }

    fn send(&self, w: &mut dyn Write, text: &str) {
        let _guard = self
            .inner
            .out
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // The live row goes in the same write as what replaces it, so that no
        // empty line shows between them.
        let was_live = self.inner.live.swap(false, Ordering::SeqCst);
        let text = &if was_live {
            format!("\r\x1b[2K{text}")
        } else {
            text.to_string()
        };
        let bytes = if self.inner.raw.load(Ordering::SeqCst) {
            text.replace('\n', "\r\n")
        } else {
            text.clone()
        };
        self.inner.at_line_start.store(
            text.ends_with('\n') || text.ends_with("\x1b[2K"),
            Ordering::SeqCst,
        );
        if let Some((record, _)) = &self.inner.record {
            let mut record = record.lock().unwrap_or_else(PoisonError::into_inner);
            record.push_str(&bytes);
            return;
        }
        // A closed pipe is the reader's business, not ours.
        let _ = w.write_all(bytes.as_bytes());
        let _ = w.flush();
    }

    /// Write `text` and a newline.
    pub fn writeln(&self, text: &str) {
        self.write(text);
        self.write("\n");
    }

    /// Start a fresh line unless the cursor is at one already.
    pub fn ensure_line_start(&self) {
        // A live row is taken back by the next output: it leaves a fresh line.
        let live = self.inner.live.load(Ordering::SeqCst);
        if !live && !self.inner.at_line_start.load(Ordering::SeqCst) {
            self.write("\n");
        }
    }

    pub fn dim(&self, s: &str) -> String {
        self.paint(Role::Quiet, s)
    }

    pub fn bold(&self, s: &str) -> String {
        self.paint(Role::Strong, s)
    }

    pub fn red(&self, s: &str) -> String {
        self.paint(Role::Needs, s)
    }

    pub fn green(&self, s: &str) -> String {
        self.paint(Role::Good, s)
    }

    pub fn yellow(&self, s: &str) -> String {
        self.paint(Role::Warning, s)
    }

    // ---- terminal modes ----

    fn enable_raw(&self) {
        if self.inner.tty && !self.inner.raw.load(Ordering::SeqCst) {
            if let Err(e) = crossterm::terminal::enable_raw_mode() {
                tracing::warn!("cannot put the terminal in raw mode: {e}");
                return;
            }
            self.inner.raw.store(true, Ordering::SeqCst);
        }
    }

    /// Leave raw mode and switch bracketed paste off. Called on exit, on a
    /// panic and when the console is dropped; harmless when nothing is on.
    pub fn restore(&self) {
        if self.inner.raw.swap(false, Ordering::SeqCst) {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(PASTE_OFF.as_bytes());
            let _ = out.flush();
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }

    /// Restore the terminal before a panic message is printed.
    pub fn install_panic_hook(&self) {
        let console = self.clone();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            console.restore();
            previous(info);
        }));
    }

    // ---- input ----

    /// Start the stdin reader thread once.
    fn start_pump(&self) {
        if self.inner.pump_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let inner = Arc::clone(&self.inner);
        let spawned = std::thread::Builder::new()
            .name("keel-stdin".to_string())
            .spawn(move || {
                let mut stdin = std::io::stdin().lock();
                let mut buf = [0u8; 4096];
                loop {
                    match stdin.read(&mut buf) {
                        Ok(0) => {
                            inner.deliver(Chunk::Eof);
                            break;
                        }
                        Ok(n) => inner.deliver(Chunk::Bytes(buf[..n].to_vec())),
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => {
                            inner.deliver(Chunk::Eof);
                            break;
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("cannot start the stdin reader: {e}");
        }
    }

    /// Become the current reader of stdin. `with_backlog` takes what was
    /// typed before (a prompt wants it; a question does not).
    fn register(&self, with_backlog: bool) -> ReaderGuard {
        self.start_pump();
        let (tx, rx) = mpsc::unbounded_channel();
        let id = self.inner.next_reader.fetch_add(1, Ordering::SeqCst);
        // Held until the reader is in the list. The pump waits for it, and
        // then finds this reader: without it a piece of the input, or its
        // end, could reach the backlog just after this reader looked there,
        // and the reader would wait for it for ever.
        let mut readers = self
            .inner
            .readers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if with_backlog {
            let mut backlog = self
                .inner
                .backlog
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for bytes in backlog.drain(..) {
                let _ = tx.send(Chunk::Bytes(bytes));
            }
        }
        if self.inner.eof.load(Ordering::SeqCst) {
            let _ = tx.send(Chunk::Eof);
        }
        readers.push(Reader { id, tx });
        drop(readers);
        ReaderGuard {
            inner: Arc::clone(&self.inner),
            id,
            rx,
        }
    }

    /// Show `prompt` and read one line. At a terminal: raw mode on, bracketed
    /// paste on while the prompt waits and off once a line is taken.
    pub async fn prompt(&self, prompt: &str) -> Answer {
        if !self.inner.tty {
            return self.read_plain_line().await;
        }
        self.enable_raw();
        let mut editor = LineEditor::new(prompt, ". ");
        self.ensure_line_start();
        self.write(&format!("{PASTE_ON}{}", editor.begin()));
        let result = self.edit(&mut editor, true).await;
        self.write(PASTE_OFF);
        result
    }

    /// Ask a question on its own line and read the answer, without touching
    /// bracketed paste (a host must not take this for the prompt).
    pub async fn question(&self, prompt: &str) -> Answer {
        if !self.inner.tty {
            return self.read_plain_line().await;
        }
        self.enable_raw();
        let mut editor = LineEditor::new(prompt, ". ");
        self.ensure_line_start();
        self.write(&editor.begin());
        self.edit(&mut editor, false).await
    }

    async fn edit(&self, editor: &mut LineEditor, with_backlog: bool) -> Answer {
        let mut reader = self.register(with_backlog);
        loop {
            let Some(chunk) = reader.rx.recv().await else {
                return Answer::Eof;
            };
            match chunk {
                Chunk::Eof => {
                    self.write("\n");
                    return Answer::Eof;
                }
                Chunk::Bytes(bytes) => {
                    // A key at a time: one read may bring more than one line
                    // (typed ahead, or sent by a host), and what follows the
                    // line this prompt takes is the next prompt's.
                    let mut echo = String::new();
                    let mut answer = None;
                    let mut used = 0;
                    for byte in &bytes {
                        used += 1;
                        let feed = editor.feed(std::slice::from_ref(byte));
                        echo.push_str(&feed.echo);
                        answer = feed.events.into_iter().find_map(|event| match event {
                            InputEvent::Line(line) => Some(Answer::Line(line)),
                            InputEvent::Interrupt { was_empty: true } => Some(Answer::Interrupt),
                            InputEvent::Interrupt { was_empty: false } => None,
                            InputEvent::Eof => Some(Answer::Eof),
                        });
                        if answer.is_some() {
                            break;
                        }
                    }
                    self.write(&echo);
                    if let Some(answer) = answer {
                        // Enter sent as CR LF is one Enter.
                        if bytes[..used].ends_with(b"\r") && bytes[used..].starts_with(b"\n") {
                            used += 1;
                        }
                        reader.keep(&bytes[used..]);
                        return answer;
                    }
                }
            }
        }
    }

    async fn read_plain_line(&self) -> Answer {
        let mut reader = self.register(true);
        let mut splitter = LineSplitter::new();
        loop {
            let Some(chunk) = reader.rx.recv().await else {
                return Answer::Eof;
            };
            match chunk {
                Chunk::Eof => {
                    return match splitter.finish() {
                        Some(line) if !line.trim().is_empty() => Answer::Line(line),
                        _ => Answer::Eof,
                    };
                }
                Chunk::Bytes(bytes) => {
                    // A line at a time: one read may bring several, and those
                    // after the one this call returns are the next call's.
                    let mut rest = bytes.as_slice();
                    while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
                        let (line, after) = rest.split_at(end + 1);
                        rest = after;
                        let line = splitter.feed(line).pop();
                        if let Some(line) = line.filter(|line| !line.trim().is_empty()) {
                            reader.keep(rest);
                            return Answer::Line(line);
                        }
                    }
                    // The start of a line whose end has not come yet.
                    splitter.feed(rest);
                }
            }
        }
    }

    /// Read everything on stdin until it ends (the task of `keel -p` without
    /// an argument).
    pub async fn read_all(&self) -> String {
        let mut reader = self.register(true);
        to_the_end(&mut reader, Vec::new()).await
    }

    /// As [`Console::read_all`], for input that may never come: a program
    /// that starts keel can leave its input open and write nothing. `None`
    /// when neither a byte nor the end came within `first`. Once a byte
    /// came, the rest is waited for as long as it takes.
    pub async fn read_all_within(&self, first: Duration) -> Option<String> {
        let mut reader = self.register(true);
        let bytes = match tokio::time::timeout(first, reader.rx.recv()).await {
            Err(_) => return None,
            Ok(None | Some(Chunk::Eof)) => return Some(String::new()),
            Ok(Some(Chunk::Bytes(bytes))) => bytes,
        };
        Some(to_the_end(&mut reader, bytes).await)
    }

    /// Watch the keyboard while a turn runs: Ctrl-C ends the watch, anything
    /// else typed is kept for the next prompt. Returns on Ctrl-C or EOF only;
    /// the caller drops the future when the turn ends.
    pub async fn watch_interrupt(&self) -> Watch {
        let mut reader = self.register(false);
        loop {
            let Some(chunk) = reader.rx.recv().await else {
                return Watch::Eof;
            };
            match chunk {
                Chunk::Eof => return Watch::Eof,
                Chunk::Bytes(bytes) => {
                    if self.inner.tty && bytes.contains(&0x03) {
                        return Watch::Interrupt;
                    }
                    reader.keep(&bytes);
                }
            }
        }
    }

    /// Watch the keyboard while a turn runs and take each line entered
    /// meanwhile. Bracketed paste stays off, as during any turn: a host
    /// reads that as "not at the prompt", and one line still goes through.
    /// The terminal is put in raw mode, as at the prompt: a turn started
    /// from the command line runs before any prompt was shown, and Ctrl-C
    /// must come as a key and nothing typed be echoed over the turn's rows.
    pub fn watch_turn(&self) -> TurnWatch {
        self.enable_raw();
        TurnWatch {
            pending: Vec::new(),
            ready: VecDeque::new(),
            escape: Escape::None,
            reader: self.register(false),
        }
    }
}

impl Inner {
    /// Hand on a piece of stdin. Bytes go to the newest reader, or wait in
    /// the backlog when nobody reads. The end of the input is told to every
    /// reader there is, and through `eof` to each one that comes after.
    fn deliver(&self, chunk: Chunk) {
        let mut readers = self.readers.lock().unwrap_or_else(PoisonError::into_inner);
        // Readers whose channel went away are gone.
        readers.retain(|r| !r.tx.is_closed());
        match chunk {
            Chunk::Eof => {
                self.eof.store(true, Ordering::SeqCst);
                for reader in readers.iter() {
                    let _ = reader.tx.send(Chunk::Eof);
                }
            }
            Chunk::Bytes(bytes) => match readers.last() {
                Some(reader) => {
                    let _ = reader.tx.send(Chunk::Bytes(bytes));
                }
                None => self
                    .backlog
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push_back(bytes),
            },
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if self.raw.swap(false, Ordering::SeqCst) {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(PASTE_OFF.as_bytes());
            let _ = out.flush();
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

/// What `reader` gets after `bytes`, up to the end of stdin.
async fn to_the_end(reader: &mut ReaderGuard, mut bytes: Vec<u8>) -> String {
    while let Some(chunk) = reader.rx.recv().await {
        match chunk {
            Chunk::Eof => break,
            Chunk::Bytes(more) => bytes.extend(more),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Unregisters the reader when dropped. Bytes still in its channel go back
/// to the backlog so a prompt after it sees them.
struct ReaderGuard {
    inner: Arc<Inner>,
    id: u64,
    rx: mpsc::UnboundedReceiver<Chunk>,
}

impl ReaderGuard {
    /// Set bytes aside for the next prompt: what this reader took and has no
    /// use for. They stand before what is still in its channel.
    fn keep(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.inner
            .backlog
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(bytes.to_vec());
    }
}

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        // Under the lock on the readers, so that the pump delivers nothing in
        // between and the bytes keep the order they came in.
        let mut readers = self
            .inner
            .readers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        readers.retain(|r| r.id != self.id);
        self.rx.close();
        let mut backlog = self
            .inner
            .backlog
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while let Ok(chunk) = self.rx.try_recv() {
            if let Chunk::Bytes(bytes) = chunk {
                backlog.push_back(bytes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console() -> Console {
        // Tests never read the real stdin: they deliver chunks by hand.
        let c = Console::new();
        c.inner.pump_started.store(true, Ordering::SeqCst);
        c
    }

    #[tokio::test(start_paused = true)]
    async fn newest_reader_gets_the_bytes_and_the_rest_wait_in_the_backlog() {
        let c = console();
        c.inner.deliver(Chunk::Bytes(b"early\n".to_vec()));
        let line = c.read_plain_line().await;
        assert_eq!(line, Answer::Line("early".into()));

        let watcher = c.register(false);
        c.inner
            .deliver(Chunk::Bytes(b"typed during the turn\n".to_vec()));
        drop(watcher);
        // The watcher's unread bytes went back to the backlog for the prompt.
        let line = c.read_plain_line().await;
        assert_eq!(line, Answer::Line("typed during the turn".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_question_does_not_take_the_backlog() {
        let c = console();
        c.inner.deliver(Chunk::Bytes(b"old text\n".to_vec()));
        let mut q = c.register(false);
        assert!(q.rx.try_recv().is_err(), "the backlog stays for the prompt");
        drop(q);
        let mut p = c.register(true);
        assert_eq!(p.rx.try_recv(), Ok(Chunk::Bytes(b"old text\n".to_vec())));
    }

    #[tokio::test(start_paused = true)]
    async fn eof_ends_a_plain_read_with_the_last_line() {
        let c = console();
        c.inner.deliver(Chunk::Bytes(b"no newline".to_vec()));
        c.inner.deliver(Chunk::Eof);
        assert_eq!(c.read_plain_line().await, Answer::Line("no newline".into()));
        assert_eq!(c.read_plain_line().await, Answer::Eof);
    }

    #[tokio::test(start_paused = true)]
    async fn read_all_collects_until_eof() {
        let c = console();
        c.inner.deliver(Chunk::Bytes(b"a\nb".to_vec()));
        c.inner.deliver(Chunk::Eof);
        assert_eq!(c.read_all().await, "a\nb");
    }

    #[tokio::test(start_paused = true)]
    async fn input_that_never_comes_is_given_up_and_none_of_it_is_lost() {
        let c = console();
        let wait = Duration::from_secs(3);
        let before = tokio::time::Instant::now();
        assert_eq!(c.read_all_within(wait).await, None);
        assert_eq!(before.elapsed(), wait);
        // What comes later still waits for whoever reads next.
        c.inner.deliver(Chunk::Bytes(b"late".to_vec()));
        c.inner.deliver(Chunk::Eof);
        assert_eq!(c.read_all().await, "late");
    }

    #[tokio::test(start_paused = true)]
    async fn input_that_began_is_read_to_its_end_however_long_that_takes() {
        let c = console();
        let wait = Duration::from_secs(3);
        let (text, ()) = tokio::join!(c.read_all_within(wait), async {
            c.inner.deliver(Chunk::Bytes(b"first".to_vec()));
            tokio::time::sleep(wait * 100).await;
            c.inner.deliver(Chunk::Bytes(b" and last".to_vec()));
            c.inner.deliver(Chunk::Eof);
        });
        assert_eq!(text.as_deref(), Some("first and last"));
    }

    #[tokio::test(start_paused = true)]
    async fn input_that_ends_at_once_is_empty_and_is_not_waited_for() {
        let c = console();
        c.inner.deliver(Chunk::Eof);
        let before = tokio::time::Instant::now();
        let text = c.read_all_within(Duration::from_secs(3)).await;
        assert_eq!(text.as_deref(), Some(""));
        assert_eq!(before.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn a_line_typed_during_a_turn_is_handed_over_when_entered() {
        let c = console();
        let mut watch = c.watch_turn();
        c.inner.deliver(Chunk::Bytes(b"use the oth".to_vec()));
        c.inner.deliver(Chunk::Bytes(b"er file\rand th".to_vec()));
        assert_eq!(watch.next().await, Typed::Line("use the other file".into()));
        // The rest is not a line yet: it waits for the next prompt.
        drop(watch);
        c.inner.deliver(Chunk::Bytes(b"en stop\n".to_vec()));
        assert_eq!(c.prompt("> ").await, Answer::Line("and then stop".into()));
    }

    #[tokio::test]
    async fn the_watch_of_a_turn_reads_keys_as_a_line_editor_would() {
        let c = console();
        let mut watch = c.watch_turn();
        // An arrow key, a backspace over a two-byte letter, Ctrl-U, a tab.
        c.inner.deliver(Chunk::Bytes(
            "ab\u{1b}[Dc\u{e9}\u{7f}d\r".as_bytes().to_vec(),
        ));
        assert_eq!(watch.next().await, Typed::Line("abcd".into()));
        c.inner
            .deliver(Chunk::Bytes(b"gone\x15kept\tit\r\n".to_vec()));
        assert_eq!(watch.next().await, Typed::Line("kept it".into()));
        // Ctrl-C drops what was typed and interrupts.
        c.inner.deliver(Chunk::Bytes(b"half\x03".to_vec()));
        assert_eq!(watch.next().await, Typed::Interrupt);
        c.inner.deliver(Chunk::Eof);
        assert_eq!(watch.next().await, Typed::Eof);
    }

    #[tokio::test]
    async fn lines_entered_as_the_turn_ends_are_not_lost() {
        let c = console();
        let mut watch = c.watch_turn();
        c.inner.deliver(Chunk::Bytes(b"one\rtwo\rthr".to_vec()));
        assert_eq!(watch.next().await, Typed::Line("one".into()));
        c.inner.deliver(Chunk::Bytes(b"ee\rfo".to_vec()));
        assert_eq!(watch.finish(), ["two", "three"]);
        c.inner.deliver(Chunk::Bytes(b"ur\n".to_vec()));
        assert_eq!(c.prompt("> ").await, Answer::Line("four".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn lines_that_come_in_one_read_are_each_a_line() {
        let c = console();
        c.inner
            .deliver(Chunk::Bytes(b"first\nsecond\n\n  \nthird\nfou".to_vec()));
        assert_eq!(c.read_plain_line().await, Answer::Line("first".into()));
        // What comes later stands after what the first read left.
        c.inner.deliver(Chunk::Bytes(b"rth\n".to_vec()));
        c.inner.deliver(Chunk::Eof);
        for line in ["second", "third", "fourth"] {
            assert_eq!(c.read_plain_line().await, Answer::Line(line.into()));
        }
        assert_eq!(c.read_plain_line().await, Answer::Eof);
    }

    #[tokio::test(start_paused = true)]
    async fn at_a_terminal_what_is_typed_after_a_line_waits_for_the_next_prompt() {
        let c = Console::recording(40, false);
        c.inner.pump_started.store(true, Ordering::SeqCst);
        // Typed ahead of the prompt, and read in one piece.
        c.inner.deliver(Chunk::Bytes(b"one\r\ntwo\rthr".to_vec()));
        let line = |c: Console| async move { c.edit(&mut LineEditor::new("> ", ". "), true).await };
        assert_eq!(line(c.clone()).await, Answer::Line("one".into()));
        assert_eq!(line(c.clone()).await, Answer::Line("two".into()));
        c.inner.deliver(Chunk::Bytes(b"ee\r".to_vec()));
        assert_eq!(line(c.clone()).await, Answer::Line("three".into()));
        // Each is echoed when its prompt takes it, and not before.
        assert_eq!(c.recorded(), "one\r\ntwo\r\nthree\r\n");
    }

    #[test]
    fn what_arrives_as_a_reader_starts_to_wait_reaches_it() {
        // The pump delivers from a thread of its own. However the two meet, a
        // reader that takes the backlog has the bytes and the end of the input.
        for round in 0..4000 {
            let c = console();
            let inner = Arc::clone(&c.inner);
            let start = Arc::new(std::sync::Barrier::new(2));
            let pump = std::thread::spawn({
                let start = Arc::clone(&start);
                move || {
                    start.wait();
                    inner.deliver(Chunk::Bytes(b"x\n".to_vec()));
                    inner.deliver(Chunk::Eof);
                }
            });
            start.wait();
            let mut reader = c.register(true);
            assert!(pump.join().is_ok());
            let got = [reader.rx.try_recv(), reader.rx.try_recv()];
            assert_eq!(
                got,
                [Ok(Chunk::Bytes(b"x\n".to_vec())), Ok(Chunk::Eof)],
                "round {round}"
            );
            assert!(reader.rx.try_recv().is_err(), "round {round}: only once");
        }
    }

    #[tokio::test]
    async fn the_end_of_the_input_comes_after_what_was_set_aside() {
        let c = console();
        let watch = c.watch_turn();
        c.inner.deliver(Chunk::Bytes(b"last line".to_vec()));
        // A question is the newest reader when the input ends.
        let question = c.register(false);
        c.inner.deliver(Chunk::Eof);
        drop(question);
        assert!(watch.finish().is_empty(), "not a whole line yet");
        assert_eq!(c.prompt("> ").await, Answer::Line("last line".into()));
        assert_eq!(c.prompt("> ").await, Answer::Eof);
    }

    #[tokio::test]
    async fn the_end_of_the_input_is_told_to_every_reader() {
        let c = console();
        let mut watch = c.watch_turn();
        let mut question = c.register(false);
        c.inner.deliver(Chunk::Eof);
        assert_eq!(question.rx.try_recv(), Ok(Chunk::Eof));
        assert_eq!(watch.next().await, Typed::Eof);
    }

    #[test]
    fn a_live_row_is_taken_back_by_what_comes_next() {
        let c = Console::recording(40, false);
        c.live("one");
        c.live("two");
        c.ensure_line_start();
        c.writeln("three");
        assert_eq!(c.recorded(), "one\r\x1b[2Ktwo\r\x1b[2Kthree\n");
        c.live("four");
        c.end_live();
        c.end_live();
        c.write("fi");
        // Not over a line that is half written.
        c.live("six");
        c.write("ve");
        assert!(c.recorded().ends_with("four\r\x1b[2Kfive"));
    }

    #[test]
    fn styles_are_plain_without_a_terminal() {
        let c = console();
        if !c.is_tty() {
            assert_eq!(c.dim("x"), "x");
            assert_eq!(c.red("x"), "x");
        }
    }
}
