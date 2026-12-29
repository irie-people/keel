//! Proof 5: `Task` in a worktree leaves the project as it was.

use crate::lab::Lab;
use crate::model::{call_id, tool_result};
use serde_json::json;
use std::path::PathBuf;

#[tokio::test]
async fn proof_5_a_task_in_a_worktree_leaves_the_project_as_it_was() {
    let lab = Lab::new().await;
    lab.write("notes.txt", "as committed\n");
    lab.repository().await;
    // The child's prompt is its first message; the parent's never holds these
    // words as a user message, so the steps are told apart by them.
    let child = "\"content\":\"CHILD-TASK";
    lab.model.call_when(
        "PARENT-TASK",
        "Task",
        json!({"prompt": "CHILD-TASK: add a note", "isolation": "worktree"}),
    );
    lab.model.call_when(
        child,
        "Write",
        json!({"file_path": "added.txt", "content": "by the subagent\n"}),
    );
    lab.model.text_when(child, "I added added.txt.");
    lab.model.text_when("PARENT-TASK", "The subagent is done.");

    let run = lab.run(&["-p", "PARENT-TASK: hand it on"]).await.ok();
    assert_eq!(run.stdout, "The subagent is done.\n", "{run:#?}");
    lab.model.assert_used_up();

    assert_eq!(lab.read("notes.txt"), "as committed\n");
    assert!(!lab.path("added.txt").exists());
    assert_eq!(lab.git(&["status", "--porcelain"]).await, "");

    let last = lab.model.requests().pop().unwrap();
    let report = tool_result(&last, &call_id(0, 0));
    assert!(report.contains("I added added.txt."), "{report}");
    let path = report
        .split("Its worktree is kept at ")
        .nth(1)
        .and_then(|rest| rest.split(" (").next())
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("no path in the report: {report}"));
    assert!(path.is_dir(), "{report}");
    assert_eq!(
        std::fs::read_to_string(path.join("added.txt")).unwrap(),
        "by the subagent\n"
    );
}
