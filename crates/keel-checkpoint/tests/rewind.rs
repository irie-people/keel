//! Putting a work tree back, with a real git.

mod common;

use common::{Lab, paths, take, user_git};
use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::Checkpointer;
use keel_core::config::CheckpointConfig;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

fn small() -> CheckpointConfig {
    CheckpointConfig {
        max_file_mb: 1,
        ..CheckpointConfig::default()
    }
}

fn big(fill: u8) -> Vec<u8> {
    vec![fill; 1024 * 1024 + 1]
}

#[tokio::test]
async fn files_come_back_go_and_return_and_the_rewind_can_be_undone() {
    // Nothing here is a git repository.
    let lab = Lab::new();
    lab.write("changed.txt", "before");
    lab.write("dir/deleted.txt", "here");
    lab.write("same.txt", "same");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;

    lab.write("changed.txt", "after!");
    fs::remove_dir_all(lab.root().join("dir")).unwrap();
    lab.write("new/deep/made.txt", "made");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored, paths(&["changed.txt", "dir/deleted.txt"]));
    assert_eq!(report.removed, paths(&["new/deep/made.txt"]));
    assert_eq!(lab.read("changed.txt"), "before");
    assert_eq!(lab.read("dir/deleted.txt"), "here");
    assert!(!lab.has("new"), "a folder left empty goes too");

    let back = cp.restore(&report.undo.unwrap()).await.unwrap();
    assert_eq!(back.removed, paths(&["dir/deleted.txt"]));
    assert_eq!(lab.read("changed.txt"), "after!");
    assert_eq!(lab.read("new/deep/made.txt"), "made");
    assert!(!lab.has("dir"));
}

#[tokio::test]
async fn restoring_what_is_there_changes_nothing() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let report = cp.restore(&one).await.unwrap();
    assert!(report.restored.is_empty() && report.removed.is_empty());
    assert_eq!(report.undo, Some(one));
}

#[tokio::test]
async fn ignored_and_too_large_files_are_left_alone() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write(".git/info/exclude", "private.txt\n");
    lab.write(".gitignore", "target/\n*.log\n");
    lab.write("a.txt", "a");
    for name in ["target/out", "dir/x.log", "private.txt"] {
        lab.write(name, "one");
    }
    lab.write("big.bin", big(1));
    let cp = lab.with(&small());
    let one = take(&cp, "one").await;
    let held = user_git(cp.repo(), &["ls-tree", "-r", "--name-only", &one.0]);
    assert_eq!(held, ".gitignore\na.txt\n");

    for name in ["target/out", "dir/x.log", "private.txt", "target/more"] {
        lab.write(name, "two");
    }
    lab.write("a.txt", "b");
    lab.write("big.bin", big(2));
    lab.write("later.bin", big(3));
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored, paths(&["a.txt"]));
    assert!(report.removed.is_empty());
    for name in ["target/out", "dir/x.log", "private.txt", "target/more"] {
        assert_eq!(lab.read(name), "two");
    }
    assert_eq!(fs::read(lab.root().join("big.bin")).unwrap(), big(2));
    assert!(lab.has("later.bin"), "no copy holds it, so it stays");
    assert_eq!(report.skipped, paths(&["later.bin"]), "and is named");
}

#[tokio::test]
async fn a_file_that_crossed_the_size_limit_is_never_lost() {
    let lab = Lab::new();
    lab.write("grows.bin", "small");
    lab.write("shrinks.bin", big(1));
    let cp = lab.with(&small());
    let one = take(&cp, "one").await;
    lab.write("grows.bin", big(2));
    lab.write("shrinks.bin", "small now");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("grows.bin"), "small");
    assert_eq!(lab.read("shrinks.bin"), "small now", "it was there then");
    assert_eq!(report.restored, paths(&["grows.bin"]));
    assert!(report.removed.is_empty() && report.skipped.is_empty());
    // The copy just before holds the large one, whatever its size.
    cp.restore(&report.undo.unwrap()).await.unwrap();
    assert_eq!(fs::read(lab.root().join("grows.bin")).unwrap(), big(2));
}

#[tokio::test]
async fn an_ignored_file_survives_its_ignore_rule_coming_and_going() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let before = take(&cp, "before").await;
    // The turn adds the rule and the file it covers.
    lab.write(".gitignore", ".env\nnode_modules/\n:odd*\n");
    lab.write(".env", "TOKEN=1");
    lab.write(":odd[1]", "odd");
    lab.write("node_modules/x/index.js", "x");
    let first = cp.restore(&before).await.unwrap();
    assert_eq!(first.removed, paths(&[".gitignore"]));
    assert!(lab.has(".env") && lab.has("node_modules/x/index.js"));

    // Now nothing ignores them, so the next copy holds them; the state gone
    // back to had them, ignored, and must not lose them.
    let second = cp.restore(&first.undo.unwrap()).await.unwrap();
    assert_eq!(second.restored, paths(&[".gitignore"]));
    assert!(second.removed.is_empty());
    assert_eq!(lab.read(".env"), "TOKEN=1");
    assert_eq!(lab.read(":odd[1]"), "odd");
    assert!(lab.has("node_modules/x/index.js"));
}

#[tokio::test]
async fn a_folder_inside_a_project_follows_the_projects_rules() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write(".gitignore", "secret.txt\n/scratch/\n");
    lab.write("pkg/a.txt", "a");
    lab.write("pkg/secret.txt", "s");
    lab.write("outside.txt", "o");
    let config = CheckpointConfig::default();
    let cp = GitCheckpoints::new(&lab.state(), &lab.root().join("pkg"), &config);
    let one = take(&cp, "one").await;
    let held = user_git(cp.repo(), &["ls-tree", "-r", "--name-only", &one.0]);
    assert_eq!(held, "a.txt\n", "paths are the folder's own");

    // The folder becomes a project of its own; old checkpoints still fit it.
    lab.write("pkg/a.txt", "b");
    lab.write("outside.txt", "p");
    user_git(&lab.root().join("pkg"), &["init", "--quiet"]);
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored, paths(&["a.txt"]));
    assert_eq!(lab.read("pkg/a.txt"), "a");
    assert_eq!(lab.read("outside.txt"), "p");
    assert!(lab.has("pkg/secret.txt"));

    // A folder the project ignores as a whole is covered all the same.
    lab.write("scratch/a.txt", "a");
    let cp = GitCheckpoints::new(&lab.state(), &lab.root().join("scratch"), &config);
    let one = take(&cp, "one").await;
    lab.write("scratch/a.txt", "b");
    cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("scratch/a.txt"), "a");
}

#[tokio::test]
async fn a_linked_work_tree_uses_its_projects_private_rules() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write("a.txt", "a");
    lab.git(&["add", "."]);
    lab.git(&["commit", "--quiet", "-m", "first"]);
    lab.write(".git/info/exclude", "private.txt\n");
    let linked = lab.root().with_file_name("linked");
    lab.git(&["worktree", "add", "--quiet", linked.to_str().unwrap()]);
    fs::write(linked.join("private.txt"), "p").unwrap();
    let cp = GitCheckpoints::new(&lab.state(), &linked, &CheckpointConfig::default());
    let one = take(&cp, "one").await;
    let held = user_git(cp.repo(), &["ls-tree", "-r", "--name-only", &one.0]);
    assert_eq!(held, "a.txt\n");
}

#[tokio::test]
async fn privately_ignored_files_survive_the_loss_of_the_rules() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write(".git/info/exclude", "private.txt\n");
    lab.write("private.txt", "p");
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    fs::remove_dir_all(lab.root().join(".git")).unwrap();
    lab.write("made.txt", "m");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.removed, paths(&["made.txt"]));
    assert_eq!(lab.read("private.txt"), "p");
}

#[tokio::test]
async fn a_repository_inside_the_work_tree_is_left_alone() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("inner/file.txt", "x");
    user_git(&lab.root().join("inner"), &["init", "--quiet"]);
    lab.write("a.txt", "b");
    let two = take(&cp, "two").await;
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("inner/file.txt"), "x");
    assert_eq!(report.skipped, paths(&["inner/"]));

    // It stops being a repository: its files were there at `two` all the same.
    fs::remove_dir_all(lab.root().join("inner/.git")).unwrap();
    let report = cp.restore(&two).await.unwrap();
    assert!(report.removed.is_empty());
    assert_eq!(lab.read("inner/file.txt"), "x");
}

#[tokio::test]
async fn names_links_and_modes_survive() {
    let lab = Lab::new();
    let names = [
        "with space.txt",
        "caf\u{e9}/\u{65e5}\u{672c}.txt",
        "new\nline.txt",
        "-dash.txt",
        "[a]*.txt",
        "tab\t\"quote\".txt",
    ];
    for name in names {
        lab.write(name, name);
    }
    lab.write("run.sh", "#!/bin/sh\n");
    lab.write("private", "mine");
    let mode = |name: &str, mode| {
        fs::set_permissions(lab.root().join(name), fs::Permissions::from_mode(mode)).unwrap();
    };
    let mode_of = |name: &str| {
        let meta = fs::metadata(lab.root().join(name)).unwrap();
        meta.permissions().mode() & 0o777
    };
    mode("run.sh", 0o755);
    mode("private", 0o600);
    symlink("run.sh", lab.root().join("link")).unwrap();
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;

    for name in &names[..3] {
        lab.write(name, "changed");
    }
    for name in &names[3..] {
        lab.remove(name);
    }
    mode("run.sh", 0o644);
    lab.write("private", "changed");
    lab.remove("link");
    lab.write("link", "a file now");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored.len(), names.len() + 3);
    for name in names {
        assert_eq!(lab.read(name), name);
    }
    assert_eq!(mode_of("run.sh"), 0o755);
    assert_eq!(mode_of("private"), 0o600, "not opened to others");
    assert_eq!(
        fs::read_link(lab.root().join("link")).unwrap(),
        std::path::Path::new("run.sh")
    );
}

#[tokio::test]
async fn files_come_back_byte_for_byte_whatever_the_attributes_say() {
    let lab = Lab::new();
    lab.write(
        ".gitattributes",
        "*.txt text eol=crlf\n*.id ident\n*.dat filter=lfs\n*.w working-tree-encoding=UTF-16\n",
    );
    let files = [
        ("mixed.txt", "a\r\nb\nc\r\n"),
        ("x.id", "$Id: mine $"),
        ("x.dat", "data"),
        ("x.w", "plain"),
    ];
    for (name, text) in files {
        lab.write(name, text);
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    for (name, _) in files {
        lab.write(name, "changed");
    }
    assert_eq!(cp.restore(&one).await.unwrap().restored.len(), 4);
    for (name, text) in files {
        assert_eq!(lab.read(name), text, "{name}");
    }
}

#[tokio::test]
async fn a_file_and_a_folder_can_trade_places() {
    let lab = Lab::new();
    lab.write("x", "a file");
    lab.write("y/in.txt", "in a folder");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.remove("x");
    lab.write("x/in.txt", "in a folder now");
    fs::remove_dir_all(lab.root().join("y")).unwrap();
    lab.write("y", "a file now");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("x"), "a file");
    assert_eq!(lab.read("y/in.txt"), "in a folder");
    cp.restore(&report.undo.unwrap()).await.unwrap();
    assert_eq!(lab.read("x/in.txt"), "in a folder now");
    assert_eq!(lab.read("y"), "a file now");
}

#[tokio::test]
async fn a_name_that_changed_only_its_case_is_not_lost() {
    let lab = Lab::new();
    lab.write("Readme.md", "one");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    fs::rename(lab.root().join("Readme.md"), lab.root().join("README.md")).unwrap();
    cp.restore(&one).await.unwrap();
    let names: Vec<_> = fs::read_dir(lab.root())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["Readme.md"]);
    assert_eq!(lab.read("Readme.md"), "one");
}

#[tokio::test]
async fn a_folder_with_ignored_files_is_not_replaced_by_a_file() {
    let lab = Lab::new();
    lab.write(".gitignore", "*.log\n");
    lab.write("x", "a file");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.remove("x");
    lab.write("x/run.log", "kept nowhere else");
    let report = cp.restore(&one).await.unwrap();
    assert!(report.restored.is_empty());
    assert_eq!(report.skipped, paths(&["x"]));
    assert_eq!(lab.read("x/run.log"), "kept nowhere else");
}

#[tokio::test]
async fn nothing_is_written_through_a_link_that_took_a_folders_place() {
    let lab = Lab::new();
    lab.write("dir/a.txt", "a");
    let outside = lab.root().with_file_name("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("a.txt"), "not ours").unwrap();
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    fs::remove_dir_all(lab.root().join("dir")).unwrap();
    symlink(&outside, lab.root().join("dir")).unwrap();
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.removed, paths(&["dir"]));
    assert_eq!(lab.read("dir/a.txt"), "a");
    assert!(!lab.root().join("dir").is_symlink());
    assert_eq!(
        fs::read_to_string(outside.join("a.txt")).unwrap(),
        "not ours"
    );
}

#[tokio::test]
async fn a_first_copy_of_many_files_goes_into_one_pack_and_comes_back() {
    let lab = Lab::new();
    for n in 0..600 {
        lab.write(&format!("d{}/{n}.txt", n % 7), format!("file {n}\n"));
    }
    lab.write("empty", "");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let packs = fs::read_dir(cp.repo().join("objects/pack")).unwrap();
    let packs = packs.filter(|f| f.as_ref().unwrap().path().extension() == Some("pack".as_ref()));
    assert_eq!(packs.count(), 1);
    fs::remove_dir_all(lab.root().join("d3")).unwrap();
    lab.write("d4/4.txt", "changed\n");
    lab.write("empty", "no more");
    let diff = cp.diff(&one, None).await.unwrap();
    assert!(diff.contains("-file 4\n+changed\n"), "text, not binary");
    cp.restore(&one).await.unwrap();
    for n in 0..600 {
        assert_eq!(
            lab.read(&format!("d{}/{n}.txt", n % 7)),
            format!("file {n}\n")
        );
    }
    assert_eq!(lab.read("empty"), "");
    user_git(cp.repo(), &["fsck", "--strict", "--full"]);
}

#[tokio::test]
async fn a_rewind_past_the_limits_does_what_it_can_and_names_the_rest() {
    let lab = Lab::new();
    lab.write("z.txt", "a");
    let config = CheckpointConfig {
        max_files: 5,
        ..CheckpointConfig::default()
    };
    let cp = lab.with(&config);
    let one = take(&cp, "one").await;
    for n in 0..20 {
        lab.write(&format!("many/{n}"), "x");
    }
    lab.write("z.txt", "b");
    assert_eq!(cp.take("two").await, Ok(None));
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(
        lab.read("z.txt"),
        "a",
        "the checkpoint's own files come first"
    );
    assert_eq!((report.removed.len(), report.skipped.len()), (4, 16));
    assert_eq!(fs::read_dir(lab.root().join("many")).unwrap().count(), 16);
    // Within the limits again, the folder is covered again.
    fs::remove_dir_all(lab.root().join("many")).unwrap();
    assert!(cp.take("three").await.unwrap().is_some());
}

#[tokio::test]
async fn a_file_that_cannot_be_put_back_is_named_and_the_others_come_back() {
    let lab = Lab::new();
    lab.write("free.txt", "a");
    lab.write("shut/a.txt", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("free.txt", "b");
    lab.write("shut/a.txt", "b");
    let shut = lab.root().join("shut");
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(shut.join("probe"), "").is_ok() {
        return; // Run as root, whom no folder is shut to.
    }
    let report = cp.restore(&one).await.unwrap();
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(report.skipped, paths(&["shut/a.txt"]));
    assert_eq!(report.restored, paths(&["free.txt"]));
    assert_eq!(lab.read("free.txt"), "a");
    cp.restore(&report.undo.unwrap()).await.unwrap();
    assert_eq!(lab.read("free.txt"), "b");
}

/// A folder the checkpoint has nothing of is named each time, unless the project
/// ignores it or it has a version control's own name.
#[tokio::test]
async fn a_rewind_names_the_folders_its_checkpoint_left_out() {
    let lab = Lab::new();
    lab.write(".gitignore", "vendor/\n");
    lab.write("a.txt", "before");
    for folder in ["inner", "sub/inner", "vendor/inner", "gone"] {
        lab.write(&format!("{folder}/f"), "before");
        user_git(&lab.root().join(folder), &["init", "--quiet"]);
    }
    lab.write("sub/.hg/x", "x");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("inner/f", "after");
    lab.write("a.txt", "after");
    fs::remove_dir_all(lab.root().join("gone")).unwrap();
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored, paths(&["a.txt"]));
    // Also the one that is gone: it does not come back.
    assert_eq!(report.skipped, paths(&["gone/", "inner/", "sub/inner/"]));
}
