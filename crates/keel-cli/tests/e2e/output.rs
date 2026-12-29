//! The two formats a program reads, and what a failing model server gives.

use crate::lab::Lab;
use serde_json::{Value, json};
use std::process::Stdio;

#[tokio::test]
async fn json_output_is_one_object_with_the_result() {
    let lab = Lab::new().await;
    lab.model.text("JSON-ANSWER");
    let run = lab
        .run(&["-p", "--output-format", "json", "hello"])
        .await
        .ok();
    let lines = run.json_lines();
    assert_eq!(lines.len(), 1, "{run:#?}");
    let result = &lines[0];
    assert_eq!(result["kind"], "result");
    assert_eq!(result["result"], "JSON-ANSWER");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["reason"], "completed");
    assert_eq!(result["model"], "fake/test-model");
    assert_eq!(result["model_calls"], 1);
    assert_eq!(result["turns"], 1);
    assert_eq!(result["usage"]["input_tokens"], 100);
    assert_eq!(result["usage"]["output_tokens"], 10);
    let id = result["session"].as_str().unwrap();
    assert!(lab.logs()[0].to_str().unwrap().contains(id));
    for field in [
        "mode",
        "cost",
        "session_usage",
        "session_cost",
        "context_tokens",
        "context_window",
    ] {
        assert!(result.get(field).is_some(), "no {field}: {result}");
    }
}

#[tokio::test]
async fn stream_json_is_a_value_a_line_and_the_result_last() {
    let lab = Lab::new().await;
    lab.model.call("Glob", json!({"pattern": "*"}));
    lab.model.text("STREAM-ANSWER");
    let run = lab
        .run(&["-p", "--output-format", "stream-json", "list"])
        .await
        .ok();
    let lines = run.json_lines();
    let last = lines.last().unwrap();
    assert_eq!(last["kind"], "result", "{run:#?}");
    assert_eq!(last["result"], "STREAM-ANSWER");
    let kinds: Vec<&str> = lines.iter().map(|l| l["kind"].as_str().unwrap()).collect();
    for kind in [
        "user_message",
        "assistant_message",
        "tool_results",
        "turn_ended",
    ] {
        assert!(kinds.contains(&kind), "no {kind}: {kinds:?}");
    }
    assert!(!kinds.contains(&"text_delta"), "{kinds:?}");
    let seqs: Vec<u64> = lines
        .iter()
        .filter_map(|l: &Value| l["seq"].as_u64())
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
}

/// keel tries a 500 again, after a pause of its own, before it gives up.
async fn broken_server(format: &str) -> crate::lab::Run {
    let lab = Lab::new().await;
    lab.model.broken(500);
    let run = lab.run(&["-p", "--output-format", format, "hello"]).await;
    let tried = lab.model.requests().len();
    assert!(tried > 1, "a 500 was not tried again");
    assert_eq!(run.code, Some(1), "{run:#?}");
    assert!(!run.stderr.contains("panicked"), "{run:#?}");
    run
}

#[tokio::test]
async fn a_server_that_fails_is_told_on_stderr_as_text() {
    let run = broken_server("text").await;
    assert_eq!(run.stdout, "", "{run:#?}");
    assert!(run.stderr.contains("broken on purpose"), "{run:#?}");
}

#[tokio::test]
async fn a_server_that_fails_is_an_error_result_as_json() {
    let run = broken_server("json").await;
    let lines = run.json_lines();
    assert_eq!(lines.len(), 1, "{run:#?}");
    assert_eq!(lines[0]["is_error"], true);
    assert_eq!(lines[0]["reason"], "error");
    let error = lines[0]["error"].as_str().unwrap_or_default();
    assert!(error.contains("broken on purpose"), "{run:#?}");
}

#[tokio::test]
async fn a_server_that_fails_is_an_error_result_as_stream_json() {
    let run = broken_server("stream-json").await;
    let lines = run.json_lines();
    let last = lines.last().unwrap();
    assert_eq!(last["kind"], "result", "{run:#?}");
    assert_eq!(last["is_error"], true);
    assert!(lines.iter().any(|l| l["kind"] == "error"), "{run:#?}");
}

#[tokio::test]
async fn a_reader_that_goes_away_gets_no_panic() {
    for format in ["text", "json", "stream-json"] {
        let lab = Lab::new().await;
        let release = lab.model.held(&"a long answer\n".repeat(2_000));
        let mut command = lab.command(env!("CARGO_BIN_EXE_keel"));
        let mut child = command
            .args(["-p", "--output-format", format, "hello"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The answer is still to come when the reader goes.
        lab.model.asked(1).await;
        drop(child.stdout.take());
        release.send(()).unwrap();
        let out = tokio::time::timeout(crate::model::PATIENCE, child.wait_with_output())
            .await
            .expect("keel ends in time")
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("panic"), "{format}: {stderr}");
        assert!(out.status.code().is_some(), "{format}: {out:?}");
    }
}
