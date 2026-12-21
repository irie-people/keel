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
use std::collections::VecDeque;
use std::io::{IsTerminal, Read as _, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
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
    readers: Mutex<Vec<Reader>>,
    /// Bytes that arrived while nobody was reading, or that a watcher set
    /// aside for the next prompt (text typed during a turn).
    backlog: Mutex<VecDeque<Chunk>>,
    next_reader: AtomicU64,
    pump_started: AtomicBool,
    /// Set once stdin ended: every later read answers EOF at once.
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
        Self {
            inner: Arc::new(Inner {
                tty,
                color,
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

    // ---- output ----

    /// Write to stdout, `\n` as `\r\n` while the terminal is in raw mode.
    pub fn write(&self, text: &str) {
        self.write_to(&mut std::io::stdout().lock(), text);
    }

    /// Write to stderr, the same way.
    pub fn write_err(&self, text: &str) {
        self.write_to(&mut std::io::stderr().lock(), text);
    }

    fn write_to(&self, w: &mut dyn Write, text: &str) {
        if text.is_empty() {
            return;
        }
        let _guard = self
            .inner
            .out
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let raw = self.inner.raw.load(Ordering::SeqCst);
        let bytes: std::borrow::Cow<'_, str> = if raw && text.contains('\n') {
            std::borrow::Cow::Owned(text.replace('\n', "\r\n"))
        } else {
            std::borrow::Cow::Borrowed(text)
        };
        // A closed pipe is the reader's business, not ours.
        let _ = w.write_all(bytes.as_bytes());
        let _ = w.flush();
        self.inner
            .at_line_start
            .store(text.ends_with('\n'), Ordering::SeqCst);
    }

    /// Write `text` and a newline.
    pub fn writeln(&self, text: &str) {
        self.write(text);
        self.write("\n");
    }

    /// Start a fresh line unless the cursor is at one already.
    pub fn ensure_line_start(&self) {
        if !self.inner.at_line_start.load(Ordering::SeqCst) {
            self.write("\n");
        }
    }

    /// Dim text, when colours are on.
    pub fn dim(&self, s: &str) -> String {
        self.styled("2", s)
    }

    pub fn bold(&self, s: &str) -> String {
        self.styled("1", s)
    }

    pub fn red(&self, s: &str) -> String {
        self.styled("31", s)
    }

    pub fn green(&self, s: &str) -> String {
        self.styled("32", s)
    }

    pub fn yellow(&self, s: &str) -> String {
        self.styled("33", s)
    }

    fn styled(&self, code: &str, s: &str) -> String {
        if self.inner.color && !s.is_empty() {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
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
        if with_backlog {
            let mut backlog = self
                .inner
                .backlog
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for chunk in backlog.drain(..) {
                let _ = tx.send(chunk);
            }
        }
        if self.inner.eof.load(Ordering::SeqCst) {
            let _ = tx.send(Chunk::Eof);
        }
        self.inner
            .readers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Reader { id, tx });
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
                    let feed = editor.feed(&bytes);
                    self.write(&feed.echo);
                    for event in feed.events {
                        match event {
                            InputEvent::Line(line) => return Answer::Line(line),
                            InputEvent::Interrupt { was_empty: true } => {
                                return Answer::Interrupt;
                            }
                            InputEvent::Interrupt { was_empty: false } => {}
                            InputEvent::Eof => return Answer::Eof,
                        }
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
                    for line in splitter.feed(&bytes) {
                        if !line.trim().is_empty() {
                            // Lines after this one wait in the channel; keep them.
                            return Answer::Line(line);
                        }
                    }
                }
            }
        }
    }

    /// Read everything on stdin until it ends (the task of `keel -p` without
    /// an argument).
    pub async fn read_all(&self) -> String {
        let mut reader = self.register(true);
        let mut bytes = Vec::new();
        while let Some(chunk) = reader.rx.recv().await {
            match chunk {
                Chunk::Eof => break,
                Chunk::Bytes(b) => bytes.extend(b),
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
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
                    self.inner
                        .backlog
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push_back(Chunk::Bytes(bytes));
                }
            }
        }
    }
}

impl Inner {
    fn deliver(&self, chunk: Chunk) {
        if chunk == Chunk::Eof {
            self.eof.store(true, Ordering::SeqCst);
        }
        let mut readers = self.readers.lock().unwrap_or_else(PoisonError::into_inner);
        // Readers whose channel went away are gone.
        readers.retain(|r| !r.tx.is_closed());
        match readers.last() {
            Some(r) => {
                let _ = r.tx.send(chunk);
            }
            None => self
                .backlog
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push_back(chunk),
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

/// Unregisters the reader when dropped. Bytes still in its channel go back
/// to the backlog so a prompt after it sees them.
struct ReaderGuard {
    inner: Arc<Inner>,
    id: u64,
    rx: mpsc::UnboundedReceiver<Chunk>,
}

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        self.inner
            .readers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|r| r.id != self.id);
        self.rx.close();
        let mut backlog = self
            .inner
            .backlog
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while let Ok(chunk) = self.rx.try_recv() {
            backlog.push_back(chunk);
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

    #[test]
    fn styles_are_plain_without_a_terminal() {
        let c = console();
        if !c.is_tty() {
            assert_eq!(c.dim("x"), "x");
            assert_eq!(c.red("x"), "x");
        }
    }
}
