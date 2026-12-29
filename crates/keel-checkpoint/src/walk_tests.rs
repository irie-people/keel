//! What the comparison with git (`as_git`) does not hold.

use super::*;
use crate::files::DEEPEST;
use keel_core::checkpoint::Checkpointer;
use keel_core::config::CheckpointConfig;
use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Command;

struct Lab {
    _dir: tempfile::TempDir,
    top: PathBuf,
    state: PathBuf,
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(base.join("top")).unwrap();
        Self {
            top: base.join("top"),
            state: base.join("state"),
            _dir: dir,
        }
    }

    /// The same, the top of a project.
    fn project() -> Self {
        let lab = Self::new();
        lab.write(".git/HEAD", "ref: refs/heads/main\n");
        lab
    }

    fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        let path = self.top.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn pipe(&self, path: &str) {
        let path = self.top.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let made = Command::new("mkfifo").arg(path).status().unwrap();
        assert!(made.success());
    }

    fn mode(&self, path: &str, mode: u32) {
        fs::set_permissions(self.top.join(path), Permissions::from_mode(mode)).unwrap();
    }

    fn at(&self, inside: &str, config: &CheckpointConfig) -> GitCheckpoints {
        GitCheckpoints::new(&self.state, &self.top.join(inside), config)
    }

    async fn walk(&self, inside: &str, limit: Option<usize>) -> Result<Walked, Error> {
        let cp = self.at(inside, &CheckpointConfig::default());
        cp.locked().await.unwrap().walk(limit).await
    }

    /// Files, apart, unseen and ignored, each in one line.
    async fn list(&self, inside: &str) -> [String; 4] {
        match self.walk(inside, Some(1000)).await {
            Ok(Walked::Done(l)) => [l.files, l.apart, l.unseen, l.ignored].map(|all| line(&all)),
            other => panic!("{other:?}"),
        }
    }
}

fn line(all: &BTreeSet<Rel>) -> String {
    let all: Vec<_> = all.iter().map(|p| String::from_utf8_lossy(p)).collect();
    all.join(" ")
}

#[tokio::test]
async fn what_stands_there_is_told_by_its_kind_and_a_link_is_not_followed() {
    let lab = Lab::new();
    lab.write("f", "");
    lab.write("dir/g", "");
    fs::create_dir(lab.top.join("empty")).unwrap();
    symlink("dir", lab.top.join("to-dir")).unwrap();
    symlink("nowhere", lab.top.join("lost")).unwrap();
    lab.pipe("p");
    lab.pipe("dir/q.log");
    lab.write(".gitignore", "*.log\nlost/\n");
    // A rule for folders does not mean a link.
    assert_eq!(
        lab.list("").await,
        [".gitignore dir/g f lost to-dir", "", "p", "dir/q.log"]
    );
}

#[tokio::test]
async fn an_ignored_folder_is_never_opened() {
    let lab = Lab::new();
    lab.write("k", "");
    lab.write(".gitignore", "no\nrules\nrepo\n.hg\n");
    lab.write("no/f", "");
    lab.pipe("rules/.gitignore");
    lab.pipe("repo/.git/HEAD");
    lab.write(".hg/f", "");
    lab.mode("no", 0);
    let said = lab.list("").await;
    lab.mode("no", 0o755);
    assert_eq!(said, [".gitignore k", "", "", ".hg/ no/ repo/ rules/"]);
}

/// Each folder has a file `f` that must not be listed, and none a word but its
/// name.
#[tokio::test]
async fn each_way_to_be_set_apart() {
    type Make = fn(&Lab);
    let ways: [(&str, Make); 17] = [
        ("x/deep/_darcs", |_| ()),
        (".SVN", |_| ()),
        ("bare", |l| {
            l.write("bare/HEAD", "");
            l.write("bare/objects/x", "");
            l.write("bare/refs/x", "");
        }),
        ("linked", |l| {
            symlink("nowhere", l.top.join("linked/HEAD")).unwrap();
            l.write("linked/commondir", "..");
        }),
        ("inner", |l| l.write("inner/.git/HEAD", "x")),
        ("empty", |l| {
            fs::create_dir(l.top.join("empty/.git")).unwrap()
        }),
        ("capitals", |l| l.write("capitals/.GIT/x", "")),
        ("file", |l| l.write("file/.git", "nothing much")),
        ("link", |l| {
            symlink("nowhere", l.top.join("link/.git")).unwrap()
        }),
        ("pipe", |l| l.pipe("pipe/.git")),
        ("closed", |l| l.mode("closed", 0)),
        ("entered-only", |l| l.mode("entered-only", 0o111)),
        ("rules-pipe", |l| l.pipe("rules-pipe/.gitignore")),
        ("rules-closed", |l| {
            l.write("rules-closed/.gitignore", "f");
            l.mode("rules-closed/.gitignore", 0);
        }),
        ("rules-large", |l| {
            l.write("rules-large/.gitignore", vec![b'#'; 1024 * 1024 + 1]);
        }),
        ("rules-huge", |l| {
            // More than the matcher takes.
            let rules = (0..60_000).map(|n| format!("*{n}?*\n"));
            l.write("rules-huge/.gitignore", rules.collect::<String>());
        }),
        ("store", |l| {
            // By what it holds, whoever names it.
            l.write("by-name/.git", "gitdir: ../store\n");
            for part in ["store/HEAD", "store/objects/x", "store/refs/x"] {
                l.write(part, "");
            }
        }),
    ];
    for (folder, make) in ways {
        let lab = Lab::new();
        lab.write("k", "");
        lab.write(&format!("{folder}/f"), "");
        make(&lab);
        let said = lab.list("").await;
        for closed in ["closed", "entered-only"] {
            if folder == closed {
                lab.mode(closed, 0o755);
            }
        }
        let other = if folder == "store" { "by-name/ " } else { "" };
        let apart = format!("{other}{folder}/");
        assert_eq!(said, ["k", &apart, "", ""], "{folder}");
    }
}

/// What such a file says makes no repository of a folder, nor is the root's own
/// `.git` anyone's business.
#[tokio::test]
async fn a_git_file_sets_nothing_apart_but_the_folder_it_is_in() {
    let lab = Lab::project();
    lab.write("src/f", "");
    lab.write("half/HEAD", "");
    lab.write("half/objects/x", "");
    lab.write("way/commondir", "../src");
    lab.write(".git/worktrees/w/HEAD", "");
    lab.write(".git/worktrees/w/commondir", "../..");
    for (n, to) in ["src", "half", "way", ".git/worktrees/w", ".", "none"]
        .into_iter()
        .enumerate()
    {
        lab.write(&format!("by/{n}/.git"), format!("gitdir: ../../{to}\n"));
        lab.write(&format!("by/{n}/f"), "");
    }
    let apart = "by/0/ by/1/ by/2/ by/3/ by/4/ by/5/";
    let files = "half/HEAD half/objects/x src/f way/commondir";
    assert_eq!(lab.list("").await, [files, apart, "", ""]);
}

/// The last folder keel goes into, and the first it does not.
#[tokio::test]
async fn a_folder_too_far_down_is_set_apart_and_named() {
    let lab = Lab::new();
    lab.write("k", "before");
    let last = "d/".repeat(DEEPEST);
    lab.write(&format!("{last}f"), "before");
    let cp = lab.at("", &CheckpointConfig::default());
    let one = cp.take("one").await.unwrap().unwrap();
    lab.write(&format!("{last}d/f"), "");
    lab.write(&format!("{last}d/d/f"), "");
    let [files, apart, ..] = lab.list("").await;
    assert_eq!(files, format!("{last}f k"));
    assert_eq!(apart, format!("{last}d/"));
    let two = cp.take("two").await.unwrap().unwrap();
    for id in [one, two] {
        lab.write("k", "after");
        fs::remove_file(lab.top.join(format!("{last}f"))).unwrap();
        let report = cp.restore(&id).await.unwrap();
        assert_eq!(report.restored.len(), 2, "{report:?}");
        assert_eq!(report.skipped, [PathBuf::from(&apart)]);
    }
}

/// An error that says nothing of the folder must not leave it out of a copy.
#[test]
fn only_what_an_error_says_of_the_folder_sets_it_apart() {
    let by = |e: Errno| Gone::by(e.into());
    for e in [Errno::ACCESS, Errno::PERM, Errno::LOOP] {
        assert!(matches!(by(e), Gone::Apart), "{e}");
    }
    assert!(matches!(Gone::by(io::Error::other("ours")), Gone::Apart));
    for e in [Errno::NOENT, Errno::NOTDIR] {
        assert!(matches!(by(e), Gone::Past), "{e}");
    }
    for e in [
        Errno::MFILE,
        Errno::NFILE,
        Errno::IO,
        Errno::STALE,
        Errno::TIMEDOUT,
        Errno::NOMEM,
        Errno::INTR,
    ] {
        assert!(matches!(by(e), Gone::End(Walked::Failed(_))), "{e}");
    }
}

#[tokio::test]
async fn a_path_too_long_to_follow_is_set_apart() {
    let lab = Lab::new();
    lab.write("k", "");
    let part = "n".repeat(255);
    // Made step by step: no such path can be written out.
    let mut at = Folder::open(&lab.top).unwrap();
    for _ in 0..LONGEST / 256 + 2 {
        at = at.make(part.as_bytes()).unwrap();
    }
    let said = match lab.walk("", None).await {
        Ok(Walked::Done(listing)) => listing,
        other => panic!("{other:?}"),
    };
    assert_eq!(line(&said.files), "k");
    assert_eq!(said.apart.len(), 1);
    let apart = said.apart.first().unwrap();
    assert!(apart.len() > LONGEST && apart.len() < LONGEST + 300);
    // The folder's own remover cannot go down there either.
    drop(at);
    let top = lab.top.join(&part);
    assert!(
        Command::new("rm")
            .arg("-rf")
            .arg(top)
            .status()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn the_roots_own_git_is_not_listed_and_sets_nothing_apart() {
    let ways: [fn(&Lab); 6] = [
        |l| l.write("pkg/.git/config", "x"),
        |l| l.write("pkg/.git", "gitdir: nowhere"),
        |l| l.write("pkg/.git", ""),
        |l| symlink("nowhere", l.top.join("pkg/.git")).unwrap(),
        |l| l.pipe("pkg/.git"),
        |l| {
            l.pipe("pkg/.git/HEAD");
            l.pipe("pkg/.git/commondir");
        },
    ];
    for (n, make) in ways.into_iter().enumerate() {
        for lab in [Lab::new(), Lab::project()] {
            lab.write("pkg/k", "");
            make(&lab);
            assert_eq!(lab.list("pkg").await, ["k", "", "", ""], "way {n}");
        }
    }
}

/// None of them are rules for git, and it goes on.
#[tokio::test]
async fn a_link_or_a_folder_in_the_place_of_rules_says_nothing() {
    let lab = Lab::project();
    lab.write("rules", "f\n");
    lab.write("a/f", "");
    symlink("../rules", lab.top.join("a/.gitignore")).unwrap();
    lab.write("b/f", "");
    fs::create_dir(lab.top.join("b/.gitignore")).unwrap();
    symlink("rules", lab.top.join(".gitignore")).unwrap();
    // But a link is followed there.
    fs::create_dir(lab.top.join(".git/info")).unwrap();
    symlink("../../rules", lab.top.join(".git/info/exclude")).unwrap();
    assert_eq!(
        lab.list("").await,
        [".gitignore a/.gitignore rules", "", "", "a/f b/f"]
    );
}

/// The root's, one above it, and the private ones: a take says so, and a
/// rewind goes on without a listing.
#[tokio::test]
async fn rules_that_cannot_be_read_and_count_for_all() {
    for rules in [
        "a/pkg/.gitignore",
        "a/.gitignore",
        ".gitignore",
        ".git/info/exclude",
    ] {
        let ways: [fn(&Lab, &str); 3] = [
            |l, at| l.pipe(at),
            |l, at| l.write(at, vec![b'#'; 1024 * 1024 + 1]),
            |l, at| {
                l.write(at, "x");
                l.mode(at, 0);
            },
        ];
        for make in ways {
            let lab = Lab::project();
            lab.write("a/pkg/k", "before");
            lab.write("a/pkg/sub/f", "");
            let cp = lab.at("a/pkg", &CheckpointConfig::default());
            let one = cp.take("one").await.unwrap().unwrap();
            lab.write("a/pkg/k", "after");
            make(&lab, rules);
            let said = cp.take("two").await.unwrap_err().to_string();
            let why = "the project's ignore rules (.gitignore or .git/info/exclude) cannot be read";
            assert!(said.contains(why), "{said}");
            let Ok(Walked::Done(listing)) = lab.walk("a/pkg", None).await else {
                panic!("a rewind must go on");
            };
            assert!(listing.files.is_empty() && listing.unseen.contains(b"k".as_slice()));
            assert_eq!(line(&listing.apart), "sub/");
            let report = cp.restore(&one).await.unwrap();
            let k = fs::read_to_string(lab.top.join("a/pkg/k")).unwrap();
            assert_eq!(k, "before", "{rules}: {report:?}");
        }
    }
}

#[tokio::test]
async fn rules_above_the_root_count_and_the_nearest_decides() {
    let lab = Lab::project();
    lab.write(".gitignore", "*.log\n/a/pkg/x\n/pkg\n!kept\n");
    lab.write("a/.gitignore", "!b.log\npkg/y\n/z\n");
    lab.write(".git/info/exclude", "private\nkept\n");
    for name in [
        "a.log", "b.log", "c.log", "x", "y", "z", "private", "kept", "pkg",
    ] {
        lab.write(&format!("a/pkg/{name}"), "");
    }
    lab.write("a/pkg/.gitignore", "!c.log\n");
    assert_eq!(
        lab.list("a/pkg").await,
        [
            ".gitignore b.log c.log kept pkg z",
            "",
            "",
            "a.log private x y"
        ]
    );
    // Above the top, they are another project's.
    lab.write("a/.git/HEAD", "");
    assert_eq!(
        lab.list("a/pkg").await,
        [
            ".gitignore a.log b.log c.log kept pkg private x z",
            "",
            "",
            "y"
        ]
    );
}

#[tokio::test]
async fn a_root_that_its_project_ignores_is_on_its_own() {
    for (file, rule) in [
        (".gitignore", "/a"),
        (".gitignore", "pkg/"),
        ("a/.gitignore", "*"),
        (".git/info/exclude", "a/pkg"),
    ] {
        let lab = Lab::project();
        lab.write("a/pkg/k.log", "");
        lab.write("a/pkg/own", "");
        lab.write("a/pkg/.gitignore", "own\n");
        lab.write(file, format!("*.log\n{rule}\n"));
        assert_eq!(
            lab.list("a/pkg").await,
            [".gitignore k.log", "", "", "own"],
            "{file} {rule}"
        );
    }
}

/// Made by hand as `git worktree add` makes it: the private rules are those of
/// the repository it shares.
#[tokio::test]
async fn the_private_rules_of_a_linked_work_tree_are_the_shared_ones() {
    let lab = Lab::new();
    lab.write("main/.git/HEAD", "");
    lab.write("main/.git/info/exclude", "shared\n");
    lab.write("main/.git/worktrees/w/commondir", "../..\n");
    lab.write("main/.git/worktrees/w/info/exclude", "k\n");
    lab.write("w/.git", "gitdir: ../main/.git/worktrees/w\n");
    lab.write("w/shared", "");
    lab.write("w/k", "");
    assert_eq!(lab.list("w").await, ["k", "", "", "shared"]);
}

#[tokio::test]
async fn keels_own_folder_is_passed_over() {
    let lab = Lab::new();
    lab.write("k", "");
    lab.write("keel/session", "");
    let state = lab.top.join("keel");
    let cp = GitCheckpoints::new(&state, &lab.top, &CheckpointConfig::default());
    let Ok(Walked::Done(listing)) = cp.locked().await.unwrap().walk(None).await else {
        panic!("no listing");
    };
    assert_eq!(line(&listing.files), "k");
    assert!(listing.apart.is_empty() && listing.ignored.is_empty());
}

#[tokio::test]
async fn the_limit_counts_files_and_not_what_is_ignored() {
    let lab = Lab::new();
    lab.write(".gitignore", "*.log\n");
    for n in 0..4 {
        lab.write(&format!("sub/{n}"), "");
        lab.write(&format!("sub/{n}.log"), "");
    }
    assert!(matches!(lab.walk("", Some(5)).await, Ok(Walked::Done(_))));
    assert!(matches!(lab.walk("", Some(4)).await, Ok(Walked::TooMany)));
}

/// A tree made to put megabytes into every checkpoint's note.
#[tokio::test]
async fn too_much_that_can_only_be_named_is_refused_and_a_rewind_goes_on() {
    let lab = Lab::new();
    lab.write("k", "before");
    let cp = lab.at("", &CheckpointConfig::default());
    let one = cp.take("one").await.unwrap().unwrap();
    lab.write("k", "after");
    let long = "n".repeat(200);
    let folder = [long.as_str(); 4].join("/");
    fs::create_dir_all(lab.top.join(&folder)).unwrap();
    let names = (0..LONGEST_NAMED / 800 + 1).map(|n| n.to_string());
    let made = Command::new("mkfifo")
        .args(names)
        .current_dir(lab.top.join(&folder))
        .status();
    assert!(made.unwrap().success());
    assert!(matches!(lab.walk("", Some(9)).await, Ok(Walked::TooOdd)));
    assert_eq!(cp.take("two").await, Ok(None));
    let report = cp.restore(&one).await.unwrap();
    assert_eq!(fs::read_to_string(lab.top.join("k")).unwrap(), "before");
    assert_eq!(report.skipped, [PathBuf::from(format!("{long}/"))]);
}

/// Before the walk comes to a folder, and after it went through it.
#[test]
fn a_repository_that_appears_meanwhile_is_not_walked_into() {
    let lab = Lab::new();
    lab.write("a/f", "");
    lab.write("b/f", "");
    let mut walk = Walk {
        root: lab.top.clone(),
        reader: Reader::new(Arc::new(Folder::open(&lab.top).unwrap())),
        own: None,
        limit: None,
        time: Time {
            stop: Arc::default(),
            until: Instant::now() + WALK_LIMIT,
        },
        named: 0,
        listing: Listing::default(),
        todo: Vec::new(),
    };
    let next = |rel: &[u8]| Next {
        rel: rel.to_vec(),
        seen: rel.to_vec(),
        rules: Rules::default(),
    };
    assert!(matches!(walk.folder(&next(b"")), Gone::Through));
    assert_eq!(walk.todo.len(), 2);
    lab.write("a/.git/config", "");
    assert!(matches!(walk.folder(&next(b"a/")), Gone::Apart));
    assert!(matches!(walk.folder(&next(b"b/")), Gone::Through));
    lab.write("b/.git/config", "");
    assert_eq!(walk.todo.len(), 2, "no folder of b/ was seen");
    assert_eq!(line(&walk.listing.files), "b/f");
}
