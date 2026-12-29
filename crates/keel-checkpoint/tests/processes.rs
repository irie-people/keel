//! keel beside other processes: a second keel, and a git hook that runs it.

mod common;

use common::{Lab, another_process, contents, take, user_git};
use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::Checkpointer;
use keel_core::config::CheckpointConfig;
use std::fs::File;
use std::sync::mpsc;
use std::time::Duration;

/// Another keel holds the lock. The caller gives up, and keel must still end.
#[test]
fn a_take_that_waits_for_the_lock_does_not_keep_the_process_from_ending() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(take(&cp, "one"));
    let held = lock_of(&cp);
    held.lock().unwrap();
    let (done, ended) = mpsc::channel();
    let end = std::thread::spawn(move || {
        let gave_up = runtime.block_on(async {
            tokio::time::pause();
            tokio::time::timeout(Duration::from_secs(1), cp.take("two"))
                .await
                .is_err()
        });
        drop(runtime);
        let _ = done.send(gave_up);
    });
    // Only a fault makes this wait.
    let gave_up = ended.recv_timeout(Duration::from_secs(20));
    drop(held);
    end.join().unwrap();
    assert_eq!(gave_up, Ok(true), "it did not end while the lock was held");
}

#[tokio::test]
async fn the_wait_for_another_session_comes_to_an_end() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    take(&cp, "one").await;
    let held = lock_of(&cp);
    held.lock().unwrap();
    tokio::time::pause();
    let before = tokio::time::Instant::now();
    let said = cp.take("two").await.unwrap_err().to_string();
    assert!(said.contains("another session"), "{said}");
    let waited = before.elapsed().as_secs();
    assert!((30..32).contains(&waited), "{waited}");
}

#[allow(clippy::unwrap_used)]
fn lock_of(cp: &GitCheckpoints) -> File {
    let lock = cp.repo().join("keel.lock");
    File::options().write(true).open(lock).unwrap()
}

/// keel may run inside a git hook, where these name the user's repository.
#[tokio::test]
async fn inherited_git_variables_do_not_reach_the_users_repository() {
    const INSIDE: &str = "KEEL_TEST_INSIDE_A_HOOK";
    if std::env::var_os(INSIDE).is_some() {
        let lab = Lab::new();
        lab.write("a.txt", "a");
        let cp = lab.checkpoints();
        let one = take(&cp, "one").await;
        lab.write("a.txt", "b");
        cp.restore(&one).await.unwrap();
        assert_eq!(lab.read("a.txt"), "a");
        return;
    }
    let users = Lab::new();
    users.git(&["init", "--quiet", "-b", "main"]);
    users.write("kept.txt", "k");
    users.git(&["add", "."]);
    users.git(&["commit", "--quiet", "-m", "first"]);
    let before = contents(&users.root());
    let git = users.root().join(".git");
    let out = another_process("inherited_git_variables_do_not_reach_the_users_repository")
        .env(INSIDE, "1")
        .env("GIT_DIR", &git)
        .env("GIT_WORK_TREE", users.root())
        .env("GIT_INDEX_FILE", git.join("index"))
        .env("GIT_OBJECT_DIRECTORY", git.join("objects"))
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.excludesFile")
        .env("GIT_CONFIG_VALUE_0", users.root().join("kept.txt"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("1 passed"), "{said}");
    assert!(contents(&users.root()) == before, "something changed");
}

#[tokio::test]
async fn two_processes_share_one_repository() {
    const STATE: &str = "KEEL_TEST_STATE";
    const ROOT: &str = "KEEL_TEST_ROOT";
    let config = CheckpointConfig::default();
    if let (Some(state), Some(root)) = (std::env::var_os(STATE), std::env::var_os(ROOT)) {
        let cp = GitCheckpoints::new(state.as_ref(), root.as_ref(), &config);
        take(&cp, "theirs").await;
        return;
    }
    let lab = Lab::new();
    for n in 0..200 {
        lab.write(&format!("d{}/{n}.txt", n % 9), n.to_string());
    }
    let others: Vec<_> = (0..3)
        .map(|_| {
            another_process("two_processes_share_one_repository")
                .env(STATE, lab.state())
                .env(ROOT, lab.root())
                .spawn()
                .unwrap()
        })
        .collect();
    let cp = lab.checkpoints();
    take(&cp, "ours").await;
    for mut other in others {
        assert!(other.wait().unwrap().success());
    }
    assert_eq!(cp.list().await.unwrap().len(), 1, "all saw the same files");
    user_git(cp.repo(), &["fsck", "--strict", "--full"]);
}
