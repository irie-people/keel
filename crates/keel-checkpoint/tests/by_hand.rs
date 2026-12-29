//! Checkpoints that keel did not make: another program wrote them into keel's
//! repository.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Lab, contents, take};
use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::Checkpointer;
use keel_core::ids::CheckpointId;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

fn plumb(repo: &Path, args: &[&str], stdin: &[u8]) -> String {
    let mut child = Command::new("git")
        .arg("--git-dir")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .envs(["GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME"].map(|n| (n, "alice")))
        .envs(["GIT_AUTHOR_EMAIL", "GIT_COMMITTER_EMAIL"].map(|n| (n, "alice@example.com")))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A checkpoint of one file, `a.txt` beside it, and lists for the note.
fn by_hand(cp: &GitCheckpoints, path: &str, usual: u32, lists: &str) -> CheckpointId {
    let repo = cp.repo();
    let write = ["hash-object", "-t", "tree", "--literally", "-w", "--stdin"];
    let entry = |mode: &str, name: &str, object: &str| {
        let head = format!("{mode} {name}\0").into_bytes();
        [head, hex::decode(object).unwrap()].concat()
    };
    let blob = plumb(repo, &["hash-object", "-w", "--stdin"], b"by hand");
    let mut parts = path.rsplit('/');
    let mut tree = plumb(repo, &write, &entry("100644", parts.next().unwrap(), &blob));
    for folder in parts {
        tree = plumb(repo, &write, &entry("40000", folder, &tree));
    }
    let note =
        format!("{{\"left_out\":[],\"usual\":[{usual},{usual},{usual}],\"odd\":{{}}{lists}}}");
    let id = plumb(
        repo,
        &["commit-tree", &tree],
        format!("\"one\"\n\n{note}").as_bytes(),
    );
    plumb(repo, &["update-ref", "refs/keel/checkpoints", &id], b"");
    std::fs::write(repo.join("ignored").join(&id), "").unwrap();
    CheckpointId(id)
}

fn list(name: &str, path: &str) -> String {
    format!(",\"{name}\":[\"{}\"]", hex::encode(path))
}

#[tokio::test]
async fn one_that_names_a_repository_is_refused_before_anything_changes() {
    let odd = [
        (".git/config", String::new()),
        (".GIT/config", String::new()),
        ("sub/.Git/hooks/x", String::new()),
        ("sub/.git", String::new()),
        ("sub/.hg/hgrc", String::new()),
        ("_darcs/x", String::new()),
        ("f", list("folders", ".git/hooks/")),
        ("f", list("folders", "sub/.jj/")),
        ("f", list("free", "a.txt/.git")),
        ("f", list("free", "../a.txt")),
        ("f", list("free", ".svn/x")),
    ];
    for (path, lists) in odd {
        let lab = Lab::new();
        lab.write("a.txt", "a");
        let cp = lab.checkpoints();
        take(&cp, "one").await;
        let id = by_hand(&cp, path, 0, &lists);
        let before = contents(&lab.root());
        let report = cp.restore(&id).await;
        assert!(report.is_err(), "{path} {lists}: {report:?}");
        assert_eq!(contents(&lab.root()), before, "{path} {lists}");
    }
}

/// A checkpoint of these files, each empty.
fn of_files(cp: &GitCheckpoints, files: &[&str], lists: &str) -> CheckpointId {
    let repo = cp.repo();
    let blob = plumb(repo, &["hash-object", "-w", "--stdin"], b"");
    let list: String = files
        .iter()
        .map(|f| format!("100644 {blob}\t{f}\n"))
        .collect();
    plumb(repo, &["read-tree", "--empty"], b"");
    let add = ["update-index", "--add", "--index-info"];
    plumb(repo, &add, list.as_bytes());
    let tree = plumb(repo, &["write-tree"], b"");
    let note = format!("\"one\"\n\n{{\"left_out\":[],\"usual\":[0,0,0],\"odd\":{{}}{lists}}}");
    let id = plumb(repo, &["commit-tree", &tree], note.as_bytes());
    plumb(repo, &["update-ref", "refs/keel/checkpoints", &id], b"");
    std::fs::write(repo.join("ignored").join(&id), "").unwrap();
    CheckpointId(id)
}

/// A repository needs no name, and its folders may come from the note.
#[tokio::test]
async fn one_that_would_make_a_repository_is_refused_before_anything_changes() {
    let refs = list("folders", "sub/refs/");
    let all: [(&[&str], &str); 5] = [
        (&["sub/HEAD", "sub/objects/x", "sub/refs/x"], ""),
        (&["HEAD", "objects/x", "refs/x"], ""),
        (&["sub/deep/HEAD", "sub/deep/commondir"], ""),
        (&["HEAD", "commondir"], ""),
        (&["sub/HEAD", "sub/objects/x"], &refs),
    ];
    for (files, lists) in all {
        let lab = Lab::new();
        lab.write("a.txt", "a");
        let cp = lab.checkpoints();
        take(&cp, "one").await;
        let id = of_files(&cp, files, lists);
        let before = contents(&lab.root());
        let report = cp.restore(&id).await;
        assert!(report.is_err(), "{files:?} {lists}: {report:?}");
        assert_eq!(contents(&lab.root()), before, "{files:?}");
    }
}

/// The project's own top may look like one: git finds its `.git` first, and
/// keel copies it. So a rewind to it works, also when one part is missing.
#[tokio::test]
async fn a_project_whose_top_looks_like_a_repository_is_rewound() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    let all = ["HEAD", "objects/x", "refs/x"];
    for file in all {
        lab.write(file, "before");
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.remove("HEAD");
    lab.write("refs/x", "after");
    let report = cp.restore(&one).await.unwrap();
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(all.map(|f| lab.read(f)), ["before"; 3]);
}

/// Half of one is no repository. What is there by then may be the other half.
#[tokio::test]
async fn a_file_that_would_complete_a_repository_is_not_put_back() {
    let lab = Lab::new();
    lab.write("sub/HEAD", "ref: refs/heads/main\n");
    lab.write("sub/config", "before");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.remove("sub/HEAD");
    lab.write("sub/config", "after");
    std::fs::create_dir(lab.root().join("sub/objects")).unwrap();
    std::fs::create_dir(lab.root().join("sub/refs")).unwrap();
    let report = cp.restore(&one).await.unwrap();
    assert!(!lab.has("sub/HEAD"), "{report:?}");
    assert_eq!(report.skipped, [Path::new("sub/HEAD")]);
    assert_eq!(lab.read("sub/config"), "before");
}

/// Such a tree is not from a take: it stops there.
#[tokio::test]
async fn one_that_lies_further_down_than_a_take_goes_is_refused() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    take(&cp, "one").await;
    let deep = "d/".repeat(201);
    for (path, lists) in [
        (format!("{deep}f"), String::new()),
        ("f".into(), list("folders", &deep)),
    ] {
        let id = by_hand(&cp, &path, 0, &lists);
        let report = cp.restore(&id).await;
        assert!(report.is_err(), "{report:?}");
        assert!(!lab.has("d") && !lab.has("f"));
    }
}

/// Only a folder of such a name is a repository.
#[tokio::test]
async fn a_plain_file_may_have_such_a_name() {
    let lab = Lab::new();
    lab.write("sub/_darcs", "before");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("sub/_darcs", "after");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("sub/_darcs"), "before", "{report:?}");
}

/// No program comes to run as someone else by a note.
#[tokio::test]
async fn permissions_are_no_more_than_permissions() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    take(&cp, "one").await;
    let id = by_hand(&cp, "new/f", 0o7755, "");
    cp.restore(&id).await.unwrap();
    for path in ["new", "new/f"] {
        let meta = std::fs::metadata(lab.root().join(path)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, 0o755, "{path}");
    }
}

/// HFS+ drops some characters from a name before it compares it.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_name_that_the_volume_takes_for_a_repositorys_is_not_made() {
    use common::Volume;
    use keel_core::config::CheckpointConfig;
    let lab = Lab::new();
    let Some(volume) = Volume::new(&lab, "HFS+") else {
        return;
    };
    std::fs::write(volume.root().join("a.txt"), "a").unwrap();
    let cp = GitCheckpoints::new(&lab.state(), &volume.root(), &CheckpointConfig::default());
    take(&cp, "one").await;
    for path in [
        ".g\u{200c}it/config",
        ".g\u{200c}it",
        "sub/.gi\u{200d}t/config",
    ] {
        let id = by_hand(&cp, path, 0, "");
        let report = cp.restore(&id).await;
        let is_there = [".git", "sub/.git"].map(|p| volume.root().join(p).exists());
        assert_eq!(is_there, [false, false], "{path:?}: {report:?}");
    }
    let id = by_hand(&cp, "f", 0, &list("folders", ".g\u{200c}it/"));
    let report = cp.restore(&id).await;
    assert!(!volume.root().join(".git").exists(), "{report:?}");
}
