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

/// What print mode is started with.
pub struct Start {
    /// Where the session works.
    pub cwd: PathBuf,
    pub from: OpenFrom,
    /// The task; without one it is all of standard input.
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

/// Run the task and say how it went: 0 when the turn completed, 1 when it
/// ended any other way, 2 when it could not start.
pub async fn run(console: &Console, factory: &Arc<Factory>, mut start: Start) -> ExitCode {
    let task = match start.task.take() {
        Some(task) => task,
        None if std::io::stdin().is_terminal() => {
            console.write_err("keel: -p needs a task, as an argument or on stdin\n");
            return ExitCode::from(2);
        }
        None => console.read_all().await,
    };
    run_task(console, factory, start, task, Io::real()).await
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
