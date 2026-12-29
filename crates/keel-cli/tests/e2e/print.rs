//! Proof 1: print mode answers and edits a file.

use crate::lab::Lab;
use crate::model::{call_id, tool_result};
use serde_json::{Value, json};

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

/// What the last message of a request says.
fn said(request: &Value) -> String {
    let last = request["messages"].as_array().unwrap().last().unwrap();
    last["content"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn what_is_piped_in_goes_to_the_model_after_the_task() {
    let lab = Lab::new().await;
    lab.model.text("It is a build log.");
    let piped = "error: no such file\n  at line 3\n";
    let run = lab.run_with(&["-p", "what is this"], piped).await.ok();
    assert_eq!(run.stdout, "It is a build log.\n", "{run:#?}");
    let said = said(&lab.model.requests()[0]);
    assert!(said.starts_with("what is this\n\n"), "{said}");
    assert!(
        said.ends_with("\n\nerror: no such file\n  at line 3"),
        "{said}"
    );
    assert!(!run.stderr.contains("standard input"), "{run:#?}");
}

#[tokio::test]
async fn with_nothing_piped_in_the_task_goes_as_it_is() {
    let lab = Lab::new().await;
    lab.model.text("Hello.");
    let run = lab.run(&["-p", "say hello"]).await.ok();
    assert_eq!(said(&lab.model.requests()[0]), "say hello", "{run:#?}");
    assert!(!run.stderr.contains("standard input"), "{run:#?}");
}

/// A program that starts keel may leave its input open and write nothing.
#[tokio::test]
async fn input_left_open_and_silent_holds_the_task_up_only_briefly() {
    let lab = Lab::new().await;
    lab.model.text("Hello.");
    // The input stays open for as long as keel runs: `wait` keeps it.
    let run = lab.start(&["-p", "say hello"]).wait().await.ok();
    assert_eq!(run.stdout, "Hello.\n", "{run:#?}");
    assert_eq!(said(&lab.model.requests()[0]), "say hello", "{run:#?}");
    assert!(
        run.stderr.contains("nothing came on standard input"),
        "{run:#?}"
    );
}
