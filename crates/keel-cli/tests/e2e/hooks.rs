//! Proof 2: a `PreToolUse` hook that exits 2 stops a command.

use crate::lab::Lab;
use crate::model::{call_id, tool_result};
use serde_json::json;

fn guard(lab: &Lab) -> String {
    lab.write_keel(
        "guard.json",
        &json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [
            {"type": "command", "command": "echo 'alice forbids this: no new files' >&2; exit 2"}
        ]}]}})
        .to_string(),
    );
    lab.keel.join("guard.json").to_str().unwrap().to_string()
}

#[tokio::test]
async fn proof_2_a_hook_that_exits_2_stops_the_command_and_the_model_sees_why() {
    let lab = Lab::new().await;
    let settings = guard(&lab);
    lab.model.call("Bash", json!({"command": "touch made.txt"}));
    lab.model.text("I was stopped.");

    // Even where every command is allowed, the hook still stops this one.
    let run = lab
        .run(&[
            "-p",
            "--permission-mode",
            "bypassPermissions",
            "--settings",
            &settings,
            "make a file",
        ])
        .await
        .ok();
    assert_eq!(run.stdout, "I was stopped.\n", "{run:#?}");
    assert!(!lab.path("made.txt").exists(), "the command ran");
    let result = tool_result(&lab.model.requests()[1], &call_id(0, 0));
    assert!(
        result.contains("alice forbids this: no new files"),
        "{result}"
    );
}

#[tokio::test]
async fn no_hooks_runs_the_command_the_hook_would_stop() {
    let lab = Lab::new().await;
    let settings = guard(&lab);
    lab.model.call("Bash", json!({"command": "touch made.txt"}));
    lab.model.text("Made.");

    lab.run(&[
        "-p",
        "--permission-mode",
        "bypassPermissions",
        "--no-hooks",
        "--settings",
        &settings,
        "make a file",
    ])
    .await
    .ok();
    assert!(lab.path("made.txt").exists(), "{:#?}", lab.model.requests());
}
