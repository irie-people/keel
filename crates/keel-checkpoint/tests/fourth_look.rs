//! A fourth look, at the fixes made after the third. The tests of the first
//! part each showed a fault, mended since; those of the second hold what was
//! tried and stood.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Lab, names, pipe, take};
use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::Checkpointer;
use keel_core::config::CheckpointConfig;
use keel_core::ids::CheckpointId;
use std::fs::{self, Permissions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::task::Poll;
use std::time::Duration;

/// Far more than a take of a few files needs, and less than keel's own limit.
const PATIENCE: Duration = Duration::from_secs(25);

/// The parts of a repository without the file `HEAD`.
fn headless(git: &Path) {
    for part in ["objects", "refs"] {
        fs::create_dir_all(git.join(part)).unwrap();
    }
}

/// A repository that git takes for one, but for what `commondir` says.
fn repository(git: &Path) {
    headless(git);
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

/// What is wrong with a take and a rewind once `turn` was at work in `sub/x`;
/// nothing when both do their work in time.
async fn fault(turn: impl FnOnce(&Path)) -> Option<String> {
    let lab = Lab::new();
    lab.write("a.txt", "before");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("a.txt", "after");
    let at = lab.root().join("sub/x");
    fs::create_dir_all(&at).unwrap();
    turn(&at);
    let taken = tokio::time::timeout(PATIENCE, cp.take("two")).await;
    let mut faults = Vec::new();
    let is_stuck = taken.is_err();
    match taken {
        Err(_) => faults.push("the take hangs".to_string()),
        Ok(Ok(Some(_))) => {}
        Ok(other) => faults.push(format!("the take gives {other:?}")),
    }
    // A take that hangs holds the lock, so a rewind could only wait for it.
    if !is_stuck {
        match tokio::time::timeout(PATIENCE, cp.restore(&one)).await {
            Err(_) => faults.push("the rewind hangs".to_string()),
            Ok(Err(e)) => faults.push(format!("the rewind fails: {e}")),
            Ok(Ok(_)) if lab.read("a.txt") != "before" => faults.push("not rewound".into()),
            Ok(Ok(_)) => {}
        }
    }
    // So that the lab can be removed.
    let _ = fs::set_permissions(&at, Permissions::from_mode(0o755));
    (!faults.is_empty()).then(|| faults.join("; "))
}

/// Run git in keel's repository with bytes for its input.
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

/// A checkpoint made by hand, of one file and maybe the folder it is in.
fn by_hand(cp: &GitCheckpoints, folder: &str, name: &str, note: &str) -> CheckpointId {
    let repo = cp.repo();
    let raw = |object: &str| hex::decode(object).unwrap();
    let tree = |entry: String, object: &str| {
        let args = ["hash-object", "-t", "tree", "--literally", "-w", "--stdin"];
        plumb(
            repo,
            &args,
            &[entry.as_bytes(), b"\0", &raw(object)].concat(),
        )
    };
    let blob = plumb(repo, &["hash-object", "-w", "--stdin"], b"by hand");
    let mut top = tree(format!("100644 {name}"), &blob);
    if !folder.is_empty() {
        top = tree(format!("40000 {folder}"), &top);
    }
    let message = format!("\"one\"\n\n{note}");
    let id = plumb(repo, &["commit-tree", &top], message.as_bytes());
    plumb(repo, &["update-ref", "refs/keel/checkpoints", &id], b"");
    fs::write(repo.join("ignored").join(&id), "").unwrap();
    CheckpointId(id)
}

const NOTE: &str = "{\"left_out\":[],\"usual\":[0,0,0],\"odd\":{}}";

// ---- Faults ----

/// git does not go on when it cannot follow `commondir`: it ends, and with it
/// every take and every rewind. All of these are plain files.
#[tokio::test]
async fn an_inner_repository_whose_common_folder_leads_nowhere_stops_nothing() {
    let mut faults = Vec::new();
    for (name, text, mode) in [
        ("empty", "", 0o644),
        ("unreadable", "..\n", 0o000),
        ("lost", "no/such/folder\n", 0o644),
        ("loop", "loop/x\n", 0o644),
    ] {
        let said = fault(|at| {
            let git = at.join(".git");
            repository(&git);
            symlink("loop", git.join("loop")).unwrap();
            fs::write(git.join("commondir"), text).unwrap();
            fs::set_permissions(git.join("commondir"), Permissions::from_mode(mode)).unwrap();
        })
        .await;
        faults.extend(said.map(|s| format!("{name}: {s}")));
    }
    assert!(faults.is_empty(), "{faults:#?}");
}

/// A folder that may be entered but not read: keel cannot open it and takes it
/// that git cannot either, but git asks for its `.git` by path.
#[tokio::test]
async fn a_pipe_in_a_folder_that_cannot_be_read_does_not_hang() {
    let said = fault(|at| {
        headless(&at.join(".git"));
        pipe(&at.join(".git/HEAD"));
        fs::set_permissions(at, Permissions::from_mode(0o111)).unwrap();
    })
    .await;
    assert_eq!(said, None);
}

/// macOS's git puts names into their composed form, each name it reads by
/// itself but an argument as a whole, and where one character is beyond its
/// table (here a picture) it leaves that name, or that whole argument, as is.
#[tokio::test]
async fn a_pipe_below_a_name_in_two_parts_and_a_picture_does_not_hang() {
    let said = fault(|at| {
        let git = at.join("cafe\u{301}/\u{1f389}/.git");
        headless(&git);
        pipe(&git.join("HEAD"));
    })
    .await;
    assert_eq!(said, None);
}

/// The same without ill will: the root itself is not found by such a name, and
/// the checkpoint holds nothing.
#[tokio::test]
async fn a_root_with_such_a_path_in_a_project_is_copied() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    let inside = "\u{1f389}/cafe\u{301}";
    lab.write(&format!("{inside}/k"), "before");
    let root = lab.root().join(inside);
    let cp = GitCheckpoints::new(&lab.state(), &root, &CheckpointConfig::default());
    let one = take(&cp, "one").await;
    lab.write(&format!("{inside}/k"), "after");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(lab.read(&format!("{inside}/k")), "before", "{report:?}");
}

/// The root's own `.git` is not looked at. That is right for the top of a
/// project; in a folder of one, git asks it like any other. A `HEAD` that is a
/// link to a branch without commits counts for git, and not for keel.
#[tokio::test]
async fn a_pipe_in_the_roots_own_git_folder_does_not_hang() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write("pkg/k", "before");
    let root = lab.root().join("pkg");
    let cp = GitCheckpoints::new(&lab.state(), &root, &CheckpointConfig::default());
    take(&cp, "one").await;
    let git = root.join(".git");
    headless(&git);
    symlink("refs/heads/main", git.join("HEAD")).unwrap();
    pipe(&git.join("commondir"));
    let taken = tokio::time::timeout(PATIENCE, cp.take("two")).await;
    assert!(matches!(taken, Ok(Ok(Some(_)))), "{taken:?}");
}

/// The same without a pipe: git takes the root for a repository of its own,
/// lists nothing of it, and the checkpoint is an empty one.
#[tokio::test]
async fn a_git_folder_of_the_roots_own_does_not_empty_the_next_checkpoint() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write("pkg/k", "before");
    let root = lab.root().join("pkg");
    let cp = GitCheckpoints::new(&lab.state(), &root, &CheckpointConfig::default());
    take(&cp, "one").await;
    headless(&root.join(".git"));
    symlink("refs/heads/main", root.join(".git/HEAD")).unwrap();
    lab.write("pkg/k", "worth keeping");
    let two = take(&cp, "two").await;
    lab.write("pkg/k", "after");
    let report = cp.restore(&two).await.unwrap();
    assert_eq!(lab.read("pkg/k"), "worth keeping", "{report:?}");
}

/// Without a listing the undo copy notes whole folders as left out, also those
/// it holds files of. What the rewind brought back into them the undo then
/// neither removes nor names.
#[tokio::test]
async fn the_undo_of_a_rewind_without_a_listing_tells_what_it_leaves() {
    let lab = Lab::new();
    lab.write("edited", "before");
    lab.write("sub/gone", "before");
    lab.write("sub/kept", "k");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("edited", "after");
    lab.remove("sub/gone");
    // Rules that cannot be read take the road of a listing that is too slow.
    pipe(&lab.root().join(".gitignore"));
    let report = cp.restore(&one).await.unwrap();
    assert!(lab.has("sub/gone"), "{report:?}");
    let undone = cp.restore(&report.undo.unwrap()).await.unwrap();
    assert_eq!(lab.read("edited"), "after");
    let is_named = undone
        .skipped
        .iter()
        .any(|p| Path::new("sub/gone").starts_with(p));
    assert!(!lab.has("sub/gone") || is_named, "{undone:?}");
}

/// The limit on the paths of closed folders leaves out the way to the root,
/// which each of them has before it twice.
#[tokio::test]
async fn many_closed_folders_far_down_in_a_project_do_not_stop_a_rewind() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    // Below the longest path a Mac opens, with the temporary folder's own.
    let part = format!("{}a", " ".repeat(199));
    let inside = [part.as_str(); 4].join("/");
    lab.write(&format!("{inside}/k"), "before");
    let root = lab.root().join(&inside);
    let cp = GitCheckpoints::new(&lab.state(), &root, &CheckpointConfig::default());
    let one = take(&cp, "one").await;
    lab.write(&format!("{inside}/k"), "after");
    let mut rules = Vec::new();
    for n in 0..490 {
        fs::create_dir(root.join(format!("x{n}"))).unwrap();
        rules.push(format!("x{n}/.gitignore"));
    }
    let made = Command::new("mkfifo")
        .args(rules)
        .current_dir(&root)
        .status();
    assert!(made.unwrap().success());
    let report = cp.restore(&one).await;
    assert!(report.is_ok(), "{report:?}");
    assert_eq!(lab.read(&format!("{inside}/k")), "before");
}

/// Needs a program that writes to keel's state folder, as `..` did.
#[tokio::test]
async fn a_checkpoint_that_names_a_repository_makes_none() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    take(&cp, "one").await;
    let id = by_hand(&cp, ".git", "config", NOTE);
    let report = cp.restore(&id).await;
    assert!(!lab.has(".git/config"), "{report:?}");
}

// ---- Tried, and held ----

/// Three names in three folders, one of which the rewind removes, and a
/// fourth outside, which keeps its text and its permissions.
#[tokio::test]
async fn many_names_of_one_file_here_and_outside() {
    let lab = Lab::new();
    let outside = lab.root().with_file_name("outside");
    lab.write("a", "before");
    lab.write("b/c", "other");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    fs::write(&outside, "theirs").unwrap();
    fs::set_permissions(&outside, Permissions::from_mode(0o640)).unwrap();
    fs::create_dir_all(lab.root().join("new/deep")).unwrap();
    for name in ["a", "b/c"] {
        lab.remove(name);
    }
    for name in ["a", "b/c", "new/deep/d", "z"] {
        fs::hard_link(&outside, lab.root().join(name)).unwrap();
    }
    let report = cp.restore(&one).await.unwrap();
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(names(&lab.root()), ["a", "b"]);
    assert_eq!(
        (lab.read("a"), lab.read("b/c")),
        ("before".into(), "other".into())
    );
    let is_untouched = || {
        let meta = fs::metadata(&outside).unwrap();
        assert_eq!(fs::read_to_string(&outside).unwrap(), "theirs");
        assert_eq!((meta.mode() & 0o777, meta.nlink()), (0o640, 1));
    };
    is_untouched();
    let undone = cp.restore(&report.undo.unwrap()).await.unwrap();
    assert!(undone.skipped.is_empty(), "{undone:?}");
    for name in ["a", "b/c", "new/deep/d", "z"] {
        assert_eq!(lab.read(name), "theirs", "{name}");
    }
    is_untouched();
}

/// Empty files, one object for several files, and files that must stay in the
/// middle of the stream.
#[tokio::test]
async fn each_file_gets_its_own_bytes_when_some_are_not_written() {
    let lab = Lab::new();
    let texts = ["", "same", "", "same", "\n", "x blob 4\nsame", "last"];
    for (n, text) in texts.iter().enumerate() {
        lab.write(&format!("f{n}"), text);
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    for n in 0..texts.len() {
        lab.remove(&format!("f{n}"));
    }
    // A folder with a new file in it, and a pipe, where files were.
    lab.write("f1/inner", "i");
    pipe(&lab.root().join("f5"));
    let report = cp.restore(&one).await.unwrap();
    for (n, text) in texts.iter().enumerate() {
        if ![1, 5].contains(&n) {
            assert_eq!(lab.read(&format!("f{n}")), *text, "{n}");
        }
    }
    // `f1/inner` is new and could be copied, so it made way.
    assert_eq!(lab.read("f1"), "same");
    assert!(report.skipped.contains(&PathBuf::from("f5")), "{report:?}");
}

#[tokio::test]
async fn odd_ways_to_name_a_repository_do_not_hang() {
    let mut faults = Vec::new();
    type Turn = (&'static str, fn(&Path));
    let turns: [Turn; 8] = [
        ("carriage return", |at| {
            fs::write(at.join(".git"), "gitdir: ../away\r\n\r\n").unwrap();
        }),
        ("a NUL", |at| {
            fs::write(at.join(".git"), "gitdir: ../away\0more\n").unwrap();
        }),
        ("no slash at the end, spaces", |at| {
            fs::write(at.join(".git"), "gitdir: ../with space \n").unwrap();
        }),
        ("a megabyte", |at| {
            let mut text = b"gitdir: ../away\0".to_vec();
            text.resize(1 << 20, b'x');
            fs::write(at.join(".git"), text).unwrap();
        }),
        ("by a link", |at| {
            fs::write(at.join(".git"), "gitdir: ../way\n").unwrap();
        }),
        ("a link to a pipe", |at| {
            symlink("../away/HEAD", at.join(".git")).unwrap();
        }),
        ("a link as commondir", |at| {
            repository(&at.join(".git"));
            symlink("../../away/HEAD", at.join(".git/commondir")).unwrap();
        }),
        ("in an ignored folder of a folder", |at| {
            headless(&at.join("i/j/.git"));
            pipe(&at.join("i/j/.git/HEAD"));
            fs::write(at.join(".gitignore"), "i/*\n!i/j\n").unwrap();
        }),
    ];
    for (name, turn) in turns {
        let said = fault(|at| {
            for away in ["away", "with space "] {
                headless(&at.with_file_name(away));
                pipe(&at.with_file_name(away).join("HEAD"));
            }
            symlink("away", at.with_file_name("way")).unwrap();
            turn(at);
        })
        .await;
        faults.extend(said.map(|s| format!("{name}: {s}")));
    }
    assert!(faults.is_empty(), "{faults:#?}");
}

#[tokio::test]
async fn paths_that_are_not_plain_are_refused_before_anything_changes() {
    for (folder, name, left_out, folders) in [
        ("..", "f", "", ""),
        (".", "f", "", ""),
        ("", "..", "", ""),
        ("", "f", "../x", ""),
        ("", "f", "/etc/", ""),
        ("", "f", "a//b", ""),
        ("", "f", "", "../made/"),
        ("", "f", "", "/made/"),
        ("", "f", "", "a/./b/"),
    ] {
        let lab = Lab::new();
        lab.write("a.txt", "a");
        let cp = lab.checkpoints();
        take(&cp, "one").await;
        let list = |p: &str| {
            if p.is_empty() {
                String::new()
            } else {
                format!("\"{}\"", hex::encode(p))
            }
        };
        let note = format!(
            "{{\"left_out\":[{}],\"usual\":[0,0,0],\"odd\":{{}},\"folders\":[{}]}}",
            list(left_out),
            list(folders)
        );
        let id = by_hand(&cp, folder, name, &note);
        let report = cp.restore(&id).await;
        assert!(report.is_err(), "{folder:?} {name:?} {note}: {report:?}");
        assert_eq!(names(&lab.root()), ["a.txt"]);
        assert_eq!(names(lab.root().parent().unwrap()), ["state", "work"]);
    }
}

/// Whether any file in keel's repository has this text, or git would take
/// ignore rules from there.
fn is_kept(repo: &Path, text: &[u8]) -> bool {
    let mut todo = vec![repo.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            // One may be gone again: a draft, or a lock.
            if path.is_dir() {
                todo.push(path);
            } else if let Ok(bytes) = fs::read(&path)
                && bytes.windows(text.len()).any(|w| w == text)
            {
                return true;
            }
        }
    }
    repo.join("info/exclude").exists()
}

/// A project with private rules that are in use.
fn private_rules() -> Lab {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write("k", "k");
    lab.write("private-0", "p");
    fs::create_dir_all(lab.root().join(".git/info")).unwrap();
    lab.write(".git/info/exclude", "private-[0-9]\n");
    lab
}

/// A comparison is polled so many times and then dropped, each time one step
/// further on, until it comes to its end: at no step are the project's private
/// rules in keel's repository.
#[tokio::test]
async fn private_rules_never_reach_keels_repository() {
    let lab = private_rules();
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let kept = || is_kept(cp.repo(), b"private-[");
    assert!(!kept());
    for steps in 0.. {
        let mut diff = Box::pin(cp.diff(&one, None));
        let mut left = steps;
        let is_done = std::future::poll_fn(|cx| {
            let is_ready = diff.as_mut().poll(cx).is_ready();
            assert!(!kept(), "{left} of {steps} steps before the end");
            if is_ready || left == 0 {
                return Poll::Ready(is_ready);
            }
            left -= 1;
            Poll::Pending
        })
        .await;
        drop(diff);
        assert!(!kept(), "dropped after {steps} steps");
        if is_done {
            break;
        }
    }
    let report = cp.restore(&one).await.unwrap();
    assert!(report.skipped.is_empty(), "{report:?}");
}

/// The same when there is no listing.
#[tokio::test]
async fn private_rules_do_not_reach_it_when_the_listing_fails() {
    let lab = private_rules();
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    pipe(&lab.root().join(".gitignore"));
    assert!(cp.take("two").await.is_err());
    cp.restore(&one).await.unwrap();
    assert!(!is_kept(cp.repo(), b"private-["));
}
