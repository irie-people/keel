//! Lines from a pipe without `-p`, sessions taken up again, and one writer.

use crate::lab::Lab;
use crate::model::{call_id, tool_result};
use serde_json::json;

#[tokio::test]
async fn at_a_pipe_a_slash_command_answers_without_the_model() {
    let lab = Lab::new().await;
    let mut keel = lab.start(&["/help"]);
    keel.line_with("/permissions").await;
    keel.line_with("/exit").await;
    assert!(lab.model.requests().is_empty());
}

/// One line at a time, each sent when keel has answered the one before.
#[tokio::test]
async fn at_a_pipe_each_line_is_a_prompt_and_slash_commands_answer() {
    let lab = Lab::new().await;
    lab.model.text("FIRST-ANSWER");
    lab.model
        .call("Write", json!({"file_path": "planned.txt", "content": "x"}));
    lab.model.text("SECOND-ANSWER");
    let mut keel = lab.start(&[]);
    for (line, answer) in [
        ("/help", "/exit"),
        ("first thing", "FIRST-ANSWER"),
        ("/mode plan", "Mode: plan"),
        ("/status", "sandbox"),
        ("second thing", "SECOND-ANSWER"),
    ] {
        keel.send(&format!("{line}\n")).await;
        keel.line_with(answer).await;
    }
    // `/exit` ends keel while its input is still open.
    keel.send("/exit\n").await;
    keel.wait().await.ok();
    let requests = lab.model.requests();
    assert!(requests[1].to_string().contains("first thing"));
    // The mode set at the pipe holds for the turn after it.
    let refused = tool_result(&requests[2], &call_id(1, 0));
    assert!(refused.contains("plan mode"), "{refused}");
    assert!(!lab.path("planned.txt").exists());
}

/// Lines that reach keel in one piece, the last without its line break.
#[tokio::test]
async fn at_a_pipe_lines_that_arrive_together_are_each_a_prompt() {
    let lab = Lab::new().await;
    for answer in ["FIRST-ANSWER", "SECOND-ANSWER", "THIRD-ANSWER"] {
        lab.model.text(answer);
    }
    let input = "first thing\nsecond thing\nthird thing";
    let run = lab.run_with(&[], input).await.ok();
    let requests = lab.model.requests();
    assert_eq!(requests.len(), 3, "{run:#?}");
    for (request, said) in requests.iter().zip(input.lines()) {
        let last = request["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(last["content"], said, "{run:#?}");
    }
    assert!(run.stdout.contains("THIRD-ANSWER"), "{run:#?}");
}

#[tokio::test]
async fn resume_and_continue_go_on_and_a_fork_leaves_the_first_alone() {
    let lab = Lab::new().await;
    for answer in ["ONE", "TWO", "THREE", "FOUR"] {
        lab.model.text(answer);
    }
    lab.run(&["-p", "first-prompt"]).await.ok();
    let first = lab.logs()[0].clone();
    let id = first.file_stem().unwrap().to_str().unwrap().to_string();

    lab.run(&["-p", "-c", "second-prompt"]).await.ok();
    lab.run(&["-p", "--resume", &id[id.len() - 8..], "third-prompt"])
        .await
        .ok();
    assert_eq!(lab.logs().len(), 1);
    let third = lab.model.requests()[2].to_string();
    for text in ["first-prompt", "ONE", "second-prompt", "TWO"] {
        assert!(third.contains(text), "no {text}: {third}");
    }

    let before = std::fs::read(&first).unwrap();
    lab.run(&["-p", "--fork", &id, "fourth-prompt"]).await.ok();
    assert_eq!(std::fs::read(&first).unwrap(), before);
    assert_eq!(lab.logs().len(), 2);
    assert!(lab.model.requests()[3].to_string().contains("third-prompt"));
}

#[tokio::test]
async fn a_second_keel_cannot_write_to_a_session_that_is_held() {
    let lab = Lab::new().await;
    let release = lab.model.held("HELD-ANSWER");
    let mut holder = lab.start(&["-p", "hold it"]);
    holder.close();
    lab.model.asked(1).await;
    let log = lab.logs()[0].clone();
    let id = log.file_stem().unwrap().to_str().unwrap().to_string();
    let before = std::fs::read(&log).unwrap();

    let second = lab.run(&["-p", "--resume", &id, "me too"]).await;
    assert!(second.code.is_some_and(|code| code != 0), "{second:#?}");
    assert!(second.stderr.contains("has it open"), "{second:#?}");
    assert_eq!(std::fs::read(&log).unwrap(), before, "{second:#?}");

    release.send(()).unwrap();
    holder.wait().await.ok();
}

/// The end of input ends keel. Many at once, so that it reaches some as they
/// start to wait: the console's own tests hold that race, this one the whole
/// way from a pipe to the exit code.
#[tokio::test]
async fn at_a_pipe_the_end_of_input_ends_keel_with_code_0() {
    let lab = Lab::new().await;
    let runs = (0..16).map(|_| lab.run_with(&[], "/help\n"));
    for run in futures::future::join_all(runs).await {
        assert_eq!(run.code, Some(0), "{run:#?}");
        assert!(run.stdout.contains("/exit"), "{run:#?}");
    }
}
