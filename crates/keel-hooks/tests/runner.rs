//! Which commands run, what they are given, and how they are stopped.

// The helpers beside the tests may panic like the tests.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{Bed, cmd, table};
use keel_core::CancellationToken;
use keel_core::hooks::{HookAgent, HookEvent, HookRunner, HooksConfig};
use keel_hooks::{CommandHooks, HookConfigError, HookEnv};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

fn read(bed: &Bed, name: &str) -> String {
    std::fs::read_to_string(bed.path().join(name)).unwrap_or_default()
}

fn mkfifo(path: &Path) {
    let made = std::process::Command::new("mkfifo").arg(path).status();
    assert!(made.unwrap().success());
}

#[tokio::test]
async fn the_input_holds_the_common_keys_and_the_fields() {
    let bed = Bed::new();
    let config = table("PreToolUse", &[(None, vec![cmd("cat > in.json")])]);
    let mut call = bed.call(HookEvent::PreToolUse);
    call.agent = Some(HookAgent {
        id: "agent-1".into(),
        kind: "explore".into(),
    });
    call.fields.insert("session_id".into(), json!("forged"));
    call.fields.insert("cwd".into(), json!("forged"));
    bed.hooks(&config)
        .run(call, &CancellationToken::new())
        .await;
    let input: Value = serde_json::from_str(&read(&bed, "in.json")).unwrap();
    assert_eq!(
        input,
        json!({
            "session_id": "session-1",
            "transcript_path": "/home/alice/log.jsonl",
            "cwd": bed.path().to_str().unwrap(),
            "permission_mode": "acceptEdits",
            "hook_event_name": "PreToolUse",
            "agent_id": "agent-1",
            "agent_type": "explore",
            "tool_name": "Bash",
            "tool_input": { "command": "ls" },
        })
    );
}

#[tokio::test]
async fn a_large_input_no_one_reads_does_not_stall() {
    let bed = Bed::new();
    let config = table("PreToolUse", &[(None, vec![cmd("echo fine >&2; exit 2")])]);
    let mut call = bed.call(HookEvent::PreToolUse);
    call.fields
        .insert("big".into(), json!("x".repeat(4_000_000)));
    let out = bed
        .hooks(&config)
        .run(call, &CancellationToken::new())
        .await;
    assert_eq!(out.reason, "fine");
}

#[tokio::test]
async fn environment_and_working_folder() {
    let bed = Bed::new();
    let project = bed.path().join("project");
    let work = bed.path().join("work");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(&work).unwrap();
    let env = HookEnv {
        project_dir: project.clone(),
        shell: None,
        vars: vec![("KEEL_HOOK_TEST".into(), "yes".into())],
        ..HookEnv::default()
    };
    let command = "printf '%s\\n' \"$CLAUDE_PROJECT_DIR\" \"$KEEL_PROJECT_DIR\" \
                   \"$KEEL_HOOK_TEST\" \"${PATH:+path}\" \"$(pwd -P)\" > seen";
    let config = table("PreToolUse", &[(None, vec![cmd(command)])]);
    let hooks = CommandHooks::new(&config, env).unwrap();
    let mut call = bed.call(HookEvent::PreToolUse);
    call.cwd = work.clone();
    hooks.run(call, &CancellationToken::new()).await;
    let seen = std::fs::read_to_string(work.join("seen")).unwrap();
    let project = project.to_str().unwrap();
    let work = work.canonicalize().unwrap();
    assert_eq!(
        seen,
        format!("{project}\n{project}\nyes\npath\n{}\n", work.display())
    );
}

#[tokio::test]
async fn args_start_a_program_without_a_shell() {
    let bed = Bed::new();
    let hook = json!({
        "type": "command",
        "command": "/usr/bin/touch",
        "args": ["${CLAUDE_PROJECT_DIR}/a b;c"],
    });
    let out = bed.run(HookEvent::PreToolUse, vec![hook]).await;
    assert!(out.is_empty(), "{out:?}");
    assert!(bed.path().join("a b;c").exists());
}

#[tokio::test]
async fn matchers_pick_the_groups() {
    let bed = Bed::new();
    let mark = |name: &str| vec![cmd(&format!("echo {name} >> ran"))];
    let config = table(
        "PreToolUse",
        &[
            (None, mark("none")),
            (Some("*"), mark("star")),
            (Some("Bash"), mark("name")),
            (Some("Edit|Bash"), mark("list")),
            (Some("^Ba"), mark("regex")),
            (Some("Edit"), mark("other")),
        ],
    );
    let hooks = bed.hooks(&config);
    let ran = async |subject: Option<&str>| {
        let _ = std::fs::remove_file(bed.path().join("ran"));
        let mut call = bed.call(HookEvent::PreToolUse);
        call.subject = subject.map(String::from);
        hooks.run(call, &CancellationToken::new()).await;
        let mut names: Vec<String> = read(&bed, "ran").lines().map(String::from).collect();
        names.sort();
        names
    };
    assert_eq!(
        ran(Some("Bash")).await,
        ["list", "name", "none", "regex", "star"]
    );
    assert_eq!(ran(Some("Read")).await, ["none", "star"]);
    assert_eq!(ran(None).await.len(), 6);
}

#[test]
fn a_matcher_that_does_not_compile_is_an_error() {
    let config = table("PreToolUse", &[(Some("Bash("), vec![cmd("true")])]);
    let error = CommandHooks::new(&config, HookEnv::default()).unwrap_err();
    assert!(matches!(
        error,
        HookConfigError::BadMatcher { event, matcher, .. }
            if event == "PreToolUse" && matcher == "Bash("
    ));
}

#[tokio::test]
async fn the_same_command_in_two_groups_runs_once() {
    let bed = Bed::new();
    let hook = cmd("echo x >> ran");
    let config = table(
        "PreToolUse",
        &[
            (None, vec![hook.clone()]),
            (Some("Bash"), vec![hook.clone(), hook]),
        ],
    );
    bed.hooks(&config)
        .run(bed.call(HookEvent::PreToolUse), &CancellationToken::new())
        .await;
    assert_eq!(read(&bed, "ran"), "x\n");
}

#[test]
fn what_is_left_out_is_named_and_wants_tells_the_truth() {
    let config: HooksConfig = serde_json::from_value(json!({
        "SomeLaterMoment": [{ "hooks": [cmd("true"), cmd("false")] }],
        "PreToolUse": [{ "hooks": [{ "type": "prompt" }, { "type": "command", "command": " " }] }],
        "Stop": [{ "hooks": [cmd("true")] }],
        "SessionStart": [{ "hooks": [{ "type": "command", "command": "x", "if": "Bash(*)" }] }],
    }))
    .unwrap();
    let hooks = CommandHooks::new(&config, HookEnv::default()).unwrap();
    let warnings = hooks.warnings();
    assert_eq!(warnings.len(), 4, "{warnings:?}");
    assert_eq!(
        warnings
            .iter()
            .filter(|w| w.contains("SomeLaterMoment"))
            .count(),
        1
    );
    assert!(warnings.iter().any(|w| w.contains("\"prompt\"")));
    assert!(warnings.iter().any(|w| w.contains("no command")));
    assert!(!hooks.is_empty());
    assert!(hooks.wants(HookEvent::Stop));
    assert!(!hooks.wants(HookEvent::PreToolUse));
    assert!(!hooks.wants(HookEvent::SessionStart));

    let none = CommandHooks::new(&HooksConfig::new(), HookEnv::default()).unwrap();
    assert!(none.is_empty() && none.warnings().is_empty());
}

#[tokio::test]
async fn two_commands_of_one_moment_overlap() {
    let bed = Bed::new();
    mkfifo(&bed.path().join("pipe"));
    // Run one after the other, the first would wait for ever.
    let out = bed
        .run(
            HookEvent::PreToolUse,
            vec![cmd("cat pipe > got"), cmd("echo hello > pipe")],
        )
        .await;
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(read(&bed, "got"), "hello\n");
}

/// Holds the write end of `alive` in the shell and in a child, and says when
/// both are up.
const HOLD: &str = "exec 3>alive; sleep 30 & echo up >&3; wait";

/// Wait for the command to be up. A running blocking task also keeps a paused
/// clock still, so no timeout fires before then.
fn until_up(alive: std::path::PathBuf) -> tokio::task::JoinHandle<BufReader<File>> {
    tokio::task::spawn_blocking(move || {
        let mut pipe = BufReader::new(File::open(alive).unwrap());
        let mut line = String::new();
        pipe.read_line(&mut line).unwrap();
        assert_eq!(line, "up\n");
        pipe
    })
}

/// Returns only once every process holding the pipe is gone.
async fn gone(mut pipe: BufReader<File>) {
    tokio::task::spawn_blocking(move || pipe.read_to_end(&mut Vec::new()).unwrap())
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_timeout_kills_the_command_and_its_child() {
    let bed = Bed::new();
    mkfifo(&bed.path().join("alive"));
    let up = until_up(bed.path().join("alive"));
    let mut hook = cmd(HOLD);
    hook["timeout"] = json!(5);
    let began = tokio::time::Instant::now();
    let (out, pipe) = tokio::join!(bed.run(HookEvent::PreToolUse, vec![hook]), up);
    assert!(began.elapsed().as_secs() >= 5);
    assert!(!out.blocked && out.verdict.is_none());
    assert!(out.messages[0].contains("timed out after 5 s"), "{out:?}");
    gone(pipe.unwrap()).await;
}

#[tokio::test]
async fn cancelling_kills_the_command_and_its_child() {
    let bed = Bed::new();
    mkfifo(&bed.path().join("alive"));
    let up = until_up(bed.path().join("alive"));
    let config = table("PreToolUse", &[(None, vec![cmd(HOLD)])]);
    let hooks = bed.hooks(&config);
    let cancel = CancellationToken::new();
    let stop = async {
        let pipe = up.await.unwrap();
        cancel.cancel();
        pipe
    };
    let (out, pipe) = tokio::join!(hooks.run(bed.call(HookEvent::PreToolUse), &cancel), stop);
    assert!(!out.blocked && out.verdict.is_none());
    assert!(out.messages[0].contains("cancelled"), "{out:?}");
    gone(pipe).await;
}

#[tokio::test(start_paused = true)]
async fn each_moment_has_its_default_timeout() {
    for (event, seconds) in [
        (HookEvent::PreToolUse, 600.0),
        (HookEvent::UserPromptSubmit, 30.0),
        (HookEvent::Interrupt, 30.0),
        (HookEvent::SessionEnd, 1.5),
    ] {
        let out = Bed::new().run(event, vec![cmd("sleep 30000")]).await;
        let line = format!("timed out after {seconds} s");
        assert!(out.messages[0].contains(&line), "{event}: {out:?}");
    }
}

#[tokio::test]
async fn a_process_left_in_the_background_does_not_hold_the_session() {
    let out = Bed::new()
        .run(HookEvent::SessionStart, vec![cmd("echo hi; sleep 5 &")])
        .await;
    assert_eq!(out.context.as_deref(), Some("hi"));
}

#[tokio::test]
async fn scrubbed_variables_do_not_reach_a_hook() {
    let bed = Bed::new();
    // Cargo always sets these, so nothing here has to set one.
    let env = HookEnv {
        project_dir: bed.path().to_path_buf(),
        vars: vec![("CARGO_MANIFEST_LINKS".into(), "ours".into())],
        scrub_env_prefixes: vec!["CARGO_MANIFEST".into(), String::new()],
        ..HookEnv::default()
    };
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let command = "echo \"${CARGO_MANIFEST_DIR-unset} $CARGO_MANIFEST_LINKS ${PATH:+path}\" > seen";
    let config = table("PreToolUse", &[(None, vec![cmd(command)])]);
    CommandHooks::new(&config, env)
        .unwrap()
        .run(bed.call(HookEvent::PreToolUse), &CancellationToken::new())
        .await;
    assert_eq!(read(&bed, "seen"), "unset ours path\n");
}

#[tokio::test]
async fn a_shell_beside_args_is_ignored() {
    let bed = Bed::new();
    let hook = json!({
        "type": "command",
        "command": "/usr/bin/touch",
        "args": ["made"],
        "shell": "powershell",
    });
    let out = bed.run(HookEvent::PreToolUse, vec![hook]).await;
    assert!(out.is_empty(), "{out:?}");
    assert!(bed.path().join("made").exists());
}

#[tokio::test(start_paused = true)]
async fn a_command_listed_twice_keeps_the_longer_timeout() {
    let mut short = cmd("sleep 30000");
    short["timeout"] = json!(1);
    let mut long = short.clone();
    long["timeout"] = json!(60);
    for hooks in [vec![short.clone(), long.clone()], vec![long, short]] {
        let out = Bed::new().run(HookEvent::PreToolUse, hooks).await;
        assert!(out.messages[0].contains("after 60 s"), "{out:?}");
    }
}
