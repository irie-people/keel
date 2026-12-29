//! Proof 8: a session log written before this round resumes and takes another
//! turn. The log is written here by hand, in the form the store had then: a
//! header line, then one event a line. That keel had no `rule` on "always", no
//! call id on a permission question and no project root in the header.

use crate::lab::Lab;
use crate::model::tool_result;
use serde_json::{Value, json};

const ID: &str = "0193e6b2-5c3e-7d4a-9f1b-2c3d4e5f6a7b";
const SHORT: &str = "4e5f6a7b";

fn old_log(cwd: &str) -> String {
    let at = "2026-12-01T10:00:00Z";
    let meta = json!({"meta": {"id": ID, "cwd": cwd, "model": "fake/test-model",
        "created_at": at, "title": "alice asks about /home/alice", "keel_version": "0.1.0"}});
    let events = [
        json!({"kind": "turn_started"}),
        json!({"kind": "user_message", "origin": "terminal",
            "message": {"role": "user", "content": [{"type": "text", "text": "OLD-QUESTION about /home/alice"}]}}),
        json!({"kind": "assistant_message", "response": {
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "old-call-1", "name": "Bash", "input": {"command": "ls"}}]},
            "stop": {"type": "tool_use"}, "usage": {"input_tokens": 50, "output_tokens": 5},
            "model": "test-model", "provider": "fake"}}),
        json!({"kind": "permission_asked", "call_id": "old-call-1", "request": {
            "tool": "Bash", "description": "Bash ls", "access": "execute", "input": {"command": "ls"}}}),
        json!({"kind": "permission_answered", "call_id": "old-call-1",
            "approval": {"approval": "allow_always"}}),
        json!({"kind": "tool_started", "call_id": "old-call-1", "name": "Bash",
            "input": {"command": "ls"}, "description": "Bash ls"}),
        json!({"kind": "tool_finished", "call_id": "old-call-1", "name": "Bash",
            "is_error": false, "duration_ms": 3}),
        json!({"kind": "tool_results", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "old-call-1",
             "content": [{"type": "text", "text": "OLD-LISTING"}]}]}}),
        json!({"kind": "assistant_message", "response": {
            "message": {"role": "assistant", "content": [{"type": "text", "text": "OLD-ANSWER"}]},
            "stop": {"type": "end_turn"}, "usage": {"input_tokens": 60, "output_tokens": 5},
            "model": "test-model", "provider": "fake"}}),
        json!({"kind": "turn_ended", "reason": "completed",
            "usage": {"input_tokens": 110, "output_tokens": 10}, "model_calls": 2}),
    ];
    let mut log = format!("{meta}\n");
    for (n, event) in events.into_iter().enumerate() {
        let mut line = json!({"seq": n + 1, "ts": at});
        line.as_object_mut()
            .unwrap()
            .extend(event.as_object().unwrap().clone());
        log.push_str(&format!("{line}\n"));
    }
    log
}

#[tokio::test]
async fn proof_8_a_log_from_before_this_round_resumes_and_takes_a_turn() {
    let lab = Lab::new().await;
    let log = old_log(lab.project.to_str().unwrap());
    lab.write_keel(&format!("sessions/{ID}.jsonl"), &log);
    lab.model.text("NEW-ANSWER");

    let run = lab
        .run(&["-p", "--resume", SHORT, "NEW-QUESTION"])
        .await
        .ok();
    assert_eq!(run.stdout, "NEW-ANSWER\n", "{run:#?}");

    let request = &lab.model.requests()[0];
    let messages: Vec<&Value> = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] != "system")
        .collect();
    let roles: Vec<&str> = messages
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(
        roles,
        ["user", "assistant", "tool", "assistant", "user"],
        "{request:#}"
    );
    assert_eq!(messages[0]["content"], "OLD-QUESTION about /home/alice");
    assert_eq!(messages[1]["tool_calls"][0]["id"], "old-call-1");
    assert_eq!(tool_result(request, "old-call-1"), "OLD-LISTING");
    assert_eq!(messages[3]["content"], "OLD-ANSWER");
    assert_eq!(messages[4]["content"], "NEW-QUESTION");

    let after = std::fs::read_to_string(&lab.logs()[0]).unwrap();
    assert_eq!(lab.logs().len(), 1);
    assert!(
        after.starts_with(&log),
        "the old lines were changed:\n{after}"
    );
    assert!(after.contains("NEW-ANSWER"), "{after}");
}
