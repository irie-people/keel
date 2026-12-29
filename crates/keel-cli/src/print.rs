//! Print mode: one task, one turn, the answer on standard output.
//!
//! No one is asked anything: what the permission mode does not allow by
//! itself is refused, and the model is told so. As text the answer goes to
//! standard output and everything else to standard error; as JSON standard
//! output carries only what [`crate::output`] writes.

use crate::deny::DenyAll;
use crate::factory::Factory;
use crate::output::{Out, OutputFormat, Program};
use crate::repl::{CLOSE_WAIT, CLOSE_WAIT_HURRIED};
use crate::signals::Interrupts;
use keel_core::CancellationToken;
use keel_core::context::ContextBudget;
use keel_core::event::{InputOrigin, TurnEnd};
use keel_core::host::{HostError, HostFactory, OpenFrom, OpenRequest, UserInput};
use keel_tui::{Console, Renderer, status_line};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What print mode is started with.
pub struct Start {
    /// Where the session works.
    pub cwd: PathBuf,
    pub from: OpenFrom,
    /// The task; without one it is all of standard input, and with one what
    /// is piped in comes after it.
    pub task: Option<String>,
    pub show_thinking: bool,
    pub format: OutputFormat,
}

/// What print mode has beside the console: where a program's lines go, and
/// the interrupts it answers.
pub struct Io {
    pub out: Out,
    pub err: Out,
    pub interrupts: Interrupts,
}

impl Io {
    /// Standard output and error. From here on an interrupt stops the turn;
    /// it does not end keel.
    fn real() -> Self {
        Self {
            out: Arc::new(Mutex::new(std::io::stdout())),
            err: Arc::new(Mutex::new(std::io::stderr())),
            interrupts: Interrupts::new(),
        }
    }
}

/// How long a task from the command line waits for input piped in beside it
/// to begin. A program that starts keel may leave the input open and never
/// write: such a keel must not wait for ever, nor for long.
const INPUT_WAIT: Duration = Duration::from_secs(3);

/// What stands between a task and the input that came with it.
const INPUT_LABEL: &str = "The text below came with this task on standard input:";

/// Run the task and say how it went: 0 when the turn completed, 1 when it
/// ended any other way, 2 when it could not start.
pub async fn run(console: &Console, factory: &Arc<Factory>, mut start: Start) -> ExitCode {
    let piped = !std::io::stdin().is_terminal();
    let task = match start.task.take() {
        Some(task) if piped => match console.read_all_within(INPUT_WAIT).await {
            Some(input) => with_input(task, &input),
            None => {
                console.write_err(&silent_input());
                task
            }
        },
        Some(task) => task,
        None if !piped => {
            console.write_err("keel: -p needs a task, as an argument or on stdin\n");
            return ExitCode::from(2);
        }
        None => console.read_all().await,
    };
    run_task(console, factory, start, task, Io::real()).await
}

/// What is said when input was waited for and did not come.
fn silent_input() -> String {
    format!(
        "keel: nothing came on standard input in {} seconds, so the task goes without it.\n\
         \x20     With `< /dev/null` keel does not wait. To wait for a slow command, pipe\n\
         \x20     the task in with its output and give -p no task.\n",
        INPUT_WAIT.as_secs()
    )
}

/// The task, and after it what was piped in beside it. The task comes first,
/// so that a list of sessions shows it. The input runs to the end of the
/// message, so that nothing in it can be taken for its end.
fn with_input(task: String, input: &str) -> String {
    let input = input.trim_end().trim_start_matches(['\n', '\r']);
    if input.trim().is_empty() {
        return task;
    }
    format!("{task}\n\n{INPUT_LABEL}\n\n{input}")
}

/// [`run`] with the task in hand.
pub async fn run_task(
    console: &Console,
    factory: &Arc<Factory>,
    start: Start,
    task: String,
    io: Io,
) -> ExitCode {
    if task.trim().is_empty() {
        console.write_err("keel: the task is empty\n");
        return ExitCode::from(2);
    }
    let Io {
        out,
        err,
        mut interrupts,
    } = io;
    let program =
        (start.format != OutputFormat::Text).then(|| Program::new(start.format, out, err));
    let sink = match &program {
        Some(program) => program.sink(),
        None => Renderer::new(console.clone(), start.show_thinking, true).into_sink(),
    };
    let mut request = OpenRequest::new(start.cwd, Arc::new(DenyAll), sink);
    request.from = start.from;
    let host = match factory.open(request).await {
        Ok(host) => host,
        Err(e) => {
            console.write_err(&format!("keel: {e}\n"));
            if let Some(program) = &program {
                program.finish(None, &Err(e.to_string()), None);
            }
            return ExitCode::from(2);
        }
    };

    let cancel = CancellationToken::new();
    let mut interrupted = false;
    let mut left = false;
    let result = {
        let work = host.prompt(UserInput::from(task, InputOrigin::Argument), cancel.clone());
        tokio::pin!(work);
        loop {
            tokio::select! {
                result = &mut work => break result,
                () = interrupts.next() => {
                    if interrupted {
                        // Asked twice: the turn is left where it stands.
                        left = true;
                        break Err(HostError::Failed("interrupted".to_string()));
                    }
                    interrupted = true;
                    cancel.cancel();
                }
            }
        }
    };

    let status = host.status();
    // The session's last hooks run before the result is written, so that
    // what they say comes before the last line.
    let wait = if left { CLOSE_WAIT_HURRIED } else { CLOSE_WAIT };
    if tokio::time::timeout(wait, host.close()).await.is_err() {
        tracing::warn!("the session took too long to close");
    }
    let completed = matches!(&result, Ok(report) if report.reason == TurnEnd::Completed);
    match &program {
        Some(program) => {
            if let Err(e) = &result {
                console.write_err(&format!("keel: {e}\n"));
            }
            program.finish(
                Some(&host.id()),
                &result.map_err(|e| e.to_string()),
                Some(&status),
            );
        }
        None => {
            console.ensure_line_start();
            match &result {
                Ok(report) => {
                    let budget = ContextBudget::new(status.used_tokens, status.window);
                    console.write_err(&format!(
                        "{}\n",
                        status_line(
                            &status.model,
                            &report.usage,
                            report.cost,
                            &budget,
                            status.cost
                        )
                    ));
                }
                Err(e) => console.write_err(&format!("keel: {e}\n")),
            }
        }
    }
    if completed {
        ExitCode::SUCCESS
    } else if left {
        ExitCode::from(130)
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests;
