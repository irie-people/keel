//! How a turn and a session end, as their hooks are told.

use super::*;
use keel_core::hooks::{EndReason, HookCall, HookEvent, HookOutcome};
use keel_core::ids::SessionId;
use keel_core::testing::FakeHooks;
use std::time::Duration;

fn hooked(hooks: &Arc<impl HookRunner + 'static>) -> Setup {
    let mut s = setup().tool(EchoTool::new(AccessKind::Read));
    s.hooks = hooks.clone();
    s
}

fn stop(reason: &str) -> HookOutcome {
    HookOutcome {
        stop: Some(reason.into()),
        ..HookOutcome::default()
    }
}

/// How each prompt ended, by its hooks.
fn endings(hooks: &FakeHooks) -> Vec<HookEvent> {
    let ends = [
        HookEvent::Stop,
        HookEvent::StopFailure,
        HookEvent::Interrupt,
    ];
    let mut met = hooks.events();
    met.retain(|e| ends.contains(e));
    met
}

#[tokio::test(start_paused = true)]
async fn a_failure_is_named_and_told_once() {
    let limited = || ProviderError::RateLimited {
        message: "slow down".into(),
        retry_after: None,
    };
    for (error, tries, kind) in [
        (
            ProviderError::Auth("no key".into()),
            1,
            "authentication_failed",
        ),
        (limited(), 3, "rate_limit"),
        (ProviderError::Overloaded("busy".into()), 3, "server_error"),
        (
            ProviderError::InvalidRequest("bad".into()),
            1,
            "invalid_request",
        ),
        (
            ProviderError::UnknownModel("nope".into()),
            1,
            "model_not_found",
        ),
        (ProviderError::Network("refused".into()), 3, "unknown"),
    ] {
        let hooks = Arc::new(FakeHooks::new());
        let mut h = hooked(&hooks).start().await;
        let text = error.to_string();
        for _ in 0..tries {
            h.p.push_error(error.clone());
        }
        assert_eq!(h.turn("go").await.reason, TurnEnd::Error, "{kind}");
        h.s.close().await.unwrap();
        assert_eq!(endings(&hooks), [HookEvent::StopFailure], "{kind}");
        let call = &hooks.calls_of(HookEvent::StopFailure)[0];
        assert_eq!(call.subject.as_deref(), Some(kind));
        assert_eq!(
            Value::from(call.fields.clone()),
            json!({"error": kind, "last_assistant_message": text})
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_turn_that_gives_up_is_a_failure() {
    let hooks = Arc::new(FakeHooks::new());
    let mut s = hooked(&hooks);
    s.max_turns = 1;
    let mut h = s.start().await;
    h.p.push_tool_use("a", "echo", json!({"text": "1"}));
    assert_eq!(h.turn("loop").await.reason, TurnEnd::MaxTurns);
    for stop in [
        StopReason::Refusal {
            category: None,
            explanation: None,
        },
        StopReason::Other {
            reason: "drift".into(),
        },
    ] {
        let r = reply(&h.p, vec![ContentBlock::text("hm")], stop);
        h.p.push(r);
        h.turn("go").await;
    }
    h.s.close().await.unwrap();
    assert_eq!(endings(&hooks), [HookEvent::StopFailure; 3]);
    let said: Vec<Value> = hooks
        .calls_of(HookEvent::StopFailure)
        .iter()
        .map(|c| c.fields["last_assistant_message"].clone())
        .collect();
    assert_eq!(
        said,
        [
            "the turn reached its limit of model calls",
            "the model declined",
            "the model stopped for an unknown reason: drift",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn an_interrupt_says_who_cut_the_turn_short() {
    let hooks = Arc::new(FakeHooks::new());
    let mut h = hooked(&hooks).start().await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let out =
        h.s.run_turn("one".into(), InputOrigin::Terminal, cancel)
            .await
            .unwrap();
    assert_eq!(out.reason, TurnEnd::Interrupted);
    hooks.push(HookEvent::UserPromptSubmit, stop("not now"));
    assert_eq!(h.turn("two").await.reason, TurnEnd::Stopped);
    h.s.close().await.unwrap();
    assert_eq!(endings(&hooks), [HookEvent::Interrupt; 2]);
    let calls = hooks.calls_of(HookEvent::Interrupt);
    let fields = |i: usize| Value::from(calls[i].fields.clone());
    assert_eq!(fields(0), json!({"source": "user", "reason": "stop"}));
    assert_eq!(fields(1), json!({"source": "system", "reason": "other"}));
}

#[tokio::test(start_paused = true)]
async fn a_turn_its_stop_hook_ended_ends_once() {
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(HookEvent::Stop, stop("enough"));
    let mut h = hooked(&hooks).start().await;
    h.p.push_text("done");
    assert_eq!(h.turn("go").await.reason, TurnEnd::Stopped);
    h.p.push_text("done");
    assert_eq!(h.turn("again").await.reason, TurnEnd::Completed);
    h.s.close().await.unwrap();
    assert_eq!(endings(&hooks), [HookEvent::Stop; 2]);
}

#[tokio::test(start_paused = true)]
async fn a_subagents_failure_is_its_parents_to_see() {
    let hooks = Arc::new(FakeHooks::new());
    let mut s = hooked(&hooks);
    let mut meta = SessionMeta::new(s.dir.path(), "scripted/scripted-model");
    meta.parent = Some(SessionId::new());
    s.meta = Some(meta);
    let mut h = s.start().await;
    h.p.push_error(ProviderError::Auth("no key".into()));
    assert_eq!(h.turn("go").await.reason, TurnEnd::Error);
    h.s.close().await.unwrap();
    assert!(endings(&hooks).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_session_ends_for_the_reason_given() {
    for (reason, name) in [
        (EndReason::Clear, "clear"),
        (EndReason::Resume, "resume"),
        (EndReason::PromptInputExit, "prompt_input_exit"),
        (EndReason::Other, "other"),
    ] {
        let hooks = Arc::new(FakeHooks::new());
        let mut h = hooked(&hooks).start().await;
        h.s.close_for(reason).await.unwrap();
        let call = &hooks.calls_of(HookEvent::SessionEnd)[0];
        assert_eq!(call.subject.as_deref(), Some(name));
        assert_eq!(call.fields["reason"], name);
    }
}

/// Hooks that take their time over a failure, or break on it.
#[derive(Default)]
struct Slow {
    takes: Duration,
    breaks: bool,
    done: Mutex<Vec<HookEvent>>,
}

#[keel_core::async_trait]
impl HookRunner for Slow {
    fn wants(&self, _: HookEvent) -> bool {
        true
    }
    async fn run(&self, call: HookCall, _: &CancellationToken) -> HookOutcome {
        if call.event == HookEvent::StopFailure {
            assert!(!self.breaks, "a runner with a fault");
            tokio::time::sleep(self.takes).await;
        }
        self.done.lock().unwrap().push(call.event);
        HookOutcome::default()
    }
}

/// One turn that fails and one that does not, the moments their hooks ended
/// in, and how long the user waited for each turn.
async fn fails_then_works(hooks: Slow) -> (Vec<HookEvent>, [Duration; 2], Vec<String>) {
    let hooks = Arc::new(hooks);
    let mut h = hooked(&hooks).start().await;
    h.p.push_error(ProviderError::Auth("no key".into()));
    h.p.push_text("fine");
    let start = tokio::time::Instant::now();
    assert_eq!(h.turn("one").await.reason, TurnEnd::Error);
    let first = start.elapsed();
    assert_eq!(h.turn("two").await.reason, TurnEnd::Completed);
    let second = start.elapsed() - first;
    let done = hooks.done.lock().unwrap().clone();
    (done, [first, second], h.warnings())
}

#[tokio::test(start_paused = true)]
async fn the_next_prompt_comes_after_the_last_ones_end() {
    let takes = Duration::from_secs(2);
    let (done, waited, warnings) = fails_then_works(Slow {
        takes,
        ..Slow::default()
    })
    .await;
    assert_eq!(
        waited,
        [Duration::ZERO, takes],
        "the failed turn is over at once"
    );
    assert_eq!(
        done,
        [
            HookEvent::SessionStart,
            HookEvent::UserPromptSubmit,
            HookEvent::StopFailure,
            HookEvent::UserPromptSubmit,
            HookEvent::Stop,
        ]
    );
    assert!(warnings.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_hook_that_hangs_or_breaks_holds_nobody_up() {
    let (done, waited, warnings) = fails_then_works(Slow {
        takes: Duration::from_secs(600),
        ..Slow::default()
    })
    .await;
    assert_eq!(waited, [Duration::ZERO, Duration::from_secs(5)]);
    assert!(!done.contains(&HookEvent::StopFailure));
    assert_eq!(
        warnings,
        ["went on without a StopFailure hook that still runs"]
    );

    let (done, waited, _) = fails_then_works(Slow {
        breaks: true,
        ..Slow::default()
    })
    .await;
    assert_eq!(waited, [Duration::ZERO; 2]);
    assert_eq!(done.last(), Some(&HookEvent::Stop));
}
