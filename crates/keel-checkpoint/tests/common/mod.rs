//! A work tree, keel's state folder beside it, and git for the user's own
//! repository, shut off from this machine's.
// clippy.toml lets test functions unwrap, not the helpers they share.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::Checkpointer;
use keel_core::config::CheckpointConfig;
use keel_core::ids::CheckpointId;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

pub struct Lab {
    dir: TempDir,
}

impl Lab {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("work")).unwrap();
        Self { dir }
    }

    pub fn root(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    pub fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    pub fn checkpoints(&self) -> GitCheckpoints {
        self.with(&CheckpointConfig::default())
    }

    pub fn with(&self, config: &CheckpointConfig) -> GitCheckpoints {
        GitCheckpoints::new(&self.state(), &self.root(), config)
    }

    pub fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        let path = self.root().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn read(&self, name: &str) -> String {
        fs::read_to_string(self.root().join(name)).unwrap()
    }

    pub fn remove(&self, name: &str) {
        fs::remove_file(self.root().join(name)).unwrap();
    }

    pub fn has(&self, name: &str) -> bool {
        self.root().join(name).symlink_metadata().is_ok()
    }

    /// The user's git, in the work tree.
    pub fn git(&self, args: &[&str]) -> String {
        user_git(&self.root(), args)
    }
}

pub fn user_git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=alice",
            "-c",
            "user.email=alice@example.com",
        ])
        // Else a commit leaves git at work in the background.
        .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Every file and folder under `dir`, with each file's size and hash.
pub fn contents(dir: &Path) -> BTreeMap<PathBuf, (u64, String)> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(at) = todo.pop() {
        for entry in fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            let meta = path.symlink_metadata().unwrap();
            if meta.is_dir() {
                out.insert(path.clone(), (0, "folder".into()));
                todo.push(path);
            } else {
                let hash = hex::encode(Sha256::digest(fs::read(&path).unwrap()));
                out.insert(path, (meta.len(), hash));
            }
        }
    }
    out
}

pub async fn take(cp: &GitCheckpoints, label: &str) -> CheckpointId {
    cp.take(label).await.unwrap().expect("a checkpoint")
}

pub fn paths(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(PathBuf::from).collect()
}

/// Run one test of the calling file again in a process of its own.
pub fn another_process(test: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([test, "--exact"]);
    cmd
}

pub fn pipe(at: &Path) {
    let made = Command::new("mkfifo").arg(at).status().unwrap();
    assert!(made.success());
}

/// The names in a folder.
pub fn names(dir: &Path) -> Vec<String> {
    let mut all: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    all.sort();
    all
}

/// A disk image of its own kind of volume, mounted in the lab's folder.
#[cfg(target_os = "macos")]
pub struct Volume(PathBuf);

#[cfg(target_os = "macos")]
impl Volume {
    /// A volume of this kind beside the lab's work tree, or nothing where
    /// this machine will not make or mount a disk image, as inside a sandbox:
    /// the test that asked then has nothing to try, and says so.
    pub fn new(lab: &Lab, kind: &str) -> Option<Self> {
        let at = lab.root().with_file_name("mounted");
        let image = lab.root().with_file_name("volume.dmg");
        fs::create_dir(&at).unwrap();
        let run = |args: &[&str], path: &Path| {
            let mut cmd = Command::new("hdiutil");
            let out = cmd.args(args).arg(path).output();
            let done = matches!(&out, Ok(out) if out.status.success());
            if !done {
                eprintln!("skipped, no {kind} volume to try: hdiutil {args:?}: {out:?}");
            }
            done
        };
        let make = [
            "create", "-quiet", "-size", "20m", "-fs", kind, "-volname", "keeltest",
        ];
        if !run(&make, &image) {
            return None;
        }
        let mount = [
            "attach",
            "-quiet",
            "-nobrowse",
            "-noautoopen",
            "-mountpoint",
            at.to_str().unwrap(),
        ];
        if !run(&mount, &image) {
            return None;
        }
        fs::create_dir(at.join("work")).unwrap();
        Some(Self(at))
    }

    pub fn root(&self) -> PathBuf {
        self.0.join("work")
    }
}

#[cfg(target_os = "macos")]
impl Drop for Volume {
    fn drop(&mut self) {
        let mut cmd = Command::new("hdiutil");
        let _ = cmd
            .args(["detach", "-quiet", "-force"])
            .arg(&self.0)
            .status();
    }
}
