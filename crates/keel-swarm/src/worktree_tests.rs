//! Worktrees, on real repositories in temp folders.

use crate::git::{Git, GitError, Place, QUICK, args};
use crate::tests::{Kit, started, waiting_turn, write_in_child};
use keel_core::inbox::InboxItem;
use keel_core::testing::{ScriptedHosts, ScriptedTurn};
use keel_core::tool::ProgressSink;
use keel_core::{
    CancellationToken, HostError, PermissionMode, Tool, ToolContext, ToolError, ToolOutput,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tokio::sync::Notify;

/// Run git in `dir`, away from the machine's own config.
pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=alice",
            "-c",
            "user.email=alice@example.com",
        ])
        .args(["-c", "protocol.file.allow=always"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("utf-8")
        .trim_end()
        .to_string()
}

/// A kit whose project is a repository with one commit: `a.txt`,
/// `src/b.txt` and a `.gitignore` for `*.log`.
pub(crate) fn repo() -> Kit {
    let kit = Kit::new();
    let root = &kit.deps.project_root;
    git(root, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    std::fs::write(root.join(".gitignore"), "*.log\n").unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("src/b.txt"), "two\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "--quiet", "-m", "first"]);
    kit
}

/// Everything about the parent that a subagent must leave alone.
pub(crate) fn state(root: &Path) -> Vec<String> {
    vec![
        git(root, &["status", "--porcelain", "--branch"]),
        git(root, &["for-each-ref"]),
        git(root, &["rev-parse", "HEAD"]),
        git(root, &["stash", "list"]),
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
    ]
}

pub(crate) fn worktrees(kit: &Kit) -> Vec<PathBuf> {
    std::fs::read_dir(kit.deps.state_dir.join("worktrees"))
        .map(|entries| entries.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default()
}

/// Run one isolated task whose child does `work` in its folder.
pub(crate) async fn isolated(
    kit: &Kit,
    ctx: ToolContext,
    work: impl Fn(&ScriptedHosts) + Send + Sync + 'static,
) -> ToolOutput {
    kit.hosts
        .push_turn(ScriptedTurn::steps(vec![started("Edit a.txt")], "done"));
    let hosts = kit.hosts.clone();
    let ctx = ToolContext {
        progress: ProgressSink::new(move |_| work(&hosts)),
        ..ctx
    };
    kit.tool().call(task(), &ctx).await.unwrap()
}

fn task() -> Value {
    json!({"prompt": "Change it.", "isolation": "worktree"})
}

#[tokio::test]
async fn an_untouched_worktree_is_removed() {
    let kit = repo();
    let root = &kit.deps.project_root;
    let before = state(root);
    let out = isolated(&kit, kit.ctx(), |hosts| {
        let cwd = &hosts.requests()[0].cwd;
        assert_eq!(std::fs::read_to_string(cwd.join("a.txt")).unwrap(), "one\n");
    })
    .await;
    let text = out.text_content();
    assert!(!out.is_error, "{text}");
    assert!(
        text.contains("It changed nothing in its worktree"),
        "{text}"
    );
    assert!(!text.contains("not yet committed"), "{text}");
    assert!(worktrees(&kit).is_empty());
    assert_eq!(git(root, &["worktree", "list"]).lines().count(), 1);
    assert_eq!(state(root), before);

    let request = &kit.hosts.requests()[0];
    let made_in = kit.deps.state_dir.canonicalize().unwrap().join("worktrees");
    assert_eq!(request.cwd.parent(), Some(made_in.as_path()));
    assert_eq!(request.child.as_ref().unwrap().project_root, *root);
    let prompt = &kit.hosts.host(0).unwrap().prompts()[0].text;
    assert!(prompt.starts_with("Change it.\n\n[You are in "), "{prompt}");
}

#[tokio::test]
async fn a_changed_file_keeps_the_worktree_and_names_it() {
    let kit = repo();
    let root = &kit.deps.project_root;
    let before = state(root);
    let out = isolated(&kit, kit.ctx(), |hosts| {
        write_in_child(hosts, "a.txt", "changed\n");
        write_in_child(hosts, "new.txt", "new\n");
    })
    .await;
    let text = out.text_content();
    let kept = worktrees(&kit);
    assert_eq!(kept.len(), 1);
    let path = kept[0].canonicalize().unwrap();
    assert!(!out.is_error, "{text}");
    assert!(
        text.contains(&format!("kept at {} (2 paths changed)", path.display())),
        "{text}"
    );
    assert!(text.contains(" diff "), "{text}");
    assert_eq!(
        std::fs::read_to_string(path.join("a.txt")).unwrap(),
        "changed\n"
    );
    assert_eq!(state(root), before);
}

#[tokio::test]
async fn a_commit_keeps_the_worktree_even_when_left_again() {
    for leave in [false, true] {
        let kit = repo();
        let before = state(&kit.deps.project_root);
        let out = isolated(&kit, kit.ctx(), move |hosts| {
            write_in_child(hosts, "a.txt", "changed\n");
            let cwd = &hosts.requests()[0].cwd;
            git(cwd, &["commit", "--quiet", "-am", "second"]);
            if leave {
                git(cwd, &["reset", "--quiet", "--hard", "HEAD~1"]);
            }
        })
        .await;
        let text = out.text_content();
        assert!(text.contains("(new commits)"), "{text}");
        assert_eq!(worktrees(&kit).len(), 1);
        assert_eq!(state(&kit.deps.project_root), before);
    }
}

#[tokio::test]
async fn a_file_git_ignores_is_work_too() {
    let kit = repo();
    let out = isolated(&kit, kit.ctx(), |hosts| {
        write_in_child(hosts, "findings.log", "all of it\n");
    })
    .await;
    let text = out.text_content();
    assert!(text.contains("(1 path git ignores)"), "{text}");
    assert_eq!(worktrees(&kit).len(), 1);
}

#[tokio::test]
async fn a_worktree_that_cannot_be_checked_is_kept() {
    let kit = repo();
    let out = isolated(&kit, kit.ctx(), |hosts| {
        let cwd = &hosts.requests()[0].cwd;
        git(cwd, &["checkout", "--quiet", "--orphan", "fresh"]);
    })
    .await;
    let text = out.text_content();
    assert!(text.contains("it could not be checked"), "{text}");
    assert_eq!(worktrees(&kit).len(), 1);
}

#[tokio::test]
async fn the_parents_folder_and_open_changes_are_respected() {
    let kit = repo();
    let root = &kit.deps.project_root;
    std::fs::write(root.join("a.txt"), "not committed\n").unwrap();
    let ctx = ToolContext {
        cwd: root.join("src"),
        ..kit.ctx()
    };
    let out = isolated(&kit, ctx, |hosts| {
        let cwd = &hosts.requests()[0].cwd;
        assert!(cwd.ends_with("src"));
        assert!(cwd.join("b.txt").exists());
        assert_eq!(
            std::fs::read_to_string(cwd.join("../a.txt")).unwrap(),
            "one\n"
        );
    })
    .await;
    let text = out.text_content();
    assert!(text.contains("not yet committed"), "{text}");
    assert!(worktrees(&kit).is_empty());
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).unwrap(),
        "not committed\n"
    );

    // A folder no commit holds is there too, and is no change by itself.
    let fresh = root.join("fresh");
    std::fs::create_dir(&fresh).unwrap();
    let ctx = ToolContext {
        cwd: fresh,
        ..kit.ctx()
    };
    isolated(&kit, ctx, |hosts| {
        assert!(hosts.requests()[1].cwd.is_dir());
    })
    .await;
    assert!(kit.hosts.requests()[1].cwd.ends_with("fresh"));
    assert!(worktrees(&kit).is_empty());
}

#[tokio::test]
async fn a_subagents_subagent_starts_from_its_parents_worktree() {
    let mut kit = repo();
    kit.deps.depth = 1;
    kit.deps.config.max_depth = 2;
    let parent = kit.dir.path().join("parent-tree");
    git(
        &kit.deps.project_root,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            parent.to_str().unwrap(),
        ],
    );
    std::fs::write(parent.join("a.txt"), "the parent's\n").unwrap();
    git(&parent, &["commit", "--quiet", "-am", "parent"]);
    let ctx = ToolContext {
        cwd: parent,
        ..kit.ctx()
    };
    let out = isolated(&kit, ctx, |hosts| {
        let cwd = &hosts.requests()[0].cwd;
        assert_eq!(
            std::fs::read_to_string(cwd.join("a.txt")).unwrap(),
            "the parent's\n"
        );
    })
    .await;
    assert!(!out.is_error);
    assert!(worktrees(&kit).is_empty());
}

#[tokio::test]
async fn no_repository_or_no_commit_is_an_error_that_says_what_to_do() {
    let kit = Kit::new();
    let tool = kit.tool();
    let out = tool.call(task(), &kit.ctx()).await.unwrap();
    assert!(out.is_error);
    assert_eq!(
        out.text_content(),
        "isolation needs a git repository with a commit, and the project is not in a git \
         repository. Call Task again without isolation."
    );
    git(&kit.deps.project_root, &["init", "--quiet"]);
    let out = tool.call(task(), &kit.ctx()).await.unwrap();
    assert!(out.is_error);
    assert!(out.text_content().contains("has no commit yet"));
    assert!(kit.hosts.requests().is_empty());
    assert!(worktrees(&kit).is_empty());
}

#[tokio::test]
async fn plan_mode_runs_in_place_and_says_so() {
    let kit = repo();
    kit.hosts.push_text("a plan");
    let ctx = ToolContext {
        mode: PermissionMode::Plan,
        ..kit.ctx()
    };
    let out = kit.tool().call(task(), &ctx).await.unwrap();
    assert!(!out.is_error);
    assert!(out.text_content().contains("In plan mode"));
    let request = &kit.hosts.requests()[0];
    assert_eq!(request.cwd, kit.deps.project_root);
    assert_eq!(request.mode, Some(PermissionMode::Plan));
    assert!(worktrees(&kit).is_empty());
}

#[tokio::test]
async fn a_child_that_cannot_start_leaves_no_worktree() {
    let kit = repo();
    kit.hosts
        .refuse_next_open(HostError::Failed("no such model".to_string()));
    let out = kit.tool().call(task(), &kit.ctx()).await.unwrap();
    assert!(out.is_error);
    assert!(out.text_content().contains("could not start"));
    assert!(worktrees(&kit).is_empty());
}

#[tokio::test]
async fn work_of_a_cancelled_task_is_kept_and_told_of_later() {
    let kit = repo();
    kit.hosts.push_turn(waiting_turn());
    let working = Arc::new(Notify::new());
    let (wake, hosts) = (working.clone(), kit.hosts.clone());
    let ctx = ToolContext {
        progress: ProgressSink::new(move |_| {
            write_in_child(&hosts, "a.txt", "half done\n");
            wake.notify_one();
        }),
        ..kit.ctx()
    };
    let tool = kit.tool();
    let (out, ()) = tokio::join!(tool.call(task(), &ctx), async {
        working.notified().await;
        ctx.cancel.cancel();
    });
    assert_eq!(out, Err(ToolError::Cancelled));
    assert!(kit.hosts.host(0).unwrap().is_closed());
    let kept = worktrees(&kit);
    assert_eq!(kept.len(), 1);
    let news = ctx.inbox.drain();
    let [InboxItem::Note(note)] = news.as_slice() else {
        panic!("one note, not {news:?}");
    };
    let path = kept[0].canonicalize().unwrap();
    assert!(note.contains("was cancelled"), "{note}");
    assert!(note.contains(path.to_str().unwrap()), "{note}");
}

/// Processes by id, as `ps` shows them: nothing for one that is gone.
fn process_state(pid: &str) -> String {
    let out = Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test]
async fn cancelling_stops_git_and_what_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let pipe = dir.path().join("pipe");
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    // An alias that says who it is and then runs on. Reading the pipe waits
    // for it, so the cancel comes while it runs.
    let alias = format!(
        "alias.linger=!echo $$ > '{}'; exec sleep 1000",
        pipe.display()
    );
    let cancel = CancellationToken::new();
    let git = Git::default()
        .guarded(Place::folder(dir.path()), &cancel)
        .await
        .unwrap();
    let (out, pid) = tokio::join!(
        git.run(args!["-c", alias, "linger"], QUICK, &cancel),
        async {
            let pid = tokio::fs::read_to_string(&pipe).await.unwrap();
            let pid = pid.trim().to_string();
            assert!(!process_state(&pid).is_empty(), "it runs");
            cancel.cancel();
            pid
        }
    );
    assert!(matches!(out, Err(GitError::Cancelled)), "{out:?}");
    // Gone, or dead and not yet collected by its parent.
    let state = process_state(&pid);
    assert!(state.is_empty() || state.starts_with('Z'), "{state}");
}
