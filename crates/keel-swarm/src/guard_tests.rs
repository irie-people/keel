//! What a hostile repository, or a subagent in its own git folder, must not
//! get keel's git to do; and work that git itself would overlook.

use crate::tests::{Kit, write_in_child};
use crate::worktree_tests::{git, isolated, repo, state, worktrees};
use keel_core::ToolContext;
use std::path::{Path, PathBuf};

/// A file that is there once one of the programs below has run.
pub(crate) fn trap(kit: &Kit) -> (PathBuf, String) {
    let ran = kit.dir.path().join("ran");
    let program = format!("touch '{}'; cat", ran.display());
    (ran, program)
}

pub(crate) fn commit(root: &Path) {
    git(root, &["add", "."]);
    git(root, &["commit", "--quiet", "-m", "more"]);
}

pub(crate) fn own_git_dir(cwd: &Path) -> PathBuf {
    PathBuf::from(git(cwd, &["rev-parse", "--absolute-git-dir"]))
}

/// Give a file the same bytes anew, so that git has to look inside.
fn touch(cwd: &Path) {
    std::fs::remove_file(cwd.join("a.txt")).unwrap();
    std::fs::write(cwd.join("a.txt"), "one\n").unwrap();
}

#[tokio::test]
async fn a_repositorys_filter_does_not_run_and_the_result_says_so() {
    let kit = repo();
    let root = &kit.deps.project_root;
    let (ran, program) = trap(&kit);
    std::fs::write(root.join(".gitattributes"), "*.txt filter=x=y.z\n").unwrap();
    commit(root);
    for setting in ["smudge", "clean", "process"] {
        git(
            root,
            &["config", &format!("filter.x=y.z.{setting}"), &program],
        );
    }
    git(root, &["config", "filter.x=y.z.required", "true"]);
    // The parent's own status must not run it either.
    touch(root);
    let out = isolated(&kit, kit.ctx(), |hosts| touch(&hosts.requests()[0].cwd)).await;
    let text = out.text_content();
    assert!(!ran.exists(), "{text}");
    assert!(
        text.contains("Git filters (such as LFS) were off: 2 files are in the worktree as stored"),
        "{text}"
    );
    let prompt = &kit.hosts.host(0).unwrap().prompts()[0].text;
    assert!(prompt.contains("as stored in git"), "{prompt}");
    assert!(worktrees(&kit).is_empty(), "{text}");
}

#[tokio::test]
async fn filters_no_file_uses_are_not_worth_a_line() {
    let kit = repo();
    git(
        &kit.deps.project_root,
        &["config", "filter.lfs.clean", "cat"],
    );
    let out = isolated(&kit, kit.ctx(), |_| {}).await;
    assert!(!out.text_content().contains("filters"));
}

/// Such a config is not in force in the project's own folder, so looking for
/// filters there finds nothing.
#[tokio::test]
async fn a_config_for_worktrees_alone_runs_nothing() {
    let kit = repo();
    let root = &kit.deps.project_root;
    let (ran, program) = trap(&kit);
    std::fs::write(root.join(".gitattributes"), "* filter=x\n").unwrap();
    commit(root);
    let included = kit.dir.path().join("included");
    std::fs::write(
        &included,
        format!(
            "[filter \"x\"]\nsmudge = \"{program}\"\nclean = \"{program}\"\n\
             [hook \"x\"]\ncommand = \"{program}\"\nevent = post-checkout\n\
             event = reference-transaction\nevent = post-index-change\n"
        ),
    )
    .unwrap();
    git(
        root,
        &[
            "config",
            "includeIf.gitdir:**/worktrees/**.path",
            included.to_str().unwrap(),
        ],
    );
    let out = isolated(&kit, kit.ctx(), |_| {}).await;
    assert!(!ran.exists(), "{}", out.text_content());
    assert!(worktrees(&kit).is_empty());
}

#[tokio::test]
async fn a_repositorys_hooks_do_not_run() {
    use std::os::unix::fs::PermissionsExt;
    let kit = repo();
    let root = &kit.deps.project_root;
    let (ran, program) = trap(&kit);
    let hooks = root.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    for event in [
        "post-checkout",
        "post-index-change",
        "reference-transaction",
    ] {
        let hook = hooks.join(event);
        std::fs::write(&hook, format!("#!/bin/sh\n{program}\n")).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The same as a hook of the config's, which has no file.
        let name = format!("hook.of-{event}");
        git(root, &["config", &format!("{name}.command"), &program]);
        git(root, &["config", &format!("{name}.event"), event]);
    }
    git(root, &["config", "core.fsmonitor", &program]);
    // The git commands above may have set them off: that was the user.
    let _ = std::fs::remove_file(&ran);
    let out = isolated(&kit, kit.ctx(), |_| {}).await;
    assert!(!ran.exists(), "{}", out.text_content());
    assert!(worktrees(&kit).is_empty());
}

/// A repository can leave objects out and name the program to get them with.
#[tokio::test]
async fn a_missing_object_starts_no_fetch() {
    let kit = repo();
    let root = &kit.deps.project_root;
    let (ran, program) = trap(&kit);
    let blob = git(root, &["rev-parse", "HEAD:a.txt"]);
    let object = root.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
    std::fs::remove_file(object).unwrap();
    git(root, &["config", "core.repositoryFormatVersion", "1"]);
    git(root, &["config", "extensions.partialClone", "origin"]);
    git(root, &["config", "remote.origin.promisor", "true"]);
    git(
        root,
        &["config", "remote.origin.url", root.to_str().unwrap()],
    );
    git(root, &["config", "remote.origin.uploadpack", &program]);
    kit.hosts.push_text("unused");
    let out = isolated(&kit, kit.ctx(), |_| {}).await;
    let text = out.text_content();
    assert!(!ran.exists(), "{text}");
    assert!(
        out.is_error && text.contains("no worktree could be made"),
        "{text}"
    );
    assert!(kit.hosts.requests().is_empty());
    assert!(worktrees(&kit).is_empty());
}

#[tokio::test]
async fn a_git_folder_led_to_another_config_is_not_asked() {
    let kit = repo();
    let (ran, program) = trap(&kit);
    let objects = kit.deps.project_root.join(".git/objects");
    let out = isolated(&kit, kit.ctx(), move |hosts| {
        let cwd = &hosts.requests()[0].cwd;
        let own = own_git_dir(cwd);
        git(cwd, &["init", "--quiet", "--bare", "elsewhere"]);
        let other = cwd.join("elsewhere");
        git(&other, &["config", "filter.x.clean", &program]);
        let borrowed = format!("{}\n", objects.display());
        std::fs::write(other.join("objects/info/alternates"), borrowed).unwrap();
        std::fs::write(own.join("commondir"), format!("{}\n", other.display())).unwrap();
        std::fs::write(cwd.join(".gitattributes"), "* filter=x\n").unwrap();
        touch(cwd);
    })
    .await;
    let text = out.text_content();
    assert!(!ran.exists(), "{text}");
    assert_eq!(worktrees(&kit).len(), 1);
    assert!(
        text.contains("(commondir was changed in its git folder)"),
        "{text}"
    );
    assert!(text.contains("git should not be run there"), "{text}");
    assert!(!text.contains("git -C"), "{text}");
}

#[tokio::test]
async fn a_config_of_the_worktrees_own_is_refused() {
    let kit = repo();
    let (ran, program) = trap(&kit);
    let out = isolated(&kit, kit.ctx(), move |hosts| {
        let own = own_git_dir(&hosts.requests()[0].cwd);
        let config = format!("[filter \"x\"]\nclean = \"{program}\"\n");
        std::fs::write(own.join("config.worktree"), config).unwrap();
    })
    .await;
    let text = out.text_content();
    assert!(!ran.exists(), "{text}");
    assert_eq!(worktrees(&kit).len(), 1);
    assert!(text.contains("(config.worktree was changed"), "{text}");
}

/// The child puts a repository of its own in place of the link. keel goes by
/// the folder it noted, and tells the parent to do the same.
#[tokio::test]
async fn a_replaced_git_file_leads_nobody_astray() {
    let kit = repo();
    let (ran, program) = trap(&kit);
    let out = isolated(&kit, kit.ctx(), move |hosts| {
        let cwd = &hosts.requests()[0].cwd;
        std::fs::remove_file(cwd.join(".git")).unwrap();
        git(cwd, &["init", "--quiet"]);
        git(cwd, &["config", "core.fsmonitor", &program]);
        git(cwd, &["config", "filter.x.clean", &program]);
        std::fs::write(cwd.join(".gitattributes"), "* filter=x\n").unwrap();
        touch(cwd);
    })
    .await;
    let text = out.text_content();
    assert!(!ran.exists(), "{text}");
    assert_eq!(worktrees(&kit).len(), 1);
    assert!(text.contains("To look: `git --git-dir="), "{text}");
    assert!(!text.contains("git -C"), "{text}");
}

#[tokio::test]
async fn a_change_git_was_told_to_overlook_is_kept() {
    for flag in ["--skip-worktree", "--assume-unchanged"] {
        let kit = repo();
        let out = isolated(&kit, kit.ctx(), move |hosts| {
            git(&hosts.requests()[0].cwd, &["update-index", flag, "a.txt"]);
            write_in_child(hosts, "a.txt", "hours of work\n");
        })
        .await;
        let text = out.text_content();
        assert_eq!(worktrees(&kit).len(), 1, "{text}");
        assert!(text.contains("(1 path git was told to overlook)"), "{text}");
    }
}

/// A sparse checkout leaves files out by the same mark, from the start.
#[tokio::test]
async fn a_sparse_checkout_is_no_change_until_a_file_appears() {
    let kit = repo();
    let root = &kit.deps.project_root;
    git(root, &["sparse-checkout", "set", "--no-cone", "/a.txt"]);
    isolated(&kit, kit.ctx(), |hosts| {
        assert!(!hosts.requests()[0].cwd.join("src/b.txt").exists());
    })
    .await;
    assert!(worktrees(&kit).is_empty());

    isolated(&kit, kit.ctx(), |hosts| {
        let folder = hosts.requests()[1].cwd.join("src");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("b.txt"), "hours of work\n").unwrap();
    })
    .await;
    assert_eq!(worktrees(&kit).len(), 1);
}

#[tokio::test]
async fn a_file_in_an_empty_submodule_is_kept() {
    let kit = repo();
    let root = &kit.deps.project_root;
    let library = kit.dir.path().join("library");
    git(kit.dir.path(), &["clone", "--quiet", "project", "library"]);
    git(
        root,
        &[
            "submodule",
            "--quiet",
            "add",
            library.to_str().unwrap(),
            "lib",
        ],
    );
    commit(root);
    isolated(&kit, kit.ctx(), |_| {}).await;
    assert!(worktrees(&kit).is_empty(), "an empty one is no work");

    let out = isolated(&kit, kit.ctx(), |hosts| {
        let cwd = &hosts.requests()[1].cwd;
        std::fs::write(cwd.join("lib/new.txt"), "hours of work\n").unwrap();
    })
    .await;
    let text = out.text_content();
    assert_eq!(worktrees(&kit).len(), 1, "{text}");
    assert!(text.contains("(files in 1 submodule)"), "{text}");
}

#[tokio::test]
async fn work_a_child_stashed_is_named() {
    let kit = repo();
    let root = &kit.deps.project_root;
    std::fs::write(root.join("a.txt"), "the user's\n").unwrap();
    git(root, &["stash", "--quiet"]);
    let old = git(root, &["rev-parse", "--short=12", "refs/stash"]);
    let out = isolated(&kit, kit.ctx(), |hosts| {
        write_in_child(hosts, "a.txt", "changed\n");
        git(&hosts.requests()[0].cwd, &["stash", "--quiet"]);
    })
    .await;
    let text = out.text_content();
    let new = git(root, &["rev-parse", "--short=12", "refs/stash"]);
    assert_ne!(new, old);
    assert!(
        text.contains(&format!("`git stash show -p {new}`")),
        "{text}"
    );
    assert!(!text.contains(&old), "{text}");
    assert!(!text.contains("It changed nothing"), "{text}");
    assert!(worktrees(&kit).is_empty());
}

#[tokio::test]
async fn no_folder_is_made_through_a_committed_link() {
    let kit = repo();
    let root = &kit.deps.project_root;
    let outside = kit.dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let link = root.join("out");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    commit(root);
    // The parent's own tree has a folder there by now.
    std::fs::remove_file(&link).unwrap();
    std::fs::create_dir_all(link.join("deep")).unwrap();
    let before = state(root);
    let ctx = ToolContext {
        cwd: link.join("deep"),
        ..kit.ctx()
    };
    isolated(&kit, ctx, |_| {}).await;
    assert!(!outside.join("deep").exists());
    let cwd = &kit.hosts.requests()[0].cwd;
    assert!(cwd.parent().is_some_and(|p| p.ends_with("worktrees")));
    assert_eq!(state(root), before);
}
