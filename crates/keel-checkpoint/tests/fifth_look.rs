//! A fifth look, after the redesign: keel lists the project itself. The tests
//! of the first part each showed a fault, mended since; those of the second
//! hold what was tried and stood.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Lab, pipe, take, user_git};
use keel_checkpoint::GitCheckpoints;
use keel_core::checkpoint::Checkpointer;
use keel_core::config::CheckpointConfig;
use keel_core::ids::CheckpointId;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Far more than a take of a few files needs, and less than keel's own limit.
const PATIENCE: Duration = Duration::from_secs(25);

/// Folders in folders, each called `d`; the last has a file `f`.
struct Deep(PathBuf);

impl Deep {
    /// Made from the bottom up: no such path can be written out, and each
    /// folder made far down costs more than the one above it.
    fn new(top: PathBuf, levels: usize, with_others: bool) -> Self {
        let aside = top.with_file_name("aside");
        fs::create_dir(&top).unwrap();
        fs::write(top.join("f"), "").unwrap();
        for _ in 1..levels {
            fs::create_dir(&aside).unwrap();
            if with_others {
                fs::create_dir(aside.join("e")).unwrap();
            }
            fs::rename(&top, aside.join("d")).unwrap();
            fs::rename(&aside, &top).unwrap();
        }
        Self(top)
    }
}

/// From the top, one level at a time: what removes a whole tree goes down first
/// and takes many minutes, or cannot.
impl Drop for Deep {
    fn drop(&mut self) {
        let aside = self.0.with_file_name("aside");
        loop {
            let is_deeper = fs::rename(self.0.join("d"), &aside).is_ok();
            let _ = fs::remove_dir_all(&self.0);
            if !is_deeper || fs::rename(&aside, &self.0).is_err() {
                return;
            }
        }
    }
}

fn below(lab: &Lab, inside: &str) -> GitCheckpoints {
    let root = lab.root().join(inside);
    GitCheckpoints::new(&lab.state(), &root, &CheckpointConfig::default())
}

fn tree(cp: &GitCheckpoints, id: &CheckpointId) -> Vec<String> {
    let dir = format!("--git-dir={}", cp.repo().display());
    let said = user_git(cp.repo(), &[&dir, "ls-tree", "-r", "--name-only", &id.0]);
    said.lines().map(String::from).collect()
}

// ---- Faults ----

/// git writes a tree of any depth and reads none deeper than 2048 folders
/// (`core.maxTreeDepth`). The take says that all is well, and from then on no
/// rewind works, not even to a checkpoint from before.
#[tokio::test]
async fn folders_far_down_do_not_stop_every_rewind() {
    let lab = Lab::new();
    lab.write("k", "one");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    let _deep = Deep::new(lab.root().join("x"), 2100, false);
    lab.write("k", "two");
    let two = cp.take("two").await.unwrap();
    let mut faults = Vec::new();
    for (id, text) in [(two, "two"), (Some(one), "one")] {
        lab.write("k", "after");
        // One that was refused holds nobody to anything.
        let Some(id) = id else { continue };
        if let Err(e) = cp.restore(&id).await {
            faults.push(format!("to {text}: {e}"));
        } else if lab.read("k") != text {
            faults.push(format!("to {text}: not rewound"));
        }
    }
    assert!(faults.is_empty(), "{faults:#?}");
}

/// Only the last folder is held open: the way to each other one is gone again
/// from the top, and each step costs more the deeper it is. Folders 1000 deep
/// with one beside each take half a minute, and from 2000 there is no
/// checkpoint after a whole one.
#[tokio::test]
async fn a_long_chain_of_folders_does_not_take_a_minute() {
    let lab = Lab::new();
    lab.write("k", "k");
    let _deep = Deep::new(lab.root().join("x"), 2000, true);
    let cp = lab.checkpoints();
    let taken = tokio::time::timeout(PATIENCE, cp.take("one")).await;
    assert!(matches!(taken, Ok(Ok(Some(_)))), "{taken:?}");
}

/// Any folder that a `.git` file names is taken for a repository, and no look
/// at it says whether it is one. The checkpoint is given as a good one, and the
/// rewind to it says nothing of what it did not put back.
#[tokio::test]
async fn a_git_file_that_names_a_plain_folder_does_not_empty_that() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write("src/main", "before");
    lab.write("x/.git", "gitdir: ../src\n");
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("src/main", "after");
    let report = cp.restore(&one).await.unwrap();
    let is_named = report.skipped.iter().any(|p| p.starts_with("src"));
    assert!(lab.read("src/main") == "before" || is_named, "{report:?}");
}

/// The limits hold a folder off for as long as keel runs, also when what was
/// too much is ignored by now, or gone.
#[tokio::test]
async fn a_folder_that_is_small_again_gets_checkpoints_again() {
    let lab = Lab::new();
    lab.write("k", "k");
    let cp = lab.with(&CheckpointConfig {
        max_files: 50,
        ..CheckpointConfig::default()
    });
    take(&cp, "one").await;
    // The packages come before the rules.
    for n in 0..60 {
        lab.write(&format!("node_modules/{n}"), "");
    }
    assert_eq!(cp.take("two").await, Ok(None));
    lab.write(".gitignore", "node_modules/\n");
    let three = cp.take("three").await;
    assert!(matches!(three, Ok(Some(_))), "{three:?}");
}

/// git reads a `HEAD` that is a link to a branch as a link. Once the branches
/// are packed it leads nowhere, and keel takes the project for none: what its
/// rules keep out is copied, and a rewind puts the old text over the new.
#[tokio::test]
async fn a_project_whose_head_is_a_link_keeps_its_rules() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write(".gitignore", ".env\n");
    lab.write("pkg/k", "k");
    lab.git(&["add", "pkg/k"]);
    lab.git(&["commit", "--quiet", "-m", "one"]);
    lab.write("pkg/.env", "old");
    let head = lab.root().join(".git/HEAD");
    let branch = lab.git(&["symbolic-ref", "HEAD"]);
    lab.git(&["pack-refs", "--all"]);
    fs::remove_file(&head).unwrap();
    symlink(branch.trim(), &head).unwrap();
    let said = lab.git(&["status", "--porcelain", "--ignored"]);
    assert!(said.contains("!! pkg/.env"), "{said}");
    let cp = below(&lab, "pkg");
    let one = take(&cp, "one").await;
    lab.write("pkg/.env", "new");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("pkg/.env"), "new", "{report:?}");
}

/// An empty file is enough for the root to be a project of its own, without the
/// rules of the one it lies in.
#[tokio::test]
async fn an_empty_git_file_does_not_take_the_rules_away() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write(".gitignore", ".env\n");
    lab.write("pkg/k", "k");
    lab.write("pkg/.env", "secret");
    lab.write("pkg/.git", "");
    let cp = below(&lab, "pkg");
    let one = cp.take("one").await;
    if let Ok(Some(one)) = one {
        assert_eq!(tree(&cp, &one), ["k"]);
    }
}

/// The turn put a file, or a link, where a folder was. The place of the file in
/// that folder was not free then but blocked, so nothing is noted of it, and
/// what the rewind brought back stays in the way of the undo.
#[tokio::test]
async fn an_undo_gives_the_file_back_that_stood_in_a_folders_place() {
    let mut faults = Vec::new();
    for is_link in [false, true] {
        let lab = Lab::new();
        lab.git(&["init", "--quiet"]);
        lab.write("out/keep", "before");
        let cp = lab.checkpoints();
        let one = take(&cp, "one").await;
        let out = lab.root().join("out");
        fs::remove_dir_all(&out).unwrap();
        fs::create_dir_all(lab.root().join(".git/info")).unwrap();
        lab.write(".git/info/exclude", "out/\n");
        if is_link {
            symlink("nowhere", &out).unwrap();
        } else {
            lab.write("out", "the turn's");
        }
        let report = cp.restore(&one).await.unwrap();
        assert_eq!(lab.read("out/keep"), "before", "{report:?}");
        let undone = cp.restore(&report.undo.unwrap()).await.unwrap();
        if out.symlink_metadata().unwrap().is_dir() {
            faults.push(format!("link {is_link}: {undone:?}"));
        }
    }
    assert!(faults.is_empty(), "{faults:#?}");
}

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

/// A repository needs no name. The user's git takes a folder with these for one
/// and does what its `config` says. Needs a program that writes to keel's state.
#[tokio::test]
async fn a_checkpoint_by_hand_makes_no_repository_without_a_name() {
    let lab = Lab::new();
    lab.write("a.txt", "a");
    let cp = lab.checkpoints();
    take(&cp, "one").await;
    let repo = cp.repo();
    let blob = |text: &str| plumb(repo, &["hash-object", "-w", "--stdin"], text.as_bytes());
    let config = "[core]\n\tbare = true\n[alias]\n\thello = !echo from the checkpoint\n";
    let list = format!(
        "100644 blob {}\tsub/HEAD\n100644 blob {}\tsub/config\n100644 blob {2}\tsub/objects/x\n100644 blob {2}\tsub/refs/x\n",
        blob("ref: refs/heads/main\n"),
        blob(config),
        blob("x"),
    );
    let index = repo.join("by-hand");
    let mut git = Command::new("git");
    git.arg("--git-dir").arg(repo).env("GIT_INDEX_FILE", &index);
    git.args(["update-index", "--add", "--index-info"]);
    let mut child = git.stdin(Stdio::piped()).spawn().unwrap();
    let mut pipe = child.stdin.take().unwrap();
    pipe.write_all(list.as_bytes()).unwrap();
    drop(pipe);
    assert!(child.wait().unwrap().success());
    let mut git = Command::new("git");
    git.arg("--git-dir").arg(repo).env("GIT_INDEX_FILE", &index);
    let made = git.arg("write-tree").output().unwrap().stdout;
    let made = String::from_utf8(made).unwrap();
    let note = b"\"one\"\n\n{\"left_out\":[],\"usual\":[0,0,0],\"odd\":{}}";
    let id = plumb(repo, &["commit-tree", made.trim()], note);
    plumb(repo, &["update-ref", "refs/keel/checkpoints", &id], b"");
    fs::write(repo.join("ignored").join(&id), "").unwrap();
    let report = cp.restore(&CheckpointId(id)).await;
    let sub = lab.root().join("sub");
    let is_one = ["HEAD", "config", "objects", "refs"].map(|p| sub.join(p).exists());
    assert_ne!(is_one, [true; 4], "{report:?}: git says {}", {
        user_git(&sub, &["hello"])
    });
}

/// Nothing of the root's own `.git` is a copy's business, nor is it named.
#[tokio::test]
async fn a_new_work_tree_names_nothing_of_the_projects_repository() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    lab.write("k", "k");
    lab.git(&["add", "k"]);
    lab.git(&["commit", "--quiet", "-m", "one"]);
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.git(&["worktree", "add", "--quiet", "tree"]);
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(report.skipped, [Path::new("tree")], "{report:?}");
}

// ---- Tried, and held ----

fn number(lab: &Lab, path: &[u8]) -> u64 {
    let path = lab.root().join(OsStr::from_bytes(path));
    fs::symlink_metadata(path).unwrap().ino()
}

/// What a checkpoint holds beside what git would list, by the files' numbers:
/// git may print a name in another form.
async fn differences(lab: &Lab) -> Vec<String> {
    let cp = lab.with(&CheckpointConfig {
        max_files: 1_000_000,
        ..CheckpointConfig::default()
    });
    let one = take(&cp, "one").await;
    let ask = |at: &Path, args: &[&str]| -> BTreeSet<(u64, String)> {
        let mut git = Command::new("git");
        git.args(args).current_dir(at);
        git.env("GIT_CONFIG_GLOBAL", "/dev/null");
        let out = git.env("GIT_CONFIG_NOSYSTEM", "1").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let all = out.stdout.split(|b| *b == 0).filter(|p| !p.is_empty());
        all.map(|p| (number(lab, p), String::from_utf8_lossy(p).into_owned()))
            .collect()
    };
    let keel = ask(cp.repo(), &["ls-tree", "-r", "-z", "--name-only", &one.0]);
    let git = ask(
        &lab.root(),
        &["ls-files", "-z", "--others", "--exclude-standard"],
    );
    let lacks = |all: &BTreeSet<(u64, String)>, n: u64| all.iter().all(|(other, _)| *other != n);
    let less = keel.iter().filter(|(n, _)| lacks(&git, *n));
    let more = git.iter().filter(|(n, _)| lacks(&keel, *n));
    less.map(|(_, p)| format!("keel copies {p:?}"))
        .chain(more.map(|(_, p)| format!("keel ignores {p:?}")))
        .collect()
}

/// Two slashes after `**`: git matches nothing with it, keel every folder. So
/// keel ignores more, and with a `!` before it less.
#[tokio::test]
async fn a_rule_that_ends_with_stars_and_two_slashes_means_what_it_means_to_git() {
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    for path in ["logs/a", "logs/deep/b", "more/deep/c"] {
        lab.write(path, "");
    }
    lab.write(".gitignore", "**//\n");
    let mut odd = differences(&lab).await;
    lab.write(".gitignore", "deep\n!**//\n");
    odd.extend(differences(&lab).await);
    assert!(odd.is_empty(), "{odd:#?}");
}

/// Lines of the usual rule files, with CRLF and a byte order mark, and names
/// that each is easily got wrong for.
#[tokio::test]
async fn the_rules_real_projects_write_mean_what_they_mean_to_git() {
    const RULES: &str = "\u{feff}node_modules/|*.log|npm-debug.log*|.env|.env.*|!.env.example|.yarn/*|\
        !.yarn/patches|/dist|**/*.rs.bk|/target|__pycache__/|*.py[cod]|*$py.class|env/|[Bb]in/|\
        [Oo]bj/|[Dd]ebug/|*.xcodeproj/*|!*.xcodeproj/project.pbxproj|!*.xcodeproj/xcshareddata/|\
        .idea/**/workspace.xml|.vscode/*|!.vscode/*.code-snippets|*.sw[a-p]|[._]*.s[a-v][a-z]|\
        [._]ss[a-gi-z]|Icon\r|._*|*~|.\\#*|\\#*\\#|~$*|data/*|!data/.gitkeep|logs/**/*.txt|\
        notes\u{a0}| lead|build/   |src/**/gen/|*.[oa]|vendor/bundle|!vendor/|.DS_Store?|\
        Thumbs.db:encryptable|$RECYCLE.BIN/|(*)/";
    const PATHS: &str = "node_modules/x|p/node_modules/y/z|a.log|npm-debug.log.1|.env|.env.local|\
        .env.example|p/.env|.yarn/cache/x|.yarn/patches/x|dist/x|p/dist/x|a.rs.bk|p/a.rs.bk|\
        target/x|p/target/x|__pycache__/x|a.pyc|a$py.class|env/x|bin/x|p/Obj/x|Debug|\
        A.xcodeproj/project.pbxproj|A.xcodeproj/xcuserdata/u|A.xcodeproj/xcshareddata/s|\
        .idea/a/workspace.xml|.idea/workspace.xml|.idea/misc.xml|.vscode/launch.json|\
        .vscode/a.code-snippets|a.swp|.a.swp|.swp|.ssa|Icon|Icon\r|p/icon/x|._a|a~|.#a|#a#|~$doc|\
        data/a.csv|data/.gitkeep|data/s/x|logs/a.txt|logs/a/b/c.txt|notes|notes\u{a0}|lead| lead|\
        build/x|src/gen/x|src/a/b/gen/x|a.o|a.a|vendor/bundle/x|vendor/k|.DS_Store|.DS_Storex|\
        Thumbs.db:encryptable|$RECYCLE.BIN/x|(a)/x|mine|p/mine";
    let lab = Lab::new();
    lab.git(&["init", "--quiet"]);
    fs::create_dir_all(lab.root().join(".git/info")).unwrap();
    lab.write(".git/info/exclude", "mine\n");
    lab.write(".gitignore", RULES.replace('|', "\r\n"));
    for path in PATHS.split('|') {
        lab.write(path, "");
    }
    let odd = differences(&lab).await;
    assert!(odd.is_empty(), "{odd:#?}");
}

/// Object files beside their sources: only what is not ignored counts for the
/// limit on what a copy names.
#[tokio::test]
async fn many_ignored_files_outside_ignored_folders_are_no_reason_to_refuse() {
    let lab = Lab::new();
    lab.write(".gitignore", "*.o\n");
    lab.write("k", "before");
    for n in 0..10_500 {
        lab.write(&format!("src/{}/{n}.o", n % 50), "");
    }
    let cp = lab.checkpoints();
    let one = take(&cp, "one").await;
    lab.write("k", "after");
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(lab.read("k"), "before");
    assert!(report.skipped.is_empty());
}

/// The rules go while the ignored files stay: a rewind leaves them alone.
#[tokio::test]
async fn an_ignored_file_outlives_the_rules_that_named_it() {
    for closed in [false, true] {
        let lab = Lab::new();
        lab.write(".gitignore", ".env\ndata/\n");
        lab.write(".env", "old");
        lab.write("data/db", "old");
        let cp = lab.checkpoints();
        let one = take(&cp, "one").await;
        lab.remove(".gitignore");
        if closed {
            pipe(&lab.root().join(".gitignore"));
        }
        lab.write(".env", "new");
        lab.write("data/db", "new");
        lab.write("data/more", "new");
        let report = cp.restore(&one).await.unwrap();
        for path in [".env", "data/db", "data/more"] {
            assert_eq!(lab.read(path), "new", "{report:?}");
        }
    }
}
