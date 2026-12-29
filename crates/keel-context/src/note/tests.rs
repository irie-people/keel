use super::*;
use keel_core::message::{ImageSource, Role};
use serde_json::json;

fn log(kinds: Vec<EventKind>) -> Vec<Event> {
    (0..).zip(kinds).map(|(i, k)| Event::new(i, k)).collect()
}

fn typed(text: &str) -> EventKind {
    from(text, InputOrigin::Terminal)
}

fn from(text: &str, origin: InputOrigin) -> EventKind {
    EventKind::UserMessage {
        message: Message::user(text),
        origin,
    }
}

/// A call and how it ended.
fn call(id: &str, name: &str, input: Value, is_error: bool) -> [EventKind; 2] {
    [
        EventKind::ToolStarted {
            call_id: id.into(),
            name: name.into(),
            input,
            description: String::new(),
        },
        EventKind::ToolFinished {
            call_id: id.into(),
            name: name.into(),
            is_error,
            duration_ms: 1,
            display: None,
        },
    ]
}

fn file(id: &str, name: &str, path: &str) -> [EventKind; 2] {
    call(id, name, json!({"file_path": path}), false)
}

#[test]
fn nothing_said_and_nothing_done_makes_no_note() {
    assert_eq!(session_note(&[]), None);
    let quiet = log(vec![
        EventKind::TurnStarted,
        from("carry on", InputOrigin::Loop),
        from("a hook's words", InputOrigin::Hook),
    ]);
    assert_eq!(session_note(&quiet), None);
}

#[test]
fn the_users_words_are_kept_with_where_they_came_from() {
    let note = session_note(&log(vec![
        typed("fix the build\nthen the tests"),
        from("carry on", InputOrigin::Loop),
        from("not that file", InputOrigin::Steer),
        EventKind::PermissionAnswered {
            call_id: "t1".into(),
            approval: Approval::Deny {
                feedback: "never push".into(),
            },
        },
        EventKind::PermissionAnswered {
            call_id: "t2".into(),
            approval: Approval::Deny {
                feedback: String::new(),
            },
        },
    ]))
    .unwrap();
    assert_eq!(
        note,
        "## What the user said, word for word, oldest first\n\n\
         - fix the build\n  then the tests\n\
         - (while you worked) not that file\n\
         - (refusing a call) never push"
    );
}

#[test]
fn a_hooks_context_and_images_stay_out_of_the_users_words() {
    let message = Message::new(
        Role::User,
        vec![
            ContentBlock::Image {
                source: ImageSource {
                    media_type: "image/png".into(),
                    data: "AAAA".into(),
                },
            },
            ContentBlock::text("like this"),
            ContentBlock::text("context from a hook"),
        ],
    );
    let origin = InputOrigin::Terminal;
    let note = session_note(&log(vec![EventKind::UserMessage { message, origin }])).unwrap();
    assert!(
        note.ends_with("- [1 image(s), not kept] like this"),
        "{note}"
    );
}

#[test]
fn a_long_talk_keeps_its_first_message_and_the_newest() {
    let mut kinds = vec![typed("the goal")];
    kinds.extend((1..=20).map(|i| typed(&format!("n{i} {}", "x".repeat(MESSAGE_CHARS * 2)))));
    let note = session_note(&log(kinds)).unwrap();
    assert!(note.contains("- the goal\n- [15 messages left out here]\n- n16 "));
    assert!(note.contains("- n20 "));
    assert!(!note.contains("- n15 "));
    assert!(note.chars().count() < MESSAGES_CHARS + 1_000);
}

#[test]
fn the_newest_todo_list_is_kept_while_some_of_it_is_open() {
    let todos = |id, last: &str| {
        let input = json!({"todos": [
            {"content": "build", "status": "completed"},
            {"content": "test", "status": "in_progress"},
            {"content": "push", "status": last},
        ]});
        call(id, "TodoWrite", input, false)
    };
    let mut kinds = Vec::from(todos("t1", "completed"));
    kinds.extend(todos("t2", "pending"));
    let note = session_note(&log(kinds.clone())).unwrap();
    assert_eq!(
        note,
        "## The todo list\n\n- [x] build\n- [~] test\n- [ ] push"
    );

    let done = json!({"todos": [{"content": "build", "status": "completed"}]});
    kinds.extend(call("t3", "TodoWrite", done, false));
    assert_eq!(session_note(&log(kinds)), None);
}

#[test]
fn files_are_named_once_newest_first() {
    let mut kinds = Vec::new();
    kinds.extend(file("t1", "Read", "src/a.rs"));
    kinds.extend(file("t2", "Read", "src/b.rs"));
    kinds.extend(file("t3", "Edit", "src/a.rs"));
    kinds.extend(file("t4", "Edit", "./src/a.rs"));
    kinds.extend(file("t5", "Write", "c.rs"));
    // One that failed changed nothing.
    kinds.extend(call("t6", "Write", json!({"file_path": "d.rs"}), true));
    let patch = "*** Begin Patch\n*** Add File: e.rs\n+x\n*** Update File: f.rs\n*** End Patch";
    kinds.extend(call("t7", "ApplyPatch", json!({"patch": patch}), false));
    assert_eq!(
        session_note(&log(kinds)).unwrap(),
        "## Files changed with the file tools, newest first\n\n\
         - f.rs\n- e.rs\n- c.rs\n- src/a.rs (2 times)\n\n\
         ## Files read, newest first\n\n- src/b.rs"
    );
}

#[test]
fn many_files_are_counted_past_the_most_named() {
    let kinds = (0..READ + 3).flat_map(|i| file(&format!("t{i}"), "Read", &format!("f{i}")));
    let note = session_note(&log(kinds.collect())).unwrap();
    assert!(note.ends_with("- f3\n- and 3 more"), "{note}");
}

#[test]
fn what_was_rewound_is_left_out() {
    let note = session_note(&log(vec![
        typed("fix the build"),
        typed("no, break it"),
        EventKind::Rewound {
            to_seq: 1,
            files: false,
        },
    ]))
    .unwrap();
    assert!(note.contains("fix the build") && !note.contains("break it"));
}
