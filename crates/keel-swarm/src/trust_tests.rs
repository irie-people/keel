//! That the guard holds with every git and in every environment, that only
//! what keel made is removed, and that hidden work is found.

use crate::git::{Git, Place, QUICK, args};
use crate::guard_tests::{commit, own_git_dir, trap};
use crate::tests::Kit;
use crate::worktree_tests::{git, isolated, repo, worktrees};
use keel_core::CancellationToken;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The system's git, which on macOS is older than the one most people add.
const SYSTEM_PATH: &str = "/usr/bin:/bin";

/// Hooks in the project's config, under names no list could foresee.
fn add_hooks(kit: &Kit) -> PathBuf {
    let (ran, program) = trap(kit);
    let program = format!("{program} >/dev/null </dev/null");
    let root = &kit.deps.project_root;
    for (name, event) in [
        ("a.b=c d", "reference-transaction"),
        ("\"quoted\"", "post-index-change"),
        ("--all", "post-checkout"),
    ] {
        git(root, &["config", &format!("hook.{name}.command"), &program]);
        git(root, &["config", &format!("hook.{name}.event"), event]);
    }
    // Setting them up may have set them off: that was the user.
    let _ = std::fs::remove_file(&ran);
    ran
}

#[tokio::test]
async fn hooks_of_any_name_do_not_run_with_either_git() {
    for path in [None, Some(SYSTEM_PATH)] {
        let mut kit = repo();
        kit.env.extend(path.map(|path| ("PATH", path)));
        let ran = add_hooks(&kit);
        let text = isolated(&kit, kit.ctx(), |_| {}).await.text_content();
        assert!(!ran.exists(), "{path:?}: {text}");
        assert!(worktrees(&kit).is_empty(), "{path:?}: {text}");
    }
}

/// A checkout that fails is cleared away by git as well.
#[tokio::test]
async fn hooks_do_not_run_when_a_failed_worktree_is_cleared_away() {
    for path in [None, Some(SYSTEM_PATH)] {
        let mut kit = repo();
        kit.env.extend(path.map(|path| ("PATH", path)));
        let root = &kit.deps.project_root;
        let blob = git(root, &["rev-parse", "HEAD:a.txt"]);
        let object = root.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
        std::fs::remove_file(object).unwrap();
        let ran = add_hooks(&kit);
        let out = isolated(&kit, kit.ctx(), |_| {}).await;
        let text = out.text_content();
        assert!(out.is_error, "{text}");
        assert!(!ran.exists(), "{path:?}: {text}");
        assert!(worktrees(&kit).is_empty(), "{text}");
        assert_eq!(git(root, &["worktree", "list"]).lines().count(), 1);
    }
}

/// Only git's own word that nothing matches means that there is nothing.
#[tokio::test]
async fn a_lookup_that_dies_is_not_an_empty_answer() {
    let mut kit = repo();
    let tools = kit.dir.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    let fake = tools.join("git");
    std::fs::write(
        &fake,
        "#!/bin/sh\ncase \" $* \" in *' config '*) kill -KILL $$ ;; esac\n\
         exec /usr/bin/git \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{SYSTEM_PATH}", tools.display());
    kit.env.push(("PATH", Box::leak(path.into_boxed_str())));
    let out = isolated(&kit, kit.ctx(), |_| {}).await;
    let text = out.text_content();
    assert!(out.is_error && text.contains("git config failed"), "{text}");
    assert!(kit.hosts.requests().is_empty());
}

/// Variables that would change what git reads or prints. The test runs again
/// in a process that has them, for a test cannot set its own.
#[tokio::test]
async fn no_variable_of_gits_gets_through_but_the_named_ones() {
    const HERE: &str = "KEEL_TEST_REPOSITORY";
    let Some(root) = std::env::var_os(HERE) else {
        let kit = repo();
        let root = &kit.deps.project_root;
        git(root, &["config", "filter.x.clean", "cat"]);
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("trust_tests::no_variable_of_gits_gets_through_but_the_named_ones")
            .env(HERE, root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG", "/dev/null")
            .env("GIT_DIR", "/nowhere")
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_TRACE", "1")
            .env("GIT_SOMETHING_NEW", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        return;
    };
    let cancel = CancellationToken::new();
    let git = Git::default();
    let git = git
        .guarded(Place::folder(Path::new(&root)), &cancel)
        .await
        .unwrap();
    assert!(git.has_filters(), "found in the repository's own config");
    // Magic that a literal pathspec would take for a file name.
    let all = args!["ls-files", "--", ":(top)a.txt"];
    let files = git.run(all, QUICK, &cancel).await.unwrap();
    assert_eq!(files, b"a.txt\n");
    let inherited = args!["-c", "alias.show-env=!env", "show-env"];
    let env = git.run(inherited, QUICK, &cancel).await.unwrap();
    let env = String::from_utf8_lossy(&env);
    assert!(env.contains("GIT_CONFIG_GLOBAL=/dev/null"), "{env}");
    for gone in [
        "GIT_CONFIG=",
        "GIT_TRACE=",
        "GIT_SOMETHING_NEW=",
        "/nowhere",
    ] {
        assert!(!env.contains(gone), "{gone} in {env}");
    }
}

/// A worktree of the user's, clean and at the same commit as the child's.
fn users_worktree(kit: &Kit) -> PathBuf {
    let users = kit.dir.path().join("users");
    let path = users.to_str().unwrap();
    git(
        &kit.deps.project_root,
        &["worktree", "add", "--quiet", "--detach", path],
    );
    users
}

/// Not a link this time but the user's folder itself, moved in, with the
/// child's own `.git` file: every file reads as keel left it.
#[tokio::test]
async fn a_folder_put_in_the_worktrees_place_is_not_removed() {
    let kit = repo();
    let users = users_worktree(&kit);
    let moved = kit.dir.path().join("moved");
    let out = isolated(&kit, kit.ctx(), move |hosts| {
        let cwd = &hosts.requests()[0].cwd;
        let link = std::fs::read(cwd.join(".git")).unwrap();
        std::fs::rename(cwd, &moved).unwrap();
        std::fs::rename(&users, cwd).unwrap();
        std::fs::write(cwd.join(".git"), link).unwrap();
    })
    .await;
    let text = out.text_content();
    assert!(kit.hosts.requests()[0].cwd.join("a.txt").exists(), "{text}");
    assert!(
        text.contains("its folder is not the one keel made"),
        "{text}"
    );
    assert!(text.contains("removed nothing"), "{text}");
}

/// The same with the folder that holds all worktrees, and with git's folder.
#[tokio::test]
async fn a_link_further_up_or_in_gits_folder_is_seen_too() {
    for in_git in [false, true] {
        let kit = repo();
        let aside = kit.dir.path().join("aside");
        let text = isolated(&kit, kit.ctx(), move |hosts| {
            let cwd = &hosts.requests()[0].cwd;
            let folder = if in_git {
                own_git_dir(cwd)
            } else {
                cwd.parent().unwrap().to_path_buf()
            };
            std::fs::rename(&folder, &aside).unwrap();
            symlink(&aside, &folder).unwrap();
        })
        .await
        .text_content();
        assert!(kit.hosts.requests()[0].cwd.join("a.txt").exists(), "{text}");
        assert!(text.contains("is not the one keel made"), "{text}");
        assert!(!text.contains("git -C"), "{text}");
    }
}

/// Work that status passes over, each kind in a repository set up for it.
#[tokio::test]
async fn work_that_status_does_not_show_is_kept() {
    type Setup = fn(&Path);
    type Work = fn(&Path);
    let cases: [(&str, Setup, Work, &str); 5] = [
        (
            "a repository with nothing in it yet, deep down",
            |root| {
                std::fs::create_dir_all(root.join("src/deep/er")).unwrap();
                std::fs::write(root.join("src/deep/er/c.txt"), "three\n").unwrap();
                commit(root);
            },
            |cwd| {
                git(&cwd.join("src/deep/er"), &["init", "--quiet"]);
            },
            "git does not show",
        ),
        (
            "a mode, where modes are not looked at",
            |root| {
                git(root, &["config", "core.fileMode", "false"]);
            },
            |cwd| {
                let mode = std::fs::Permissions::from_mode(0o755);
                std::fs::set_permissions(cwd.join("a.txt"), mode).unwrap();
            },
            "1 path changed that git does not show",
        ),
        (
            "line ends, where git evens them out",
            |root| {
                std::fs::write(root.join(".gitattributes"), "* text=auto\n").unwrap();
                commit(root);
            },
            |cwd| {
                std::fs::write(cwd.join("a.txt"), "one\r\n").unwrap();
                // So that git has looked at it, and found nothing to say.
                git(cwd, &["add", "a.txt"]);
            },
            "1 path changed that git does not show",
        ),
        (
            "an edit of the same size and time, where git trusts those",
            |root| {
                git(root, &["config", "core.trustctime", "false"]);
                git(root, &["config", "core.checkStat", "minimal"]);
            },
            |cwd| {
                let file = cwd.join("a.txt");
                // Long ago, for git reads a file as new as its index again.
                let write = |file: &Path, text: &str| {
                    std::fs::write(file, text).unwrap();
                    let file = std::fs::File::options().write(true).open(file).unwrap();
                    let then =
                        std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
                    file.set_modified(then).unwrap();
                };
                write(&file, "one\n");
                git(cwd, &["update-index", "--refresh"]);
                // In a new file moved over the old, as many tools write.
                write(&cwd.join("new"), "two\n");
                std::fs::rename(cwd.join("new"), &file).unwrap();
            },
            "1 path changed",
        ),
        (
            "a commit held by a name of the worktree's own",
            |_| {},
            |cwd| {
                let made = git(cwd, &["commit-tree", "-m", "work", "HEAD^{tree}"]);
                git(cwd, &["update-ref", "SAVED_HEAD", &made]);
            },
            "commits under SAVED_HEAD",
        ),
    ];
    for (what, setup, work, says) in cases {
        let kit = repo();
        setup(&kit.deps.project_root);
        let out = isolated(&kit, kit.ctx(), move |hosts| {
            work(&hosts.requests()[0].cwd);
        })
        .await;
        let text = out.text_content();
        assert_eq!(worktrees(&kit).len(), 1, "{what}: {text}");
        assert!(text.contains(says), "{what}: {text}");
    }
}

#[tokio::test]
async fn refs_a_child_leaves_in_the_project_are_named() {
    let kit = repo();
    let root = &kit.deps.project_root;
    git(root, &["branch", "old"]);
    let out = isolated(&kit, kit.ctx(), |hosts| {
        let cwd = &hosts.requests()[0].cwd;
        let made = git(cwd, &["commit-tree", "-m", "work", "HEAD^{tree}"]);
        git(cwd, &["branch", "fresh", &made]);
        git(cwd, &["branch", "--quiet", "-D", "old"]);
    })
    .await;
    let text = out.text_content();
    let fresh = git(root, &["rev-parse", "--short=12", "fresh"]);
    assert!(
        text.contains(&format!("refs/heads/fresh is new ({fresh})")),
        "{text}"
    );
    assert!(text.contains("refs/heads/old is gone (was "), "{text}");
    assert!(!text.contains("It changed nothing"), "{text}");
    assert!(worktrees(&kit).is_empty(), "the work is safe: {text}");

    // Many are cut short.
    let out = isolated(&kit, kit.ctx(), |hosts| {
        let cwd = &hosts.requests()[1].cwd;
        for i in 0..8 {
            git(cwd, &["tag", &format!("v{i}")]);
        }
    })
    .await;
    let text = out.text_content();
    assert!(text.contains("; and 3 more."), "{text}");
}
