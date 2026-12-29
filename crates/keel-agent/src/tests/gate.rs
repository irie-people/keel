//! The gate: its order, `CallTool`, "always", hidden tools, the mode.

use super::*;
use keel_core::hooks::{HookEvent, HookOutcome, HookVerdict};
use keel_core::permission::{Decision, PolicyCall, decide_call};
use keel_core::testing::FakeHooks;
use std::sync::OnceLock;

/// A policy with rules by tool name, and by an input whose text is
/// `forbidden`. It records what it was shown.
#[derive(Default)]
pub(super) struct Rules {
    deny: Vec<&'static str>,
    hide: Vec<&'static str>,
    /// Refuse every session rule.
    no_rules: bool,
    added: Mutex<Vec<String>>,
    judged: Mutex<Vec<(String, Value, PermissionMode)>>,
}

impl Rules {
    pub(super) fn added(&self) -> Vec<String> {
        self.added.lock().unwrap().clone()
    }

    fn judged(&self) -> Vec<(String, Value, PermissionMode)> {
        self.judged.lock().unwrap().clone()
    }
}

impl PermissionPolicy for Rules {
    fn evaluate(&self, call: &PolicyCall<'_>) -> Decision {
        self.judged
            .lock()
            .unwrap()
            .push((call.tool.to_string(), call.input.clone(), call.mode));
        if self.deny.contains(&call.tool) || call.input["text"] == "forbidden" {
            return Decision::Deny {
                reason: "a rule closes it".into(),
            };
        }
        if self.added().contains(&format!("{}(*)", call.tool)) {
            return Decision::Allow;
        }
        decide_call(call.mode, call.access, call.paths, call.cwd)
    }

    fn suggest(&self, call: &PolicyCall<'_>) -> Option<String> {
        Some(format!("{}(*)", call.tool))
    }

    fn allow_for_session(&self, rule: &str) -> Result<(), String> {
        if self.no_rules {
            return Err("no room for rules".into());
        }
        self.added.lock().unwrap().push(rule.to_string());
        Ok(())
    }

    fn hides(&self, tool: &str) -> bool {
        self.hide.contains(&tool)
    }
}

fn verdict(verdict: HookVerdict) -> HookOutcome {
    HookOutcome {
        verdict: Some(verdict),
        ..HookOutcome::default()
    }
}

fn new_input(verdict: Option<HookVerdict>, input: Value) -> HookOutcome {
    HookOutcome {
        verdict,
        updated_input: Some(input),
        ..HookOutcome::default()
    }
}

/// A session with an `echo` of `access`, these hooks and these rules, that
/// called `echo` with `{"text": "one"}` once and is done.
async fn one_call(access: AccessKind, hooks: Arc<FakeHooks>, rules: Arc<Rules>) -> H {
    let mut s = setup().tool(EchoTool::new(access));
    s.hooks = hooks;
    s.policy = rules;
    let mut h = s.start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "one"}));
    h.p.push_text("ok");
    assert_eq!(h.turn("go").await.reason, TurnEnd::Completed);
    h
}

#[tokio::test(start_paused = true)]
async fn a_rules_deny_wins_over_a_hooks_allow() {
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(HookEvent::PreToolUse, verdict(HookVerdict::Allow));
    let rules = Arc::new(Rules {
        deny: vec!["echo"],
        ..Rules::default()
    });
    let h = one_call(AccessKind::Read, hooks, rules).await;
    let want = ("t1".into(), "not allowed: a rule closes it".into(), true);
    assert_eq!(h.last_results(), [want]);
    assert!(!h.kinds().contains(&"tool_started"));
}

#[tokio::test(start_paused = true)]
async fn a_hooks_allow_answers_the_question() {
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(HookEvent::PreToolUse, verdict(HookVerdict::Allow));
    let h = one_call(AccessKind::Execute, hooks.clone(), Arc::default()).await;
    assert_eq!(h.last_results(), [("t1".into(), "one".into(), false)]);
    assert!(h.approver.asked().is_empty());
    assert!(hooks.calls_of(HookEvent::PermissionRequest).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_hooks_ask_makes_a_question_of_an_allowed_call() {
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(HookEvent::PreToolUse, verdict(HookVerdict::Ask));
    let h = one_call(AccessKind::Read, hooks, Arc::default()).await;
    assert_eq!(h.last_results(), [("t1".into(), "one".into(), false)]);
    assert_eq!(h.approver.asked().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_hooks_deny_is_read_by_the_model() {
    for blocked in [true, false] {
        let hooks = Arc::new(FakeHooks::new());
        hooks.push(
            HookEvent::PreToolUse,
            HookOutcome {
                blocked,
                verdict: (!blocked).then_some(HookVerdict::Deny),
                reason: "not on a Friday".into(),
                ..HookOutcome::default()
            },
        );
        let rules: Arc<Rules> = Arc::default();
        let h = one_call(AccessKind::Read, hooks.clone(), rules.clone()).await;
        let last = h.p.requests().pop().unwrap();
        let (_, content, is_error) = last.messages[2].tool_results().next().unwrap();
        assert!(is_error);
        assert_eq!(
            tool_result_text(content),
            "A hook refused this call: not on a Friday"
        );
        assert!(rules.judged().is_empty(), "the hook spoke before the rules");
        assert!(hooks.calls_of(HookEvent::PostToolUseFailure).is_empty());
        assert!(!h.kinds().contains(&"tool_started"));
    }
}

#[tokio::test(start_paused = true)]
async fn an_updated_input_is_validated_then_judged_then_run() {
    // It fits: the rules, the log and the tool see the new input.
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(
        HookEvent::PreToolUse,
        new_input(None, json!({"text": "two"})),
    );
    let rules: Arc<Rules> = Arc::default();
    let h = one_call(AccessKind::Read, hooks.clone(), rules.clone()).await;
    assert_eq!(h.last_results(), [("t1".into(), "two".into(), false)]);
    assert_eq!(rules.judged()[0].1, json!({"text": "two"}));
    assert!(h.events().iter().any(|e| matches!(
        &e.kind,
        EventKind::ToolStarted { input, .. } if input["text"] == "two"
    )));
    let post = &hooks.calls_of(HookEvent::PostToolUse)[0];
    assert_eq!(post.fields["tool_input"], json!({"text": "two"}));

    // It does not fit: no rule sees it, no tool runs.
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(HookEvent::PreToolUse, new_input(None, json!({"text": 2})));
    let rules: Arc<Rules> = Arc::default();
    let h = one_call(AccessKind::Read, hooks, rules.clone()).await;
    let results = h.last_results();
    assert!(results[0].2);
    assert!(
        results[0].1.contains("field \"text\" should be string"),
        "{}",
        results[0].1
    );
    assert!(rules.judged().is_empty());

    // It fits, and a rule closes it, whatever the hook says of it.
    let hooks = Arc::new(FakeHooks::new());
    let allow = Some(HookVerdict::Allow);
    hooks.push(
        HookEvent::PreToolUse,
        new_input(allow, json!({"text": "forbidden"})),
    );
    let h = one_call(AccessKind::Read, hooks, Arc::default()).await;
    assert_eq!(h.last_results()[0].1, "not allowed: a rule closes it");
}

#[tokio::test(start_paused = true)]
async fn a_permission_request_hook_can_answer() {
    let event = HookEvent::PermissionRequest;
    // Yes.
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(event, verdict(HookVerdict::Allow));
    let h = one_call(AccessKind::Execute, hooks.clone(), Arc::default()).await;
    assert_eq!(h.last_results(), [("t1".into(), "one".into(), false)]);
    assert!(h.approver.asked().is_empty());
    assert!(hooks.calls_of(HookEvent::Notification).is_empty());
    assert!(!h.kinds().contains(&"permission_asked"));

    // No.
    let hooks = Arc::new(FakeHooks::new());
    hooks.block(event, "ask me tomorrow");
    let h = one_call(AccessKind::Execute, hooks, Arc::default()).await;
    assert_eq!(
        h.last_results()[0].1,
        "A hook refused this call: ask me tomorrow"
    );
    assert!(h.approver.asked().is_empty());

    // Yes to another input, which the rules judge.
    for (text, want) in [
        ("two", "two"),
        ("forbidden", "not allowed: a rule closes it"),
    ] {
        let hooks = Arc::new(FakeHooks::new());
        let allow = Some(HookVerdict::Allow);
        hooks.push(event, new_input(allow, json!({"text": text})));
        let h = one_call(AccessKind::Execute, hooks, Arc::default()).await;
        assert_eq!(h.last_results()[0].1, want);
        assert!(h.approver.asked().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_question_notifies_then_asks_with_the_id_and_the_rule() {
    let hooks = Arc::new(FakeHooks::new());
    let h = one_call(AccessKind::Execute, hooks.clone(), Arc::default()).await;
    let asked = h.approver.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].call_id.as_deref(), Some("t1"));
    assert_eq!(asked[0].always.as_deref(), Some("echo(*)"));
    let tool_moments: Vec<HookEvent> = hooks.events()[2..6].to_vec();
    assert_eq!(
        tool_moments,
        [
            HookEvent::PreToolUse,
            HookEvent::PermissionRequest,
            HookEvent::Notification,
            HookEvent::PostToolUse
        ]
    );
    let note = &hooks.calls_of(HookEvent::Notification)[0];
    assert_eq!(note.subject.as_deref(), Some("permission_prompt"));
    assert_eq!(note.fields["notification_type"], "permission_prompt");
    assert!(note.fields["message"].as_str().unwrap().contains("echo"));
}

#[tokio::test(start_paused = true)]
async fn always_with_a_rule_reaches_the_policy() {
    let rules: Arc<Rules> = Arc::default();
    let mut s = setup().tool(EchoTool::new(AccessKind::Execute));
    s.policy = rules.clone();
    s.approval = Approval::AllowAlways {
        rule: Some("echo(*)".into()),
    };
    let mut h = s.start().await;
    for text in ["1", "2"] {
        h.p.push_tool_use(text, "echo", json!({"text": text}));
    }
    h.p.push_text("ok");
    h.turn("go").await;
    assert_eq!(rules.added(), ["echo(*)"]);
    assert_eq!(h.approver.asked().len(), 1);

    // The session still has the rule when it is opened again.
    let again: Arc<Rules> = Arc::default();
    let mut s = setup();
    s.policy = again.clone();
    let _resumed = h.resume_with(s).await;
    assert_eq!(again.added(), ["echo(*)"]);
}

#[tokio::test(start_paused = true)]
async fn a_rule_the_policy_will_not_take_is_a_warning_and_the_call_runs() {
    let mut s = setup().tool(EchoTool::new(AccessKind::Execute));
    s.policy = Arc::new(Rules {
        no_rules: true,
        ..Rules::default()
    });
    s.approval = Approval::AllowAlways {
        rule: Some("echo(*)".into()),
    };
    let mut h = s.start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "ran"}));
    h.p.push_text("ok");
    h.turn("go").await;
    assert_eq!(h.last_results(), [("t1".into(), "ran".into(), false)]);
    let told = |w: &String| w.contains("echo(*)") && w.contains("no room for rules");
    assert_eq!(h.warnings().iter().filter(|w| told(w)).count(), 1);
}

/// A tool only a source has.
struct Far;

#[keel_core::async_trait]
impl Tool for Far {
    fn name(&self) -> &str {
        "mcp__files__stat"
    }
    fn spec(&self) -> ToolSpec {
        let schema = json!({"type": "object", "properties": {"path": {"type": "string"}}});
        ToolSpec::new(self.name(), "Stats.", schema)
    }
    fn access(&self, _: &Value) -> AccessKind {
        AccessKind::Execute
    }
    async fn call(&self, input: Value, _: &ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::text(format!("stat of {}", input["path"])))
    }
}

struct FarSource;

#[keel_core::async_trait]
impl ToolSource for FarSource {
    fn name(&self) -> &str {
        "far"
    }
    async fn find(&self, _: &str, _: usize) -> Vec<ToolSpec> {
        vec![Far.spec()]
    }
    async fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        (name == Far.name()).then(|| Arc::new(Far) as Arc<dyn Tool>)
    }
}

#[tokio::test(start_paused = true)]
async fn everyone_sees_the_tool_inside_call_tool() {
    let name = "mcp__files__stat";
    let hooks = Arc::new(FakeHooks::new());
    let rules: Arc<Rules> = Arc::default();
    let mut s = setup();
    s.sources.push(Arc::new(FarSource));
    s.hooks = hooks.clone();
    s.policy = rules.clone();
    let mut h = s.start().await;
    let wrapped = json!({"name": name, "input": {"path": "a"}});
    h.p.push_tool_use("t1", keel_core::CALL_TOOL, wrapped);
    let missing = json!({"name": "mcp__files__nope"});
    h.p.push_tool_use("t2", keel_core::CALL_TOOL, missing);
    h.p.push_text("ok");
    h.turn("go").await;

    assert_eq!(rules.judged()[0].0, name);
    assert_eq!(rules.judged()[0].1, json!({"path": "a"}));
    let pre = hooks.calls_of(HookEvent::PreToolUse);
    assert_eq!(pre.len(), 1, "a tool that is not there meets no hook");
    assert_eq!(pre[0].subject.as_deref(), Some(name));
    assert_eq!(pre[0].fields["tool_name"], name);
    assert_eq!(pre[0].fields["tool_input"], json!({"path": "a"}));
    assert_eq!(pre[0].fields["tool_use_id"], "t1");
    assert_eq!(h.approver.asked()[0].tool, name);
    let logged: Vec<String> = h
        .events()
        .into_iter()
        .filter_map(|e| match e.kind {
            EventKind::ToolStarted { name, .. } | EventKind::ToolFinished { name, .. } => {
                Some(name)
            }
            _ => None,
        })
        .collect();
    assert_eq!(logged, [name, name]);
    let last = h.last_results();
    assert!(
        last[0].2 && last[0].1.contains("mcp__files__nope"),
        "{last:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_hidden_tool_is_never_offered_and_never_runs() {
    let ran: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut s = setup()
        .tool(EchoTool::new(AccessKind::Read))
        .tool(OrderTool { ran: ran.clone() });
    s.mode = PermissionMode::BypassPermissions;
    s.sources.push(Arc::new(FarSource));
    s.policy = Arc::new(Rules {
        hide: vec!["write", "mcp__files__stat"],
        ..Rules::default()
    });
    let mut h = s.start().await;
    let r = reply(
        &h.p,
        vec![
            tool_use("a", "write", json!({"text": "x"})),
            tool_use("b", "mcp__files__stat", json!({"path": "x"})),
            tool_use("c", "nope", json!({})),
        ],
        StopReason::ToolUse,
    );
    h.p.push(r);
    h.p.push_text("ok");
    h.turn("one").await;
    let results = h.last_results();
    assert_eq!(results[0].1, "not allowed: write is turned off");
    assert_eq!(results[1].1, "not allowed: mcp__files__stat is turned off");
    assert_eq!(results[2].1, "unknown tool nope; the tools are: echo");
    assert!(ran.lock().unwrap().is_empty());
    h.p.push_text("ok");
    h.turn("two").await;

    let reqs = h.p.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].tools.len(), 1);
    for req in &reqs {
        assert_eq!(req.tools, reqs[0].tools);
        assert_eq!(req.system, reqs[0].system);
    }
}

/// A write that switches the session to plan mode, and records the mode each
/// call ran in.
struct PlanTool {
    switch: Arc<OnceLock<ModeSwitch>>,
    modes: Arc<Mutex<Vec<PermissionMode>>>,
}

#[keel_core::async_trait]
impl Tool for PlanTool {
    fn name(&self) -> &str {
        "plan"
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec::new("plan", "Switches.", json!({"type": "object"}))
    }
    fn access(&self, _: &Value) -> AccessKind {
        AccessKind::Write
    }
    async fn call(&self, _: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        self.modes.lock().unwrap().push(ctx.mode);
        self.switch.get().unwrap().set(PermissionMode::Plan);
        Ok(ToolOutput::text("switched"))
    }
}

#[tokio::test(start_paused = true)]
async fn a_mode_change_in_a_turn_holds_from_the_next_call() {
    let switch: Arc<OnceLock<ModeSwitch>> = Arc::default();
    let modes: Arc<Mutex<Vec<PermissionMode>>> = Arc::default();
    let mut s = setup().tool(PlanTool {
        switch: switch.clone(),
        modes: modes.clone(),
    });
    s.mode = PermissionMode::BypassPermissions;
    let mut h = s.start().await;
    switch.set(h.s.mode_switch()).unwrap();
    // The very next call, in the same reply.
    let r = reply(
        &h.p,
        vec![
            tool_use("a", "plan", json!({})),
            tool_use("b", "plan", json!({})),
        ],
        StopReason::ToolUse,
    );
    h.p.push(r);
    h.p.push_text("ok");
    h.turn("go").await;
    assert_eq!(*modes.lock().unwrap(), [PermissionMode::BypassPermissions]);
    let results = h.last_results();
    assert!(!results[0].2);
    assert!(results[1].1.starts_with("not allowed: plan mode"));
    assert_eq!(h.s.mode(), PermissionMode::Plan);
    let kinds = h.kinds();
    let changes = kinds.iter().filter(|k| **k == "mode_changed").count();
    assert_eq!(changes, 1, "{kinds:?}");
}

#[tokio::test(start_paused = true)]
async fn what_a_hook_adds_goes_with_a_refusal_too() {
    let add = |text: &str| HookOutcome {
        context: Some(text.into()),
        ..HookOutcome::default()
    };
    let noted = "[keel] A hook adds: use the staging key";
    // A rule refuses.
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(HookEvent::PreToolUse, add("use the staging key"));
    let rules = Arc::new(Rules {
        deny: vec!["echo"],
        ..Rules::default()
    });
    let h = one_call(AccessKind::Read, hooks, rules).await;
    let want = format!("not allowed: a rule closes it\n{noted}");
    assert_eq!(h.last_results()[0].1, want);

    // The user refuses, after both hooks had something to add.
    let hooks = Arc::new(FakeHooks::new());
    hooks.push(HookEvent::PreToolUse, add("use the staging key"));
    hooks.push(HookEvent::PermissionRequest, add("and ask again"));
    let mut s = setup().tool(EchoTool::new(AccessKind::Execute));
    s.hooks = hooks;
    s.approval = Approval::Deny {
        feedback: String::new(),
    };
    let mut h = s.start().await;
    h.p.push_tool_use("t1", "echo", json!({"text": "one"}));
    h.p.push_text("ok");
    h.turn("go").await;
    let want = format!("The user declined this call.\n{noted}\n[keel] A hook adds: and ask again");
    assert_eq!(h.last_results()[0].1, want);
}
