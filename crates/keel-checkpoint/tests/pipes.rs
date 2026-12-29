//! Pipes where git opens a file while it lists a project. git would wait at
//! one for good, so it must not come near them, whatever the project ignores.
//! A listing that waited would show: after its time is over there is no
//! checkpoint.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Lab, pipe, take};
use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::Checkpointer;
use keel_core::config::CheckpointConfig;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

/// The parts of a repository without the file `HEAD`.
fn headless(at: &Path) {
    for part in ["objects", "refs"] {
        fs::create_dir_all(at.join(part)).unwrap();
    }
}

/// Folders in `dir` that each hold a file and a way to a pipe.
fn traps(dir: &Path, outside: &Path) -> Vec<String> {
    let away = outside.join("away");
    if !away.exists() {
        headless(&away);
        pipe(&away.join("HEAD"));
    }
    let names = [
        "rules",
        "capitals",
        "head",
        "common",
        "file",
        "link",
        "link-to-file",
        "other",
        "a [b]*\\ ",
        "e\u{301}",
        "new\nline",
        "!x",
        "#y",
    ];
    for name in names {
        let at = dir.join(name);
        let git = at.join(".git");
        fs::create_dir_all(&at).unwrap();
        // Those two are open to git themselves, or are on some volumes: a file
        // of the turn's in them would go with a rewind.
        if !["other", "capitals"].contains(&name) {
            fs::write(at.join("f"), "f").unwrap();
        }
        match name {
            "rules" => pipe(&at.join(".gitignore")),
            "capitals" => {
                fs::create_dir(at.join(".GIT")).unwrap();
                pipe(&at.join(".GIT/HEAD"));
            }
            "common" => {
                headless(&git);
                fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
                pipe(&git.join("commondir"));
            }
            "file" => fs::write(git, format!("gitdir: {}\n", away.display())).unwrap(),
            "link" => symlink(&away, git).unwrap(),
            "link-to-file" => {
                let file = outside.join("gitfile");
                fs::write(&file, format!("gitdir: {}\n", away.display())).unwrap();
                symlink(file, git).unwrap();
            }
            // git goes into a folder of another version control.
            "other" => {
                fs::create_dir(at.join(".hg")).unwrap();
                pipe(&at.join(".hg/.gitignore"));
            }
            _ => {
                headless(&git);
                pipe(&git.join("HEAD"));
            }
        }
    }
    names.map(str::to_string).into()
}

#[tokio::test]
async fn git_is_kept_away_from_every_pipe_whatever_is_ignored() {
    for rule in [
        "",
        "head\nfile\nrules\nlink\n",
        "/sub/*\n!/sub/k\n",
        "sub/\n",
        "f\n",
    ] {
        let lab = Lab::new();
        lab.write(".gitignore", rule);
        lab.write("k", "before");
        lab.write("sub/k", "before");
        let cp = lab.checkpoints();
        let one = take(&cp, "one").await;
        traps(&lab.root().join("sub"), lab.root().parent().unwrap());
        let before = names_below(&lab);
        lab.write("k", "after");
        lab.write("sub/k", "after");
        // Neither listing took too long, or there would be none.
        take(&cp, "two").await;
        let report = cp.restore(&one).await.unwrap();
        assert_eq!(lab.read("k"), "before", "{rule:?}");
        let is_held = rule != "sub/\n";
        assert_eq!(
            lab.read("sub/k") == "before",
            is_held,
            "{rule:?}: {report:?}"
        );
        assert!(
            !report.skipped.contains(&"k".into()),
            "{rule:?}: {report:?}"
        );
        assert_eq!(names_below(&lab), before, "{rule:?}");
    }
}

/// The path of everything in the work tree.
fn names_below(lab: &Lab) -> Vec<String> {
    let mut all = Vec::new();
    let mut todo = vec![lab.root()];
    while let Some(at) = todo.pop() {
        for entry in fs::read_dir(at).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                todo.push(entry.path());
            }
            all.push(entry.path().display().to_string());
        }
    }
    all.sort();
    all
}

/// The root is a folder of a larger project, whose rules count.
#[tokio::test]
async fn the_same_in_a_folder_of_a_project() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write(".gitignore", "head\n");
    lab.write("pkg/k", "before");
    let root = lab.root().join("pkg");
    let cp = GitCheckpoints::new(&lab.state(), &root, &CheckpointConfig::default());
    let one = take(&cp, "one").await;
    // Beside the root as well: git has no business there.
    traps(&lab.root(), lab.root().parent().unwrap());
    traps(&root, lab.root().parent().unwrap());
    lab.write("pkg/k", "after");
    take(&cp, "two").await;
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored, [Path::new("k")], "{report:?}");
    assert_eq!(lab.read("pkg/k"), "before");
}

/// git weeds out what lies beside the root by the first letters of a name
/// only. An ignored folder there whose name begins as the root's does, or the
/// root's as its own, it would still ask whether it is a repository.
#[tokio::test]
async fn nor_from_a_pipe_beside_the_root_in_a_folder_named_alike() {
    for inside in ["pkg", "a [b]*/deep er/pkg"] {
        let lab = Lab::new();
        lab.git(&["init", "--quiet"]);
        lab.write(".gitignore", "pk\npkg-old/\npkg.d\n");
        lab.write(&format!("{inside}/k"), "before");
        let root = lab.root().join(inside);
        let cp = GitCheckpoints::new(&lab.state(), &root, &CheckpointConfig::default());
        let one = take(&cp, "one").await;
        for beside in ["pk", "pkg-old", "pkg.d"] {
            let git = root.with_file_name(beside).join(".git");
            headless(&git);
            pipe(&git.join("HEAD"));
        }
        lab.write(&format!("{inside}/k"), "after");
        // Neither listing took too long, or there would be none.
        take(&cp, "two").await;
        let report = cp.restore(&one).await.unwrap();
        assert_eq!(report.restored, [Path::new("k")], "{inside}: {report:?}");
        assert_eq!(lab.read(&format!("{inside}/k")), "before");
    }
}

/// A folder with a `.git` is left out as a whole, whatever that is: also where
/// git would find no repository and list the files.
#[tokio::test]
async fn plain_repositories_and_none_are_left_out_alike() {
    let lab = Lab::new();
    lab.write("k", "before");
    lab.write("inner/f", "theirs");
    common::user_git(&lab.root().join("inner"), &["init", "--quiet"]);
    lab.write("odd/.git", "no repository\n");
    lab.write("odd/f", "before");
    lab.write("empty/f", "before");
    fs::create_dir(lab.root().join("empty/.git")).unwrap();
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let all = ["k", "inner/f", "odd/f", "empty/f"];
    for file in all {
        lab.write(file, "after");
    }
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored, [Path::new("k")], "{report:?}");
    // Nothing is new about them, but nor were they put back.
    let apart = ["empty/", "inner/", "odd/"].map(Path::new);
    assert_eq!(report.skipped, apart, "{report:?}");
    assert!(report.removed.is_empty());
    assert_eq!(
        all.map(|f| lab.read(f)),
        ["before", "after", "after", "after"]
    );
}

/// Not in the middle of a listing, and not after one that failed.
#[tokio::test]
async fn private_rules_are_used_and_then_not_kept() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write("private", "p");
    lab.write("k", "k");
    fs::create_dir_all(lab.root().join(".git/info")).unwrap();
    lab.write(".git/info/exclude", "private\n");
    let cp = lab.checkpoints();
    let kept = || fs::read_to_string(cp.repo().join("info/exclude")).unwrap_or_default();
    let one = take(&cp, "one").await;
    assert_eq!(kept(), "");
    lab.remove("private");
    let report = cp.restore(&one).await.unwrap();
    assert!(!lab.has("private") && report.restored.is_empty());
    assert_eq!(kept(), "");
    // Too many files: the listing is broken off.
    let few = CheckpointConfig {
        max_files: 1,
        ..CheckpointConfig::default()
    };
    lab.write("more", "m");
    assert_eq!(lab.with(&few).take("two").await, Ok(None));
    assert_eq!(kept(), "");
}
