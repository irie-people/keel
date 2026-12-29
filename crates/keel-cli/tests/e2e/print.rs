//! Proof 1: print mode answers and edits a file.

use crate::lab::Lab;
use crate::model::{call_id, tool_result};
use serde_json::json;

#[tokio::test]
async fn proof_1_print_mode_edits_a_file_and_answers() {
    let lab = Lab::new().await;
    lab.write("greeting.txt", "hello world\n");
    lab.model.call("Read", json!({"file_path": "greeting.txt"}));
    lab.model.call(
        "Edit",
        json!({"file_path": "greeting.txt", "old_string": "world", "new_string": "alice"}),
    );
    lab.model.text("The greeting now names alice.");

    let run = lab.run(&["-p", "greet alice"]).await.ok();
    assert_eq!(run.stdout, "The greeting now names alice.\n", "{run:#?}");
    assert_eq!(lab.read("greeting.txt"), "hello alice\n");

    let requests = lab.model.requests();
    assert_eq!(requests.len(), 3);
    assert!(tool_result(&requests[1], &call_id(0, 0)).contains("hello world"));
    let edited = tool_result(&requests[2], &call_id(1, 0));
    assert!(edited.contains("greeting.txt"), "{edited}");

    let listed = lab.run(&["sessions"]).await.ok();
    assert_eq!(listed.stdout.lines().count(), 1, "{listed:#?}");
    let log = lab.logs()[0]
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        listed.stdout.starts_with(&log[log.len() - 8..]),
        "{listed:#?}"
    );
    let project = lab.project.to_str().unwrap();
    assert!(listed.stdout.contains(project), "{listed:#?}");
    assert!(listed.stdout.contains("fake/test-model"), "{listed:#?}");
}
