//! One test's own machine: a home, keel's folder and a project in a temp
//! folder, the fake model, and `keel` started there with a clean environment.

use crate::model::{Model, PATIENCE};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::task::JoinHandle;

pub struct Lab {
    _dir: tempfile::TempDir,
    pub home: PathBuf,
    pub keel: PathBuf,
    pub project: PathBuf,
    pub model: Model,
}

/// How a run ended.
#[derive(Debug)]
pub struct Run {
    /// The exit code; none when a signal ended it.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    /// Standard output as one JSON value a line.
    pub fn json_lines(&self) -> Vec<Value> {
        self.stdout
            .lines()
            .map(|line| {
                serde_json::from_str(line)
                    .unwrap_or_else(|e| panic!("not JSON ({e}): {line:?}\n{self:#?}"))
            })
            .collect()
    }

    #[track_caller]
    pub fn ok(self) -> Self {
        assert_eq!(self.code, Some(0), "{self:#?}");
        self
    }
}

impl Lab {
    pub async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // The true path: keel records it so, and `/var` is a link on macOS.
        let root = dir.path().canonicalize().unwrap();
        let (home, keel, project) = (root.join("home"), root.join("keel"), root.join("project"));
        for folder in [&home, &keel.join("config"), &project] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let lab = Self {
            _dir: dir,
            home,
            keel,
            project,
            model: Model::start().await,
        };
        lab.config("");
        lab
    }

    /// Write keel's config: both providers at the fake server, then `more`.
    /// `more` starts with any top-level keys, before its own tables.
    pub fn config(&self, more: &str) {
        self.config_with(Some("fake/test-model"), more);
    }

    pub fn config_with(&self, model: Option<&str>, more: &str) {
        let url = &self.model.url;
        let model = model.map_or_else(String::new, |m| format!("model = \"{m}\"\n"));
        let (keys, tables) = match more.find("\n[") {
            _ if more.starts_with('[') => ("", more),
            Some(at) => more.split_at(at),
            None => (more, ""),
        };
        self.write_keel(
            "config/config.toml",
            &format!(
                "{model}{keys}\n\
                 [providers.fake]\nkind = \"open_ai_compat\"\nbase_url = \"{url}/v1\"\n\
                 [providers.ollama]\nkind = \"ollama\"\nbase_url = \"{url}\"\n{tables}\n"
            ),
        );
    }

    /// Where a file of the project lies.
    pub fn path(&self, name: &str) -> PathBuf {
        self.project.join(name)
    }

    pub fn write(&self, name: &str, text: &str) {
        put(&self.path(name), text);
    }

    pub fn write_keel(&self, name: &str, text: &str) {
        put(&self.keel.join(name), text);
    }

    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name))
            .unwrap_or_else(|e| panic!("cannot read {name}: {e}"))
    }

    /// The session logs keel keeps.
    pub fn logs(&self) -> Vec<PathBuf> {
        let mut logs: Vec<PathBuf> = std::fs::read_dir(self.keel.join("sessions"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == "jsonl"))
            .collect();
        logs.sort();
        logs
    }

    /// A command with nothing of this machine's in its environment but where
    /// programs and temp files are.
    pub fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("HOME", &self.home)
            .env("KEEL_HOME", &self.keel)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&self.project)
            .kill_on_drop(true);
        for name in ["PATH", "TMPDIR"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
    }

    /// Run git in the project and give what it printed.
    pub async fn git(&self, args: &[&str]) -> String {
        let out = self
            .command("git")
            .args([
                "-c",
                "user.name=alice",
                "-c",
                "user.email=alice@example.com",
            ])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// Make the project a repository with one commit of what is in it.
    pub async fn repository(&self) {
        self.git(&["init", "-q", "-b", "main"]).await;
        self.git(&["add", "-A"]).await;
        self.git(&["commit", "-q", "--allow-empty", "-m", "first"])
            .await;
    }

    /// Start keel with its input and output in the test's hands.
    pub fn start(&self, args: &[&str]) -> Running {
        self.start_with(args, &[])
    }

    /// As `start`, with more in keel's environment.
    pub fn start_with(&self, args: &[&str], more: &[(&str, &str)]) -> Running {
        let mut command = self.command(env!("CARGO_BIN_EXE_keel"));
        command
            .args(args)
            .envs(more.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut errors = child.stderr.take().unwrap();
        let errors = tokio::spawn(async move {
            let mut text = String::new();
            errors.read_to_string(&mut text).await.unwrap();
            text
        });
        Running {
            stdin: child.stdin.take(),
            child,
            stdout,
            seen: String::new(),
            errors,
            model: self.model.clone(),
        }
    }

    /// Run keel to its end with nothing on standard input.
    pub async fn run(&self, args: &[&str]) -> Run {
        let mut running = self.start(args);
        running.close();
        running.wait().await
    }

    /// Run keel to its end with `input` on standard input.
    pub async fn run_with(&self, args: &[&str], input: &str) -> Run {
        let mut running = self.start(args);
        running.send(input).await;
        running.close();
        running.wait().await
    }
}

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A keel that is running.
pub struct Running {
    pub child: Child,
    pub stdin: Option<ChildStdin>,
    stdout: Lines<BufReader<ChildStdout>>,
    /// What was read of standard output line by line.
    seen: String,
    errors: JoinHandle<String>,
    model: Model,
}

impl Running {
    pub async fn send(&mut self, text: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(text.as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
    }

    /// Close standard input.
    pub fn close(&mut self) {
        self.stdin = None;
    }

    /// The next line of standard output.
    pub async fn line(&mut self) -> String {
        let line = tokio::time::timeout(PATIENCE, self.stdout.next_line())
            .await
            .unwrap_or_else(|_| panic!("no line in time after:\n{}", self.seen))
            .unwrap()
            .unwrap_or_else(|| panic!("keel closed its output after:\n{}", self.seen));
        self.seen.push_str(&line);
        self.seen.push('\n');
        line
    }

    /// Read lines up to the first that holds `text`.
    pub async fn line_with(&mut self, text: &str) -> String {
        loop {
            let line = self.line().await;
            if line.contains(text) {
                return line;
            }
        }
    }

    /// Send the signal named (`INT`, `TERM`) to keel.
    pub async fn signal(&self, name: &str) {
        let pid = self.child.id().expect("keel is running").to_string();
        let status = Command::new("kill")
            .args([&format!("-{name}"), &pid])
            .status()
            .await
            .unwrap();
        assert!(status.success());
    }

    /// Wait for the end; fails when the model was asked what nobody scripted.
    pub async fn wait(mut self) -> Run {
        let rest = async {
            while let Some(line) = self.stdout.next_line().await.unwrap() {
                self.seen.push_str(&line);
                self.seen.push('\n');
            }
            let status = self.child.wait().await.unwrap();
            (status, self.errors.await.unwrap())
        };
        let (status, stderr) = tokio::time::timeout(PATIENCE, rest)
            .await
            .expect("keel ends in time");
        self.model.assert_all_answered();
        Run {
            code: status.code(),
            stdout: self.seen,
            stderr,
        }
    }
}
