//! A turn, or a program it left running, that tries to lead a rewind out of the
//! project.
// clippy.toml lets test functions unwrap, not the helpers they share.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Lab, names, take};
use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::Checkpointer;
use keel_core::config::CheckpointConfig;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Puts a link to another folder in place of `d` and takes it away again, as
/// fast as it can, until it is dropped.
struct Swapper {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Swapper {
    fn new(d: PathBuf, outside: &Path) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (link, aside) = (
            d.parent().unwrap().with_file_name("link"),
            d.parent().unwrap().with_file_name("aside"),
        );
        let _ = fs::remove_file(&link);
        symlink(outside, &link).unwrap();
        let until = stop.clone();
        let thread = std::thread::spawn(move || {
            for n in 0.. {
                if until.load(Ordering::Relaxed) {
                    break;
                }
                let aside = aside.with_extension(n.to_string());
                let _ = fs::rename(&d, &aside);
                let _ = fs::rename(&link, &d);
                let _ = fs::rename(&d, &link);
                let _ = fs::rename(&aside, &d);
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Swapper {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

/// The files to remove have namesakes behind the link.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_swapped_for_a_link_during_a_remove_costs_nothing_outside() {
    let lab = Lab::new();
    lab.write("d/kept", "k");
    let outside = lab.root().with_file_name("outside");
    fs::create_dir(&outside).unwrap();
    for n in 0..500 {
        fs::write(outside.join(n.to_string()), "the user's").unwrap();
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    for _ in 0..8 {
        for n in 0..500 {
            lab.write(&format!("d/{n}"), "made by the turn");
        }
        let swapper = Swapper::new(lab.root().join("d"), &outside);
        let _ = cp.restore(&one).await;
        drop(swapper);
        assert_eq!(names(&outside).len(), 500);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_swapped_for_a_link_while_folders_are_made_gets_none_outside() {
    let lab = Lab::new();
    for n in 0..400 {
        lab.write(&format!("d/{n}/deep/file"), "x");
    }
    let outside = lab.root().with_file_name("outside");
    fs::create_dir(&outside).unwrap();
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    for _ in 0..8 {
        let _ = fs::remove_dir_all(lab.root().join("d"));
        fs::create_dir(lab.root().join("d")).unwrap();
        let swapper = Swapper::new(lab.root().join("d"), &outside);
        let _ = cp.restore(&one).await;
        drop(swapper);
        assert_eq!(names(&outside), [""; 0]);
    }
}

/// The copy is read by the same road: a link must not bring in what is not the
/// project's.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_swapped_for_a_link_during_a_take_brings_nothing_in() {
    let lab = Lab::new();
    let outside = lab.root().with_file_name("outside");
    fs::create_dir(&outside).unwrap();
    for n in 0..300 {
        lab.write(&format!("d/{n}"), "ours");
        fs::write(outside.join(n.to_string()), "SECRET").unwrap();
    }
    let cp = lab.checkpoints();
    take(&cp, "one").await;
    for round in 0..8 {
        for n in 0..300 {
            lab.write(&format!("d/{n}"), format!("ours {round}"));
        }
        let swapper = Swapper::new(lab.root().join("d"), &outside);
        let _ = cp.take("while it swaps").await;
        drop(swapper);
        let all = common::user_git(cp.repo(), &["cat-file", "--batch-all-objects", "--batch"]);
        assert!(all.contains("ours") && !all.contains("SECRET"));
    }
}

/// Links in place of the files keel writes in its own repository, which lies
/// in the project here.
#[tokio::test]
async fn a_link_in_keels_own_folder_is_not_written_through() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let config = CheckpointConfig::default();
    let cp = GitCheckpoints::new(&lab.root().join("state"), &lab.root(), &config);
    take(&cp, "one").await;
    let victim = lab.root().with_file_name("victim");
    fs::write(&victim, "the user's own").unwrap();
    for name in [
        "config",
        "info/exclude",
        "info/attributes",
        "known",
        "marks",
        "index",
    ] {
        let at = cp.repo().join(name);
        let _ = fs::remove_file(&at);
        symlink(&victim, &at).unwrap();
    }
    lab.write("a.txt", "b");
    take(&cp, "two").await;
    assert_eq!(fs::read_to_string(&victim).unwrap(), "the user's own");
    fs::remove_file(cp.repo().join("keel.lock")).unwrap();
    let new = lab.root().with_file_name("new");
    symlink(&new, cp.repo().join("keel.lock")).unwrap();
    assert!(cp.take("three").await.is_err());
    assert!(!new.exists());
}
