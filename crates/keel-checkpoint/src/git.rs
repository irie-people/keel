//! Running the `git` program so that it sees keel's repository and nothing
//! else: not the project's repository, not the user's or the machine's
//! configuration, no hooks and no conversion of what files hold.
//!
//! No command is told where the project is: each runs in keel's repository, on
//! keel's repository. What files are called and what they hold reaches git, and
//! comes back, through a pipe, so git opens nothing of the project.

use crate::error::Error;
use crate::folder::Folder;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::mpsc::{Receiver, Sender};

/// Settings given on every command line, where they win over any file.
const SETTINGS: &[&str] = &[
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "core.splitIndex=false",
    // Its default is a file in the user's home folder.
    "core.attributesFile=/dev/null",
    "core.autocrlf=false",
    "core.safecrlf=false",
    // A name is written back only where it was found.
    "core.protectNTFS=false",
    "core.protectHFS=false",
    "core.quotePath=false",
    "core.logAllRefUpdates=false",
    // One flush for all the files of a checkpoint, not one for each.
    "core.fsyncMethod=batch",
    "commit.gpgSign=false",
    "gc.auto=0",
];

/// keel's whole repository config. It is written anew before git reads it, for
/// a program that can write there could otherwise name one for git to run.
const CONFIG: &str = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = true\n";

/// How much of a stream is handed on at once.
pub(crate) const CHUNK: usize = 256 * 1024;

/// How long one command may take, and one that carries what files hold. Every
/// one is stopped then: a git that waits for good would keep keel's lock.
pub(crate) const CALL_LIMIT: Duration = Duration::from_secs(120);
pub(crate) const COPY_LIMIT: Duration = Duration::from_secs(600);

/// The author of every checkpoint. Never the user: these commits are keel's.
const AUTHOR: &str = "keel";
const EMAIL: &str = "keel@example.com";

/// The git program and the repository it works on.
#[derive(Clone, Debug)]
pub(crate) struct Git {
    program: OsString,
    repo: PathBuf,
    /// keel's lock, while it is held. Each command gets a share of it, so that
    /// a git which outlives a killed keel keeps the next one out until it ends.
    pub lock: Option<Arc<File>>,
}

/// One command: what it is told and what it reads.
pub(crate) struct Call<'a> {
    /// The index file's name within keel's repository.
    pub index: &'a str,
    pub args: Vec<&'a OsStr>,
    pub stdin: Vec<u8>,
}

pub(crate) struct Answer {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl From<std::process::Output> for Answer {
    fn from(out: std::process::Output) -> Self {
        Self {
            code: out.status.code(),
            stdout: out.stdout,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }
}

impl Answer {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    /// The first line, for commands that print one object name.
    pub fn line(&self) -> String {
        let text = String::from_utf8_lossy(&self.stdout);
        text.lines().next().unwrap_or("").trim().to_string()
    }

    /// The parts of an answer that ends each one with a NUL.
    pub fn parts(&self) -> impl Iterator<Item = &[u8]> {
        self.stdout.split(|b| *b == 0).filter(|p| !p.is_empty())
    }
}

impl Git {
    pub fn new(program: &OsStr, repo: &Path) -> Self {
        Self {
            program: program.to_os_string(),
            repo: repo.to_path_buf(),
            lock: None,
        }
    }

    /// Run one command and require it to succeed.
    pub async fn run(&self, call: Call<'_>) -> Result<Answer, Error> {
        let name = name_of(&call.args);
        let answer = self.ask(call).await?;
        if answer.ok() {
            Ok(answer)
        } else {
            Err(failed(&name, &answer))
        }
    }

    /// Run one command whose exit code is an answer of its own.
    pub async fn ask(&self, call: Call<'_>) -> Result<Answer, Error> {
        let name = name_of(&call.args);
        let cmd = self.command_for(&call)?;
        within(CALL_LIMIT, &name, answer(cmd, call.stdin, &self.repo)).await
    }

    /// Run one command that reads what comes from `input`, and require it to
    /// succeed.
    pub async fn feed(&self, call: Call<'_>, mut input: Receiver<Vec<u8>>) -> Result<(), Error> {
        let name = name_of(&call.args);
        let mut child = start(self.command_for(&call)?, &self.repo)?;
        let pipe = child.stdin.take();
        let feed = async move {
            let Some(mut pipe) = pipe else { return };
            while let Some(chunk) = input.recv().await {
                // A git that stopped early closes its end; its exit code tells.
                if pipe.write_all(&chunk).await.is_err() {
                    return;
                }
            }
            let _ = pipe.shutdown().await;
        };
        let work = async { Ok(tokio::join!(feed, child.wait_with_output()).1?) };
        let out = Answer::from(within(COPY_LIMIT, &name, work).await?);
        if out.ok() {
            Ok(())
        } else {
            Err(failed(&name, &out))
        }
    }

    /// Run one command and pass what it prints on to `output`, for as long as
    /// that wants it.
    pub async fn pour(&self, call: Call<'_>, output: Sender<Vec<u8>>) -> Result<(), Error> {
        let name = name_of(&call.args);
        let mut child = start(self.command_for(&call)?, &self.repo)?;
        let (pipe, out) = (child.stdin.take(), child.stdout.take());
        let stdin = call.stdin;
        let ask = async move {
            if let Some(mut pipe) = pipe {
                let _ = pipe.write_all(&stdin).await;
                let _ = pipe.shutdown().await;
            }
        };
        let read = async move {
            let Some(mut out) = out else { return Ok(()) };
            loop {
                let mut chunk = Vec::with_capacity(CHUNK);
                if out.read_buf(&mut chunk).await? == 0 || output.send(chunk).await.is_err() {
                    return Ok::<_, std::io::Error>(());
                }
            }
        };
        let work = async {
            let ((), read, out) = tokio::join!(ask, read, child.wait_with_output());
            read?;
            Ok(out?)
        };
        let out = Answer::from(within(COPY_LIMIT, &name, work).await?);
        if out.ok() {
            Ok(())
        } else {
            Err(failed(&name, &out))
        }
    }

    /// Make the settings in keel's repository keel's own again.
    pub fn settle(&self) -> Result<(), Error> {
        let repo = Folder::open(&self.repo)?;
        repo.write_if_other("config", CONFIG.as_bytes())?;
        // It would name another folder to read the settings from.
        Ok(repo.clear("commondir")?)
    }

    fn command_for(&self, call: &Call<'_>) -> Result<Command, Error> {
        self.settle()?;
        let mut cmd = self.command(&self.repo);
        for setting in SETTINGS {
            cmd.arg("-c").arg(setting);
        }
        cmd.env("GIT_INDEX_FILE", self.repo.join(call.index))
            .args(&call.args);
        // These two print nothing, so their stdout can carry the lock; the
        // others that change something read nothing.
        if let Some(lock) = &self.lock {
            let prints_nothing = ["update-index", "fast-import"].map(OsStr::new);
            if call.args.iter().any(|a| prints_nothing.contains(a)) {
                cmd.stdout(lock.try_clone()?);
            } else if call.stdin.is_empty() {
                cmd.stdin(lock.try_clone()?);
            }
        }
        Ok(cmd)
    }

    /// Fail with [`Error::NoGit`] when there is no program to run, or only
    /// one that cannot: macOS has a stub that asks for the developer tools.
    pub async fn probe(&self, cwd: &Path) -> Result<(), Error> {
        let mut cmd = self.command(cwd);
        cmd.arg("--version");
        let said = within(CALL_LIMIT, "--version", answer(cmd, Vec::new(), cwd)).await?;
        if said.ok() {
            Ok(())
        } else {
            tracing::debug!(error = %said.stderr.trim(), "git --version failed");
            Err(Error::NoGit)
        }
    }

    /// Make the repository. Running it on one that exists changes nothing.
    pub async fn init(&self) -> Result<(), Error> {
        let mut cmd = self.command(&self.repo);
        // No template: a template is where a machine's own hooks come from.
        cmd.args(["init", "--quiet", "--bare", "--template="]);
        let said = within(CALL_LIMIT, "init", answer(cmd, Vec::new(), &self.repo)).await?;
        if said.ok() {
            Ok(())
        } else {
            Err(failed("init", &said))
        }
    }

    fn command(&self, cwd: &Path) -> Command {
        let mut cmd = Command::new(&self.program);
        for (name, _) in std::env::vars_os() {
            // keel itself may run inside a git hook, where these name the
            // user's repository and index.
            if name.to_string_lossy().starts_with("GIT_") {
                cmd.env_remove(&name);
            }
        }
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            // A git older than GIT_CONFIG_GLOBAL looks in these two.
            .env("HOME", &self.repo)
            .env("XDG_CONFIG_HOME", &self.repo)
            // What a later git may choose by itself.
            .env("GIT_DEFAULT_HASH", "sha1")
            .env("GIT_DEFAULT_REF_FORMAT", "files")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_PAGER", "cat")
            .env("LC_ALL", "C")
            .env("GIT_AUTHOR_NAME", AUTHOR)
            .env("GIT_AUTHOR_EMAIL", EMAIL)
            .env("GIT_COMMITTER_NAME", AUTHOR)
            .env("GIT_COMMITTER_EMAIL", EMAIL)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Ctrl-C in the terminal is for keel, not for a git at work.
            .process_group(0)
            .kill_on_drop(true)
            .current_dir(cwd)
            .arg("--git-dir")
            .arg(&self.repo);
        cmd
    }
}

fn name_of(args: &[&OsStr]) -> String {
    let settings = args.iter().step_by(2).take_while(|a| **a == "-c").count() * 2;
    args.get(settings)
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(crate) fn failed(name: &str, answer: &Answer) -> Error {
    let said = answer.stderr.trim();
    let code = answer
        .code
        .map_or_else(|| "a signal".to_string(), |c| format!("exit code {c}"));
    Error::Git(if said.is_empty() {
        format!("{name} ended with {code}")
    } else {
        format!("{name}: {said}")
    })
}

fn start(mut cmd: Command, cwd: &Path) -> Result<Child, Error> {
    match cmd.spawn() {
        Ok(child) => Ok(child),
        // The same error means a missing folder to start in.
        Err(e) if e.kind() == ErrorKind::NotFound && cwd.is_dir() => Err(Error::NoGit),
        Err(e) => Err(e.into()),
    }
}

/// Do `work`, or stop it when `limit` has passed: what is dropped is killed.
async fn within<T>(
    limit: Duration,
    name: &str,
    work: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|_| Err(Error::Slow(name.to_string(), limit.as_secs())))
}

async fn answer(cmd: Command, stdin: Vec<u8>, cwd: &Path) -> Result<Answer, Error> {
    let mut child = start(cmd, cwd)?;
    let pipe = child.stdin.take();
    // Written while the output is read: git answers as it goes, and a full
    // pipe on either side would stop both.
    let feed = async move {
        if let Some(mut pipe) = pipe {
            // A git that stopped early closes its end; its exit code tells.
            let _ = pipe.write_all(&stdin).await;
            let _ = pipe.shutdown().await;
        }
    };
    let ((), out) = tokio::join!(feed, child.wait_with_output());
    Ok(out?.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A program that stands in for git.
    fn program(dir: &Path, text: &str) -> Git {
        let program = dir.join("stand-in");
        std::fs::write(&program, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        Git::new(program.as_os_str(), dir)
    }

    fn call(command: &str) -> Call<'_> {
        Call {
            index: "index",
            args: vec![OsStr::new(command)],
            stdin: b"a".to_vec(),
        }
    }

    #[tokio::test]
    async fn a_git_that_outlives_keel_keeps_the_lock_until_it_ends() {
        for command in ["update-index", "fast-import"] {
            let dir = tempfile::tempdir().unwrap();
            // Still at work until its input ends.
            let mut git = program(dir.path(), "while read -r _; do :; done");
            let path = dir.path().join("lock");
            let lock = File::create(&path).unwrap();
            lock.lock().unwrap();
            git.lock = Some(Arc::new(lock));
            let cmd = git.command_for(&call(command)).unwrap();
            let mut child = start(cmd, dir.path()).unwrap();
            drop(git);
            let next = File::options().write(true).open(&path).unwrap();
            assert!(next.try_lock().is_err(), "keel let go, its git did not");
            drop(child.stdin.take());
            child.wait().await.unwrap();
            next.try_lock().unwrap();
        }
    }

    /// Time stands still but for the limits.
    #[tokio::test(start_paused = true)]
    async fn a_git_that_never_ends_is_stopped_whatever_it_was_asked() {
        let dir = tempfile::tempdir().unwrap();
        let mut git = program(dir.path(), "exec sleep 3600");
        let path = dir.path().join("lock");
        let lock = File::create(&path).unwrap();
        lock.lock().unwrap();
        git.lock = Some(Arc::new(lock));
        let slow = |e: Error| matches!(e, Error::Slow(..));
        assert!(slow(git.ask(call("write-tree")).await.err().unwrap()));
        assert!(slow(git.run(call("update-index")).await.err().unwrap()));
        assert!(slow(git.probe(dir.path()).await.unwrap_err()));
        assert!(slow(git.init().await.unwrap_err()));
        let (_tx, rx) = tokio::sync::mpsc::channel(1);
        assert!(slow(git.feed(call("fast-import"), rx).await.unwrap_err()));
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        assert!(slow(git.pour(call("cat-file"), tx).await.unwrap_err()));
        drop(git);
        // This waits for good if one of them still ran with the lock.
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .lock()
            .unwrap();
    }
}
