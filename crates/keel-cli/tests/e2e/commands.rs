//! The commands that list what is kept.

use crate::lab::Lab;

#[tokio::test]
async fn the_lists_are_fine_on_an_empty_home() {
    let lab = Lab::new().await;
    for command in ["sessions", "models", "agents"] {
        let run = lab.run(&[command]).await.ok();
        assert!(!run.stderr.contains("panic"), "{command}: {run:#?}");
        assert!(!run.stdout.is_empty(), "{command}: {run:#?}");
    }
    let sessions = lab.run(&["sessions"]).await.ok();
    assert_eq!(sessions.stdout, "no sessions yet\n");
}

#[tokio::test]
async fn sessions_with_a_word_finds_the_session_that_says_it() {
    let lab = Lab::new().await;
    lab.model.text("Noted: the PANGOLIN is fed.");
    lab.model.text("Nothing of note.");
    lab.run(&["-p", "feed the animals"]).await.ok();
    lab.run(&["-p", "water the plants"]).await.ok();
    let found = lab.run(&["sessions", "pangolin"]).await.ok();
    assert_eq!(found.stdout.lines().count(), 1, "{found:#?}");
    assert!(found.stdout.contains("PANGOLIN"), "{found:#?}");
}
