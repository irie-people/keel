//! Ctrl-C and SIGTERM while the model's answer is held.

use crate::lab::Lab;

/// Signal keel while its turn waits for the model; its exit code. The session
/// must resume afterwards.
async fn signalled(args: &[&str], name: &str) -> Option<i32> {
    let lab = Lab::new().await;
    let held = lab.model.held("NEVER-SEEN");
    let mut keel = lab.start(args);
    keel.close();
    lab.model.asked(1).await;
    keel.signal(name).await;
    let run = keel.wait().await;
    drop(held);
    assert!(!run.stdout.contains("NEVER-SEEN"), "{run:#?}");

    lab.model.text("BACK-AGAIN");
    let again = lab.run(&["-p", "-c", "again"]).await.ok();
    assert_eq!(again.stdout, "BACK-AGAIN\n", "{again:#?}");
    assert!(lab.model.requests()[1].to_string().contains("first words"));
    run.code
}

#[tokio::test]
async fn an_interrupt_cancels_a_printed_turn() {
    // The turn did not complete: 1, as `print::run` says.
    assert_eq!(signalled(&["-p", "first words"], "INT").await, Some(1));
}

#[tokio::test]
async fn a_termination_closes_the_session_and_exits_143() {
    assert_eq!(signalled(&["-p", "first words"], "TERM").await, Some(143));
}

/// At a pipe an interrupt cancels the turn and keel stays: it takes the next
/// line, and a termination still finds it.
#[tokio::test]
async fn an_interrupt_at_a_pipe_cancels_the_turn_and_keel_stays() {
    let lab = Lab::new().await;
    let held = lab.model.held("NEVER-SEEN");
    let mut keel = lab.start(&["first words"]);
    lab.model.asked(1).await;
    keel.signal("INT").await;
    keel.line_with("You stopped it").await;
    lab.model.text("STILL-HERE");
    keel.send("second words\n").await;
    keel.line_with("STILL-HERE").await;
    keel.signal("TERM").await;
    let run = keel.wait().await;
    drop(held);
    assert_eq!(run.code, Some(143), "{run:#?}");
    assert!(!run.stdout.contains("NEVER-SEEN"), "{run:#?}");
}
