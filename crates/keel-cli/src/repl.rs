//! The prompt loop, and print mode.

use crate::setup::Prepared;
use keel_agent::{AgentError, AgentSession, TurnOutcome};
use keel_core::CancellationToken;
use keel_core::event::{InputOrigin, TurnEnd};
use keel_core::permission::PermissionMode;
use keel_tui::{Answer, Console, Watch, status_line};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const HELP: &str = "\
/help             this list
/compact [note]   summarise the conversation so far; the note says what to keep
/status           the model, the mode, the context and the cost so far
/mode MODE        auto, default, acceptEdits, plan or bypassPermissions
/exit             leave (Ctrl-D, or Ctrl-C twice, does too)
A line ending in \\ continues on the next; a paste keeps its lines.";

/// Run the session: print mode or the prompt loop.
pub async fn run(prepared: Prepared, task: Option<String>) -> ExitCode {
    let Prepared {
        console,
        mut session,
        model_spec,
        mode,
        print,
        tty,
    } = prepared;
    if print {
        return print_mode(&console, &mut session, &model_spec, task, tty).await;
    }
    console.writeln(&console.dim(&format!(
        "keel {} · {model_spec} · {mode} · session {}",
        keel_core::VERSION,
        session.session_id().short()
    )));
    let mut last_interrupt: Option<Instant> = None;
    if let Some(task) = task {
        match turn(
            &console,
            &mut session,
            &model_spec,
            task,
            InputOrigin::Argument,
            tty,
        )
        .await
        {
            Flow::Continue => {}
            Flow::Leave(code) => return code,
        }
    }
    loop {
        match console.prompt("> ").await {
            Answer::Eof => return ExitCode::SUCCESS,
            Answer::Interrupt => {
                if last_interrupt.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                    return ExitCode::SUCCESS;
                }
                last_interrupt = Some(Instant::now());
                console.writeln(&console.dim("(Ctrl-C again to leave, or /exit)"));
            }
            Answer::Line(text) => {
                last_interrupt = None;
                if let Some(command) = text.strip_prefix('/') {
                    match slash(&console, &mut session, &model_spec, command, tty).await {
                        Flow::Continue => {}
                        Flow::Leave(code) => return code,
                    }
                    continue;
                }
                match turn(
                    &console,
                    &mut session,
                    &model_spec,
                    text,
                    InputOrigin::Terminal,
                    tty,
                )
                .await
                {
                    Flow::Continue => {}
                    Flow::Leave(code) => return code,
                }
            }
        }
    }
}

enum Flow {
    Continue,
    Leave(ExitCode),
}

async fn slash(
    console: &Console,
    session: &mut AgentSession,
    model_spec: &str,
    command: &str,
    tty: bool,
) -> Flow {
    let (name, rest) = match command.split_once(char::is_whitespace) {
        Some((n, r)) => (n, r.trim()),
        None => (command, ""),
    };
    match name {
        "exit" | "quit" | "q" => return Flow::Leave(ExitCode::SUCCESS),
        "help" | "?" => console.writeln(&console.dim(HELP)),
        "status" => {
            let status = session.status();
            console.writeln(&console.dim(&status_line(
                model_spec,
                &status.session_usage,
                status.session_cost,
                &status.budget,
                status.session_cost,
            )));
            console.writeln(&console.dim(&format!(
                "mode {} · {} turns · session {}",
                status.mode,
                status.turns,
                session.session_id()
            )));
        }
        "mode" => match PermissionMode::parse(rest) {
            Some(mode) => session.set_mode(mode),
            None => console.writeln(
                &console.red("modes: auto, default, acceptEdits, plan, bypassPermissions"),
            ),
        },
        "compact" => {
            let instructions = if rest.is_empty() {
                None
            } else {
                Some(rest.to_string())
            };
            let cancel = CancellationToken::new();
            let work = session.compact(instructions, cancel.clone());
            tokio::pin!(work);
            let result = loop {
                tokio::select! {
                    r = &mut work => break r,
                    w = watch(console, tty) => {
                        cancel.cancel();
                        if w == Watch::Eof {
                            return Flow::Leave(ExitCode::SUCCESS);
                        }
                    }
                }
            };
            if let Err(e) = result {
                console.writeln(&console.red(&format!("✗ compaction failed: {e}")));
            }
        }
        other => {
            console.writeln(&console.dim(&format!("unknown command /{other}; /help lists them")))
        }
    }
    Flow::Continue
}

/// Ctrl-C at the terminal, or SIGINT when there is none.
async fn watch(console: &Console, tty: bool) -> Watch {
    if tty {
        console.watch_interrupt().await
    } else {
        match tokio::signal::ctrl_c().await {
            Ok(()) => Watch::Interrupt,
            Err(_) => std::future::pending().await,
        }
    }
}

async fn turn(
    console: &Console,
    session: &mut AgentSession,
    model_spec: &str,
    text: String,
    origin: InputOrigin,
    tty: bool,
) -> Flow {
    let cancel = CancellationToken::new();
    let mut interrupted = false;
    let mut eof = false;
    // The turn's future borrows the session; it ends with this block.
    let result = {
        let work = session.run_turn(text, origin, cancel.clone());
        tokio::pin!(work);
        loop {
            tokio::select! {
                r = &mut work => break r,
                w = watch(console, tty) => match w {
                    Watch::Interrupt if interrupted => {
                        console.ensure_line_start();
                        console.writeln(&console.dim("leaving"));
                        return Flow::Leave(ExitCode::from(130));
                    }
                    Watch::Interrupt => {
                        interrupted = true;
                        cancel.cancel();
                        console.ensure_line_start();
                        console.writeln(&console.dim("· interrupting (Ctrl-C again to leave)"));
                    }
                    Watch::Eof => {
                        eof = true;
                        cancel.cancel();
                    }
                }
            }
        }
    };
    report(console, session, model_spec, &result);
    if eof {
        return Flow::Leave(ExitCode::SUCCESS);
    }
    Flow::Continue
}

fn report(
    console: &Console,
    session: &AgentSession,
    model_spec: &str,
    result: &Result<TurnOutcome, AgentError>,
) {
    console.ensure_line_start();
    match result {
        Ok(outcome) => {
            let status = session.status();
            let mut line = status_line(
                model_spec,
                &outcome.usage,
                outcome.cost,
                &status.budget,
                status.session_cost,
            );
            match outcome.reason {
                TurnEnd::Completed => {}
                TurnEnd::Interrupted => line.push_str(" · interrupted"),
                TurnEnd::Error => line.push_str(" · ended on an error"),
                TurnEnd::MaxTurns => line.push_str(" · stopped at the turn limit"),
                TurnEnd::Refusal => line.push_str(" · the model declined"),
                TurnEnd::Stuck => line.push_str(" · stopped: the same call kept repeating"),
                TurnEnd::Stopped => line.push_str(" · stopped by a hook"),
            }
            console.writeln(&console.dim(&line));
        }
        Err(e) => console.writeln(&console.red(&format!("✗ {e}"))),
    }
}

async fn print_mode(
    console: &Console,
    session: &mut AgentSession,
    model_spec: &str,
    task: Option<String>,
    tty: bool,
) -> ExitCode {
    let task = match task {
        Some(t) => t,
        None if tty => {
            console.write_err("keel: -p needs a task, as an argument or on stdin\n");
            return ExitCode::from(2);
        }
        None => console.read_all().await,
    };
    if task.trim().is_empty() {
        console.write_err("keel: the task is empty\n");
        return ExitCode::from(2);
    }
    let cancel = CancellationToken::new();
    let result = {
        let work = session.run_turn(task, InputOrigin::Argument, cancel.clone());
        tokio::pin!(work);
        loop {
            tokio::select! {
                r = &mut work => break r,
                _ = tokio::signal::ctrl_c() => cancel.cancel(),
            }
        }
    };
    console.ensure_line_start();
    match result {
        Ok(outcome) => {
            let status = session.status();
            console.write_err(&format!(
                "{}\n",
                status_line(
                    model_spec,
                    &outcome.usage,
                    outcome.cost,
                    &status.budget,
                    status.session_cost
                )
            ));
            if outcome.reason == TurnEnd::Completed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(e) => {
            console.write_err(&format!("keel: {e}\n"));
            ExitCode::from(1)
        }
    }
}
