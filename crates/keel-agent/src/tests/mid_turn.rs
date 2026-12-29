//! What happens while a turn runs: the inbox and the repeat guard. Also
//! pictures in a prompt.

use super::*;
use keel_core::InboxItem;
use keel_core::UserInput;
use keel_core::hooks::{HookEvent, HookOutcome};
use keel_core::message::ImageSource;
use keel_core::testing::FakeHooks;

impl H {
    /// Post `item` as soon as the model has given its first answer.
    fn post_after_the_first_answer(&self, item: InboxItem) {
        let inbox = self.s.inbox();
        let mut waiting = Some(item);
        *self.on_event.lock().unwrap() = Some(Box::new(move |e| {
            if matches!(e.kind, EventKind::AssistantMessage { .. })
                && let Some(item) = waiting.take()
            {
                inbox.post(item);
            }
        }));
    }
}

/// A read that posts to the inbox it is given.
struct NewsTool;

#[keel_core::async_trait]
impl Tool for NewsTool {
    fn name(&self) -> &str {
        "news"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("news", "Posts.", json!({"type": "object"}))
    }
    fn access(&self, _: &Value) -> AccessKind {
        AccessKind::Read
    }
    async fn call(&self, _: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        ctx.inbox.post(InboxItem::User("the other file".into()));
        ctx.inbox.post(InboxItem::Note("command 2 ended".into()));
        ctx.inbox.post(InboxItem::User("  ".into()));
        Ok(ToolOutput::text("posted"))
    }
}

#[tokio::test(start_paused = true)]
async fn a_steer_and_a_note_reach_the_next_request_in_order() {
    let mut h = setup().tool(NewsTool).start().await;
    h.p.push_tool_use("t1", "news", json!({}));
    h.p.push_text("ok");
    let out = h.turn("go").await;
    assert_eq!((out.reason, out.model_calls), (TurnEnd::Completed, 2));
    let sent = h.p.requests().pop().unwrap().messages;
    assert_eq!(check_transcript(&sent), Ok(()));
    assert_eq!(sent.len(), 5, "an empty line is not a message");
    assert_eq!(sent[2].tool_results().count(), 1);
    assert_eq!(sent[3], Message::user("the other file"));
    assert_eq!(sent[4], Message::user("[keel] command 2 ended"));
    let origins: Vec<InputOrigin> = h.said().iter().map(|s| s.1).collect();
    assert_eq!(
        origins,
        [InputOrigin::Terminal, InputOrigin::Steer, InputOrigin::Hook]
    );
    assert!(h.s.inbox().is_empty());
    let resumed = h.resume_with(setup()).await;
    assert_eq!(resumed.s.messages(), h.s.messages());
}

#[tokio::test(start_paused = true)]
async fn news_after_the_last_answer_keeps_the_turn_going() {
    for item in [
        InboxItem::Note("command 2 ended".into()),
        InboxItem::User("one more thing".into()),
    ] {
        let mut h = setup().start().await;
        h.p.push_text("first answer");
        h.p.push_text("second answer");
        h.post_after_the_first_answer(item);
        let out = h.turn("go").await;
        assert_eq!((out.reason, out.model_calls), (TurnEnd::Completed, 2));
        assert_eq!(out.text, "second answer");
        assert_eq!(check_transcript(h.s.messages()), Ok(()));
        assert_eq!(h.said().len(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn news_waits_while_a_reply_is_paused() {
    let mut h = setup().start().await;
    let r = reply(
        &h.p,
        vec![ContentBlock::text("on it")],
        StopReason::PauseTurn,
    );
    h.p.push(r);
    h.p.push_text("done");
    h.p.push_text("and that too");
    h.post_after_the_first_answer(InboxItem::User("also this".into()));
    let out = h.turn("go").await;
    assert_eq!(out.text, "and that too");
    let reqs = h.p.requests();
    assert_eq!(reqs[1].messages.last().unwrap().role, Role::Assistant);
    assert_eq!(reqs[2].messages.last().unwrap().text(), "also this");
}

#[tokio::test(start_paused = true)]
async fn a_paused_reply_goes_back_as_it_is_when_the_request_is_tried_again() {
    let mut h = setup().start().await;
    let text = vec![ContentBlock::text("searching")];
    let r = reply(&h.p, text, StopReason::PauseTurn);
    h.p.push(r);
    h.p.push_error(ProviderError::Stream("it broke off".into()));
    h.p.push_text("found");
    h.p.push_text("and the note");
    h.post_after_the_first_answer(InboxItem::Note("command 1 ended".into()));
    let out = h.turn("go").await;
    assert_eq!(out.text, "and the note");
    let last: Vec<String> =
        h.p.requests()
            .iter()
            .map(|r| r.messages.last().unwrap().text())
            .collect();
    let news = "[keel] command 1 ended";
    assert_eq!(last, ["go", "searching", "searching", news]);
}

#[tokio::test(start_paused = true)]
async fn an_empty_line_after_the_last_answer_makes_no_request() {
    let mut h = setup().start().await;
    h.p.push_text("all done");
    h.post_after_the_first_answer(InboxItem::User("  ".into()));
    let out = h.turn("go").await;
    assert_eq!((out.reason, out.model_calls), (TurnEnd::Completed, 1));
}

#[tokio::test(start_paused = true)]
async fn what_came_too_late_for_a_turn_goes_before_the_next_prompt() {
    let mut h = setup().start().await;
    h.p.push_text("done");
    h.turn("first").await;
    h.s.inbox().post(InboxItem::User("use tabs".into()));
    h.p.push_text("done again");
    h.turn("no, use spaces").await;
    let said: Vec<String> = h.said().into_iter().map(|s| s.2).collect();
    assert_eq!(said, ["first", "use tabs", "no, use spaces"]);
    let sent = h.p.requests().pop().unwrap().messages;
    assert_eq!(sent.last().unwrap().text(), "no, use spaces");
}

#[tokio::test(start_paused = true)]
async fn a_steer_passes_the_prompt_hooks() {
    let event = HookEvent::UserPromptSubmit;
    let hooks = Arc::new(FakeHooks::new());
    let mut s = setup().tool(NewsTool);
    s.hooks = hooks.clone();
    let mut h = s.start().await;
    // Refused: dropped, and keel's own news still arrives.
    hooks.push(event, HookOutcome::default());
    hooks.block(event, "it holds a key");
    h.p.push_tool_use("t1", "news", json!({}));
    h.p.push_text("ok");
    assert_eq!(h.turn("go").await.reason, TurnEnd::Completed);
    let asked = hooks.calls_of(event);
    assert_eq!(asked.len(), 2, "a note is not the user's");
    assert_eq!(asked[1].fields["prompt"], "the other file");
    let said: Vec<String> = h.said().into_iter().map(|s| s.2).collect();
    assert_eq!(said, ["go", "[keel] command 2 ended"]);
    let why = "a hook refused a message you sent while keel worked: it holds a key";
    assert_eq!(h.warnings(), [why]);

    // Allowed, with something added.
    hooks.push(event, HookOutcome::default());
    hooks.push(
        event,
        HookOutcome {
            context: Some("it moved".into()),
            ..HookOutcome::default()
        },
    );
    h.p.push_tool_use("t2", "news", json!({}));
    h.p.push_text("ok");
    h.turn("again").await;
    let want = "the other file\n[keel] A hook adds: it moved";
    assert_eq!(h.said()[3].2, want);

    // A stop ends the turn; the note waits for the next one.
    hooks.push(event, HookOutcome::default());
    hooks.push(
        event,
        HookOutcome {
            stop: Some("enough".into()),
            ..HookOutcome::default()
        },
    );
    h.p.push_tool_use("t3", "news", json!({}));
    assert_eq!(h.turn("more").await.reason, TurnEnd::Stopped);
    let left = h.s.inbox().drain();
    assert_eq!(left[0], InboxItem::Note("command 2 ended".into()));
}

#[tokio::test(start_paused = true)]
async fn a_picture_rides_in_the_users_message() {
    let mut h = setup().start().await;
    let source = ImageSource {
        media_type: "image/png".into(),
        data: "aGk=".into(),
    };
    let image = ContentBlock::Image {
        source: source.clone(),
    };
    for (text, want) in [
        (
            "what is it",
            vec![image.clone(), ContentBlock::text("what is it")],
        ),
        ("", vec![image]),
    ] {
        h.p.push_text("a cat");
        let input = UserInput {
            images: vec![source.clone()],
            ..UserInput::from(text, InputOrigin::Host)
        };
        let out = h.s.run_input(input, CancellationToken::new()).await;
        assert_eq!(out.unwrap().reason, TurnEnd::Completed);
        let sent = h.p.requests().pop().unwrap().messages;
        assert_eq!(sent.last().unwrap().content, want);
    }
    assert_eq!(h.said()[0].1, InputOrigin::Host);
}

const LINE: &str = "try something else";

#[tokio::test(start_paused = true)]
async fn the_same_call_is_told_at_three_and_ends_the_turn_at_five() {
    let mut h = setup().tool(EchoTool::new(AccessKind::Read)).start().await;
    for i in 0..6 {
        h.p.push_tool_use(&format!("t{i}"), "echo", json!({"text": "same"}));
    }
    let out = h.turn("go").await;
    assert_eq!((out.reason, out.model_calls), (TurnEnd::Stuck, 5));
    let results: Vec<String> =
        h.s.messages()
            .iter()
            .flat_map(|m| m.tool_results())
            .map(|(_, content, _)| tool_result_text(content))
            .collect();
    let told: Vec<bool> = results.iter().map(|r| r.contains(LINE)).collect();
    assert_eq!(told, [false, false, true, false, false]);
    assert!(results[2].starts_with("same\n"));
    assert_eq!(h.warnings().len(), 1);
    assert!(h.warnings()[0].contains("five times"));
    assert_eq!(check_transcript(h.s.messages()), Ok(()));
    assert!(matches!(
        h.events().pop().unwrap().kind,
        EventKind::TurnEnded {
            reason: TurnEnd::Stuck,
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn another_call_starts_the_count_again() {
    let mut h = setup().tool(EchoTool::new(AccessKind::Read)).start().await;
    for text in ["same", "same", "other", "same", "same"] {
        h.p.push_tool_use("t", "echo", json!({"text": text}));
    }
    h.p.push_text("done");
    assert_eq!(h.turn("go").await.reason, TurnEnd::Completed);
    // A new prompt may well want the same call again.
    h.p.push_tool_use("t", "echo", json!({"text": "same"}));
    h.p.push_text("done");
    assert_eq!(h.turn("again").await.reason, TurnEnd::Completed);
    let log = serde_json::to_string(h.s.messages()).unwrap();
    assert!(!log.contains(LINE));
}

#[tokio::test(start_paused = true)]
async fn a_refused_call_that_repeats_ends_the_turn_too() {
    let mut h = setup().tool(EchoTool::new(AccessKind::Read)).start().await;
    for _ in 0..5 {
        h.p.push_tool_use("t", "nope", json!({}));
    }
    assert_eq!(h.turn("go").await.reason, TurnEnd::Stuck);
}

/// A host spawns a turn on another thread, so its future must be `Send`.
#[tokio::test(start_paused = true)]
async fn a_turn_can_be_spawned() {
    let mut h = setup().start().await;
    h.p.push_text("ok");
    let turn = tokio::spawn(async move {
        let out = h.turn("go").await;
        h.s.rewind(2, false).await.unwrap();
        h.s.close().await.unwrap();
        out.reason
    });
    assert_eq!(turn.await.unwrap(), TurnEnd::Completed);
}

/// The host awaits these inside `Send` futures; this fails to compile when one
/// of them holds something that is not `Send` across an await.
#[tokio::test(start_paused = true)]
async fn the_sessions_futures_are_send() {
    fn assert_send<T: Send>(_: &T) {}
    let mut h = setup().start().await;
    let cancel = CancellationToken::new();
    let input = UserInput::from("go", InputOrigin::Host);
    assert_send(&h.s.run_input(input, cancel.clone()));
    assert_send(&h.s.run_turn("go".into(), InputOrigin::Host, cancel.clone()));
    assert_send(&h.s.compact(None, cancel));
    assert_send(&h.s.rewind(1, true));
    assert_send(&h.s.close());
}

/// Reads the output of a command that has nothing new to say.
struct PollTool;

#[keel_core::async_trait]
impl Tool for PollTool {
    fn name(&self) -> &str {
        "poll"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("poll", "Polls.", json!({"type": "object"}))
    }
    fn access(&self, _: &Value) -> AccessKind {
        AccessKind::Read
    }
    fn polls(&self, _: &Value) -> bool {
        true
    }
    async fn call(&self, _: Value, _: &ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::text("still running"))
    }
}

#[tokio::test(start_paused = true)]
async fn waiting_for_a_command_is_not_repeating() {
    let s = setup().tool(PollTool);
    let mut h = s.tool(EchoTool::new(AccessKind::Read)).start().await;
    for _ in 0..7 {
        h.p.push_tool_use("t", "poll", json!({}));
    }
    h.p.push_text("it ended");
    let out = h.turn("wait for it").await;
    assert_eq!((out.reason, out.model_calls), (TurnEnd::Completed, 8));
    let log = serde_json::to_string(h.s.messages()).unwrap();
    assert!(!log.contains(LINE) && h.warnings().is_empty());

    // Left out of the count, a poll does not start it again either.
    for _ in 0..5 {
        h.p.push_tool_use("t", "echo", json!({"text": "same"}));
        h.p.push_tool_use("t", "poll", json!({}));
    }
    assert_eq!(h.turn("go").await.reason, TurnEnd::Stuck);
}
