//! The prompt loop: one session at the terminal.
//!
//! The user says something, a turn runs, and the line under it says how it
//! went. While a turn runs the keyboard is still read: a line entered then
//! is said to the turn, and Ctrl-C stops it. At a pipe every line of
//! standard input is one prompt, and they run in order.

mod slash;

use crate::deny::DenyAll;
use crate::factory::{Extras, Factory, NO_SANDBOX};
use crate::gate::Gate;
use crate::show;
use crate::signals::Interrupts;
use keel_core::CancellationToken;
use keel_core::context::ContextBudget;
use keel_core::event::InputOrigin;
use keel_core::hooks::EndReason;
use keel_core::host::{HostFactory, OpenFrom, OpenRequest, SessionHost, UserInput};
use keel_core::ids::CheckpointId;
use keel_core::permission::{Approver, PermissionMode};
use keel_tui::theme::{Role, mark};
use keel_tui::{Answer, Console, Renderer, TerminalApprover, TurnWatch, Typed, turn_line, welcome};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Two Ctrl-C this close together at the prompt mean leave.
const TWICE: Duration = Duration::from_secs(2);
/// How long leaving waits for the session's last hooks and what it started.
pub const CLOSE_WAIT: Duration = Duration::from_secs(10);
/// The same after a second Ctrl-C, when the user wants out now.
pub const CLOSE_WAIT_HURRIED: Duration = Duration::from_secs(2);

/// What the prompt loop is started with.
pub struct Start {
    /// Where the session works.
    pub cwd: PathBuf,
    pub from: OpenFrom,
    /// The first message, from the command line.
    pub task: Option<String>,
    pub show_thinking: bool,
}

/// What a mode means for the person at the keyboard, in one sentence.
pub fn promise(mode: PermissionMode, sandboxed: bool) -> &'static str {
    match (mode, sandboxed) {
        (PermissionMode::Auto, true) => {
            "It works on its own, and asks before it leaves this folder."
        }
        (PermissionMode::Auto, false) => {
            "It changes files here on its own, and asks before each command."
        }
        (PermissionMode::Default, _) => "It asks before it changes a file or runs a command.",
        (PermissionMode::AcceptEdits, _) => {
            "It changes files here on its own, and asks before it runs a command."
        }
        (PermissionMode::Plan, _) => "It reads and plans, and changes nothing.",
        (PermissionMode::BypassPermissions, _) => "It does everything without asking.",
    }
}

/// How the loop ends.
#[derive(Clone, Copy)]
struct Leave {
    code: ExitCode,
    /// The user asked twice: do not wait long for the session to close.
    hurried: bool,
    /// Why, as the session's last hooks are told.
    reason: EndReason,
}

impl Leave {
    /// Leave for a reason the hooks have no name of its own for.
    fn with(code: ExitCode) -> Self {
        Self {
            code,
            hurried: false,
            reason: EndReason::Other,
        }
    }
}

enum Flow {
    Continue,
    Leave(Leave),
}

/// A line to run next that did not come from the prompt.
struct Queued {
    text: String,
    /// The user saw it on the screen already.
    shown: bool,
}

struct Repl<'a> {
    console: &'a Console,
    host: Arc<dyn SessionHost>,
    extras: Arc<Extras>,
    tty: bool,
    interrupts: Interrupts,
    /// What was entered while a turn ran and is run after it, oldest first.
    queue: VecDeque<Queued>,
    /// The files as they were before the last rewind put others back.
    undo: Option<CheckpointId>,
    /// The user was told how a line typed during a turn lands.
    steer_hint: bool,
}

/// Open the session and run the loop until the user leaves.
pub async fn run(console: &Console, factory: &Arc<Factory>, start: Start) -> ExitCode {
    let tty = console.is_tty();
    let approver: Arc<dyn Approver> = if tty {
        Arc::new(TerminalApprover::new(console.clone()))
    } else {
        Arc::new(DenyAll)
    };
    let gate = Gate::new(Renderer::new(console.clone(), start.show_thinking, false).into_sink());
    let came_back = match &start.from {
        OpenFrom::New => None,
        OpenFrom::Resume(_) => {
            Some("You are back in an earlier talk; it goes on from where it stopped.")
        }
        OpenFrom::Fork { .. } => {
            Some("This is a copy of an earlier talk; the first one stays as it was.")
        }
    };
    let mut request = OpenRequest::new(start.cwd, approver, gate.sink());
    request.from = start.from;
    // From here on an interrupt is keel's to answer, not the end of it.
    let interrupts = Interrupts::new();
    let host = match factory.open(request).await {
        Ok(host) => host,
        Err(e) => {
            console.write_err(&format!("keel: {e}\n"));
            return ExitCode::from(2);
        }
    };
    let Some(extras) = factory.extras(&host.id()) else {
        console.write_err("keel: the session closed as it opened\n");
        return ExitCode::from(2);
    };

    let status = host.status();
    if tty {
        let folder = extras.project.file_name().map_or_else(
            || extras.project.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        welcome(
            console,
            &extras.model_spec,
            &folder,
            promise(status.mode, extras.sandboxed),
        );
        // The promise says it in plainer words.
        gate.open(&[NO_SANDBOX]);
    } else {
        gate.open(&[]);
    }
    if let Some(words) = came_back {
        show::note(console, words);
        show::gap(console);
    }

    let mut repl = Repl {
        console,
        host,
        extras,
        tty,
        interrupts,
        queue: VecDeque::new(),
        undo: None,
        steer_hint: false,
    };
    let leave = repl.go(start.task).await;
    repl.close(leave).await
}

impl Repl<'_> {
    async fn go(&mut self, task: Option<String>) -> Leave {
        if let Some(task) = task {
            show::typed(self.console, &task);
            if let Flow::Leave(leave) = self.line(task, InputOrigin::Argument).await {
                return leave;
            }
        }
        let prompt = format!("{} ", self.console.paint(Role::Accent, mark::PROMPT));
        let mut last_interrupt: Option<Instant> = None;
        loop {
            let text = match self.queue.pop_front() {
                Some(queued) => {
                    if !queued.shown {
                        show::typed(self.console, &queued.text);
                    }
                    queued.text
                }
                None => match self.ask(&prompt).await {
                    Answer::Eof => return self.left_at_prompt(),
                    Answer::Interrupt => {
                        if last_interrupt.is_some_and(|at| at.elapsed() < TWICE) {
                            return self.left_at_prompt();
                        }
                        last_interrupt = Some(Instant::now());
                        show::note(self.console, "Ctrl-C again to leave, or /exit.");
                        continue;
                    }
                    Answer::Line(text) => {
                        if !self.tty {
                            show::typed(self.console, &text);
                        }
                        text
                    }
                },
            };
            last_interrupt = None;
            if let Flow::Leave(leave) = self.line(text, InputOrigin::Terminal).await {
                return leave;
            }
        }
    }

    /// The user left at the prompt: with `/exit`, Ctrl-D or Ctrl-C twice. At
    /// a pipe nobody sat at one: the input ran out, or a line of it said so.
    fn left_at_prompt(&self) -> Leave {
        let reason = if self.tty {
            EndReason::PromptInputExit
        } else {
            EndReason::Other
        };
        Leave {
            reason,
            ..Leave::with(ExitCode::SUCCESS)
        }
    }

    /// The next line. At a pipe an interrupt while keel waits for one ends
    /// the loop: there is no key to press twice.
    async fn ask(&mut self, prompt: &str) -> Answer {
        if self.tty {
            return self.console.prompt(prompt).await;
        }
        tokio::select! {
            answer = self.console.prompt("") => answer,
            () = self.interrupts.next() => Answer::Eof,
        }
    }

    /// Run a line: one of keel's own commands, or words for the model.
    async fn line(&mut self, text: String, origin: InputOrigin) -> Flow {
        match slash::sort(&text, &self.host.commands()) {
            slash::Said::Words | slash::Said::Command => self.turn(text, origin).await,
            slash::Said::Own(name, rest) => self.own(name, &rest).await,
            slash::Said::Unknown(name) => {
                show::gap(self.console);
                show::note(
                    self.console,
                    &format!("There is no command /{name}; /help lists them."),
                );
                show::gap(self.console);
                Flow::Continue
            }
        }
    }

    /// Run a turn to its end, with the keyboard watched meanwhile.
    async fn turn(&mut self, text: String, origin: InputOrigin) -> Flow {
        let cancel = CancellationToken::new();
        let started = Instant::now();
        let host = self.host.clone();
        let mut watch: Option<TurnWatch> = self.tty.then(|| self.console.watch_turn());
        let mut interrupted = false;
        let mut leave: Option<Leave> = None;
        // Commands entered meanwhile that wait for the turn to end.
        let mut later: Vec<String> = Vec::new();

        let result = {
            let work = host.prompt(UserInput::from(text, origin), cancel.clone());
            tokio::pin!(work);
            loop {
                let typed = tokio::select! {
                    result = &mut work => break result,
                    typed = next_typed(&mut watch) => typed,
                    () = self.interrupts.next() => Typed::Interrupt,
                };
                match typed {
                    Typed::Line(line) => {
                        show::typed(self.console, &line);
                        match self.during(&line).await {
                            During::Said => {}
                            During::Later => later.push(line),
                            During::Leave => {
                                leave = Some(Leave::with(ExitCode::SUCCESS));
                                cancel.cancel();
                            }
                        }
                    }
                    Typed::Interrupt if interrupted => {
                        // The turn is left where it stands; closing the
                        // session ends what it started.
                        show::note(self.console, "Leaving.");
                        return Flow::Leave(Leave {
                            hurried: true,
                            ..Leave::with(ExitCode::from(130))
                        });
                    }
                    Typed::Interrupt => {
                        interrupted = true;
                        cancel.cancel();
                        show::note(self.console, "Stopping… (Ctrl-C again to leave)");
                    }
                    Typed::Eof => {
                        // Standard input is gone: end the turn, then leave.
                        watch = None;
                        leave = Some(Leave::with(ExitCode::SUCCESS));
                        cancel.cancel();
                    }
                }
            }
        };

        // What was said too late for the turn to read starts the next one;
        // then what waited for the turn's end, then what was entered in the
        // moment it ended.
        let unread = self.host.take_steers();
        if !unread.is_empty() {
            self.queue.push_back(Queued {
                text: unread.join("\n"),
                shown: true,
            });
        }
        self.queue
            .extend(later.into_iter().map(|text| Queued { text, shown: true }));
        if let Some(watch) = watch {
            self.queue.extend(
                watch
                    .finish()
                    .into_iter()
                    .map(|text| Queued { text, shown: false }),
            );
        }

        self.console.ensure_line_start();
        match result {
            Ok(report) => {
                let status = self.host.status();
                let budget = ContextBudget::new(status.used_tokens, status.window);
                self.console.writeln("");
                self.console.writeln(&turn_line(
                    self.console,
                    &report.reason,
                    started.elapsed(),
                    &budget,
                    report.cost,
                ));
                self.console.writeln("");
            }
            Err(e) => {
                show::fail(self.console, &e.to_string());
                show::gap(self.console);
            }
        }
        match leave {
            Some(leave) => Flow::Leave(leave),
            None => Flow::Continue,
        }
    }

    /// A line entered while a turn runs. Words are said to the turn; the
    /// commands that can be answered at once are; the rest wait.
    async fn during(&mut self, line: &str) -> During {
        match slash::sort(line, &self.host.commands()) {
            slash::Said::Own("exit", _) => During::Leave,
            slash::Said::Own("mode", rest) => {
                self.mode(&rest).await;
                During::Said
            }
            slash::Said::Own("status", _) => {
                self.status();
                During::Said
            }
            slash::Said::Own("permissions", _) => {
                self.permissions();
                During::Said
            }
            // The rest of keel's commands change the talk itself, and one of
            // the session's commands is a prompt of its own: they come next.
            slash::Said::Own(..) | slash::Said::Command => {
                show::note(self.console, "That waits until this turn has ended.");
                During::Later
            }
            // Said again after the turn, where the answer to it is not lost
            // among the turn's rows.
            slash::Said::Unknown(_) => During::Later,
            slash::Said::Words => {
                self.host.steer(line.to_string());
                if !std::mem::replace(&mut self.steer_hint, true) {
                    show::note(self.console, "Sent. It reads this before its next step.");
                }
                During::Said
            }
        }
    }

    /// End the session: its last hooks run, told why, and what it started
    /// stops.
    async fn close(&mut self, leave: Leave) -> ExitCode {
        let wait = if leave.hurried {
            CLOSE_WAIT_HURRIED
        } else {
            CLOSE_WAIT
        };
        let turns = self.host.status().turns;
        let closing = self.host.close_for(leave.reason);
        if tokio::time::timeout(wait, closing).await.is_err() {
            tracing::warn!("the session took too long to close");
        }
        if self.tty && turns > 0 {
            self.console.ensure_line_start();
            show::note(
                self.console,
                &format!(
                    "To pick this up again: keel --resume {}",
                    self.host.id().short()
                ),
            );
        }
        leave.code
    }
}

/// What became of a line entered during a turn.
enum During {
    /// It was said to the turn, or answered at once.
    Said,
    /// It runs when the turn has ended.
    Later,
    /// The user wants to leave.
    Leave,
}

/// The next thing typed, or nothing for ever where no keyboard is watched.
async fn next_typed(watch: &mut Option<TurnWatch>) -> Typed {
    match watch {
        Some(watch) => watch.next().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
