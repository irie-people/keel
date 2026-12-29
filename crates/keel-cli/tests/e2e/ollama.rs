//! A run that names no model, against Ollama's own wire.

use crate::lab::Lab;

#[tokio::test]
async fn a_run_that_names_no_model_takes_the_one_ollama_has_loaded() {
    let lab = Lab::new().await;
    lab.config_with(None, "");
    lab.model.ollama(
        &["idle-model:latest", "warm-model:7b"],
        Some("warm-model:7b"),
    );
    lab.model.text("From the warm one.");
    let run = lab.run(&["-p", "hello"]).await.ok();
    assert_eq!(run.stdout, "From the warm one.\n", "{run:#?}");
    let request = &lab.model.requests()[0];
    assert_eq!(
        request["model"],
        "warm-model:7b",
        "{:?}",
        lab.model.others()
    );
}
