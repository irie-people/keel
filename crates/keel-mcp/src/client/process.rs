//! A stdio server's process.

use super::error::{McpError, plain};
use super::plan::StdioPlan;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

/// How long a server gets to end by itself once its input is closed.
pub(crate) const EXIT_GRACE: Duration = Duration::from_secs(2);
/// How long its process group gets between `SIGTERM` and `SIGKILL`.
const TERM_GRACE: Duration = Duration::from_millis(500);

/// A server keel started, in a process group of its own.
pub(crate) struct Process {
    /// None once it is stopped and reaped.
    child: Mutex<Option<Child>>,
    group: Option<u32>,
}

/// Start the server `name`. Its standard error goes to the debug log. It gets
/// keel's environment without the variables whose names start with one of
/// `scrub`, unless its own config names them.
pub(crate) fn start(
    name: &str,
    plan: &StdioPlan,
    scrub: &[String],
) -> Result<(Process, ChildStdout, ChildStdin), McpError> {
    // Checked first, because the system reports a missing folder and a missing
    // program the same way.
    if !plan.cwd.as_os_str().is_empty() && !plan.cwd.is_dir() {
        return Err(McpError::Start(format!(
            "the folder {} does not exist",
            plan.shown_cwd
        )));
    }
    let mut command = Command::new(&plan.command);
    command
        .args(&plan.args)
        .envs(&plan.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        let hidden = scrub.iter().any(|prefix| name.starts_with(prefix.as_str()));
        if hidden && !plan.env.contains_key(name.as_ref()) {
            command.env_remove(&key);
        }
    }
    if !plan.cwd.as_os_str().is_empty() {
        command.current_dir(&plan.cwd);
    }
    let mut child = command
        .spawn()
        .map_err(|e| McpError::Start(format!("could not start {}: {e}", plan.shown)))?;
    let pipes = (child.stdout.take(), child.stdin.take());
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(log(name.to_string(), stderr));
    }
    let (Some(stdout), Some(stdin)) = pipes else {
        return Err(McpError::Start(format!("{} has no pipes", plan.shown)));
    };
    let process = Process {
        group: child.id(),
        child: Mutex::new(Some(child)),
    };
    Ok((process, stdout, stdin))
}

impl Process {
    /// Stop the server and whatever it started. Its input must be closed
    /// already; it gets `grace` to end by itself. Returns how it ended, when
    /// it did so on its own.
    pub(crate) async fn stop(&self, grace: Duration) -> Option<ExitStatus> {
        let mut held = self.child.lock().await;
        let child = held.as_mut()?;
        let ended = timeout(grace, child.wait()).await.ok().and_then(Result::ok);
        if let Some(group) = self.group {
            // The group outlives its leader when the server left children.
            if signal("TERM", group).await {
                if ended.is_none() {
                    let _ = timeout(TERM_GRACE, child.wait()).await;
                } else {
                    tokio::time::sleep(TERM_GRACE).await;
                }
                signal("KILL", group).await;
            }
        }
        let _ = child.kill().await;
        *held = None;
        ended
    }
}

/// Send `signal` to every process of `group` with the `kill` command (this
/// crate allows no unsafe code). True when some process got it.
async fn signal(signal: &str, group: u32) -> bool {
    Command::new("kill")
        .args(["-s", signal, "--", &format!("-{group}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|status| status.success())
}

/// The longest line of the log. A longer one is logged in pieces, so a server
/// that never ends its line does not fill keel's memory.
const LOG_LINE: u64 = 8 * 1024;

async fn log(server: String, stderr: ChildStderr) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    while (&mut reader)
        .take(LOG_LINE)
        .read_until(b'\n', &mut line)
        .await
        .is_ok_and(|n| n > 0)
    {
        let text = plain(&String::from_utf8_lossy(&line), LOG_LINE as usize);
        tracing::debug!(server, "{text}");
        line.clear();
    }
}
