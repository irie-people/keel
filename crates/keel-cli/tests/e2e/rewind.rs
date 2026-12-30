//! Proof 6: rewind puts the files back, and its undo brings them again.

use crate::lab::{Lab, Run};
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

    lab.run(&undo_of(&back)).await.ok();
    assert_eq!(lab.read("kept.txt"), "after\n");
    assert_eq!(lab.read("made.txt"), "new\n");
}

/// The line that says how to take a rewind back is a command to run as it
/// stands: its words after `keel`.
fn undo_of(back: &Run) -> Vec<&str> {
    back.stdout
        .lines()
        .find_map(|line| line.split_once(": keel ").map(|(_, rest)| rest))
        .unwrap_or_else(|| panic!("no undo line: {back:#?}"))
        .split_whitespace()
        .collect()
}

/// A repository inside the project is not copied. A rewind says so in a line
/// of its own, and so does its undo: it is no file that could not be put back.
#[tokio::test]
async fn a_rewind_names_the_folder_it_has_no_copy_of() {
    let lab = Lab::new().await;
    lab.git(&["init", "-q", "inner"]).await;
    lab.write("inner/theirs.txt", "theirs\n");
    a_turn_that_changes_files(&lab, &[]).await;

    let back = lab.run(&["rewind", "1"]).await.ok();
    assert_eq!(lab.read("kept.txt"), "before\n", "{back:#?}");
    assert!(!lab.path("made.txt").exists(), "{back:#?}");
    assert_eq!(lab.read("inner/theirs.txt"), "theirs\n");
    let counted = "files: 1 file put back, 1 file removed, 1 folder left as it is";
    assert!(back.stdout.contains(counted), "{back:#?}");
    let told = "keel: left as it is, the checkpoint has no copy of it: inner/";
    assert!(back.stderr.contains(told), "{back:#?}");

    let again = lab.run(&undo_of(&back)).await.ok();
    assert_eq!(lab.read("kept.txt"), "after\n", "{again:#?}");
    assert_eq!(lab.read("made.txt"), "new\n", "{again:#?}");
    assert!(again.stderr.contains(told), "{again:#?}");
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
