//! The `Bash` tool: run one shell command in the working directory.

use crate::output::{self, Exit};
use crate::{ExecOptions, Sandbox, Shells};
use keel_core::tool::ProgressSink;
use keel_core::util::truncate_middle;
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec, async_trait};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

/// How long a process group gets between `SIGTERM` and `SIGKILL`.
const TERM_GRACE: Duration = Duration::from_secs(2);
/// How long to wait for the pipes to close once the shell is gone; a
/// background process that kept them open must not hold the call.
const PIPE_GRACE: Duration = Duration::from_millis(500);
/// The most bytes kept of one stream; the rest is read and dropped.
const CAPTURE_LIMIT: usize = 64 * 1024 * 1024;
/// A line longer than this is reported as progress in pieces.
const PROGRESS_LINE_MAX: usize = 4096;

const DESCRIPTION: &str = "\
Run a shell command and return what it printed.

Each call starts a fresh shell in the working directory, so `cd`, `export` and \
shell variables do not carry over to the next call; chain steps with `&&` in \
one command, or pass absolute paths. Quote any path that may contain spaces. \
Stdin is closed, so a command that waits for input gets end-of-file at once; \
pass flags that skip prompts.

Prefer the dedicated tools to shell utilities: use Read instead of cat, head or \
tail, Grep instead of grep or rg, Glob instead of find or ls patterns, and the \
edit tools instead of sed or echo redirection.

The result is stdout, then stderr under a [stderr] line, then [exit code N] \
when the command failed. Output past 30 KB keeps its beginning and its end and \
says how much was cut. A command that runs longer than `timeout` \
(milliseconds; default 120000, at most 600000) is stopped, together with \
everything it started.";

/// Added to the description while commands are sandboxed.
const SANDBOX_NOTE: &str = "

Commands run in a sandbox: they write only in the working directory, temp \
folders and build caches, and reach no network but this machine. That is \
enough for most work and runs without asking. When a command truly needs more, \
such as installing a package, set `unsandboxed` to true; the user is asked \
first.";

/// Runs a shell command with a time limit and a scrubbed environment, and
/// gives back its output laid out for the model.
pub struct BashTool {
    options: ExecOptions,
    shells: Shells,
}

impl BashTool {
    /// A Bash tool that runs commands as `options` says.
    pub fn new(options: ExecOptions) -> Self {
        Self {
            options,
            shells: Shells::default(),
        }
    }

    /// Keep background commands in `shells`, where `BashOutput` reads them.
    pub(crate) fn with_shells(mut self, shells: Shells) -> Self {
        self.shells = shells;
        self
    }

    /// The sandbox this call runs in, unless it asked to go without.
    fn sandbox_for(&self, unsandboxed: bool) -> Option<&Sandbox> {
        self.options.sandbox.as_ref().filter(|_| !unsandboxed)
    }

    fn shell(&self) -> PathBuf {
        match &self.options.shell {
            Some(s) => s.clone(),
            None if Path::new("/bin/bash").exists() => PathBuf::from("/bin/bash"),
            None => PathBuf::from("/bin/sh"),
        }
    }

    /// The process a call starts, in the foreground or not: its shell or
    /// sandbox, folder, environment and a process group of its own.
    fn command(&self, input: &Input, ctx: &ToolContext) -> Command {
        let mut cmd = match self.sandbox_for(input.unsandboxed) {
            Some(s) => {
                let (program, args) = s.wrap(&self.shell(), &input.command, &ctx.cwd);
                let mut cmd = Command::new(program);
                cmd.args(args);
                cmd
            }
            None => {
                let mut cmd = Command::new(self.shell());
                cmd.arg("-c").arg(&input.command);
                cmd
            }
        };
        cmd.current_dir(&ctx.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        self.scrubbed(&mut cmd);
        cmd
    }

    fn scrubs(&self, name: &str) -> bool {
        self.options
            .scrub_env_prefixes
            .iter()
            .any(|p| !p.is_empty() && name.starts_with(p.as_str()))
    }

    fn scrubbed(&self, cmd: &mut Command) {
        for (name, _) in std::env::vars_os() {
            if self.scrubs(&name.to_string_lossy()) {
                cmd.env_remove(&name);
            }
        }
        // A folder checked into a project can pass for a bare repository,
        // whose config git would then obey, down to running programs.
        let held = std::env::var("GIT_CONFIG_COUNT")
            .ok()
            .filter(|_| !self.scrubs("GIT_CONFIG_COUNT"));
        cmd.envs(git_guard(held.as_deref()));
        cmd.env("PAGER", "cat")
            .env("GIT_PAGER", "cat")
            .env("GIT_EDITOR", "true")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("NO_COLOR", "1")
            .env("CLICOLOR", "0");
    }
}

/// The environment that adds `safe.bareRepository=explicit` to git's config,
/// after the `held` pairs the environment already has.
fn git_guard(held: Option<&str>) -> [(String, String); 3] {
    let n: usize = held.and_then(|c| c.trim().parse().ok()).unwrap_or(0);
    [
        ("GIT_CONFIG_COUNT".into(), (n.saturating_add(1)).to_string()),
        (format!("GIT_CONFIG_KEY_{n}"), "safe.bareRepository".into()),
        (format!("GIT_CONFIG_VALUE_{n}"), "explicit".into()),
    ]
}

#[derive(Deserialize)]
struct Input {
    command: String,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    unsandboxed: bool,
    #[serde(default)]
    run_in_background: bool,
}

fn parse(input: &Value) -> Result<Input, ToolError> {
    serde_json::from_value(input.clone()).map_err(|e| ToolError::InvalidInput(e.to_string()))
}

#[async_trait]
impl Tool for BashTool {
    fn name(&self) -> &str {
        "Bash"
    }

    fn spec(&self) -> ToolSpec {
        let mut description = DESCRIPTION.to_string();
        let mut schema = json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The command line to run."
                },
                "timeout": {
                    "type": "integer",
                    "description": "Milliseconds to allow; default 120000, at most 600000."
                },
                "description": {
                    "type": "string",
                    "description": "Five to ten words saying what the command does, shown in the terminal."
                },
                "run_in_background": {
                    "type": "boolean",
                    "description": "Keep running; answer at once, no timeout."
                }
            },
            "required": ["command"]
        });
        if self.options.sandbox.is_some() {
            description.push_str(SANDBOX_NOTE);
            schema["properties"]["unsandboxed"] = json!({
                "type": "boolean",
                "description": "Run outside the sandbox, after asking the user."
            });
        }
        ToolSpec::new("Bash", description, schema)
    }

    fn contained(&self, input: &Value) -> bool {
        let unsandboxed = input.get("unsandboxed").is_some_and(|v| v != &json!(false));
        self.sandbox_for(unsandboxed).is_some()
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Execute
    }

    fn describe(&self, input: &Value) -> String {
        let text = input
            .get("description")
            .and_then(Value::as_str)
            .filter(|d| !d.trim().is_empty())
            .or_else(|| input.get("command").and_then(Value::as_str))
            .unwrap_or("");
        let runs_on = input
            .get("run_in_background")
            .is_some_and(|v| v != &json!(false));
        let after = if runs_on { " (in the background)" } else { "" };
        format!("Bash {}{after}", truncate_middle(text, 120))
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let input = parse(&input)?;
        if input.command.trim().is_empty() {
            return Err(ToolError::InvalidInput("command is empty".into()));
        }
        let sandbox = self.sandbox_for(input.unsandboxed);
        let mut cmd = self.command(&input, ctx);
        if input.run_in_background {
            if ctx.cancel.is_cancelled() {
                return Err(ToolError::Cancelled);
            }
            let id = self.shells.start(
                &mut cmd,
                &input.command,
                sandbox.cloned(),
                ctx.inbox.clone(),
            )?;
            return Ok(ToolOutput::text(format!(
                "Started {id} in the background. Read it with BashOutput {{\"id\":\"{id}\"}}; a note tells you when it ends."
            ))
            .with_display(format!("started {id}")));
        }
        let limit = ctx.limits.timeout(input.timeout.map(Duration::from_millis));

        let mut child = cmd.spawn().map_err(|e| {
            ToolError::Failed(format!("could not start {}: {e}", self.shell().display()))
        })?;
        let pgid = child.id();

        let out_buf = Arc::new(Mutex::new(Vec::new()));
        let err_buf = Arc::new(Mutex::new(Vec::new()));
        let mut readers: Vec<JoinHandle<()>> = Vec::new();
        if let Some(pipe) = child.stdout.take() {
            readers.push(tokio::spawn(pump(
                pipe,
                out_buf.clone(),
                ctx.progress.clone(),
            )));
        }
        if let Some(pipe) = child.stderr.take() {
            readers.push(tokio::spawn(pump(
                pipe,
                err_buf.clone(),
                ctx.progress.clone(),
            )));
        }

        let ended = tokio::select! {
            r = child.wait() => Ended::Exited(r),
            () = tokio::time::sleep(limit) => Ended::TimedOut,
            () = ctx.cancel.cancelled() => Ended::Cancelled,
        };

        let cancelled = matches!(ended, Ended::Cancelled);
        let status = match ended {
            Ended::Exited(r) => Some(r.map_err(ToolError::from)?),
            Ended::TimedOut | Ended::Cancelled => {
                stop_group(&mut child, pgid).await;
                None
            }
        };
        drain(readers).await;
        if cancelled {
            return Err(ToolError::Cancelled);
        }

        let stdout = text_of(&out_buf);
        let stderr = text_of(&err_buf);
        let exit = status.map(exit_of);
        let mut text = output::layout(&stdout, &stderr, exit);
        let is_error;
        let shown;
        match exit {
            Some(e) => {
                is_error = e.failed();
                shown = output::display(&text, e);
            }
            None => {
                is_error = true;
                text = format!(
                    "Command timed out after {} and its process group was killed.\n{text}",
                    describe_duration(limit)
                );
                shown = "timed out".to_string();
            }
        }

        let hint = sandbox.filter(|_| is_error).and_then(|s| s.hint(&text));

        let max = ctx.limits.max_output_bytes;
        // 0 is no limit.
        if max > 0 && text.len() > max {
            let spill = spill(self.options.spill_dir.as_deref(), &ctx.call_id, &text).await;
            text = output::cut(&text, max, spill.as_deref());
        }
        if let Some(hint) = hint {
            text.push_str(hint);
        }
        let mut result = if is_error {
            ToolOutput::error(text)
        } else {
            ToolOutput::text(text)
        };
        result = result.with_display(shown);
        Ok(result)
    }
}

/// Write `text` whole to `dir/<call id>.txt`; `None` when there is no spill
/// dir or the write failed.
pub(crate) async fn spill(dir: Option<&Path>, call_id: &str, text: &str) -> Option<PathBuf> {
    let dir = dir?;
    let name: String = call_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = dir.join(format!("{name}.txt"));
    tokio::fs::create_dir_all(dir).await.ok()?;
    tokio::fs::write(&path, text).await.ok()?;
    Some(path)
}

enum Ended {
    Exited(io::Result<ExitStatus>),
    TimedOut,
    Cancelled,
}

pub(crate) fn exit_of(status: ExitStatus) -> Exit {
    match (status.code(), status.signal()) {
        (Some(c), _) => Exit::Code(c),
        (None, Some(s)) => Exit::Signal(s),
        (None, None) => Exit::Code(-1),
    }
}

fn describe_duration(d: Duration) -> String {
    if d.subsec_nanos() == 0 {
        format!("{} s", d.as_secs())
    } else {
        format!("{} ms", d.as_millis())
    }
}

fn text_of(buf: &Mutex<Vec<u8>>) -> String {
    let bytes = buf.lock().unwrap_or_else(PoisonError::into_inner);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Read `pipe` to its end into `buf`, reporting each finished line as progress.
async fn pump<R>(mut pipe: R, buf: Arc<Mutex<Vec<u8>>>, progress: ProgressSink)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut chunk = [0u8; 8192];
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let n = match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        {
            let mut b = buf.lock().unwrap_or_else(PoisonError::into_inner);
            let room = CAPTURE_LIMIT.saturating_sub(b.len());
            b.extend_from_slice(&chunk[..n.min(room)]);
        }
        for &byte in &chunk[..n] {
            if byte == b'\n' {
                progress.report(&String::from_utf8_lossy(&pending));
                pending.clear();
            } else {
                pending.push(byte);
                if pending.len() >= PROGRESS_LINE_MAX {
                    progress.report(&String::from_utf8_lossy(&pending));
                    pending.clear();
                }
            }
        }
    }
    if !pending.is_empty() {
        progress.report(&String::from_utf8_lossy(&pending));
    }
}

/// Wait for the readers to see end-of-file; one that does not within
/// `PIPE_GRACE` (a background process holds the pipe) is dropped.
pub(crate) async fn drain(readers: Vec<JoinHandle<()>>) {
    for mut r in readers {
        if tokio::time::timeout(PIPE_GRACE, &mut r).await.is_err() {
            r.abort();
        }
    }
}

/// Send `signal` to every process of group `pgid` with the `kill` command
/// (this crate allows no unsafe code, so no libc). `true` when it was
/// delivered, which for signal `0` means the group still has a member.
pub(crate) async fn signal_group(signal: &str, pgid: u32) -> bool {
    Command::new("kill")
        .args(["-s", signal, "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Stop the shell and everything it started: `SIGTERM` to the group, a
/// two-second grace, then `SIGKILL` to whatever is left, then reap the shell.
pub(crate) async fn stop_group(child: &mut Child, pgid: Option<u32>) {
    let Some(pgid) = pgid else {
        let _ = child.kill().await;
        return;
    };
    signal_group("TERM", pgid).await;
    let _ = tokio::time::timeout(TERM_GRACE, child.wait()).await;
    if signal_group("0", pgid).await {
        signal_group("KILL", pgid).await;
    }
    let _ = child.wait().await;
}

#[cfg(test)]
mod tests;
