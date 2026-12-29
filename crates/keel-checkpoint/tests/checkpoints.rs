//! Taking, listing and comparing checkpoints, with a real git.

mod common;

use common::{Lab, contents, take, user_git};
use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::{CheckpointError, Checkpointer};
use keel_core::config::CheckpointConfig;
use keel_core::ids::CheckpointId;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[tokio::test]
async fn nothing_is_made_before_the_first_take() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let id = CheckpointId("0".repeat(40));
    assert!(cp.list().await.unwrap().is_empty());
    assert!(cp.diff(&id, None).await.is_err());
    assert!(cp.restore(&id).await.is_err());
    assert!(!lab.state().exists());

    take(&cp, "one").await;
    assert!(cp.repo().join("HEAD").exists());
    assert_eq!(
        fs::metadata(cp.repo()).unwrap().permissions().mode() & 0o777,
        0o700,
        "the copies are for this user only"
    );
}

#[tokio::test]
async fn off_or_too_many_files_gives_none() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    lab.write("b.txt", "b");
    lab.write("built/c.txt", "c");
    lab.write(".gitignore", "built/\n");
    let off = CheckpointConfig {
        enabled: false,
        ..CheckpointConfig::default()
    };
    assert_eq!(lab.with(&off).take("one").await, Ok(None));
    assert!(!lab.state().exists());

    let config = |max_files| CheckpointConfig {
        max_files,
        ..CheckpointConfig::default()
    };
    assert_eq!(lab.with(&config(2)).take("one").await, Ok(None));
    assert!(lab.with(&config(2)).list().await.unwrap().is_empty());
    let id = lab.with(&config(3)).take("one").await.unwrap();
    assert!(id.is_some(), "an ignored file does not count");
}

#[tokio::test]
async fn an_unchanged_tree_gives_the_same_checkpoint() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    assert_eq!(take(&cp, "two").await, one);
    // Another session on the same folder agrees.
    assert_eq!(take(&lab.checkpoints(), "three").await, one);
    // Written again with the same bytes is unchanged too.
    lab.write("a.txt", "a");
    assert_eq!(take(&cp, "four").await, one);
    assert_eq!(cp.list().await.unwrap(), [(one.clone(), "one".to_string())]);

    lab.write("a.txt", "b");
    assert_ne!(take(&cp, "five").await, one);
}

#[tokio::test]
async fn an_empty_folder_can_be_checkpointed() {
    let lab = Lab::new();
    let cp = lab.checkpoints();
    let empty = take(&cp, "empty").await;
    lab.write("deep/er/a.txt", "a");
    let report = cp.restore(&empty).await.unwrap();
    assert_eq!(report.removed, common::paths(&["deep/er/a.txt"]));
    assert!(lab.root().exists(), "the root itself stays");
    assert!(!lab.has("deep"));
}

#[tokio::test]
async fn list_is_oldest_first_and_keeps_labels_as_given() {
    let lab = Lab::new();
    let cp = lab.checkpoints();
    let labels = ["first", "", "two\nlines \u{e9}\n\n", "# last"];
    let mut taken = Vec::new();
    for (n, label) in labels.iter().enumerate() {
        lab.write("a.txt", n.to_string());
        taken.push((take(&cp, label).await, label.to_string()));
    }
    assert_eq!(cp.list().await.unwrap(), taken);
}

#[tokio::test]
async fn an_id_that_was_never_taken_is_not_found() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let tree = user_git(cp.repo(), &["rev-parse", &format!("{one}^{{tree}}")]);

    let other = Lab::new();
    other.write("b.txt", "b");
    let theirs = take(&other.checkpoints(), "theirs").await;

    for id in [
        "".to_string(),
        "HEAD".into(),
        "refs/keel/checkpoints".into(),
        "--all".into(),
        "0".repeat(40),
        one.0[..12].to_string(),
        tree.trim().to_string(),
        theirs.0,
    ] {
        let id = CheckpointId(id);
        let missing = CheckpointError::NotFound(id.0.clone());
        assert_eq!(cp.restore(&id).await, Err(missing.clone()));
        assert_eq!(cp.diff(&id, None).await, Err(missing.clone()));
        assert_eq!(cp.diff(&one, Some(&id)).await, Err(missing));
    }
    assert_eq!(cp.list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn diff_shows_a_summary_and_then_the_changes() {
    let lab = Lab::new();
    lab.write("a.txt", "old line\n");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("a.txt", "new line\n");
    lab.write("caf\u{e9}.txt", "made\n");
    let two = take(&cp, "two").await;
    lab.write("a.txt", "newest line\n");

    let between = cp.diff(&one, Some(&two)).await.unwrap();
    let summary = between.find("2 files changed").expect(&between);
    let patch = between.find("diff --git").expect(&between);
    assert!(summary < patch, "{between}");
    assert!(
        between.contains("-old line\n+new line\n") && between.contains("+++ b/caf\u{e9}.txt"),
        "{between}"
    );

    let now = cp.diff(&two, None).await.unwrap();
    assert!(now.contains("-new line\n+newest line\n"), "{now}");
    assert_eq!(cp.list().await.unwrap().len(), 2, "it made no checkpoint");
    assert_eq!(cp.diff(&two, Some(&two)).await.unwrap(), "");
}

#[tokio::test]
async fn takes_at_once_leave_a_sound_repository() {
    let lab = Lab::new();
    for n in 0..50 {
        lab.write(&format!("d{}/f{n}.txt", n % 5), n.to_string());
    }
    let (a, b) = (lab.checkpoints(), lab.checkpoints());
    let (one, two) = tokio::join!(a.take("a"), b.take("b"));
    let (one, two) = (one.unwrap().unwrap(), two.unwrap().unwrap());
    assert_eq!(one, two, "the second found nothing changed");

    lab.write("d0/f0.txt", "changed");
    let (three, back) = tokio::join!(a.take("c"), b.restore(&one));
    three.unwrap();
    back.unwrap();
    assert_eq!(lab.read("d0/f0.txt"), "0");
    user_git(a.repo(), &["fsck", "--strict", "--full"]);
}

#[tokio::test]
async fn a_lock_or_an_index_spoiled_by_a_crash_does_not_stop_the_next_take() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    fs::write(cp.repo().join("index.lock"), "").unwrap();
    fs::write(cp.repo().join("index"), "not an index").unwrap();
    assert_eq!(take(&cp, "two").await, one);
    lab.write("a.txt", "b");
    fs::write(cp.repo().join("refs/keel/checkpoints.lock"), "").unwrap();
    assert_ne!(take(&cp, "three").await, one);
}

#[tokio::test]
async fn a_file_that_cannot_be_read_is_left_out() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    lab.write("b.txt", "b");
    let cp = lab.checkpoints();
    let set = |mode| {
        let path = lab.root().join("b.txt");
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    set(0o000);
    if fs::read(lab.root().join("b.txt")).is_ok() {
        return; // Run as root, who can read everything.
    }
    let one = take(&cp, "one").await;
    set(0o644);
    let two = take(&cp, "two").await;
    // And one that git already knows.
    set(0o000);
    lab.write("a.txt", "changed");
    take(&cp, "three").await;
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored, common::paths(&["a.txt"]));
    assert!(report.removed.is_empty(), "b.txt was there all along");
    set(0o644);
    assert_eq!(lab.read("b.txt"), "b");
    assert_ne!(one, two);
}

#[tokio::test]
async fn the_state_folder_inside_the_work_tree_is_never_copied() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    lab.write(".local/keel/sessions/log.jsonl", "one\n");
    let state = lab.root().join(".local/keel");
    let cp = GitCheckpoints::new(&state, &lab.root(), &CheckpointConfig::default());
    let one = take(&cp, "one").await;
    assert_eq!(
        take(&cp, "again").await,
        one,
        "its own copies are no change"
    );
    lab.write("a.txt", "b");
    lab.write(".local/keel/sessions/log.jsonl", "one\ntwo\n");
    cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("a.txt"), "a");
    assert_eq!(lab.read(".local/keel/sessions/log.jsonl"), "one\ntwo\n");
}

#[tokio::test]
async fn the_users_repository_is_untouched() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet", "-b", "main"]);
    lab.write("kept.txt", "committed\n");
    lab.write("staged.txt", "committed\n");
    lab.git(&["add", "."]);
    lab.git(&["commit", "--quiet", "-m", "first"]);
    lab.write("kept.txt", "stashed\n");
    lab.git(&["stash", "push", "--quiet", "-m", "work in progress"]);
    lab.write("staged.txt", "staged\n");
    lab.git(&["add", "staged.txt"]);
    lab.write("staged.txt", "staged, then changed\n");
    lab.write("untracked.txt", "new\n");
    // A hook and settings that would show if git ever used them.
    let hook = lab.root().join(".git/hooks/post-index-change");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\ntouch \"$GIT_DIR/hook-ran\"\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    lab.git(&["config", "core.autocrlf", "true"]);

    let git = |args: &[&str]| lab.git(&[&["--no-optional-locks"], args].concat());
    let look = || {
        (
            git(&["rev-parse", "HEAD"]),
            git(&["symbolic-ref", "HEAD"]),
            git(&["status", "--porcelain=v2", "--branch"]),
            git(&["stash", "list"]),
            git(&["for-each-ref"]),
            git(&["ls-files", "--stage"]),
            contents(&lab.root().join(".git")),
        )
    };
    let before = look();

    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    assert_eq!(look(), before, "after take");
    lab.write("staged.txt", "a turn's work\n");
    lab.write("made/by/turn.txt", "x\n");
    lab.remove("kept.txt");
    cp.diff(&one, None).await.unwrap();
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored.len(), 2);
    assert_eq!(look(), before, "after restore");
    assert_eq!(lab.read("staged.txt"), "staged, then changed\n");
}

#[tokio::test]
async fn an_unchanged_folder_of_a_project_without_ignore_rules_gives_the_same_id() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet", "--template="]);
    lab.write("pkg/a.txt", "a");
    let cp = GitCheckpoints::new(
        &lab.state(),
        &lab.root().join("pkg"),
        &CheckpointConfig::default(),
    );
    let one = take(&cp, "one").await;
    assert_eq!(take(&cp, "two").await, one);
}

/// macOS keeps a decomposed name as it was made, and git prints it composed.
#[tokio::test]
async fn a_folder_with_a_decomposed_name_inside_a_project_is_covered() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write("cafe\u{301}/a.txt", "a");
    let cp = GitCheckpoints::new(
        &lab.state(),
        &lab.root().join("cafe\u{301}"),
        &CheckpointConfig::default(),
    );
    let one = take(&cp, "one").await;
    let held = user_git(cp.repo(), &["ls-tree", "-r", "--name-only", &one.0]);
    assert_eq!(held, "a.txt\n");
}

#[tokio::test]
async fn a_folder_named_in_another_case_inside_a_project_is_covered() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write("pkg/a.txt", "a");
    let other = lab.root().join("PKG");
    if !other.exists() {
        return; // Here names differ by case.
    }
    let cp = GitCheckpoints::new(&lab.state(), &other, &CheckpointConfig::default());
    let one = take(&cp, "one").await;
    let held = user_git(cp.repo(), &["ls-tree", "-r", "--name-only", &one.0]);
    assert_eq!(held, "a.txt\n");
}

#[tokio::test]
async fn the_projects_attributes_do_not_hide_a_change_from_the_diff() {
    let lab = Lab::new();
    lab.write(".gitattributes", "* -diff\n");
    lab.write("a.sh", "echo old\n");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("a.sh", "echo new\n");
    let diff = cp.diff(&one, None).await.unwrap();
    assert!(diff.contains("+echo new"), "{diff}");
}

#[tokio::test]
async fn too_much_in_all_gives_none_and_is_remembered() {
    let lab = Lab::new();
    lab.write("a.bin", vec![1; 700 * 1024]);
    lab.write("b.bin", vec![2; 700 * 1024]);
    let config = CheckpointConfig {
        max_total_mb: 1,
        ..CheckpointConfig::default()
    };
    let cp = lab.with(&config);
    assert_eq!(cp.take("one").await, Ok(None));
    // It would fit now, but nobody looks again: looking is what costs.
    lab.remove("b.bin");
    assert_eq!(cp.take("two").await, Ok(None));
    assert_eq!(lab.with(&config).take("three").await, Ok(None));
    assert!(lab.checkpoints().take("four").await.unwrap().is_some());
}

#[tokio::test]
async fn diff_says_what_it_could_not_compare() {
    let lab = Lab::new();
    lab.write("a.txt", "a\n");
    lab.write("old.bin", vec![0; 1024 * 1024 + 1]);
    let config = CheckpointConfig {
        max_file_mb: 1,
        ..CheckpointConfig::default()
    };
    let cp = lab.with(&config);
    let one = take(&cp, "one").await;
    assert_eq!(cp.diff(&one, None).await.unwrap(), "");
    lab.write("a.txt", "b\n");
    lab.write("new.bin", vec![0; 1024 * 1024 + 1]);
    let diff = cp.diff(&one, None).await.unwrap();
    assert!(diff.starts_with("Not compared: new.bin\n\n"), "{diff}");
    assert!(diff.contains("+b\n"), "{diff}");
}

#[tokio::test]
async fn a_ref_a_crash_left_empty_starts_a_new_chain() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    take(&cp, "one").await;
    fs::write(cp.repo().join("refs/keel/checkpoints"), "").unwrap();
    assert!(cp.list().await.unwrap().is_empty());
    let two = take(&cp, "two").await;
    assert_eq!(cp.list().await.unwrap(), [(two, "two".to_string())]);
}

#[tokio::test]
async fn a_pipe_in_place_of_the_private_rules_is_named_and_does_not_hang() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write("a.txt", "a");
    let rules = lab.root().join(".git/info/exclude");
    fs::create_dir_all(rules.parent().unwrap()).unwrap();
    let _ = fs::remove_file(&rules);
    let made = Command::new("mkfifo").arg(&rules).status().unwrap();
    assert!(made.success());
    let said = lab.checkpoints().take("one").await.unwrap_err().to_string();
    assert!(said.contains(".git/info/exclude"), "{said}");
}
