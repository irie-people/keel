//! Files a turn can make to stop a copy or the way back.
// clippy.toml lets test functions unwrap, not the helpers they share.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Lab, names, paths, pipe, take, user_git};
use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::Checkpointer;
use keel_core::config::CheckpointConfig;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn tree(cp: &GitCheckpoints, id: &str) -> Vec<String> {
    let said = user_git(cp.repo(), &["ls-tree", "-r", "--name-only", id]);
    said.lines().map(String::from).collect()
}

/// Opened to be read, it would wait for the pipe's other end.
#[tokio::test]
async fn a_pipe_in_place_of_a_folders_rules_only_sets_that_folder_apart() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    lab.write("odd [x]/deep/b.txt", "b");
    lab.write(".gitignore", "skipped/\n");
    lab.write("skipped/x", "x");
    pipe(&lab.root().join("odd [x]/deep/.gitignore"));
    pipe(&lab.root().join("skipped/.gitignore"));
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    assert_eq!(tree(&cp, &one.0), [".gitignore", "a.txt"]);
}

#[tokio::test]
async fn a_turn_that_makes_the_rules_unreadable_can_be_undone() {
    for how in ["pipe", "shut"] {
        let lab = Lab::new();
        lab.write(".gitignore", ".env\n");
        lab.write(".env", "TOKEN=1");
        lab.write("a.txt", "a");
        lab.write("d/b.txt", "b");
        let cp = lab.checkpoints();
        let one = take(&cp, "one").await;
        lab.remove(".gitignore");
        let rules = lab.root().join(".gitignore");
        if how == "pipe" {
            pipe(&rules);
        } else {
            fs::write(&rules, "").unwrap();
            fs::set_permissions(&rules, Permissions::from_mode(0o000)).unwrap();
        }
        lab.write("a.txt", "changed");
        lab.remove("d/b.txt");
        lab.write("made", "m");
        assert!(cp.take("two").await.is_err(), "what is ignored?");
        let report = cp.restore(&one).await.unwrap();
        assert_eq!(lab.read("a.txt"), "a", "{report:?}");
        assert_eq!(lab.read("d/b.txt"), "b");
        assert_eq!(lab.read(".env"), "TOKEN=1");
        // No rule says that it may be copied, so it stays and is named.
        assert_eq!(lab.read("made"), "m");
        assert!(report.skipped.contains(&"made".into()), "{report:?}");
        assert!(report.skipped.contains(&".gitignore".into()));
        assert!(!tree(&cp, &report.undo.unwrap().0).contains(&".env".into()));
    }
}

#[tokio::test]
async fn no_attributes_file_is_ever_read_wherever_it_lies() {
    let lab = Lab::new();
    lab.write("sub/a.txt", "a\r\n");
    lab.write(
        "bad/.gitattributes",
        "!x y\n[attr]\n\u{1} \u{2} =\n* ident filter=x\n",
    );
    lab.write("bad/$Id$.txt", "$Id$\r\n");
    pipe(&lab.root().join("sub/.gitattributes"));
    fs::create_dir(lab.root().join(".gitattributes")).unwrap();
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("sub/a.txt", "b");
    lab.write("bad/$Id$.txt", "c");
    let diff = cp.diff(&one, None).await.unwrap();
    assert!(diff.contains("+c"), "{diff}");
    cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("sub/a.txt"), "a\r\n");
    assert_eq!(lab.read("bad/$Id$.txt"), "$Id$\r\n");
}

#[tokio::test]
async fn a_pipe_made_since_is_named_and_an_older_one_is_not() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    pipe(&lab.root().join("old"));
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    fs::create_dir(lab.root().join("d")).unwrap();
    pipe(&lab.root().join("d/new"));
    lab.write("a.txt", "b");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.skipped, paths(&["d/new"]));
    assert_eq!(lab.read("a.txt"), "a");
}

#[tokio::test]
async fn other_repositories_are_known_by_name_at_any_depth() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    for name in [".svn", "sub/.jj", "sub/deep/.HG", "_darcs"] {
        lab.write(&format!("{name}/state"), "before");
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    assert_eq!(tree(&cp, &one.0), ["a.txt"]);
    lab.write(".svn/state", "after");
    lab.write("sub/.jj/new", "after");
    let report = cp.restore(&one).await.unwrap();
    assert!(report.skipped.is_empty() && report.removed.is_empty());
    assert_eq!(lab.read(".svn/state"), "after");
    // Nor is one that the turn made written into.
    lab.write("x/b.txt", "b");
    let two = take(&cp, "two").await;
    fs::rename(lab.root().join("x"), lab.root().join("y")).unwrap();
    lab.write(".bzr/new", "n");
    let report = cp.restore(&two).await.unwrap();
    assert_eq!(lab.read("x/b.txt"), "b");
    assert_eq!(report.skipped, paths(&[".bzr"]));
}

#[tokio::test]
async fn a_diff_does_not_copy_what_was_ignored_either() {
    let lab = Lab::new();
    lab.write(".gitignore", "*.key\n");
    lab.write("my.key", "PRIVATE");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write(".gitignore", "");
    cp.diff(&one, None).await.unwrap();
    let all = user_git(cp.repo(), &["cat-file", "--batch-all-objects", "--batch"]);
    assert!(!all.contains("PRIVATE"));
}

#[tokio::test]
async fn empty_folders_that_made_way_come_back_with_their_permissions() {
    let lab = Lab::new();
    lab.write("x", "a file");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.remove("x");
    for inner in ["x/a/b", "x/c"] {
        fs::create_dir_all(lab.root().join(inner)).unwrap();
    }
    let private = lab.root().join("x/a");
    fs::set_permissions(&private, Permissions::from_mode(0o700)).unwrap();
    let undo = cp.restore(&one).await.unwrap().undo.unwrap();
    assert_eq!(lab.read("x"), "a file");
    let report = cp.restore(&undo).await.unwrap();
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(names(&lab.root().join("x")), ["a", "c"]);
    assert!(lab.root().join("x/a/b").is_dir());
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&private), 0o700);
    assert_eq!(mode(&lab.root().join("x/c")), 0o755);
}

/// A link of this name git takes into no tree.
#[tokio::test]
async fn a_name_git_refuses_does_not_stop_a_rewind() {
    let lab = Lab::new();
    lab.write(".gitmodules", "");
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.remove(".gitmodules");
    std::os::unix::fs::symlink("a.txt", lab.root().join(".gitmodules")).unwrap();
    lab.write("a.txt", "b");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("a.txt"), "a");
    assert_eq!(report.skipped, paths(&[".gitmodules"]));
}

const COMPOSED: &str = "caf\u{e9}";
const DECOMPOSED: &str = "cafe\u{301}";

/// Files whose names differ only in their Unicode form, or one that changed it.
/// Which of the two it is depends on the volume.
async fn names_in_two_forms(state: &Path, root: &Path) {
    let read = |n: &str| fs::read_to_string(root.join(n)).unwrap();
    fs::write(root.join(COMPOSED), "one").unwrap();
    let are_one = root.join(DECOMPOSED).exists();
    if !are_one {
        fs::write(root.join(DECOMPOSED), "two").unwrap();
    }
    fs::create_dir(root.join(format!("{DECOMPOSED}.d"))).unwrap();
    fs::write(root.join(format!("{DECOMPOSED}.d/f")), "in").unwrap();
    let cp = GitCheckpoints::new(state, root, &CheckpointConfig::default());
    let one = take(&cp, "one").await;
    fs::remove_file(root.join(COMPOSED)).unwrap();
    fs::write(root.join(DECOMPOSED), "changed").unwrap();
    fs::remove_dir_all(root.join(format!("{DECOMPOSED}.d"))).unwrap();
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(read(COMPOSED), "one", "{report:?}");
    assert_eq!(read(DECOMPOSED), if are_one { "one" } else { "two" });
    assert_eq!(read(&format!("{COMPOSED}.d/f")), "in");
    assert!(report.skipped.is_empty(), "{report:?}");
    cp.restore(&report.undo.unwrap()).await.unwrap();
    assert_eq!(read(DECOMPOSED), "changed");
    assert!(are_one || !root.join(COMPOSED).exists());
}

#[tokio::test]
async fn names_that_differ_only_in_their_unicode_form_are_not_mixed_up() {
    let lab = Lab::new();
    names_in_two_forms(&lab.state(), &lab.root()).await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn the_same_on_volumes_of_other_kinds() {
    for kind in ["Case-sensitive APFS", "HFS+"] {
        let lab = Lab::new();
        let Some(volume) = common::Volume::new(&lab, kind) else {
            continue;
        };
        names_in_two_forms(&lab.state(), &volume.root()).await;
    }
}

/// Folders, files and a rule that differ only in case, on a volume that tells
/// them apart, while the one with keel's state does not.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn folders_and_rules_that_differ_only_in_case_are_kept_apart() {
    let lab = Lab::new();
    let Some(volume) = common::Volume::new(&lab, "Case-sensitive APFS") else {
        return;
    };
    let root = volume.root();
    let files = ["src/Mod", "src/mod", "SRC/mod", "Src/MOD"];
    for file in files {
        fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
        fs::write(root.join(file), file).unwrap();
    }
    fs::write(root.join(".gitignore"), "secret\n").unwrap();
    fs::write(root.join("secret"), "s").unwrap();
    fs::write(root.join("Secret"), "no secret").unwrap();
    let cp = GitCheckpoints::new(&lab.state(), &root, &CheckpointConfig::default());
    let one = take(&cp, "one").await;
    for file in files {
        fs::write(root.join(file), "x").unwrap();
    }
    fs::remove_file(root.join("Secret")).unwrap();
    let report = cp.restore(&one).await.unwrap();
    for file in files {
        assert_eq!(fs::read_to_string(root.join(file)).unwrap(), file);
    }
    assert_eq!(
        fs::read_to_string(root.join("Secret")).unwrap(),
        "no secret"
    );
    assert!(report.skipped.is_empty(), "{report:?}");
    assert!(!tree(&cp, &one.0).contains(&"secret".into()));
}

/// HFS+ drops some characters from a name before it compares it, so that a
/// folder of another name is its `.git`.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_repository_that_only_the_volume_knows_for_one_is_left_out() {
    let lab = Lab::new();
    let Some(volume) = common::Volume::new(&lab, "HFS+") else {
        return;
    };
    let write = |path: &str, text: &str| {
        let path = volume.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write("k", "k");
    write(".g\u{200c}it/config", "x");
    write("sub/f", "f");
    write("sub/.gi\u{200d}t/config", "x");
    assert!(volume.root().join("sub/.git").is_dir());
    let cp = GitCheckpoints::new(&lab.state(), &volume.root(), &CheckpointConfig::default());
    let one = take(&cp, "one").await;
    assert_eq!(tree(&cp, &one.0), ["k"]);
}
