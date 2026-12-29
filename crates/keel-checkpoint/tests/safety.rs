//! What a rewind must never lose or touch, with a real git.

mod common;

use common::{Lab, paths, take, user_git};
use keel_core::checkpoint::Checkpointer;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;

/// A project cloned bare into `.bare`, with `.git` a file that names it and
/// each branch in a folder of its own: a common layout for linked work trees.
#[tokio::test]
async fn a_rewind_does_not_touch_a_repository_kept_in_the_work_tree() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet", "--bare", "-b", "trunk", ".bare"]);
    lab.write(".git", "gitdir: ./.bare\n");
    lab.git(&[
        "worktree", "add", "--quiet", "--orphan", "-b", "main", "main",
    ]);
    let main = lab.root().join("main");
    let commit = |text: &str| {
        fs::write(main.join("a.txt"), text).unwrap();
        user_git(&main, &["add", "a.txt"]);
        user_git(&main, &["commit", "--quiet", "-m", text]);
        user_git(&main, &["rev-parse", "refs/heads/main"])
    };
    commit("first");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let second = commit("second");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(
        user_git(&main, &["rev-parse", "refs/heads/main"]),
        second,
        "the rewind moved the user's branch; it reports {report:?}"
    );
}

/// `.gitignore` files that ignore themselves are common: a virtual
/// environment's holds `*`, and a private one is named in `.git/info/exclude`.
#[tokio::test]
async fn files_ignored_by_an_uncopied_ignore_file_are_not_taken_for_new_ones() {
    let lab = Lab::new();
    lab.write(".gitignore", ".gitignore\n.env\n");
    lab.write(".env", "TOKEN=1");
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    // The turn rewrites the ignore file. `.env` was there all along.
    lab.write(".gitignore", "target/\n");
    let report = cp.restore(&one).await.unwrap();
    assert!(
        lab.has(".env"),
        "a file older than the checkpoint was removed: {report:?}"
    );
}

#[tokio::test]
async fn files_in_a_folder_that_could_not_be_read_are_not_taken_for_new_ones() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    lab.write("shut/old.txt", "old");
    let shut = lab.root().join("shut");
    fs::set_permissions(&shut, Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&shut).is_ok() {
        fs::set_permissions(&shut, Permissions::from_mode(0o755)).unwrap();
        return; // Run as root.
    }
    let cp = lab.checkpoints();
    let one = cp.take("one").await;
    fs::set_permissions(&shut, Permissions::from_mode(0o755)).unwrap();
    let report = cp.restore(&one.unwrap().unwrap()).await.unwrap();
    assert!(
        lab.has("shut/old.txt"),
        "a file older than the checkpoint was removed: {report:?}"
    );
}

/// The checkpoint holds the file, so a rewind owes it back.
#[tokio::test]
async fn a_copied_file_comes_back_though_the_turn_made_the_project_ignore_it() {
    let lab = Lab::new();
    lab.write("notes.md", "the user's words");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("notes.md", "overwritten");
    lab.write(".gitignore", "*.md\n");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("notes.md"), "the user's words", "{report:?}");
}

#[tokio::test]
async fn an_empty_folder_in_its_place_does_not_keep_a_file_from_coming_back() {
    let lab = Lab::new();
    lab.write("x", "a file");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.remove("x");
    fs::create_dir(lab.root().join("x")).unwrap();
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored, paths(&["x"]));
}

#[tokio::test]
async fn a_private_file_removed_by_a_rewind_comes_back_private() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("id_key", "secret");
    let key = lab.root().join("id_key");
    fs::set_permissions(&key, Permissions::from_mode(0o600)).unwrap();
    let undo = cp.restore(&one).await.unwrap().undo.unwrap();
    cp.restore(&undo).await.unwrap();
    let mode = fs::metadata(&key).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "now {mode:o}");
}

/// A folder whose files are all ignored is not itself ignored.
#[tokio::test]
async fn a_new_file_in_a_folder_of_ignored_ones_is_removed() {
    let lab = Lab::new();
    lab.write(".gitignore", "*.log\nbuild/\n");
    lab.write("dir/x.log", "x");
    lab.write("build/out", "o");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("dir/made.txt", "m");
    lab.write("build/more", "o");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.removed, paths(&["dir/made.txt"]));
    assert!(report.skipped.is_empty(), "{report:?}");
    assert!(lab.has("dir/x.log") && lab.has("build/more"));
}

/// The rule the turn added hides its file from the copy just before, so the
/// file cannot go; the answer says so.
#[tokio::test]
async fn a_new_file_the_turn_hid_by_a_rule_of_its_own_is_named() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write(".gitignore", "hidden.txt\nout/\n");
    lab.write("hidden.txt", "h");
    lab.write("out/1", "1");
    lab.write("out/2", "2");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.removed, paths(&[".gitignore"]));
    assert_eq!(report.skipped, paths(&["hidden.txt", "out/"]));
}

/// Ignored files can appear without the work tree counting as changed. The
/// checkpoint given again stands for the later moment too.
#[tokio::test]
async fn an_ignored_file_made_between_two_equal_checkpoints_is_remembered() {
    let lab = Lab::new();
    lab.write(".gitignore", ".gitignore\n.env\n");
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write(".env", "TOKEN=1");
    assert_eq!(take(&cp, "two").await, one);
    lab.remove(".gitignore");
    let report = cp.restore(&one).await.unwrap();
    assert!(lab.has(".env"), "{report:?}");
}

#[tokio::test]
async fn a_folder_that_became_a_repository_is_not_written_into() {
    let lab = Lab::new();
    lab.write("store/config", "ours\n");
    lab.write("store/notes", "ours\n");
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    fs::remove_dir_all(lab.root().join("store")).unwrap();
    lab.git(&["init", "--quiet", "--bare", "store"]);
    lab.write("a.txt", "b");
    let before = common::contents(&lab.root().join("store"));
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(common::contents(&lab.root().join("store")), before);
    assert_eq!(report.restored, paths(&["a.txt"]));
    assert_eq!(
        report.skipped,
        paths(&["store/", "store/config", "store/notes"])
    );
}

#[tokio::test]
async fn a_repositorys_own_files_are_never_checkpointed() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet", "--bare"]);
    assert_eq!(lab.checkpoints().take("one").await, Ok(None));
    assert!(!lab.state().exists());

    let lab = Lab::new();
    let store = lab.root().join("store");
    fs::create_dir(lab.root().join("w")).unwrap();
    let separate = format!("--separate-git-dir={}", store.display());
    user_git(&lab.root().join("w"), &["init", "--quiet", &separate]);
    lab.write("w/a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let held = user_git(cp.repo(), &["ls-tree", "-r", "--name-only", &one.0]);
    assert_eq!(held, "", "neither the repository nor its work tree");
}

#[tokio::test]
async fn private_files_and_folders_a_turn_deleted_come_back_private() {
    let lab = Lab::new();
    lab.write("keys/id", "secret");
    lab.write("open/a", "a");
    lab.write("open/b", "b");
    lab.write("shut/c", "c");
    let set = |name: &str, mode| {
        fs::set_permissions(lab.root().join(name), Permissions::from_mode(mode)).unwrap();
    };
    let mode = |name: &str| {
        let m = fs::metadata(lab.root().join(name)).unwrap();
        m.permissions().mode() & 0o777
    };
    set("keys/id", 0o600);
    set("keys", 0o700);
    set("shut", 0o555);
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    set("shut", 0o755);
    for name in ["keys", "open", "shut"] {
        fs::remove_dir_all(lab.root().join(name)).unwrap();
    }
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored.len(), 4, "{report:?}");
    assert_eq!((mode("keys/id"), mode("keys")), (0o600, 0o700));
    assert_eq!((mode("open/a"), mode("open")), (0o644, 0o755));
    assert_eq!(mode("shut"), 0o555);
    set("shut", 0o755);
}
