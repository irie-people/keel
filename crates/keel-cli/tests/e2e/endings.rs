//! How a turn and a session end, as hooks hear it: `Stop`, `StopFailure`,
//! `Interrupt` and `SessionEnd`, through the real binary and real commands.
//! A program that watches keel learns from these that a turn is over, so each
//! turn must end in exactly one of the first three.

use crate::lab::Lab;
use serde_json::{Map, Value, json};

const HEARD: [&str; 4] = ["Stop", "StopFailure", "Interrupt", "SessionEnd"];

/// A settings file whose hooks keep what they are told, one line an event, in
/// a file named after the event. Gives the path to hand to `--settings`.
fn listeners(lab: &Lab) -> String {
    let told = lab.home.join("told");
    std::fs::create_dir_all(&told).unwrap();
    let mut hooks = Map::new();
    for event in HEARD {
        let file = told.join(event);
        let command = format!("cat >> '{0}'; echo >> '{0}'", file.display());
        // A long limit: only so that a busy machine cannot cut a hook short.
        let hook = json!({"type": "command", "command": command, "timeout": 60});
        hooks.insert(event.to_string(), json!([{"hooks": [hook]}]));
    }
    lab.write_keel("listen.json", &json!({"hooks": hooks}).to_string());
    lab.keel.join("listen.json").to_str().unwrap().to_string()
}

/// What the hooks of `event` were told, in the order it came.
fn told(lab: &Lab, event: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(lab.home.join("told").join(event)).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line:?}")))
        .collect()
}

/// How often each of `HEARD` was told, in that order.
fn counts(lab: &Lab) -> [usize; 4] {
    HEARD.map(|event| told(lab, event).len())
}

#[tokio::test]
async fn a_turn_that_completes_is_a_stop_and_no_other_ending() {
    let lab = Lab::new().await;
    let settings = listeners(&lab);
    lab.model.text("Done.");
    let run = lab
        .run(&["-p", "--settings", &settings, "hello"])
        .await
        .ok();
    assert_eq!(counts(&lab), [1, 0, 0, 1], "{run:#?}");
    let end = &told(&lab, "SessionEnd")[0];
    assert_eq!(end["hook_event_name"], "SessionEnd");
    assert_eq!(end["reason"], "other");
}

/// A 401, which keel does not try again.
#[tokio::test]
async fn a_server_that_refuses_ends_the_turn_in_one_stop_failure() {
    let lab = Lab::new().await;
    let settings = listeners(&lab);
    lab.model.broken(401);
    let run = lab.run(&["-p", "--settings", &settings, "hello"]).await;
    assert_eq!(run.code, Some(1), "{run:#?}");
    assert_eq!(lab.model.requests().len(), 1, "{run:#?}");
    assert_eq!(counts(&lab), [0, 1, 0, 1], "{run:#?}");
    let failed = &told(&lab, "StopFailure")[0];
    assert_eq!(failed["hook_event_name"], "StopFailure");
    assert_eq!(failed["error"], "authentication_failed");
    let shown = failed["last_assistant_message"].as_str().unwrap();
    assert!(shown.contains("broken on purpose"), "{failed:#}");
}

/// At a pipe keel stays after an interrupt, and the turn after it ends as any
/// other. Nobody sat at a prompt, so the session's end has no reason of its
/// own.
#[tokio::test]
async fn an_interrupt_ends_the_turn_in_one_interrupt_and_keel_goes_on() {
    let lab = Lab::new().await;
    let settings = listeners(&lab);
    let held = lab.model.held("NEVER-SEEN");
    let mut keel = lab.start(&["--settings", &settings, "first words"]);
    lab.model.asked(1).await;
    keel.signal("INT").await;
    keel.line_with("You stopped it").await;
    lab.model.text("STILL-HERE");
    keel.send("second words\n").await;
    keel.line_with("STILL-HERE").await;
    keel.close();
    let run = keel.wait().await.ok();
    drop(held);
    assert_eq!(counts(&lab), [1, 0, 1, 1], "{run:#?}");
    let stopped = &told(&lab, "Interrupt")[0];
    assert_eq!(stopped["hook_event_name"], "Interrupt");
    assert_eq!(stopped["source"], "user");
    assert_eq!(stopped["reason"], "stop");
    assert_eq!(told(&lab, "SessionEnd")[0]["reason"], "other");
}

/// A turn that a signal ends with keel itself is still told, before keel goes.
async fn signalled(name: &str) -> [usize; 4] {
    let lab = Lab::new().await;
    let settings = listeners(&lab);
    let held = lab.model.held("NEVER-SEEN");
    let mut keel = lab.start(&["-p", "--settings", &settings, "first words"]);
    keel.close();
    lab.model.asked(1).await;
    keel.signal(name).await;
    keel.wait().await;
    drop(held);
    counts(&lab)
}

#[tokio::test]
async fn an_interrupt_of_a_printed_turn_is_told_before_keel_ends() {
    assert_eq!(signalled("INT").await, [0, 0, 1, 1]);
}

#[tokio::test]
async fn a_termination_in_a_turn_is_told_before_keel_ends() {
    assert_eq!(signalled("TERM").await, [0, 0, 1, 1]);
}
