//! Proof 6: rewind puts the files back, and its undo brings them again.

use crate::lab::Lab;
use serde_json::json;

async fn a_turn_that_changes_files(lab: &Lab, extra: &[&str]) {
    lab.write("kept.txt", "before\n");
    lab.model.call("Read", json!({"file_path": "kept.txt"}));
    lab.model.call(
        "Edit",
        json!({"file_path": "kept.txt", "old_string": "before", "new_string": "after"}),
    );
    lab.model
        .call("Bash", json!({"command": "printf 'new\\n' > made.txt"}));
    lab.model.text("Changed.");
    let mut args = vec!["-p", "--permission-mode", "bypassPermissions"];
    args.extend_from_slice(extra);
    args.push("change the files");
    lab.run(&args).await.ok();
    assert_eq!(lab.read("kept.txt"), "after\n");
    assert_eq!(lab.read("made.txt"), "new\n");
}

#[tokio::test]
async fn proof_6_rewind_puts_the_files_back_and_undo_brings_them_again() {
    let lab = Lab::new().await;
    a_turn_that_changes_files(&lab, &[]).await;

    let list = lab.run(&["rewind"]).await.ok();
    assert!(list.stdout.contains("change the files"), "{list:#?}");
    assert!(!list.stdout.contains("talk only"), "{list:#?}");

    let back = lab.run(&["rewind", "1"]).await.ok();
    assert_eq!(lab.read("kept.txt"), "before\n", "{back:#?}");
    assert!(!lab.path("made.txt").exists(), "{back:#?}");

    // The line that says how to take it back is a command to run as it stands.
    let undo = back
        .stdout
        .lines()
        .find_map(|line| line.split_once(": keel ").map(|(_, rest)| rest))
        .unwrap_or_else(|| panic!("no undo line: {back:#?}"));
    let args: Vec<&str> = undo.split_whitespace().collect();
    lab.run(&args).await.ok();
    assert_eq!(lab.read("kept.txt"), "after\n");
    assert_eq!(lab.read("made.txt"), "new\n");
}

#[tokio::test]
async fn no_checkpoints_keeps_no_copy_to_go_back_to() {
    let lab = Lab::new().await;
    a_turn_that_changes_files(&lab, &["--no-checkpoints"]).await;

    let list = lab.run(&["rewind"]).await.ok();
    assert!(list.stdout.contains("talk only"), "{list:#?}");
    lab.run(&["rewind", "1"]).await.ok();
    assert_eq!(lab.read("kept.txt"), "after\n");
    assert!(lab.path("made.txt").exists());
}
