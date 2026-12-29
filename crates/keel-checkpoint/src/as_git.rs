//! What keel lists beside what real git lists, in the same project.

use crate::GitCheckpoints;
use crate::files::{Rel, path_of};
use crate::walk::Walked;
use keel_core::config::CheckpointConfig;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The parts of the generated paths. Few, so that rules hit.
const NAMES: [&str; 22] = [
    "a",
    "b",
    "c",
    "ab",
    "a b",
    "Foo",
    "foo.log",
    "x.log",
    "Build",
    "out",
    "[x]",
    "x*",
    "{a,b}",
    "a ",
    "#h",
    "!n",
    "a\\",
    "a\t",
    "caf\u{e9}",
    "cafe\u{301}",
    "e\u{301}\u{1f389}",
    "\u{212b}",
];

/// Each means something that is easily got wrong.
const RULES: &[&str] = &[
    // Bound to their folder, or not.
    "a",
    "/a",
    "a/",
    "/a/",
    "a/b",
    "/a/b",
    "a/b/",
    "b/c",
    "//a",
    "a//",
    "a//b",
    "**//",
    "/**//",
    "**///",
    "a/**//",
    "**//a",
    "a//**",
    "a/**//b",
    "*//",
    "a\\//b",
    "a/\\/b",
    "**\\//",
    "[x//]*",
    "a[//]b",
    "[//]",
    "\\/a",
    "a\\/b",
    "a\\/",
    "Foo",
    "/Foo/",
    "a/Foo",
    "out/",
    "/out",
    "x.log/",
    "./a",
    "../a",
    // Stars.
    "*",
    "*/",
    "/*",
    "/*/",
    "*.log",
    "a*",
    "*a",
    "a/*",
    "a/*/c",
    "*/b",
    "**",
    "**/",
    "/**",
    "**/a",
    "**/a/b",
    "a/**",
    "a/**/",
    "a/**/b",
    "a/**/*",
    "**/b/**",
    "a/**b",
    "a/**\\/b",
    "a/a**\\/b",
    "[a-\u{e9}]",
    "[\u{e9}-a]",
    "[]-a]",
    "[]-\u{e9}]",
    "a**",
    "**a/b",
    "a/a**/b",
    "***",
    "a/***/b",
    "a/***",
    "**/**/a",
    "a/**/**/b",
    "*?*",
    "*.*",
    "*b*",
    "x\\*",
    // One character, and classes.
    "?",
    "??",
    "a?",
    "?/b",
    "a[ ]b",
    "[ab]",
    "[a-c]",
    "[!a]",
    "[^a-b]",
    "[c-a]",
    "[a-",
    "[a",
    "[",
    "[]",
    "[]a]",
    "[!]a]",
    "[a-]",
    "[-a]",
    "[a\\]b]",
    "[\\a]",
    "[\\[]x]",
    "\\[x\\]",
    "[[]x[]]",
    "[a/]b",
    "a[/]b",
    "a[!x]b",
    "[a-c-e]",
    "[[:alpha:]]",
    "[[:upper:]]oo",
    "[[:foo:]]",
    "[[:alpha:]",
    "[[:space:][:digit:]]",
    "a[[:blank:]]b",
    "[^[:lower:]]*",
    "[*]",
    "x[*]",
    "[?]",
    "[+--]",
    // The letters' size.
    "foo",
    "FOO.LOG",
    "\\Foo",
    "\\foo",
    "[F]oo",
    "[f]oo",
    "[F-G]oo",
    "[E-f]oo",
    "[!F]oo",
    "BUILD/",
    "[a-f]uild",
    "[A-F]uild",
    "*.LOG",
    "CAF\u{c9}",
    // Braces are only letters.
    "{a,b}",
    "{a,b",
    "a}",
    "{a",
    // Taken back.
    "!a",
    "!/a",
    "!a/",
    "!a/b",
    "!*.log",
    "!*/",
    "!**//",
    "!a//b",
    "!a/**",
    "!\\!n",
    "!",
    "!/",
    "/",
    "!foo.log",
    // Ends, starts and what is no rule.
    "a ",
    "a  ",
    "a\\ ",
    "a\\  ",
    "a\\\\ ",
    "a\t",
    "a \t",
    " a",
    "\\ a",
    "a b",
    "a\\ b",
    "#h",
    "\\#h",
    "\\!n",
    "!#h",
    "",
    " ",
    "\\",
    "a\\",
    "a\\\\",
    "a\r",
    "a \r",
    "\\a",
    "a\0b",
    "\u{feff}a",
    // Names in two forms, and beyond a table.
    "caf\u{e9}",
    "cafe\u{301}",
    "caf?",
    "caf??",
    "caf[\u{e9}]",
    "caf[\u{e9}][\u{e9}]",
    "caf[!x]*",
    "e\u{301}\u{1f389}",
    "\u{e9}\u{1f389}",
    "\u{212b}",
    "\u{c5}",
    "\u{1f389}",
    "*\u{1f389}",
    "????",
];

/// Numbers that are the same each time (xorshift).
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).unwrap() % n
    }

    fn of<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len())]
    }
}

struct Lab {
    _dir: tempfile::TempDir,
    top: PathBuf,
    state: PathBuf,
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let top = fs::canonicalize(dir.path()).unwrap().join("top");
        fs::create_dir(&top).unwrap();
        let lab = Self {
            state: dir.path().join("state"),
            top,
            _dir: dir,
        };
        lab.git(&lab.top, &["init", "--quiet", "--template="]);
        lab
    }

    fn command(&self, at: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new("git");
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            cmd.env_remove(name);
        }
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "core.excludesFile=/dev/null"])
            .args(["-c", "core.precomposeUnicode=true"])
            .args(args)
            .current_dir(at);
        cmd
    }

    fn git(&self, at: &Path, args: &[&str]) -> Vec<u8> {
        let out = self.command(at, args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        out.stdout
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.top.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Files, links and folders, as far as they can stand beside each other.
    fn plant(&self, dice: &mut Dice) {
        for _ in 0..30 + dice.below(31) {
            let parts: Vec<_> = (0..=dice.below(4)).map(|_| dice.of(&NAMES)).collect();
            let path = self.top.join(parts.join("/"));
            if fs::create_dir_all(path.parent().unwrap()).is_err() {
                continue;
            }
            let _ = match dice.below(10) {
                0 => symlink("a", &path),
                1 => fs::create_dir(&path),
                _ => fs::File::create_new(&path).map(drop),
            };
        }
    }

    /// Where the two answers differ, by keel's names: what only keel ignores or
    /// leaves out, and what only git does. `None` where the project ignores
    /// the root.
    async fn compare(&self, inside: &str, folds: Option<bool>) -> Option<Vec<String>> {
        let root = self.top.join(inside);
        let cp = GitCheckpoints::new(&self.state, &root, &CheckpointConfig::default());
        let mut cp = cp.locked().await.unwrap();
        cp.folds_case = folds.unwrap_or(cp.folds_case);
        let folds = format!("core.ignoreCase={}", cp.folds_case);
        let list = |how: &[&str]| {
            let args = [
                "-c",
                &folds,
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
            ];
            self.git(&root, &[&args[..], how].concat())
        };
        if !inside.is_empty() {
            // git lists nothing of a folder that it is asked from and ignores.
            let args = ["-c", &folds, "check-ignore", "--no-index", inside];
            let said = self.command(&self.top, &args).output().unwrap();
            if said.status.success() {
                return None;
            }
        }
        let files: BTreeSet<Rel> = list(&[])
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(<[u8]>::to_vec)
            .collect();
        let ignored = ignored_whole(&list(&["--ignored", "--directory"]));
        let Walked::Done(listing) = cp.walk(None).await.unwrap() else {
            panic!("no listing");
        };
        assert!(listing.unseen.is_empty() && listing.apart.is_empty());
        // By the files' numbers: git may print a name in another form.
        let known = |all: &BTreeSet<Rel>| -> BTreeMap<u64, String> {
            all.iter()
                .map(|p| {
                    let number = fs::symlink_metadata(root.join(path_of(p))).unwrap().ino();
                    (number, format!("{:?}", OsStr::from_bytes(p)))
                })
                .collect()
        };
        let mut odd = Vec::new();
        for (what, git, keel) in [
            ("file", known(&files), known(&listing.files)),
            ("ignored", known(&ignored), known(&listing.ignored)),
        ] {
            let only = |a: &BTreeMap<u64, String>, b: &BTreeMap<u64, String>, who: &str| {
                let more = a.iter().filter(|(n, _)| !b.contains_key(n));
                more.map(|(_, p)| format!("{what} {p} by {who} only"))
                    .collect::<Vec<_>>()
            };
            odd.extend(only(&git, &keel, "git"));
            odd.extend(only(&keel, &git, "keel"));
        }
        Some(odd)
    }
}

/// What git printed of the ignored files and folders. `./` is the folder it was
/// asked from, when all in that is ignored.
fn ignored_whole(said: &[u8]) -> BTreeSet<Rel> {
    let all: BTreeSet<Rel> = said
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty() && *p != b"./")
        .map(<[u8]>::to_vec)
        .collect();
    // git also names a folder whose files are each ignored, and then its
    // files. That folder is not ignored: a new file in it would be new.
    let next = all.iter().skip(1).map(Some).chain([None]);
    all.iter()
        .zip(next)
        .filter(|(entry, next)| {
            !(entry.ends_with(b"/") && next.is_some_and(|n| n.starts_with(entry)))
        })
        .map(|(entry, _)| entry.clone())
        .collect()
}

/// Every rule by itself, with letters of either size told apart and not.
#[tokio::test]
async fn each_rule_means_what_it_means_to_git() {
    let lab = Lab::new();
    for name in NAMES {
        lab.write(&format!("deep/{name}/b/c"), "");
        lab.write(&format!("files/{name}"), "");
    }
    for path in [
        "b", "Foo", "a/b/c", "a/x/y/b", "a/ab/b", "x/a/b", "ab/b", "c/e", "ad",
    ] {
        let path = lab.top.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _ = fs::write(path, "");
    }
    let mut odd = Vec::new();
    for folds in [false, true] {
        for rule in RULES {
            // The second line shows what the first takes back.
            let text = match rule.strip_prefix('!') {
                Some(_) => format!("*.log\na\nb\n!n\n{rule}\n"),
                None => format!("{rule}\n"),
            };
            lab.write(".gitignore", &text);
            for said in lab.compare("", Some(folds)).await.unwrap() {
                odd.push(format!("{rule:?}, folds {folds}: {said}"));
            }
        }
    }
    assert!(odd.is_empty(), "{odd:#?}");
}

/// Each way a `.git` may look, in a folder of a project that ignores `.env`.
/// Where git finds no repository, or gives up, the project's rules go on; else
/// that folder is on its own.
#[tokio::test]
async fn a_git_that_git_cannot_work_with_ends_nothing() {
    type Make = fn(&Path);
    let id = "0123456789012345678901234567890123456789";
    fn head(at: &Path, text: impl AsRef<[u8]>) {
        for part in ["objects", "refs"] {
            fs::create_dir_all(at.join(".git").join(part)).unwrap();
        }
        fs::write(at.join(".git/HEAD"), text).unwrap();
    }
    fn link(at: &Path, to: &str) {
        head(at, "");
        fs::remove_file(at.join(".git/HEAD")).unwrap();
        symlink(to, at.join(".git/HEAD")).unwrap();
    }
    fn file(at: &Path, text: &str) {
        head(at, "ref: refs/heads/main\n");
        fs::rename(at.join(".git"), at.join("real")).unwrap();
        fs::write(at.join(".git"), text).unwrap();
    }
    let ways: [(&str, Make); 25] = [
        ("whole", |at| head(at, "ref: refs/heads/main\n")),
        ("tab", |at| head(at, "ref:\trefs/heads/main")),
        ("empty head", |at| head(at, "")),
        ("odd head", |at| head(at, "ref: main\n")),
        ("short head", |at| head(at, "0123\n")),
        ("link", |at| link(at, "refs/heads/none")),
        ("odd link", |at| link(at, "../k")),
        ("empty folder", |at| {
            fs::create_dir(at.join(".git")).unwrap()
        }),
        ("only a head", |at| {
            fs::create_dir(at.join(".git")).unwrap();
            fs::write(at.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        }),
        ("no objects", |at| {
            head(at, "ref: refs/heads/main\n");
            fs::remove_dir(at.join(".git/objects")).unwrap();
        }),
        ("no refs", |at| {
            head(at, "ref: refs/heads/main\n");
            fs::remove_dir(at.join(".git/refs")).unwrap();
        }),
        ("shared", |at| {
            file(at, "gitdir: real/w\n");
            fs::create_dir(at.join("real/w")).unwrap();
            fs::write(at.join("real/w/HEAD"), "ref: refs/heads/w\n").unwrap();
            fs::write(at.join("real/w/commondir"), "..\n").unwrap();
        }),
        ("shared nowhere", |at| {
            file(at, "gitdir: real\n");
            fs::write(at.join("real/commondir"), "none\n").unwrap();
        }),
        ("a link to it", |at| {
            head(at, "ref: refs/heads/main\n");
            fs::rename(at.join(".git"), at.join("real")).unwrap();
            symlink("real", at.join(".git")).unwrap();
        }),
        ("a link to nothing", |at| {
            symlink("none", at.join(".git")).unwrap();
        }),
        ("file", |at| file(at, "gitdir: real")),
        ("line ends", |at| file(at, "gitdir: real\r\n\n")),
        ("nul", |at| file(at, "gitdir: real\0x")),
        ("two lines", |at| file(at, "gitdir: real\nmore\n")),
        ("space after", |at| file(at, "gitdir: real \n")),
        ("no space", |at| file(at, "gitdir:real\n")),
        ("no path", |at| file(at, "gitdir: \n")),
        ("other text", |at| file(at, "real\n")),
        ("empty", |at| file(at, "")),
        ("to nowhere", |at| file(at, "gitdir: none\n")),
    ];
    let mut odd = Vec::new();
    let mut works = 0;
    let detached = ("detached", id);
    for n in 0..=ways.len() {
        let lab = Lab::new();
        lab.write(".gitignore", ".env\n");
        lab.write("pkg/k", "");
        lab.write("pkg/.env", "");
        let at = lab.top.join("pkg");
        let name = match ways.get(n) {
            Some((name, make)) => {
                make(&at);
                *name
            }
            None => {
                head(&at, detached.1);
                detached.0
            }
        };
        let said = lab.command(&at, &["rev-parse", "--show-prefix"]).output();
        let said = said.unwrap();
        let is_own = said.status.success() && said.stdout.trim_ascii().is_empty();
        works += usize::from(is_own);
        let cp = GitCheckpoints::new(&lab.state, &at, &CheckpointConfig::default());
        let cp = cp.locked().await.unwrap();
        let Walked::Done(listing) = cp.walk(Some(100)).await.unwrap() else {
            panic!("no listing");
        };
        let is_copied = listing.files.contains(b".env".as_slice());
        if is_copied != is_own {
            odd.push(format!("{name}: git {is_own}, keel {is_copied}: {said:?}"));
        }
    }
    assert!(odd.is_empty(), "{odd:#?}");
    assert_eq!(works, 9);
}

#[tokio::test]
async fn whole_projects_are_listed_as_git_lists_them() {
    let mut odd = Vec::new();
    let mut compared = [0, 0];
    for seed in 1..=60u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let lab = Lab::new();
        lab.plant(&mut dice);
        let mut folders = vec![String::new()];
        for entry in fs::read_dir(&lab.top).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            if entry.file_type().unwrap().is_dir() && name != ".git" {
                folders.push(format!("{name}/"));
                for inner in fs::read_dir(entry.path()).unwrap() {
                    let inner = inner.unwrap();
                    if inner.file_type().unwrap().is_dir() {
                        let inner = inner.file_name().into_string().unwrap();
                        folders.push(format!("{name}/{inner}/"));
                    }
                }
            }
        }
        for (n, folder) in folders.iter().enumerate() {
            if n > 0 && dice.below(3) > 0 {
                continue;
            }
            let end = ["\n", "\r\n"][dice.below(2)];
            let mut text = ["", "", "\u{feff}"][dice.below(3)].to_string();
            for _ in 0..1 + dice.below(7) {
                let not = ["", "", "", "!"][dice.below(4)];
                text.push_str(not);
                text.push_str(dice.of(RULES));
                text.push_str(end);
            }
            if dice.below(2) == 0 {
                text.truncate(text.trim_end().len());
            }
            lab.write(&format!("{folder}.gitignore"), &text);
        }
        if dice.below(2) == 0 {
            let text: Vec<_> = (0..3).map(|_| dice.of(RULES)).collect();
            lab.write(".git/info/exclude", &text.join("\n"));
        }
        let below = folders[dice.below(folders.len())].trim_end_matches('/');
        for (n, inside) in ["", below].into_iter().enumerate() {
            if let Some(said) = lab.compare(inside, None).await {
                compared[n] += 1;
                odd.extend(
                    said.iter()
                        .map(|s| format!("tree {seed} in {inside:?}: {s}")),
                );
            }
        }
    }
    assert!(odd.is_empty(), "{odd:#?}");
    assert!(compared[1] >= 20, "too few roots below a top: {compared:?}");
}

/// The differences that are left. Each of these rules is for a name that hardly
/// anyone gives.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn where_keel_and_git_do_not_agree() {
    let lab = Lab::new();
    let has = |all: &[String], who: &str| {
        all.iter()
            .any(|s| s.starts_with("ignored") && s.contains(who))
    };
    // Two marks on one letter in an order that is not the usual one: git
    // compares them as they stand, keel puts them in order.
    lab.write("a\u{327}\u{301}", "");
    lab.write(".gitignore", "a\u{327}\u{301}\n");
    let odd = lab.compare("", None).await.unwrap();
    assert!(
        has(&odd, "by git only") && !has(&odd, "by keel only"),
        "{odd:?}"
    );
    lab.write(".gitignore", "\u{e1}\u{327}\n");
    let odd = lab.compare("", None).await.unwrap();
    assert!(
        has(&odd, "by keel only") && !has(&odd, "by git only"),
        "{odd:?}"
    );
    // A line that is not UTF-8 matches nothing for keel.
    lab.write("k", "");
    fs::write(lab.top.join(".gitignore"), b"[k\xff]\n").unwrap();
    let odd = lab.compare("", None).await.unwrap();
    assert!(
        has(&odd, "by git only") && !has(&odd, "by keel only"),
        "{odd:?}"
    );
}
