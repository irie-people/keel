//! The `Bash` tool: run one shell command in the working directory.

use crate::output::{self, Exit};
use crate::{ExecOptions, Sandbox};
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
}

impl BashTool {
    /// A Bash tool that runs commands as `options` says.
    pub fn new(options: ExecOptions) -> Self {
        Self { options }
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

    fn scrubbed(&self, cmd: &mut Command) {
        for (name, _) in std::env::vars_os() {
            let name_lossy = name.to_string_lossy();
            if self
                .options
                .scrub_env_prefixes
                .iter()
                .any(|p| !p.is_empty() && name_lossy.starts_with(p.as_str()))
            {
                cmd.env_remove(&name);
            }
        }
        cmd.env("PAGER", "cat")
            .env("GIT_PAGER", "cat")
            .env("GIT_EDITOR", "true")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("NO_COLOR", "1")
            .env("CLICOLOR", "0");
    }
}

#[derive(Deserialize)]
struct Input {
    command: String,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    unsandboxed: bool,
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
        format!("Bash {}", truncate_middle(text, 120))
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let input = parse(&input)?;
        if input.command.trim().is_empty() {
            return Err(ToolError::InvalidInput("command is empty".into()));
        }
        let limit = ctx.limits.timeout(input.timeout.map(Duration::from_millis));

        let sandbox = self.sandbox_for(input.unsandboxed);
        let mut cmd = match sandbox {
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
        if text.len() > max {
            let spill = self.spill(&ctx.call_id, &text).await;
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

impl BashTool {
    /// Write `text` whole to `spill_dir/<call id>.txt`; `None` when there is
    /// no spill dir or the write failed.
    async fn spill(&self, call_id: &str, text: &str) -> Option<PathBuf> {
        let dir = self.options.spill_dir.as_ref()?;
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
}

enum Ended {
    Exited(io::Result<ExitStatus>),
    TimedOut,
    Cancelled,
}

fn exit_of(status: ExitStatus) -> Exit {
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
async fn drain(readers: Vec<JoinHandle<()>>) {
    for mut r in readers {
        if tokio::time::timeout(PIPE_GRACE, &mut r).await.is_err() {
            r.abort();
        }
    }
}

/// Send `signal` to every process of group `pgid` with the `kill` command
/// (this crate allows no unsafe code, so no libc). `true` when it was
/// delivered, which for signal `0` means the group still has a member.
async fn signal_group(signal: &str, pgid: u32) -> bool {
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
async fn stop_group(child: &mut Child, pgid: Option<u32>) {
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
mod tests {
    use super::*;
    use keel_core::testing::test_tool_context;
    use keel_core::{CancellationToken, ToolLimits};

    fn tool() -> BashTool {
        BashTool::new(ExecOptions {
            shell: Some(PathBuf::from("/bin/sh")),
            ..ExecOptions::default()
        })
    }

    async fn run(tool: &BashTool, input: Value, ctx: &ToolContext) -> ToolOutput {
        tool.call(input, ctx).await.expect("call succeeds")
    }

    async fn sh(command: &str) -> ToolOutput {
        let dir = tempfile::tempdir().expect("tempdir");
        run(
            &tool(),
            json!({ "command": command }),
            &test_tool_context(dir.path()),
        )
        .await
    }

    #[tokio::test]
    async fn bash_captures_stdout_then_stderr_then_exit_code() {
        let out = sh("echo out; echo err >&2; exit 3").await;
        assert!(out.is_error);
        assert_eq!(out.text_content(), "out\n[stderr]\nerr\n[exit code 3]");
        assert_eq!(out.display.as_deref(), Some("exit 3"));
    }

    #[tokio::test]
    async fn bash_zero_exit_is_not_error() {
        let out = sh("echo fine").await;
        assert!(!out.is_error);
        assert_eq!(out.text_content(), "fine");
        assert_eq!(out.display.as_deref(), Some("1 lines"));
    }

    #[tokio::test]
    async fn bash_no_output_says_so() {
        let out = sh("true").await;
        assert!(!out.is_error);
        assert_eq!(out.text_content(), "(no output)");
    }

    #[tokio::test]
    async fn bash_fresh_shell_per_call() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_tool_context(dir.path());
        let t = tool();
        run(
            &t,
            json!({ "command": "cd / && export KEEL_TEST_VAR_X=1" }),
            &ctx,
        )
        .await;
        let out = run(
            &t,
            json!({ "command": "pwd -P; echo \"[${KEEL_TEST_VAR_X:-unset}]\"" }),
            &ctx,
        )
        .await;
        let here = dir.path().canonicalize().expect("canonical");
        assert_eq!(out.text_content(), format!("{}\n[unset]", here.display()));
    }

    #[tokio::test]
    async fn bash_runs_in_ctx_cwd() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("marker.txt"), "x").expect("write");
        let ctx = test_tool_context(dir.path());
        let out = run(&tool(), json!({ "command": "ls" }), &ctx).await;
        assert_eq!(out.text_content(), "marker.txt");
    }

    #[tokio::test]
    async fn bash_stdin_is_null() {
        let out = sh("cat; echo done").await;
        assert_eq!(out.text_content(), "done");
    }

    #[tokio::test]
    async fn bash_timeout_kills_the_whole_group() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_tool_context(dir.path());
        let out = run(
            &tool(),
            json!({ "command": "echo $$; sleep 30 & sleep 30; wait", "timeout": 200 }),
            &ctx,
        )
        .await;
        assert!(out.is_error);
        let text = out.text_content();
        assert!(text.contains("timed out after 200 ms"), "{text}");
        let pgid: u32 = text
            .lines()
            .find_map(|l| l.trim().parse().ok())
            .expect("the shell printed its pid");
        let alive = std::process::Command::new("kill")
            .args(["-0", "--", &format!("-{pgid}")])
            .stderr(Stdio::null())
            .status()
            .expect("kill runs")
            .success();
        assert!(!alive, "process group {pgid} is still alive");
    }

    #[tokio::test]
    async fn bash_cancel_kills_group_and_returns_cancelled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut ctx = test_tool_context(dir.path());
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let slot = Mutex::new(Some(tx));
        ctx.progress = ProgressSink::new(move |_| {
            if let Some(tx) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
                let _ = tx.send(());
            }
        });
        let token: CancellationToken = ctx.cancel.clone();
        tokio::spawn(async move {
            if rx.await.is_ok() {
                token.cancel();
            }
        });
        let res = tool()
            .call(json!({ "command": "echo started; sleep 30" }), &ctx)
            .await;
        assert_eq!(res.unwrap_err(), ToolError::Cancelled);
    }

    #[tokio::test]
    async fn bash_clamps_timeout_to_max() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut ctx = test_tool_context(dir.path());
        ctx.limits = ToolLimits {
            max_timeout: Duration::from_millis(300),
            ..ToolLimits::default()
        };
        let out = run(
            &tool(),
            json!({ "command": "sleep 30", "timeout": 10_000 }),
            &ctx,
        )
        .await;
        assert!(out.is_error);
        assert!(
            out.text_content().contains("timed out after 300 ms"),
            "{}",
            out.text_content()
        );
    }

    #[tokio::test]
    async fn bash_truncates_head_and_tail_and_spills() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spill = dir.path().join("spill");
        let t = BashTool::new(ExecOptions {
            shell: Some(PathBuf::from("/bin/sh")),
            spill_dir: Some(spill.clone()),
            ..ExecOptions::default()
        });
        let ctx = test_tool_context(dir.path());
        let out = run(
            &t,
            json!({ "command": "printf START; head -c 100000 /dev/zero | tr '\\0' x; printf FINISH" }),
            &ctx,
        )
        .await;
        let text = out.text_content();
        assert!(text.starts_with("START"), "{}", &text[..20]);
        assert!(text.ends_with("FINISH"));
        assert!(text.contains("bytes cut; the full output is in"));
        assert!(text.len() < 31_000);
        let whole = std::fs::read_to_string(spill.join("toolu_test.txt")).expect("spill file");
        assert!(whole.len() >= 100_011);
        assert!(whole.starts_with("START") && whole.ends_with("FINISH"));
    }

    #[tokio::test]
    async fn bash_truncates_without_spill_dir() {
        let out = sh("head -c 100000 /dev/zero | tr '\\0' x").await;
        let text = out.text_content();
        assert!(text.contains("bytes cut] …"));
        assert!(!text.contains("full output is in"));
    }

    #[tokio::test]
    async fn bash_scrubs_secret_env_and_sets_pager() {
        // Setting a variable needs unsafe code, so scrub one cargo always sets.
        let t = BashTool::new(ExecOptions {
            shell: Some(PathBuf::from("/bin/sh")),
            scrub_env_prefixes: vec!["CARGO_MANIFEST_DIR".to_string()],
            ..ExecOptions::default()
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_tool_context(dir.path());
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let out = run(&t, json!({ "command": "env" }), &ctx).await;
        let text = out.text_content();
        assert!(!text.contains("CARGO_MANIFEST_DIR="), "{text}");
        assert!(text.lines().any(|l| l == "PAGER=cat"));
        assert!(text.lines().any(|l| l == "GIT_TERMINAL_PROMPT=0"));
        // Without the prefix the variable passes through.
        let out = run(&tool(), json!({ "command": "env" }), &ctx).await;
        assert!(out.text_content().contains("CARGO_MANIFEST_DIR="));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn bash_sandbox_holds_writes_reads_and_network() {
        if !crate::sandbox_available().await {
            return; // Already inside a sandbox, which allows no second one.
        }
        // Not a temp folder: those are open to every command.
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-test");
        std::fs::create_dir_all(&base).expect("base");
        let home = tempfile::tempdir_in(&base).expect("home");
        let home = home.path().canonicalize().expect("canonical");
        let project = home.join("project");
        std::fs::create_dir_all(project.join(".git/hooks")).expect("project");
        std::fs::create_dir(home.join("closed")).expect("closed");
        std::fs::write(home.join("closed/key"), "hidden words").expect("key");
        let t = BashTool::new(ExecOptions {
            shell: Some(PathBuf::from("/bin/sh")),
            sandbox: Some(Sandbox {
                home: home.clone(),
                unreadable: vec![format!("^{}/closed(/.*)?$", home.display())],
                ..Sandbox::default()
            }),
            ..ExecOptions::default()
        });
        let ctx = test_tool_context(&project);
        let sh = async |command: &str| run(&t, json!({ "command": command }), &ctx).await;

        let out = sh("echo x > in.txt && cat in.txt && echo y > \"$TMPDIR/keel-sandbox-t\"").await;
        assert!(!out.is_error, "{}", out.text_content());
        for command in [
            "echo x > ../out.txt",
            "cat ../closed/key",
            "cat ../clo*/key",
            "sh -c 'cat ../closed/key'",
            "echo x > .git/hooks/pre-commit",
            "mkdir .claude",
            "mv .git .gitx",
            "launchctl submit -l keel.test -- /usr/bin/true",
            "printf x | pbcopy",
        ] {
            let out = sh(command).await;
            assert!(out.is_error, "{command}: {}", out.text_content());
            assert!(!out.text_content().contains("hidden words"), "{command}");
        }
        assert!(
            sh("echo x > ../out.txt")
                .await
                .text_content()
                .contains("unsandboxed")
        );
        assert!(!home.join("out.txt").exists());

        // This machine's ports answer; an address elsewhere does not. No
        // packet leaves: the kernel refuses the connect call.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let near = sh(&format!("nc -z -w 2 127.0.0.1 {port}")).await;
        assert!(!near.is_error, "{}", near.text_content());
        assert!(sh("nc -z -w 2 192.0.2.1 80").await.is_error);

        assert!(t.contained(&json!({ "command": "ls" })));
        let free = json!({ "command": "echo x > ../out.txt", "unsandboxed": true });
        assert!(!t.contained(&free));
        assert!(!run(&t, free, &ctx).await.is_error);
        assert!(home.join("out.txt").exists());
    }

    #[test]
    fn bash_offers_the_way_out_only_from_a_sandbox() {
        let spec = tool().spec();
        assert!(spec.input_schema["properties"].get("unsandboxed").is_none());
        assert!(!tool().contained(&json!({ "command": "ls" })));
        let boxed = BashTool::new(ExecOptions {
            sandbox: Some(Sandbox::default()),
            ..ExecOptions::default()
        });
        assert!(boxed.spec().description.contains("sandbox"));
        assert!(
            boxed.spec().input_schema["properties"]
                .get("unsandboxed")
                .is_some()
        );
    }

    #[tokio::test]
    async fn bash_signal_killed_child_is_reported() {
        let out = sh("kill -9 $$").await;
        assert!(out.is_error);
        assert!(out.text_content().contains("[killed by signal 9]"));
    }

    #[tokio::test]
    async fn bash_rejects_bad_input() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = test_tool_context(dir.path());
        let t = tool();
        assert!(matches!(
            t.call(json!({}), &ctx).await,
            Err(ToolError::InvalidInput(_))
        ));
        assert!(matches!(
            t.call(json!({ "command": "  " }), &ctx).await,
            Err(ToolError::InvalidInput(_))
        ));
    }

    #[test]
    fn bash_describe_and_access() {
        let t = tool();
        assert_eq!(t.name(), "Bash");
        assert_eq!(t.spec().name, "Bash");
        assert_eq!(t.access(&json!({ "command": "ls" })), AccessKind::Execute);
        assert!(
            t.paths(&json!({ "command": "ls" }), Path::new("/"))
                .is_empty()
        );
        assert_eq!(t.describe(&json!({ "command": "ls -l" })), "Bash ls -l");
        assert_eq!(
            t.describe(&json!({ "command": "ls -l", "description": "List files" })),
            "Bash List files"
        );
        let long = "a".repeat(500);
        assert!(t.describe(&json!({ "command": long })).chars().count() <= 125);
    }
}
