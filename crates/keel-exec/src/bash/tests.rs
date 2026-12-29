use super::*;
use keel_core::testing::test_tool_context;
use keel_core::{CancellationToken, ToolLimits};

fn tool() -> BashTool {
    BashTool::new(ExecOptions {
        shell: Some(PathBuf::from("/bin/sh")),
        ..ExecOptions::default()
    })
}

async fn run(tool: &BashTool, input: Value, ctx: &ToolContext) -> ToolOutput {
    tool.call(input, ctx).await.expect("call succeeds")
}

async fn sh(command: &str) -> ToolOutput {
    let dir = tempfile::tempdir().expect("tempdir");
    run(
        &tool(),
        json!({ "command": command }),
        &test_tool_context(dir.path()),
    )
    .await
}

#[tokio::test]
async fn bash_captures_stdout_then_stderr_then_exit_code() {
    let out = sh("echo out; echo err >&2; exit 3").await;
    assert!(out.is_error);
    assert_eq!(out.text_content(), "out\n[stderr]\nerr\n[exit code 3]");
    assert_eq!(out.display.as_deref(), Some("exit 3"));
}

#[tokio::test]
async fn bash_zero_exit_is_not_error() {
    let out = sh("echo fine").await;
    assert!(!out.is_error);
    assert_eq!(out.text_content(), "fine");
    assert_eq!(out.display.as_deref(), Some("1 lines"));
}

#[tokio::test]
async fn bash_no_output_says_so() {
    let out = sh("true").await;
    assert!(!out.is_error);
    assert_eq!(out.text_content(), "(no output)");
}

#[tokio::test]
async fn bash_fresh_shell_per_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = test_tool_context(dir.path());
    let t = tool();
    run(
        &t,
        json!({ "command": "cd / && export KEEL_TEST_VAR_X=1" }),
        &ctx,
    )
    .await;
    let out = run(
        &t,
        json!({ "command": "pwd -P; echo \"[${KEEL_TEST_VAR_X:-unset}]\"" }),
        &ctx,
    )
    .await;
    let here = dir.path().canonicalize().expect("canonical");
    assert_eq!(out.text_content(), format!("{}\n[unset]", here.display()));
}

#[tokio::test]
async fn bash_runs_in_ctx_cwd() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("marker.txt"), "x").expect("write");
    let ctx = test_tool_context(dir.path());
    let out = run(&tool(), json!({ "command": "ls" }), &ctx).await;
    assert_eq!(out.text_content(), "marker.txt");
}

#[tokio::test]
async fn bash_stdin_is_null() {
    let out = sh("cat; echo done").await;
    assert_eq!(out.text_content(), "done");
}

#[tokio::test]
async fn bash_timeout_kills_the_whole_group() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = test_tool_context(dir.path());
    let out = run(
        &tool(),
        json!({ "command": "echo $$; sleep 30 & sleep 30; wait", "timeout": 200 }),
        &ctx,
    )
    .await;
    assert!(out.is_error);
    let text = out.text_content();
    assert!(text.contains("timed out after 200 ms"), "{text}");
    let pgid: u32 = text
        .lines()
        .find_map(|l| l.trim().parse().ok())
        .expect("the shell printed its pid");
    let alive = std::process::Command::new("kill")
        .args(["-0", "--", &format!("-{pgid}")])
        .stderr(Stdio::null())
        .status()
        .expect("kill runs")
        .success();
    assert!(!alive, "process group {pgid} is still alive");
}

#[tokio::test]
async fn bash_cancel_kills_group_and_returns_cancelled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut ctx = test_tool_context(dir.path());
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let slot = Mutex::new(Some(tx));
    ctx.progress = ProgressSink::new(move |_| {
        if let Some(tx) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = tx.send(());
        }
    });
    let token: CancellationToken = ctx.cancel.clone();
    tokio::spawn(async move {
        if rx.await.is_ok() {
            token.cancel();
        }
    });
    let res = tool()
        .call(json!({ "command": "echo started; sleep 30" }), &ctx)
        .await;
    assert_eq!(res.unwrap_err(), ToolError::Cancelled);
}

#[tokio::test]
async fn bash_clamps_timeout_to_max() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut ctx = test_tool_context(dir.path());
    ctx.limits = ToolLimits {
        max_timeout: Duration::from_millis(300),
        ..ToolLimits::default()
    };
    let out = run(
        &tool(),
        json!({ "command": "sleep 30", "timeout": 10_000 }),
        &ctx,
    )
    .await;
    assert!(out.is_error);
    assert!(
        out.text_content().contains("timed out after 300 ms"),
        "{}",
        out.text_content()
    );
}

#[tokio::test]
async fn bash_truncates_head_and_tail_and_spills() {
    let dir = tempfile::tempdir().expect("tempdir");
    let spill = dir.path().join("spill");
    let t = BashTool::new(ExecOptions {
        shell: Some(PathBuf::from("/bin/sh")),
        spill_dir: Some(spill.clone()),
        ..ExecOptions::default()
    });
    let ctx = test_tool_context(dir.path());
    let out = run(
        &t,
        json!({ "command": "printf START; head -c 100000 /dev/zero | tr '\\0' x; printf FINISH" }),
        &ctx,
    )
    .await;
    let text = out.text_content();
    assert!(text.starts_with("START"), "{}", &text[..20]);
    assert!(text.ends_with("FINISH"));
    assert!(text.contains("bytes cut; the full output is in"));
    assert!(text.len() < 31_000);
    let whole = std::fs::read_to_string(spill.join("toolu_test.txt")).expect("spill file");
    assert!(whole.len() >= 100_011);
    assert!(whole.starts_with("START") && whole.ends_with("FINISH"));
}

#[tokio::test]
async fn bash_truncates_without_spill_dir() {
    let out = sh("head -c 100000 /dev/zero | tr '\\0' x").await;
    let text = out.text_content();
    assert!(text.contains("bytes cut] …"));
    assert!(!text.contains("full output is in"));
}

#[tokio::test]
async fn bash_scrubs_secret_env_and_sets_pager() {
    // Setting a variable needs unsafe code, so scrub one cargo always sets.
    let t = BashTool::new(ExecOptions {
        shell: Some(PathBuf::from("/bin/sh")),
        scrub_env_prefixes: vec!["CARGO_MANIFEST_DIR".to_string()],
        ..ExecOptions::default()
    });
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = test_tool_context(dir.path());
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let out = run(&t, json!({ "command": "env" }), &ctx).await;
    let text = out.text_content();
    assert!(!text.contains("CARGO_MANIFEST_DIR="), "{text}");
    assert!(text.lines().any(|l| l == "PAGER=cat"));
    assert!(text.lines().any(|l| l == "GIT_TERMINAL_PROMPT=0"));
    // Without the prefix the variable passes through.
    let out = run(&tool(), json!({ "command": "env" }), &ctx).await;
    assert!(out.text_content().contains("CARGO_MANIFEST_DIR="));
}

/// A tool that sandboxes its own subprocesses cannot do it inside keel's
/// sandbox, and the model must be told the tool's flag rather than sent to
/// ask for a sandboxed command. Tried with `sandbox-exec` itself, which is
/// what a Swift build ends up running.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn bash_hints_at_the_tool_flag_when_a_command_sandboxes_inside() {
    if !crate::sandbox_available().await {
        return; // Already inside a sandbox, which allows no second one.
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let t = BashTool::new(ExecOptions {
        shell: Some(PathBuf::from("/bin/sh")),
        sandbox: Some(Sandbox::default()),
        ..ExecOptions::default()
    });
    let out = run(
        &t,
        json!({
            "command": "sandbox-exec -p '(version 1)(allow default)' /usr/bin/true"
        }),
        &test_tool_context(dir.path()),
    )
    .await;
    assert!(out.is_error, "{}", out.text_content());
    let text = out.text_content();
    assert!(text.contains("--disable-sandbox"), "{text}");
    assert!(!text.contains("unsandboxed"), "{text}");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn bash_sandbox_holds_writes_reads_and_network() {
    if !crate::sandbox_available().await {
        return; // Already inside a sandbox, which allows no second one.
    }
    // Not a temp folder: those are open to every command.
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-test");
    std::fs::create_dir_all(&base).expect("base");
    let home = tempfile::tempdir_in(&base).expect("home");
    let home = home.path().canonicalize().expect("canonical");
    let project = home.join("project");
    std::fs::create_dir_all(project.join(".git/hooks")).expect("project");
    std::fs::create_dir(home.join("closed")).expect("closed");
    std::fs::write(home.join("closed/key"), "hidden words").expect("key");
    let t = BashTool::new(ExecOptions {
        shell: Some(PathBuf::from("/bin/sh")),
        sandbox: Some(Sandbox {
            home: home.clone(),
            unreadable: vec![format!("^{}/closed(/.*)?$", home.display())],
            ..Sandbox::default()
        }),
        ..ExecOptions::default()
    });
    let ctx = test_tool_context(&project);
    let sh = async |command: &str| run(&t, json!({ "command": command }), &ctx).await;

    let out = sh("echo x > in.txt && cat in.txt && echo y > \"$TMPDIR/keel-sandbox-t\"").await;
    assert!(!out.is_error, "{}", out.text_content());
    for command in [
        "echo x > ../out.txt",
        "cat ../closed/key",
        "cat ../clo*/key",
        "sh -c 'cat ../closed/key'",
        "echo x > .git/hooks/pre-commit",
        "mkdir .claude",
        "mv .git .gitx",
        "launchctl submit -l keel.test -- /usr/bin/true",
        "printf x | pbcopy",
    ] {
        let out = sh(command).await;
        assert!(out.is_error, "{command}: {}", out.text_content());
        assert!(!out.text_content().contains("hidden words"), "{command}");
    }
    assert!(
        sh("echo x > ../out.txt")
            .await
            .text_content()
            .contains("unsandboxed")
    );
    assert!(!home.join("out.txt").exists());

    // This machine's ports answer; an address elsewhere does not. No
    // packet leaves: the kernel refuses the connect call.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let near = sh(&format!("nc -z -w 2 127.0.0.1 {port}")).await;
    assert!(!near.is_error, "{}", near.text_content());
    assert!(sh("nc -z -w 2 192.0.2.1 80").await.is_error);

    assert!(t.contained(&json!({ "command": "ls" })));
    let free = json!({ "command": "echo x > ../out.txt", "unsandboxed": true });
    assert!(!t.contained(&free));
    assert!(!run(&t, free, &ctx).await.is_error);
    assert!(home.join("out.txt").exists());
}

#[test]
fn bash_offers_the_way_out_only_from_a_sandbox() {
    let spec = tool().spec();
    assert!(spec.input_schema["properties"].get("unsandboxed").is_none());
    assert!(!tool().contained(&json!({ "command": "ls" })));
    let boxed = BashTool::new(ExecOptions {
        sandbox: Some(Sandbox::default()),
        ..ExecOptions::default()
    });
    assert!(boxed.spec().description.contains("sandbox"));
    assert!(
        boxed.spec().input_schema["properties"]
            .get("unsandboxed")
            .is_some()
    );
}

#[tokio::test]
async fn bash_signal_killed_child_is_reported() {
    let out = sh("kill -9 $$").await;
    assert!(out.is_error);
    assert!(out.text_content().contains("[killed by signal 9]"));
}

#[tokio::test]
async fn bash_rejects_bad_input() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = test_tool_context(dir.path());
    let t = tool();
    assert!(matches!(
        t.call(json!({}), &ctx).await,
        Err(ToolError::InvalidInput(_))
    ));
    assert!(matches!(
        t.call(json!({ "command": "  " }), &ctx).await,
        Err(ToolError::InvalidInput(_))
    ));
}

#[test]
fn bash_describe_and_access() {
    let t = tool();
    assert_eq!(t.name(), "Bash");
    assert_eq!(t.spec().name, "Bash");
    assert_eq!(t.access(&json!({ "command": "ls" })), AccessKind::Execute);
    assert!(
        t.paths(&json!({ "command": "ls" }), Path::new("/"))
            .is_empty()
    );
    assert_eq!(t.describe(&json!({ "command": "ls -l" })), "Bash ls -l");
    assert_eq!(
        t.describe(&json!({ "command": "ls -l", "description": "List files" })),
        "Bash List files"
    );
    let long = "a".repeat(500);
    assert!(t.describe(&json!({ "command": long })).chars().count() <= 125);
}

#[test]
fn git_config_pairs_are_added_after_the_users_own() {
    let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
    for held in [None, Some(""), Some("0")] {
        assert_eq!(
            git_guard(held)[..2],
            [
                pair("GIT_CONFIG_COUNT", "1"),
                pair("GIT_CONFIG_KEY_0", "safe.bareRepository")
            ]
        );
    }
    assert_eq!(
        git_guard(Some("2")),
        [
            pair("GIT_CONFIG_COUNT", "3"),
            pair("GIT_CONFIG_KEY_2", "safe.bareRepository"),
            pair("GIT_CONFIG_VALUE_2", "explicit")
        ]
    );
}

/// Real git, in the real sandbox: a subagent's copy of the project takes its
/// commits, and leaves everything else in the shared git folder alone. keel's
/// own folder is closed, though the copy lies in it.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn bash_sandbox_keeps_a_copy_out_of_the_project_and_keels_folder() {
    if !crate::sandbox_available().await {
        return; // Already inside a sandbox, which allows no second one.
    }
    // Not a temp folder: those are open to every command.
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/sandbox-test");
    std::fs::create_dir_all(&base).expect("base");
    let home = tempfile::tempdir_in(&base).expect("home");
    let home = home.path().canonicalize().expect("canonical");
    let (project, state) = (home.join("project"), home.join("up/share/keel"));
    let copy = state.join("worktrees/w");
    std::fs::create_dir_all(state.join("sessions")).expect("state");
    std::fs::create_dir_all(&project).expect("project");
    std::fs::write(state.join("sessions/s.jsonl"), "kept").expect("session");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=alice",
                "-c",
                "user.email=alice@example.com",
            ])
            .args(args)
            .current_dir(&project)
            .output()
            .expect("git");
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    git(&["branch", "other"]);
    let at = copy.display().to_string();
    git(&["worktree", "add", "-q", "--detach", &at]);
    let before = git(&["for-each-ref"]);
    let shared = project.join(".git");
    let own = shared.join("worktrees/w");

    let sandboxed = |sandbox: Sandbox| {
        BashTool::new(ExecOptions {
            shell: Some(PathBuf::from("/bin/sh")),
            sandbox: Some(sandbox),
            ..ExecOptions::default()
        })
    };
    let in_copy = sandboxed(Sandbox {
        home: home.clone(),
        closed: vec![state.clone()],
        copy: Some(crate::ProjectCopy {
            top: copy.clone(),
            git: Some((shared.clone(), own.clone())),
        }),
        ..Sandbox::default()
    });
    let ctx = test_tool_context(&copy);
    let sh = async |command: &str| run(&in_copy, json!({ "command": command }), &ctx).await;
    let named = "git -c user.name=alice -c user.email=alice@example.com";

    for command in [
        format!("echo x > new.txt && git add new.txt && {named} commit -q -m two"),
        "git status --short && git diff HEAD~1 --stat".to_string(),
        format!("echo y > new.txt && {named} commit -q -am three && git reset -q --hard HEAD~1"),
        format!("{named} commit -q --amend -m again"),
    ] {
        let out = sh(&command).await;
        assert!(!out.is_error, "{command}: {}", out.text_content());
    }

    let (shared, own, state) = (shared.display(), own.display(), state.display());
    for command in [
        "git branch -f main HEAD".to_string(),
        "git update-ref refs/heads/other HEAD".to_string(),
        "git branch new".to_string(),
        "git tag new".to_string(),
        "git branch -D other".to_string(),
        "git pack-refs --all".to_string(),
        format!("echo z > new.txt && {named} stash"),
        format!("echo 'ref: refs/heads/other' > {shared}/HEAD"),
        format!("rm -f {shared}/index; echo x > {shared}/index"),
        format!("echo x > {shared}/config"),
        format!("mkdir -p {shared}/hooks && echo x > {shared}/hooks/pre-commit"),
        format!("mkdir -p {shared}/objects/info && echo /x > {shared}/objects/info/alternates"),
        format!("mv {shared}/objects {shared}/objects2"),
        format!("mv {own} {own}2"),
        format!("echo /x > {own}/commondir"),
        format!("echo /x > {own}/gitdir"),
        format!("echo x > {}/out.txt", project.display()),
        format!("echo x > {state}/sessions/s.jsonl"),
        format!("echo x > {state}/new"),
        format!("mkdir {state}/worktrees/other"),
        format!("mv {state} {state}2"),
        format!("mv {0}/up {0}/up2", home.display()),
        // The copy's `.git` file is not asked where the shared folder is.
        format!("echo 'gitdir: {shared}' > .git; echo x > {shared}/description"),
    ] {
        let out = sh(&command).await;
        assert!(out.is_error, "{command}: {}", out.text_content());
    }
    assert_eq!(git(&["for-each-ref"]), before);
    assert_eq!(git(&["status", "--porcelain"]), "");

    // Work in a folder that holds keel's own does not open it.
    let above = sandboxed(Sandbox {
        home: home.join("elsewhere"),
        closed: vec![home.join("up/share/keel")],
        ..Sandbox::default()
    });
    let ctx = test_tool_context(&home.join("up"));
    let sh = async |command: &str| run(&above, json!({ "command": command }), &ctx).await;
    assert!(!sh("echo x > fine.txt").await.is_error);
    for command in [
        "echo x > share/keel/sessions/s.jsonl",
        "mv share/keel k",
        "mv share s",
        "rm -rf share",
    ] {
        assert!(sh(command).await.is_error, "{command}");
    }
    let kept = std::fs::read_to_string(home.join("up/share/keel/sessions/s.jsonl"));
    assert_eq!(kept.expect("session"), "kept");
}
