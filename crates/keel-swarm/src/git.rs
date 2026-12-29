//! Running git for the worktrees.
//!
//! keel starts these commands itself, outside any sandbox and unasked, while
//! git lets a repository's config name programs to run. A project may have
//! come with such a config, and a subagent can write in the git folder of its
//! worktree. Every call here therefore switches off what is known to start
//! one on the way: hooks (as files and as config), the file system monitor,
//! the check of signatures, the fetch of missing objects, and filters.
//!
//! Hooks and filters have names of the repository's own choosing, so there is
//! no running git before they were looked up: [`Git::guarded`] does that, and
//! only the [`Guarded`] it gives back has a `run`.

use keel_core::CancellationToken;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// The arguments of a call, from strings and paths alike.
macro_rules! args {
    ($($arg:expr),+ $(,)?) => {
        vec![$(std::ffi::OsString::from($arg)),+]
    };
}
pub(crate) use args;

/// For a question about a repository.
pub(crate) const QUICK: Duration = Duration::from_secs(60);
/// For a checkout, which may be large.
pub(crate) const CHECKOUT: Duration = Duration::from_secs(600);
/// How long git gets to clean up after `SIGTERM` before `SIGKILL`.
const TERM_GRACE: Duration = Duration::from_secs(2);

/// The variables of git's that a call inherits. Any other could point git at
/// another repository or another config than the one looked at, or change what
/// it prints; keel itself may have been started from a git hook.
const INHERITED: [&str; 4] = [
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_EXEC_PATH",
];

/// Settings over whatever the repository's config says.
const SETTINGS: [&str; 12] = [
    // Start no program. By event as well as by name, for a git that knows it:
    // a config that holds in one place alone may name a hook unseen.
    "core.hooksPath=/dev/null",
    "hook.post-checkout.enabled=false",
    "hook.post-index-change.enabled=false",
    "hook.reference-transaction.enabled=false",
    "core.fsmonitor=false",
    "log.showSignature=false",
    "submodule.recurse=false",
    // Overlook nothing.
    "core.untrackedCache=false",
    "core.ignoreCase=false",
    "core.trustctime=true",
    "core.checkStat=default",
    "core.logAllRefUpdates=always",
];

/// Why a worktree could not be made or looked at.
#[derive(Debug, thiserror::Error)]
pub(crate) enum GitError {
    #[error("the project is not in a git repository")]
    NotARepository,
    #[error("the git repository has no commit yet")]
    NoCommit,
    #[error("git {command} failed: {reason}")]
    Failed {
        command: String,
        /// `None` when a signal ended it.
        code: Option<i32>,
        reason: String,
    },
    #[error("git {command} took longer than {}s", .limit.as_secs())]
    TimedOut { command: String, limit: Duration },
    #[error("could not start git: {0}")]
    Start(io::Error),
    #[error("could not prepare the worktree's folder: {0}")]
    Folder(io::Error),
    #[error("could not look through the worktree's files: {0}")]
    Look(io::Error),
    #[error("cancelled")]
    Cancelled,
}

/// The git on this machine, before anyone looked at a repository's config.
#[derive(Clone, Debug, Default)]
pub(crate) struct Git {
    /// Set over the inherited environment. Tests keep the machine's own git
    /// config out with it.
    pub(crate) env: Vec<(&'static str, &'static str)>,
}

/// Where a command works.
#[derive(Clone, Debug)]
pub(crate) struct Place {
    /// The options that say so.
    options: Vec<OsString>,
    /// The folder whose config and refs git uses, whatever the git folder of
    /// a worktree says itself.
    common_dir: Option<PathBuf>,
}

impl Place {
    /// Whatever repository `dir` is in.
    pub(crate) fn folder(dir: &Path) -> Self {
        Self {
            options: args!["-C", dir],
            common_dir: None,
        }
    }

    /// The worktree at `top` by its git folder, and not by its `.git` file,
    /// which is a subagent's to write.
    pub(crate) fn tree(top: &Path, git_dir: &Path) -> Self {
        let mut own = OsString::from("--git-dir=");
        own.push(git_dir);
        let mut files = OsString::from("--work-tree=");
        files.push(top);
        Self {
            options: args!["-C", top, own, files],
            common_dir: None,
        }
    }

    /// The same, sharing the refs and the config in `common_dir`.
    pub(crate) fn sharing(self, common_dir: &Path) -> Self {
        Self {
            common_dir: Some(common_dir.to_path_buf()),
            ..self
        }
    }
}

/// git at one place, with every filter and every configured hook switched off
/// that the config in force there names.
#[derive(Debug)]
pub(crate) struct Guarded {
    git: Git,
    place: Place,
    /// Config set for each call, over the repository's.
    off: Vec<(OsString, &'static str)>,
}

impl Git {
    /// Look up what the config in force at `place` names, and switch it off.
    /// Reading the config runs nothing.
    pub(crate) async fn guarded(
        &self,
        place: Place,
        cancel: &CancellationToken,
    ) -> Result<Guarded, GitError> {
        let mut guard = Guarded {
            git: self.clone(),
            place,
            off: Vec::new(),
        };
        let names = guard
            .run(
                args![
                    "config",
                    "-z",
                    "--name-only",
                    "--get-regexp",
                    r"^(filter|hook)\.",
                ],
                QUICK,
                cancel,
            )
            .await;
        match names {
            Ok(names) => guard.off = switched_off(&names),
            // The code for "nothing matches". Any other end is no answer.
            Err(GitError::Failed { code: Some(1), .. }) => {}
            Err(e) => return Err(e),
        }
        Ok(guard)
    }
}

/// The settings that switch off each filter and hook among the config's keys.
fn switched_off(keys: &[u8]) -> Vec<(OsString, &'static str)> {
    let sections: BTreeSet<&[u8]> = entries(keys)
        // `filter.<name>.clean`: the name may hold dots of its own.
        .filter_map(|key| key.iter().rposition(|b| *b == b'.').map(|dot| &key[..dot]))
        .filter(|section| section.contains(&b'.'))
        .collect();
    let mut off = Vec::new();
    for section in sections {
        let settings: &[(&str, &'static str)] = if section.starts_with(b"filter.") {
            &[
                (".clean", ""),
                (".smudge", ""),
                (".process", ""),
                (".required", "false"),
            ]
        } else {
            &[(".enabled", "false")]
        };
        for (setting, value) in settings {
            let key = [section, setting.as_bytes()].concat();
            off.push((OsString::from_vec(key), *value));
        }
    }
    off
}

impl Guarded {
    /// Also switch off what `other` found, for a command that starts git at
    /// the other place too.
    pub(crate) fn and(mut self, other: &Self) -> Self {
        self.off.extend(other.off.iter().cloned());
        self
    }

    /// Whether there was a filter to switch off.
    pub(crate) fn has_filters(&self) -> bool {
        self.off
            .iter()
            .any(|(key, _)| key.as_encoded_bytes().starts_with(b"filter."))
    }

    /// The one place where git is started from.
    fn command(&self, args: &[OsString]) -> Command {
        let mut cmd = Command::new("git");
        for setting in SETTINGS {
            cmd.args(["-c", setting]);
        }
        cmd.args(&self.place.options)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        for (name, _) in std::env::vars_os() {
            if name.as_encoded_bytes().starts_with(b"GIT_")
                && !INHERITED.iter().any(|kept| name == *kept)
            {
                cmd.env_remove(name);
            }
        }
        // Messages are matched below, so they must not be translated. Without
        // optional locks a look at the parent's tree never writes its index.
        cmd.env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            // A repository may leave objects out and name the program that
            // fetches them.
            .env("GIT_NO_LAZY_FETCH", "1")
            .envs(self.git.env.iter().copied());
        if let Some(dir) = &self.place.common_dir {
            cmd.env("GIT_COMMON_DIR", dir);
        }
        // Not with -c: that splits at the first `=`, which a name may hold.
        cmd.env("GIT_CONFIG_COUNT", self.off.len().to_string());
        for (i, (key, value)) in self.off.iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{i}"), key)
                .env(format!("GIT_CONFIG_VALUE_{i}"), value);
        }
        cmd
    }

    /// Run `git args` and give back what it printed. Cancelling `cancel`
    /// stops git and everything it started.
    pub(crate) async fn run(
        &self,
        args: Vec<OsString>,
        limit: Duration,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, GitError> {
        let command = subcommand(&args);
        let child = self.command(&args).spawn().map_err(GitError::Start)?;
        let pgid = child.id();
        let mut done = pin!(child.wait_with_output());
        let stopped = tokio::select! {
            out = &mut done => {
                let out = out.map_err(GitError::Start)?;
                if out.status.success() {
                    return Ok(out.stdout);
                }
                return Err(failure(command, out.status.code(), &out.stderr));
            }
            () = tokio::time::sleep(limit) => GitError::TimedOut { command, limit },
            () = cancel.cancelled() => GitError::Cancelled,
        };
        if let Some(pgid) = pgid {
            signal_group("TERM", pgid).await;
            if tokio::time::timeout(TERM_GRACE, &mut done).await.is_err() {
                signal_group("KILL", pgid).await;
                let _ = tokio::time::timeout(TERM_GRACE, &mut done).await;
            }
        }
        Err(stopped)
    }
}

/// The first line git printed, as text.
pub(crate) fn line(out: &[u8]) -> String {
    String::from_utf8_lossy(out)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string()
}

/// What git printed with `-z`, entry by entry.
pub(crate) fn entries(out: &[u8]) -> impl Iterator<Item = &[u8]> {
    out.split(|b| *b == 0).filter(|entry| !entry.is_empty())
}

/// The path git printed, byte for byte.
pub(crate) fn path(mut out: Vec<u8>) -> PathBuf {
    if out.last() == Some(&b'\n') {
        out.pop();
    }
    PathBuf::from(OsString::from_vec(out))
}

/// The subcommand, for messages: the first argument that is no option.
fn subcommand(args: &[OsString]) -> String {
    args.iter()
        .map(|arg| arg.to_string_lossy())
        .find(|arg| !arg.starts_with('-'))
        .unwrap_or_default()
        .into_owned()
}

fn failure(command: String, code: Option<i32>, stderr: &[u8]) -> GitError {
    let reason = String::from_utf8_lossy(stderr).trim().to_string();
    if reason.contains("not a git repository") {
        GitError::NotARepository
    } else {
        GitError::Failed {
            command,
            code,
            reason,
        }
    }
}

/// Send `signal` to every process of group `pgid`, with the `kill` command:
/// this crate allows no unsafe code, so no libc.
async fn signal_group(signal: &str, pgid: u32) {
    let _ = Command::new("kill")
        .args(["-s", signal, "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}
