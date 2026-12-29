//! A session log written by keel before the round-two seam still reads.
//!
//! `fixtures/session-v1.jsonl` was written by the code as it stood at commit
//! 6a4628d. Every change to an event, a request or an answer must keep it
//! loading: add fields with a default, never rename or remove one.

use keel_core::{Approval, Event, EventKind, Usage, in_force, transcript};

const LOG: &str = include_str!("fixtures/session-v1.jsonl");

fn events() -> Vec<Event> {
    LOG.lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
        .map(|(i, line)| {
            serde_json::from_str::<Event>(line)
                .unwrap_or_else(|e| panic!("line {}: {e}\n{line}", i + 1))
        })
        .collect()
}

#[test]
fn every_line_of_the_old_log_is_a_known_event() {
    let events = events();
    assert_eq!(events.len(), 25);
    assert!(events.iter().all(|e| e.kind != EventKind::Unknown));
    assert!(events.iter().all(|e| !e.is_ephemeral()));
    let seqs: Vec<u64> = events.iter().map(|e| e.seq).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
}

#[test]
fn the_old_log_rebuilds_a_conversation() {
    let events = events();
    // Nothing was rewound then, so every event is in force.
    assert_eq!(in_force(&events).len(), events.len());
    let messages = transcript(&events);
    assert!(!messages.is_empty());
    assert_eq!(keel_core::check_transcript(&messages), Ok(()));
}

#[test]
fn old_answers_and_compactions_get_their_defaults() {
    let events = events();
    let always = events.iter().find_map(|e| match &e.kind {
        EventKind::PermissionAnswered { approval, .. } => Some(approval.clone()),
        _ => None,
    });
    assert_eq!(always, Some(Approval::AllowAlways { rule: None }));
    let asked = events.iter().find_map(|e| match &e.kind {
        EventKind::PermissionAsked { request, .. } => Some(request.clone()),
        _ => None,
    });
    let asked = asked.expect("the log asks once");
    assert_eq!(asked.always, None);
    assert_eq!(asked.call_id, None);
    let usage = events.iter().find_map(|e| match &e.kind {
        EventKind::Compacted { usage, .. } => Some(*usage),
        _ => None,
    });
    assert_eq!(usage, Some(Usage::default()));
    let meta = events.iter().find_map(|e| match &e.kind {
        EventKind::SessionStarted { meta } => Some(meta.clone()),
        _ => None,
    });
    let meta = meta.expect("the log starts a session");
    assert_eq!(meta.parent, None);
    assert_eq!(meta.forked_from, None);
}
