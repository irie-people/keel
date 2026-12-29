//! Background commands: started, read as they go, and ended with the session.
//! A job is its process group: when its shell ends, anything it left running
//! is killed, so nothing lives on untracked.

use crate::Sandbox;
use crate::bash::{drain, exit_of, signal_group, stop_group};
use crate::output::Exit;
use crate::text::hidden;
use keel_core::{CancellationToken, Inbox, InboxItem, ToolError};
use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// How many background commands may run at once.
const MAX_RUNNING: usize = 8;
/// The unread output kept of one command; older bytes are dropped and counted.
pub(crate) const KEEP: usize = 256 * 1024;
/// How much of the end is kept for the note's last line.
const LAST_KEPT: usize = 1024;
/// How many ended commands keep output that was never read.
const KEPT_ENDED: usize = 8;

/// A background command that is still running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellInfo {
    pub id: String,
    pub command: String,
    /// How long it has run.
    pub elapsed: Duration,
}

/// The background commands of one session. A clone is the same set.
#[derive(Clone, Debug, Default)]
pub struct Shells {
    table: Arc<Mutex<Table>>,
}

#[derive(Debug, Default)]
struct Table {
    jobs: Vec<Arc<Job>>,
    /// The session is closing: nothing more starts.
    closed: bool,
}

#[derive(Debug)]
pub(crate) struct Job {
    pub(crate) id: String,
    command: String,
    started: Instant,
    /// The sandbox it runs in, to explain a failure.
    pub(crate) sandbox: Option<Sandbox>,
    kill: CancellationToken,
    state: watch::Sender<State>,
}

#[derive(Debug, Default)]
struct State {
    unread: VecDeque<u8>,
    dropped: u64,
    last: VecDeque<u8>,
    end: Option<End>,
}

/// How a background command ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum End {
    Exited(Exit),
    /// keel stopped it.
    Stopped,
    /// Its status could not be read.
    Lost(String),
}

impl End {
    pub(crate) fn words(&self) -> String {
        match self {
            End::Exited(Exit::Code(c)) => format!("exit code {c}"),
            End::Exited(Exit::Signal(s)) => format!("killed by signal {s}"),
            End::Stopped => "stopped".to_string(),
            End::Lost(why) => format!("status unknown: {why}"),
        }
    }
}

/// What one read of a job found.
pub(crate) struct Read {
    pub(crate) text: String,
    pub(crate) dropped: u64,
    /// `None` while it still runs.
    pub(crate) end: Option<End>,
    pub(crate) elapsed: Duration,
}

impl State {
    fn push(&mut self, bytes: &[u8]) {
        self.unread.extend(bytes);
        let over = self.unread.len().saturating_sub(KEEP);
        if over > 0 {
            self.unread.drain(..over);
            self.dropped += over as u64;
        }
        self.last.extend(bytes);
        let over = self.last.len().saturating_sub(LAST_KEPT);
        self.last.drain(..over);
    }

    /// Everything unread.
    fn take(&mut self) -> (String, u64) {
        let mut bytes: Vec<u8> = std::mem::take(&mut self.unread).into();
        let dropped = std::mem::take(&mut self.dropped);
        if dropped > 0 {
            // The cut may have split a character: drop what is left of it.
            let rest = bytes.iter().take_while(|&&b| b & 0xC0 == 0x80).count();
            bytes.drain(..rest.min(3));
        }
        (String::from_utf8_lossy(&bytes).into_owned(), dropped)
    }

    /// The last line printed, fit to stand in keel's own note: no character
    /// that could redraw the terminal or end the quotation.
    fn last_line(&self) -> Option<String> {
        let (a, b) = self.last.as_slices();
        let text = String::from_utf8_lossy(&[a, b].concat()).into_owned();
        text.lines().rev().find_map(|line| {
            let line: String = line.chars().filter_map(plain).collect();
            let line = line.trim();
            (!line.is_empty()).then(|| shortened(line))
        })
    }
}

/// The note is keel's own words around a command's, so what it quotes is plain
/// ASCII: any kind of double quote becomes `'`, other letters `?`.
fn plain(c: char) -> Option<char> {
    match c {
        '\t' | '\r' => Some(' '),
        '"' | '\u{ab}' | '\u{bb}' | '\u{201c}'..='\u{201f}' | '\u{ff02}' => Some('\''),
        c if hidden(c) => None,
        c if c.is_ascii() => Some(c),
        _ => Some('?'),
    }
}

/// The most of a line the note quotes.
const QUOTED: usize = 200;

/// The ends of an ASCII line that is longer than the note quotes.
fn shortened(line: &str) -> String {
    if line.len() <= QUOTED {
        return line.to_string();
    }
    let half = QUOTED / 2 - 2;
    format!("{}...{}", &line[..half], &line[line.len() - half..])
}

/// The part of `carry` and `bytes` that ends on a whole character; the rest
/// stays in `carry`, so the other stream cannot come between its halves.
fn whole(carry: &mut Vec<u8>, bytes: &[u8]) -> Vec<u8> {
    let mut all = std::mem::take(carry);
    all.extend_from_slice(bytes);
    if let Some(at) = unfinished(&all) {
        *carry = all.split_off(at);
    }
    all
}

/// Where a UTF-8 character that has not wholly arrived starts.
fn unfinished(bytes: &[u8]) -> Option<usize> {
    let from = bytes.len().saturating_sub(3);
    let at = (from..bytes.len()).rfind(|&i| bytes[i] & 0xC0 != 0x80)?;
    match std::str::from_utf8(&bytes[at..]) {
        Err(e) if e.error_len().is_none() => Some(at),
        _ => None,
    }
}

impl Job {
    fn running(&self) -> bool {
        self.state.borrow().end.is_none()
    }

    /// Wait until it has ended.
    pub(crate) async fn ended(&self) {
        let mut state = self.state.subscribe();
        // The sender lives in `self`, so this cannot fail.
        let _ = state.wait_for(|s| s.end.is_some()).await;
    }

    pub(crate) fn kill(&self) {
        self.kill.cancel();
    }

    pub(crate) fn read(&self) -> Read {
        let mut found = (String::new(), 0, None);
        self.state.send_modify(|s| {
            let (text, dropped) = s.take();
            found = (text, dropped, s.end.clone());
            if s.end.is_some() {
                s.last = VecDeque::new();
            }
        });
        let (text, dropped, end) = found;
        Read {
            text,
            dropped,
            end,
            elapsed: self.started.elapsed(),
        }
    }

    /// Give up the unread output, counting it.
    fn forget(&self) {
        self.state.send_modify(|s| {
            s.dropped += std::mem::take(&mut s.unread).len() as u64;
            s.last = VecDeque::new();
        });
    }

    #[cfg(test)]
    pub(crate) async fn printed(&self, needle: &str) {
        let mut state = self.state.subscribe();
        let _ = state
            .wait_for(|s| {
                let (a, b) = s.last.as_slices();
                String::from_utf8_lossy(&[a, b].concat()).contains(needle)
            })
            .await;
    }
}

impl Shells {
    /// How many background commands are still running.
    pub fn running(&self) -> usize {
        self.table().jobs.iter().filter(|j| j.running()).count()
    }

    /// The background commands still running, oldest first.
    pub fn list(&self) -> Vec<ShellInfo> {
        self.table()
            .jobs
            .iter()
            .filter(|j| j.running())
            .map(|j| ShellInfo {
                id: j.id.clone(),
                command: j.command.clone(),
                elapsed: j.started.elapsed(),
            })
            .collect()
    }

    /// Stop every background command still running, each with its whole
    /// process group, and start no more. A session calls this when it closes.
    pub async fn kill_all(&self) {
        let live: Vec<Arc<Job>> = {
            let mut table = self.table();
            table.closed = true;
            table.jobs.iter().filter(|j| j.running()).cloned().collect()
        };
        for job in &live {
            job.kill();
        }
        for job in live {
            job.ended().await;
        }
    }

    /// The job `id`, or an error that lists the ids there are.
    pub(crate) fn get(&self, id: &str) -> Result<Arc<Job>, ToolError> {
        let table = self.table();
        if let Some(job) = table.jobs.iter().find(|j| j.id == id) {
            return Ok(job.clone());
        }
        let ids: Vec<&str> = table.jobs.iter().map(|j| j.id.as_str()).collect();
        let ids = if ids.is_empty() {
            "none".to_string()
        } else {
            ids.join(", ")
        };
        Err(ToolError::NotFound(format!(
            "no background command {id:?}; there are: {ids}"
        )))
    }

    /// Start `cmd`, which pipes its output and leads a process group, and give
    /// its id. When it ends a note goes to `inbox`.
    pub(crate) fn start(
        &self,
        cmd: &mut Command,
        command: &str,
        sandbox: Option<Sandbox>,
        inbox: Inbox,
    ) -> Result<String, ToolError> {
        // Held across the spawn, so two calls cannot both take the last place,
        // and none starts behind `kill_all`.
        let mut table = self.table();
        if table.closed {
            return Err(ToolError::Failed(
                "the session is closing: no background command was started".to_string(),
            ));
        }
        if table.jobs.iter().filter(|j| j.running()).count() >= MAX_RUNNING {
            return Err(ToolError::Failed(format!(
                "{MAX_RUNNING} background commands are already running: stop one with BashOutput kill, or wait for one to end"
            )));
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| ToolError::Failed(format!("could not start the command: {e}")))?;
        let job = Arc::new(Job {
            id: format!("b{}", table.jobs.len() + 1),
            command: command.to_string(),
            started: Instant::now(),
            sandbox,
            kill: CancellationToken::new(),
            state: watch::Sender::new(State::default()),
        });
        let mut readers = Vec::new();
        if let Some(pipe) = child.stdout.take() {
            readers.push(tokio::spawn(gather(pipe, job.clone())));
        }
        if let Some(pipe) = child.stderr.take() {
            readers.push(tokio::spawn(gather(pipe, job.clone())));
        }
        table.jobs.push(job.clone());
        let id = job.id.clone();
        let group = Group(child.id());
        let shells = self.clone();
        tokio::spawn(async move {
            supervise(child, group, readers, job, inbox).await;
            shells.prune();
        });
        Ok(id)
    }

    /// Keep unread output for the newest ended commands only.
    fn prune(&self) {
        let table = self.table();
        let ended = table.jobs.iter().rev().filter(|j| !j.running());
        for job in ended.skip(KEPT_ENDED) {
            job.forget();
        }
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A process group to kill if its supervisor is dropped, as it is when the
/// runtime shuts down. `kill_on_drop` alone would reach only the shell.
struct Group(Option<u32>);

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(pgid) = self.0 {
            let _ = std::process::Command::new("kill")
                .args(["-s", "KILL", "--", &format!("-{pgid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

async fn gather<R: AsyncRead + Unpin>(mut pipe: R, job: Arc<Job>) {
    let mut chunk = [0u8; 8192];
    let mut carry = Vec::new();
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let bytes = whole(&mut carry, &chunk[..n]);
                job.state.send_modify(|s| s.push(&bytes));
            }
        }
    }
    if !carry.is_empty() {
        job.state.send_modify(|s| s.push(&carry));
    }
}

async fn supervise(
    mut child: Child,
    mut group: Group,
    readers: Vec<JoinHandle<()>>,
    job: Arc<Job>,
    inbox: Inbox,
) {
    let waited = tokio::select! {
        r = child.wait() => Some(r),
        () = job.kill.cancelled() => None,
    };
    let end = match waited {
        Some(Ok(status)) => End::Exited(exit_of(status)),
        Some(Err(e)) => End::Lost(e.to_string()),
        None => {
            stop_group(&mut child, group.0).await;
            End::Stopped
        }
    };
    // Whatever the shell left behind goes with it. The shell is reaped by now,
    // so if nothing was left the number is free and could in principle name a
    // new group; seeing to that needs a pidfd or waitid, which need `unsafe`.
    if let Some(pgid) = group.0.take() {
        signal_group("KILL", pgid).await;
    }
    drain(readers).await;
    let last = job.state.borrow().last_line().map_or_else(
        || "It printed nothing.".to_string(),
        |line| format!("The last line it printed: \"{line}\""),
    );
    inbox.post(InboxItem::Note(format!(
        "Background command {} ended: {}. {last}",
        job.id,
        end.words()
    )));
    job.state.send_modify(|s| s.end = Some(end));
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod split {
    use super::whole;

    #[test]
    fn a_character_cut_between_two_reads_is_held_until_whole() {
        let bytes = "a\u{20ac}b".as_bytes();
        for at in 1..bytes.len() {
            let mut carry = Vec::new();
            let first = whole(&mut carry, &bytes[..at]);
            assert!(std::str::from_utf8(&first).is_ok(), "split at {at}");
            let second = whole(&mut carry, &bytes[at..]);
            assert_eq!([first, second].concat(), bytes);
            assert!(carry.is_empty());
        }
    }
}
