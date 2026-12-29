//! Running one command: its own process group, a time limit, capped output.

use crate::HookEnv;
use crate::table::Hook;
use keel_core::CancellationToken;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::task::JoinHandle;

/// The most bytes kept of one stream; the rest is read and dropped.
const CAPTURE_LIMIT: usize = 1024 * 1024;
/// How long to wait for the pipes once the command is gone: a process it left
/// in the background must not hold the session.
const PIPE_GRACE: Duration = Duration::from_millis(500);

pub(crate) enum Ran {
    /// `code` is `None` when a signal ended it.
    Exited {
        code: Option<i32>,
        stdout: String,
        stderr: String,
        /// Standard output went past the limit, so its end is missing.
        cut: bool,
        /// Something the command left running still held standard output, so
        /// more might have come.
        held: bool,
    },
    NotStarted(String),
    Failed(String),
    TimedOut(Duration),
    Cancelled,
}

#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    cut: bool,
}

type Buffer = Arc<Mutex<Captured>>;

fn command_for(hook: &Hook, env: &HookEnv) -> Command {
    let project = env.project_dir.to_string_lossy();
    let fill = |text: &str| {
        text.replace("${CLAUDE_PROJECT_DIR}", &project)
            .replace("${KEEL_PROJECT_DIR}", &project)
    };
    match &hook.args {
        Some(args) => {
            let mut command = Command::new(fill(&hook.command));
            command.args(args.iter().map(|a| fill(a)));
            command
        }
        None => {
            let shell = env.shell.clone().unwrap_or_else(|| "/bin/sh".into());
            let mut command = Command::new(shell);
            command.arg("-c").arg(&hook.command);
            command
        }
    }
}

pub(crate) async fn execute(
    hook: &Hook,
    env: &HookEnv,
    cwd: &Path,
    input: Arc<[u8]>,
    limit: Duration,
    cancel: &CancellationToken,
) -> Ran {
    if cancel.is_cancelled() {
        return Ran::Cancelled;
    }
    // The session's folder may have been deleted under it; a guard still runs.
    let cwd: PathBuf = if cwd.is_dir() {
        cwd.into()
    } else {
        env.project_dir.clone()
    };
    let mut command = command_for(hook, env);
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        let prefixes = &env.scrub_env_prefixes;
        if prefixes
            .iter()
            .any(|p| !p.is_empty() && text.starts_with(p.as_str()))
        {
            command.env_remove(&name);
        }
    }
    let spawned = command
        .current_dir(cwd)
        .env("CLAUDE_PROJECT_DIR", &env.project_dir)
        .env("KEEL_PROJECT_DIR", &env.project_dir)
        .envs(env.vars.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => return Ran::NotStarted(e.to_string()),
    };
    let group = child.id();

    // Written beside the reads, so a large input and a chatty command cannot
    // wait on each other. A command that never reads it is fine.
    let writer = child.stdin.take().map(|mut stdin| {
        tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
        })
    });
    let (stdout, out_reader) = capture(child.stdout.take());
    let (stderr, err_reader) = capture(child.stderr.take());

    let ended = tokio::select! {
        status = child.wait() => Some(status),
        () = tokio::time::sleep(limit) => None,
        () = cancel.cancelled() => None,
    };
    if ended.is_none() {
        if let Some(group) = group {
            kill_group(group).await;
        }
        let _ = child.kill().await;
    }
    let held = drain(out_reader).await;
    drain(err_reader).await;
    if let Some(writer) = writer {
        writer.abort();
    }

    match ended {
        Some(Ok(status)) => Ran::Exited {
            code: status.code(),
            stdout: text_of(&stdout),
            stderr: text_of(&stderr),
            cut: stdout.lock().unwrap_or_else(PoisonError::into_inner).cut,
            held,
        },
        Some(Err(e)) => Ran::Failed(e.to_string()),
        None if cancel.is_cancelled() => Ran::Cancelled,
        None => Ran::TimedOut(limit),
    }
}

/// Wait a little for a reader to reach the end; `true` when it did not.
async fn drain(reader: Option<JoinHandle<()>>) -> bool {
    let Some(mut reader) = reader else {
        return false;
    };
    let held = tokio::time::timeout(PIPE_GRACE, &mut reader).await.is_err();
    if held {
        reader.abort();
    }
    held
}

fn capture<R>(pipe: Option<R>) -> (Buffer, Option<JoinHandle<()>>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let buffer = Buffer::default();
    let into = buffer.clone();
    let reader = pipe.map(|mut pipe| {
        tokio::spawn(async move {
            let mut chunk = [0u8; 8192];
            while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
                let mut into = into.lock().unwrap_or_else(PoisonError::into_inner);
                let room = CAPTURE_LIMIT.saturating_sub(into.bytes.len());
                into.bytes.extend_from_slice(&chunk[..n.min(room)]);
                into.cut |= n > room;
            }
        })
    });
    (buffer, reader)
}

fn text_of(buffer: &Buffer) -> String {
    let captured = buffer.lock().unwrap_or_else(PoisonError::into_inner);
    String::from_utf8_lossy(&captured.bytes).into_owned()
}

/// Kill every process of the group with the `kill` command; this crate has no
/// unsafe code.
async fn kill_group(group: u32) {
    let _ = Command::new("kill")
        .args(["-s", "KILL", "--", &format!("-{group}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}
