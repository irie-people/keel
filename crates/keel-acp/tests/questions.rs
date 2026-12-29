//! A call that needs a yes: what the user is shown, and what counts as one.
// clippy.toml lets test functions unwrap; the helpers beside them need this.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Client;
use keel_core::permission::{Approval, PermissionRequest};
use keel_core::testing::{HostStep, ScriptedHosts, ScriptedTurn};
use keel_core::tool::AccessKind;
use serde_json::{Value, json};
use std::sync::Arc;

fn bash_request(always: Option<&str>) -> PermissionRequest {
    let mut request = PermissionRequest::new(
        "Bash",
        "Bash cargo test",
        AccessKind::Execute,
        json!({"command": "cargo test"}),
    );
    request.call_id = Some("t1".into());
    request.always = always.map(str::to_string);
    request
}

/// Run a turn that asks once; `outcome` answers it. Gives the question's
/// parameters, the prompt's answer and what the session was told.
async fn ask(
    request: PermissionRequest,
    outcome: Value,
) -> (Value, Result<Value, Value>, Vec<Approval>) {
    let hosts = Arc::new(ScriptedHosts::new());
    hosts.push_turn(ScriptedTurn::steps(vec![HostStep::Ask(request)], ""));
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let id = client.say(&session, "test it").await;
    let (question, params) = client.question().await;
    assert_eq!(params["sessionId"], session.as_str());
    client.reply(&question, json!({"outcome": outcome})).await;
    let (_, answer) = client.answer(id).await;
    (params, answer, hosts.host(0).unwrap().answers())
}

fn selected(option: &str) -> Value {
    json!({"outcome": "selected", "optionId": option})
}

fn option_kinds(params: &Value) -> Vec<&str> {
    let options = params["options"].as_array().unwrap();
    options
        .iter()
        .map(|o| o["kind"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn allow_once() {
    let (params, answer, answers) = ask(bash_request(None), selected("allow_once")).await;
    assert_eq!(params["toolCall"]["toolCallId"], "t1");
    assert_eq!(params["toolCall"]["title"], "Bash cargo test");
    assert_eq!(params["toolCall"]["kind"], "execute");
    assert_eq!(params["toolCall"]["rawInput"]["command"], "cargo test");
    // No rule to remember, so "always" is not on offer.
    assert_eq!(option_kinds(&params), ["allow_once", "reject_once"]);
    assert_eq!(answers, [Approval::AllowOnce]);
    assert_eq!(answer.unwrap()["stopReason"], "end_turn");
}

#[tokio::test]
async fn allow_always_names_its_rule_and_gives_it_back() {
    let rule = "Bash(cargo test:*)";
    let (params, _, answers) = ask(bash_request(Some(rule)), selected("allow_always")).await;
    assert_eq!(
        option_kinds(&params),
        ["allow_once", "allow_always", "reject_once"]
    );
    assert!(
        params["options"][1]["name"]
            .as_str()
            .unwrap()
            .contains(rule)
    );
    assert_eq!(
        answers,
        [Approval::AllowAlways {
            rule: Some(rule.into())
        }]
    );
}

#[tokio::test]
async fn only_an_offered_yes_is_a_yes() {
    let no = Approval::Deny {
        feedback: String::new(),
    };
    for outcome in [
        selected("reject_once"),
        // Not on offer: the request has no rule.
        selected("allow_always"),
        selected("made_up"),
        json!({"outcome": "maybe"}),
        Value::Null,
    ] {
        let (_, answer, answers) = ask(bash_request(None), outcome).await;
        assert_eq!(answers, std::slice::from_ref(&no));
        assert_eq!(answer.unwrap()["stopReason"], "end_turn");
    }
}

#[tokio::test]
async fn a_cancelled_question_cancels_the_turn() {
    let (_, answer, answers) = ask(bash_request(None), json!({"outcome": "cancelled"})).await;
    assert_eq!(answer.unwrap()["stopReason"], "cancelled");
    assert!(!answers.iter().any(Approval::allowed));
}

#[tokio::test]
async fn cancel_settles_an_open_question_the_client_never_answers() {
    let hosts = Arc::new(ScriptedHosts::new());
    let ask = HostStep::Ask(bash_request(None));
    hosts.push_turn(ScriptedTurn::steps(vec![ask], ""));
    let mut client = Client::start(hosts.clone()).await;
    let session = client.open().await;
    let id = client.say(&session, "go").await;
    client.question().await;
    client
        .notify("session/cancel", json!({"sessionId": session}))
        .await;
    let (_, answer) = client.answer(id).await;
    assert_eq!(answer.unwrap()["stopReason"], "cancelled");
    let answers = hosts.host(0).unwrap().answers();
    assert!(!answers.iter().any(Approval::allowed));
}

#[tokio::test]
async fn a_rule_that_cannot_be_shown_whole_is_not_offered() {
    for rule in ["Bash(ls\nrm -rf .)".to_string(), "x".repeat(400)] {
        let (params, _, answers) = ask(bash_request(Some(&rule)), selected("allow_always")).await;
        assert_eq!(option_kinds(&params), ["allow_once", "reject_once"]);
        assert!(!answers[0].allowed());
    }
}
