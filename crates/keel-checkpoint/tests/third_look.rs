//! A third look, at the way through pipes and open folders. The tests of the
//! first part each showed a fault, mended since; those of the second hold what
//! was tried and stood.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Lab, another_process, names, pipe, take, user_git};
use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::{Checkpointer, RewindReport};
use keel_core::config::CheckpointConfig;
use keel_core::ids::CheckpointId;
use std::ffi::OsStr;
use std::fs::{self, Permissions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Far more than a take of a few files needs, and less than keel's own limit.
const PATIENCE: Duration = Duration::from_secs(25);

const STATE: &str = "KEEL_REVIEW_STATE";
const ROOT: &str = "KEEL_REVIEW_ROOT";
const ID: &str = "KEEL_REVIEW_ID";

fn has(all: &[PathBuf], name: &str) -> bool {
    all.iter().any(|p| p == Path::new(name))
}

/// The checkpoints and the id that the calling test handed to this process.
fn handed() -> Option<(GitCheckpoints, CheckpointId)> {
    let (state, root) = (std::env::var_os(STATE)?, std::env::var_os(ROOT)?);
    let cp = GitCheckpoints::new(state.as_ref(), root.as_ref(), &CheckpointConfig::default());
    Some((cp, CheckpointId(std::env::var(ID).unwrap())))
}

fn passed(out: &Output) {
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("1 passed"), "{said}");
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

// ---- Faults, mended since ----

/// The first file does not fit on the disk (here: under a limit on the size of
/// a file, which fails the write in the same place). What had come out of the
/// pipe by then still counts: else the next header would be looked for inside
/// the next file's bytes, and the project says what those are.
#[tokio::test]
async fn a_write_that_fails_does_not_put_other_bytes_into_the_next_files() {
    if let Some((cp, id)) = handed() {
        let report = cp.restore(&id).await.unwrap();
        let root = cp.root();
        assert!(has(&report.skipped, "a"), "the limit did not work");
        for (name, own) in [("c", "c's own"), ("d", "d's own")] {
            let now = fs::read_to_string(root.join(name)).unwrap_or_default();
            assert!(
                now == own || !has(&report.restored, name),
                "{name} is reported as restored and holds {now:?}"
            );
        }
        return;
    }
    let lab = Lab::new();
    lab.write("a", vec![b'a'; 4 << 20]);
    // Each line reads as the header of a blob of 19 bytes, which two make.
    lab.write("b", "x blob 19\n".repeat(400_000));
    lab.write("c", "c's own");
    lab.write("d", "d's own");
    let one = take(&lab.checkpoints(), "one").await;
    for name in ["a", "b", "c", "d"] {
        lab.remove(name);
    }
    let out = Command::new("sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 2048; exec \"$0\" \"$@\""])
        .arg(std::env::current_exe().unwrap())
        .args([
            "a_write_that_fails_does_not_put_other_bytes_into_the_next_files",
            "--exact",
        ])
        .env(STATE, lab.state())
        .env(ROOT, lab.root())
        .env(ID, &one.0)
        .output()
        .unwrap();
    passed(&out);
}

/// The same without anyone's ill will: one file too many for the disk. All
/// that come after it, however small, still come back.
#[tokio::test]
async fn a_write_that_fails_costs_that_file_only() {
    if let Some((cp, id)) = handed() {
        let report = cp.restore(&id).await.unwrap();
        assert!(has(&report.skipped, "a"), "the limit did not work");
        assert_eq!(report.skipped, [PathBuf::from("a")], "{report:?}");
        return;
    }
    let lab = Lab::new();
    lab.write("a", vec![b'a'; 4 << 20]);
    for n in 0..20 {
        lab.write(&format!("b{n}"), n.to_string());
    }
    let one = take(&lab.checkpoints(), "one").await;
    lab.remove("a");
    for n in 0..20 {
        lab.remove(&format!("b{n}"));
    }
    let out = Command::new("sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 2048; exec \"$0\" \"$@\""])
        .arg(std::env::current_exe().unwrap())
        .args(["a_write_that_fails_costs_that_file_only", "--exact"])
        .env(STATE, lab.state())
        .env(ROOT, lab.root())
        .env(ID, &one.0)
        .output()
        .unwrap();
    passed(&out);
}

/// Take a checkpoint, let `turn` have its way, and see that both a rewind and
/// the next checkpoint still work.
async fn survives(turn: impl FnOnce(&Lab)) {
    let lab = Lab::new();
    lab.write("a.txt", "before");
    lab.write("sub/b.txt", "b");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("a.txt", "after");
    turn(&lab);
    let restored = tokio::time::timeout(PATIENCE, cp.restore(&one)).await;
    assert!(restored.is_ok(), "the rewind hangs");
    restored.unwrap().unwrap();
    assert_eq!(lab.read("a.txt"), "before");
}

/// Where names do not differ by case, git opens this one as `.gitignore`.
#[tokio::test]
async fn a_pipe_named_gitignore_in_capitals_does_not_stop_a_rewind() {
    survives(|lab| pipe(&lab.root().join("sub/.GITIGNORE"))).await;
}

/// git asks every folder with a `.git` which commit it is at.
#[tokio::test]
async fn a_pipe_as_the_head_of_an_inner_repository_does_not_stop_a_rewind() {
    survives(|lab| {
        for part in ["objects", "refs"] {
            fs::create_dir_all(lab.root().join("sub/x/.git").join(part)).unwrap();
        }
        pipe(&lab.root().join("sub/x/.git/HEAD"));
    })
    .await;
}

#[tokio::test]
async fn a_pipe_as_the_common_folder_of_an_inner_repository_does_not_stop_a_rewind() {
    survives(|lab| {
        for part in ["objects", "refs"] {
            fs::create_dir_all(lab.root().join("sub/x/.git").join(part)).unwrap();
        }
        lab.write("sub/x/.git/HEAD", "ref: refs/heads/main\n");
        pipe(&lab.root().join("sub/x/.git/commondir"));
    })
    .await;
}

/// The second name's file is the first one's: once that is moved aside, its
/// change time is another. The second is not taken for changed by someone else.
#[tokio::test]
async fn two_names_of_one_file_are_both_rewound() {
    let lab = Lab::new();
    lab.write("a", "before");
    fs::hard_link(lab.root().join("a"), lab.root().join("b")).unwrap();
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("a", "after!");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(
        (lab.read("a"), lab.read("b")),
        ("before".into(), "before".into()),
        "{report:?}"
    );
}

#[tokio::test]
async fn two_names_of_one_new_file_are_both_removed() {
    let lab = Lab::new();
    lab.write("kept", "k");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("x", "made by the turn");
    fs::hard_link(lab.root().join("x"), lab.root().join("y")).unwrap();
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(names(&lab.root()), ["kept"], "{report:?}");
}

/// A take never makes such a copy. No step of a rewind follows the path.
#[tokio::test]
async fn a_checkpoint_that_names_the_folder_above_writes_nothing_there() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    take(&cp, "one").await;
    let repo = cp.repo();
    let raw = |object: &str| hex::decode(object).unwrap();
    let blob = plumb(repo, &["hash-object", "-w", "--stdin"], b"escaped");
    let tree = |entry: &[u8], object: &str| {
        let args = ["hash-object", "-t", "tree", "--literally", "-w", "--stdin"];
        plumb(repo, &args, &[entry, b"\0", &raw(object)].concat())
    };
    let inner = tree(b"100644 escaped", &blob);
    let outer = tree(b"40000 ..", &inner);
    let message = b"\"one\"\n\n{\"left_out\":[],\"usual\":[0,0,0],\"odd\":{}}";
    let id = plumb(repo, &["commit-tree", &outer], message);
    plumb(repo, &["update-ref", "refs/keel/checkpoints", &id], b"");
    fs::write(repo.join("ignored").join(&id), "").unwrap();
    let report = cp.restore(&CheckpointId(id)).await;
    let outside = lab.root().with_file_name("escaped");
    assert!(!outside.exists(), "written outside: {report:?}");
}

/// The project's private rules may be a link to anything the user can read.
#[tokio::test]
async fn the_text_behind_a_link_as_private_rules_is_not_kept() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet", "-b", "main"]);
    lab.write("a.txt", "a");
    let secret = lab.root().with_file_name("secret");
    fs::write(&secret, "token-of-alice").unwrap();
    let exclude = lab.root().join(".git/info/exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    let _ = fs::remove_file(&exclude);
    symlink(&secret, &exclude).unwrap();
    let cp = lab.checkpoints();
    let _ = cp.take("one").await;
    let kept = fs::read_to_string(cp.repo().join("info/exclude")).unwrap_or_default();
    assert!(!kept.contains("token-of-alice"));
}

/// One line in the rules does not make each file of a folder cost a reading
/// of the whole folder.
#[tokio::test]
#[ignore = "compares two times: run it by hand, on a quiet machine"]
async fn a_rewind_of_a_large_folder_that_is_ignored_now_is_not_slower_by_far() {
    let lab = Lab::new();
    for n in 0..6000 {
        lab.write(&format!("d/{n}"), "x");
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    // The shortest of three, for the machine may be busy with other things.
    let mut listed = Duration::MAX;
    for _ in 0..3 {
        lab.write("new", "x");
        let began = Instant::now();
        cp.restore(&one).await.unwrap();
        listed = listed.min(began.elapsed());
    }
    lab.write(".gitignore", "d/\n");
    let began = Instant::now();
    cp.restore(&one).await.unwrap();
    let ignored = began.elapsed();
    println!("listed {listed:?}, ignored {ignored:?}");
    assert!(ignored < listed * 6, "{ignored:?}, and {listed:?} listed");
}

/// On purpose: the file that comes back is a new one, made from a copy, and
/// running a program as its owner is a right to give again by hand.
#[tokio::test]
async fn the_setuid_and_setgid_bits_do_not_come_back() {
    let lab = Lab::new();
    lab.write("tool", "#!/bin/sh\n");
    let tool = lab.root().join("tool");
    fs::set_permissions(&tool, Permissions::from_mode(0o4755)).unwrap();
    let mode = |at: &Path| fs::metadata(at).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(&tool), 0o4755);
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.remove("tool");
    let report = cp.restore(&one).await.unwrap();
    assert!(has(&report.restored, "tool"), "{report:?}");
    assert_eq!(mode(&tool), 0o755);
}

// ---- Tried, and held ----

#[tokio::test]
async fn no_name_steers_a_stream() {
    let lab = Lab::new();
    let long = "n".repeat(255);
    let all = [
        "a\ndone\n",
        "\"quoted\"",
        "back\\slash\\n",
        " led",
        "trailing ",
        "-rf",
        "--stdin",
        ":1",
        "tab\there",
        "x blob 3",
        "new\nline/in a\nfolder",
        "\u{1b}[2J",
        "*",
        "[a]",
        "!not",
        "#no",
        long.as_str(),
    ];
    for name in all {
        lab.write(name, name);
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    for name in all {
        lab.write(name, "changed");
    }
    let report = cp.restore(&one).await.unwrap();
    assert!(report.skipped.is_empty(), "{report:?}");
    for name in all {
        assert_eq!(lab.read(name), name);
        lab.remove(name);
    }
    cp.restore(&one).await.unwrap();
    for name in all {
        assert_eq!(lab.read(name), name);
    }
}

/// macOS's own volumes take no such name, so there this shows nothing.
#[tokio::test]
async fn a_name_that_is_not_text_comes_back() {
    let lab = Lab::new();
    lab.write("a", "a");
    let odd = lab.root().join(OsStr::from_bytes(b"\xff\xfe"));
    if fs::write(&odd, "odd").is_err() {
        return;
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    fs::remove_file(&odd).unwrap();
    cp.restore(&one).await.unwrap();
    assert_eq!(fs::read(&odd).unwrap(), b"odd");
}

/// The pattern that keeps git out must fit the folder's name in both forms.
#[tokio::test]
async fn folders_with_odd_names_and_a_pipe_for_rules_do_not_hang() {
    survives(|lab| {
        for name in [
            "e\u{301}",
            "\u{e9}t\u{e9}",
            "a [b]*\\ ",
            "new\nline",
            "!x",
            "#y",
        ] {
            fs::create_dir(lab.root().join(name)).unwrap();
            pipe(&lab.root().join(name).join(".gitignore"));
        }
    })
    .await;
}

#[tokio::test]
async fn a_hard_link_to_a_file_outside_is_cut_not_written_through() {
    let lab = Lab::new();
    lab.write("a", "ours");
    let outside = lab.root().with_file_name("outside");
    fs::write(&outside, "the user's").unwrap();
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.remove("a");
    fs::hard_link(&outside, lab.root().join("a")).unwrap();
    let mode = fs::metadata(&outside).unwrap().mode();
    cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("a"), "ours");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "the user's");
    assert_eq!(fs::metadata(&outside).unwrap().mode(), mode);
}

#[tokio::test]
async fn pipes_and_sockets_where_files_were_stay_and_are_named() {
    let lab = Lab::new();
    lab.write("p", "p");
    lab.write("s", "s");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.remove("p");
    lab.remove("s");
    pipe(&lab.root().join("p"));
    let _socket = std::os::unix::net::UnixListener::bind(lab.root().join("s")).unwrap();
    let report = cp.restore(&one).await.unwrap();
    assert!(has(&report.skipped, "p") && has(&report.skipped, "s"));
    assert!(report.restored.is_empty());
}

#[tokio::test]
async fn a_root_that_became_a_link_is_refused() {
    let lab = Lab::new();
    lab.write("a", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let outside = lab.root().with_file_name("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("theirs"), "t").unwrap();
    fs::rename(lab.root(), lab.root().with_file_name("moved")).unwrap();
    symlink(&outside, lab.root()).unwrap();
    assert!(cp.restore(&one).await.is_err());
    assert!(cp.take("two").await.is_err());
    assert_eq!(names(&outside), ["theirs"]);
}

/// As a rewind that was killed leaves one.
#[tokio::test]
async fn a_leftover_draft_goes_with_a_rewind_and_the_undo_has_it() {
    const DRAFT: &str = ".keel-0123456789abcdef0123456789abcdef";
    let lab = Lab::new();
    lab.write("a", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write(DRAFT, "perhaps the user's file");
    let report: RewindReport = cp.restore(&one).await.unwrap();
    assert!(has(&report.removed, DRAFT) && !lab.has(DRAFT));
    cp.restore(&report.undo.unwrap()).await.unwrap();
    assert_eq!(lab.read(DRAFT), "perhaps the user's file");
}

/// A git that ends in the middle of either stream.
#[tokio::test]
async fn a_git_that_dies_in_a_stream_leaves_no_checkpoint_and_no_wrong_file() {
    const BREAK: &str = "KEEL_REVIEW_BREAK";
    let Some(at) = std::env::var_os(BREAK).map(PathBuf::from) else {
        let dir = tempfile::tempdir().unwrap();
        let path = std::env::var("PATH").unwrap();
        let script = format!(
            "#!/bin/sh\nPATH='{path}'\ncase \"$*\" in\n\
             *'cat-file --batch') [ -e \"$KEEL_REVIEW_BREAK/out\" ] && {{ git \"$@\" | head -c 200000; exit 1; }} ;;\n\
             *fast-import*) [ -e \"$KEEL_REVIEW_BREAK/in\" ] && {{ head -c 200000 | git \"$@\"; exit 1; }} ;;\n\
             esac\nexec git \"$@\"\n"
        );
        let git = dir.path().join("git");
        fs::write(&git, script).unwrap();
        fs::set_permissions(&git, Permissions::from_mode(0o755)).unwrap();
        let test = "a_git_that_dies_in_a_stream_leaves_no_checkpoint_and_no_wrong_file";
        let out = another_process(test)
            .env(BREAK, dir.path())
            .env("PATH", format!("{}:{path}", dir.path().display()))
            .output()
            .unwrap();
        passed(&out);
        return;
    };
    let lab = Lab::new();
    let text = |n: u32| n.to_string().repeat(50_000);
    for n in 10..20 {
        lab.write(&n.to_string(), text(n));
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    for n in 10..20 {
        lab.write(&n.to_string(), text(n + 10));
    }
    fs::write(at.join("in"), "").unwrap();
    assert!(cp.take("cut").await.is_err());
    assert_eq!(cp.list().await.unwrap().len(), 1);
    fs::remove_file(at.join("in")).unwrap();
    fs::write(at.join("out"), "").unwrap();
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.restored.len() + report.skipped.len(), 10);
    assert!(!report.restored.is_empty() && !report.skipped.is_empty());
    for n in 10..20 {
        let back = has(&report.restored, &n.to_string());
        let own = if back { n } else { n + 10 };
        assert!(lab.read(&n.to_string()) == text(own), "{n}");
    }
    fs::remove_file(at.join("out")).unwrap();
    let report = cp.restore(&one).await.unwrap();
    assert!(report.skipped.is_empty());
    assert_eq!(names(&lab.root()).len(), 10);
}

/// An object that is not there, and one that is a tree, stop a rewind before
/// it touches a file.
#[tokio::test]
async fn a_lost_object_is_found_before_a_file_is_touched() {
    let lab = Lab::new();
    lab.write("a", "a");
    let cp = lab.checkpoints();
    take(&cp, "one").await;
    let gone = "1".repeat(40);
    let list = format!("100644 blob {gone}\ta\n");
    let tree = plumb(cp.repo(), &["mktree", "--missing"], list.as_bytes());
    let id = plumb(cp.repo(), &["commit-tree", &tree], b"\"x\"\n\n{}");
    user_git(cp.repo(), &["update-ref", "refs/keel/checkpoints", &id]);
    fs::write(cp.repo().join("ignored").join(&id), "").unwrap();
    lab.write("a", "now");
    lab.write("b", "now");
    assert!(cp.restore(&CheckpointId(id)).await.is_err());
    assert_eq!((lab.read("a"), lab.read("b")), ("now".into(), "now".into()));
}

/// Settings that would make git run a program or look elsewhere, in the
/// project's own repository and in keel's.
#[tokio::test]
async fn settings_that_name_a_program_run_none() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet", "-b", "main"]);
    let ran = lab.root().with_file_name("ran");
    let program = lab.root().with_file_name("program");
    fs::write(
        &program,
        format!("#!/bin/sh\n: > '{}'\ncat\n", ran.display()),
    )
    .unwrap();
    fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
    let program = program.display();
    let more = lab.root().with_file_name("more");
    let text = format!(
        "[core]\n\tfsmonitor = {program}\n\thooksPath = {}\n[filter \"x\"]\n\tclean = {program}\n\
         \tsmudge = {program}\n[diff \"x\"]\n\ttextconv = {program}\n",
        lab.root().with_file_name("hooks").display()
    );
    fs::write(&more, &text).unwrap();
    let include = format!(
        "{text}[includeIf \"gitdir:**\"]\n\tpath = {}\n",
        more.display()
    );
    let hooks = lab.root().with_file_name("hooks");
    fs::create_dir(&hooks).unwrap();
    for hook in ["reference-transaction", "post-index-change"] {
        fs::copy(lab.root().with_file_name("program"), hooks.join(hook)).unwrap();
    }
    lab.write(".gitattributes", "* filter=x diff=x\n");
    lab.write("a", "a");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    for config in [lab.root().join(".git/config"), cp.repo().join("config")] {
        let mut file = fs::File::options().append(true).open(config).unwrap();
        file.write_all(include.as_bytes()).unwrap();
    }
    lab.write("a", "b");
    let two = take(&cp, "two").await;
    cp.diff(&one, Some(&two)).await.unwrap();
    cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("a"), "a");
    assert!(!ran.exists());
}
