//! The tool against scripted sessions, and the test kit both test files use.

use crate::git::Git;
use crate::spec::{self, MAX_TOKENS};
use crate::task::TaskTool;
use crate::{TaskDeps, register};
use keel_core::config::SubagentConfig;
use keel_core::ext::{AgentDef, Catalog, CommandInfo, ExtError, SkillInfo};
use keel_core::store::SessionMeta;
use keel_core::testing::{AutoApprover, HostStep, ScriptedHosts, ScriptedTurn, test_tool_context};
use keel_core::tool::{ProgressSink, ToolRegistry, validate_input};
use keel_core::util::estimate_tokens;
use keel_core::{
    AccessKind, Approval, EventKind, HostError, HostFactory, InputOrigin, OpenFrom, PermissionMode,
    PermissionRequest, SessionId, Tool, ToolContext, ToolError, TurnEnd, Usd,
};
use keel_core::{OpenRequest, SessionHost, async_trait};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Notify;

pub(crate) struct Agents(pub(crate) Vec<AgentDef>);

impl Catalog for Agents {
    fn skills(&self) -> &[SkillInfo] {
        &[]
    }

    fn commands(&self) -> &[CommandInfo] {
        &[]
    }

    fn agents(&self) -> &[AgentDef] {
        &self.0
    }

    fn skill(&self, name: &str) -> Result<String, ExtError> {
        Err(ExtError::NotFound {
            kind: "skill",
            name: name.to_string(),
        })
    }

    fn command(&self, name: &str, _args: &str) -> Result<String, ExtError> {
        Err(ExtError::NotFound {
            kind: "command",
            name: name.to_string(),
        })
    }
}

fn agent(name: &str, description: &str) -> AgentDef {
    AgentDef {
        name: name.to_string(),
        description: description.to_string(),
        prompt: format!("You are {name}."),
        tools: None,
        disallowed_tools: Vec::new(),
        model: None,
        max_turns: None,
    }
}

/// Three agents; `explore` has tools, a model and a cap of its own.
pub(crate) fn agents() -> Vec<AgentDef> {
    let explore = AgentDef {
        tools: Some(vec!["Read".to_string(), "Grep".to_string()]),
        model: Some("scripted/small".to_string()),
        max_turns: Some(7),
        ..agent("explore", "Finds where something is in the code.")
    };
    vec![
        explore,
        agent("general", "Any task that takes several steps."),
        agent("review", "Reads a diff and lists what is wrong with it."),
    ]
}

/// A tool over scripted sessions, with a folder to work in.
pub(crate) struct Kit {
    pub(crate) hosts: Arc<ScriptedHosts>,
    pub(crate) deps: TaskDeps,
    pub(crate) approver: Arc<AutoApprover>,
    pub(crate) dir: TempDir,
    /// What git's environment has over the test's own.
    pub(crate) env: Vec<(&'static str, &'static str)>,
}

impl Kit {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("project");
        std::fs::create_dir(&project).expect("project folder");
        let hosts = Arc::new(ScriptedHosts::new());
        let factory: Arc<dyn HostFactory> = hosts.clone();
        let approver = Arc::new(AutoApprover::allow());
        let deps = TaskDeps {
            hosts: Arc::downgrade(&factory),
            catalog: Arc::new(Agents(agents())),
            config: SubagentConfig {
                max_parallel: 1,
                ..SubagentConfig::default()
            },
            approver: approver.clone(),
            parent: SessionId::new(),
            parent_tools: vec!["Bash".to_string(), "Grep".to_string(), "Read".to_string()],
            project_root: project,
            state_dir: dir.path().join("state"),
            depth: 0,
        };
        Self {
            hosts,
            deps,
            approver,
            dir,
            // The machine's own git config stays out.
            env: vec![
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
            ],
        }
    }

    pub(crate) fn tool(&self) -> TaskTool {
        let env = self.env.clone();
        TaskTool::new(self.deps.clone(), Git { env })
    }

    pub(crate) fn ctx(&self) -> ToolContext {
        test_tool_context(&self.deps.project_root)
    }
}

/// A child's tool call, as its session reports it.
pub(crate) fn started(description: &str) -> HostStep {
    HostStep::Emit(EventKind::ToolStarted {
        call_id: "toolu_child".to_string(),
        name: "Read".to_string(),
        input: json!({}),
        description: description.to_string(),
    })
}

/// A turn that makes one tool call and then waits to be cancelled.
pub(crate) fn waiting_turn() -> ScriptedTurn {
    ScriptedTurn::steps(vec![started("Read a.rs"), HostStep::WaitCancel], "so far")
}

/// A context whose first progress line wakes the `Notify`.
fn noticed(ctx: ToolContext) -> (ToolContext, Arc<Notify>) {
    let seen = Arc::new(Notify::new());
    let wake = seen.clone();
    let ctx = ToolContext {
        progress: ProgressSink::new(move |_| wake.notify_one()),
        ..ctx
    };
    (ctx, seen)
}

#[test]
fn registered_unless_the_parent_is_at_the_depth_cap() {
    let kit = Kit::new();
    let mut registry = ToolRegistry::new();
    register(&mut registry, kit.deps.clone());
    assert_eq!(registry.names(), ["Task"]);

    let mut registry = ToolRegistry::new();
    register(
        &mut registry,
        TaskDeps {
            depth: 1,
            ..kit.deps.clone()
        },
    );
    assert!(registry.is_empty());
}

#[tokio::test]
async fn the_default_agent_gets_the_task_and_reports() {
    let kit = Kit::new();
    let mut turn = ScriptedTurn::text("It is in src/lib.rs.");
    turn.report.model_calls = 3;
    turn.report.cost = Some(Usd::from_micros(12_300));
    kit.hosts.push_turn(turn);
    let ctx = ToolContext {
        mode: PermissionMode::Auto,
        ..kit.ctx()
    };
    let out = kit
        .tool()
        .call(json!({"prompt": "Find it."}), &ctx)
        .await
        .unwrap();

    let host = kit.hosts.host(0).unwrap();
    assert!(!out.is_error);
    assert_eq!(
        out.text_content(),
        format!(
            "general, session {}: 3 model calls, $0.0123\n\nIt is in src/lib.rs.",
            host.meta().id
        )
    );
    assert_eq!(out.display.as_deref(), Some("3 model calls"));
    assert!(host.is_closed());
    let prompts = host.prompts();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].text, "Find it.");
    assert_eq!(prompts[0].origin, InputOrigin::Subagent);

    let request = &kit.hosts.requests()[0];
    assert_eq!(request.cwd, ctx.cwd);
    assert_eq!(request.from, OpenFrom::New);
    assert_eq!(request.mode, Some(PermissionMode::Auto));
    assert_eq!(request.model, None);
    assert!(request.mcp_servers.is_empty());
    let child = request.child.as_ref().unwrap();
    assert_eq!(child.def.name, "general");
    assert_eq!(child.def.prompt, "You are general.");
    assert_eq!(child.def.max_turns, Some(50), "the configured cap");
    assert_eq!(child.depth, 1);
    assert_eq!(child.parent, kit.deps.parent);
    assert_eq!(child.parent_tools, ["Bash", "Grep", "Read"]);
    assert_eq!(child.project_root, kit.deps.project_root);
}

#[tokio::test]
async fn a_named_agent_brings_its_own_definition() {
    let mut kit = Kit::new();
    kit.deps.config.model = Some("scripted/configured".to_string());
    kit.deps.config.max_depth = 3;
    kit.deps.depth = 1;
    kit.hosts.push_text("found");
    kit.hosts.push_text("done");
    let tool = kit.tool();
    let ctx = kit.ctx();
    tool.call(json!({"prompt": "Look.", "agent": "explore"}), &ctx)
        .await
        .unwrap();
    // An empty field is one the model did not mean.
    tool.call(json!({"prompt": "Do.", "agent": "", "isolation": ""}), &ctx)
        .await
        .unwrap();

    let requests = kit.hosts.requests();
    let explore = requests[0].child.as_ref().unwrap();
    assert_eq!(explore.def, agents()[0], "passed on as it is");
    assert_eq!(explore.depth, 2);
    assert_eq!(requests[0].model.as_deref(), Some("scripted/small"));
    assert_eq!(requests[1].child.as_ref().unwrap().def.name, "general");
    assert_eq!(requests[1].model.as_deref(), Some("scripted/configured"));
}

#[tokio::test]
async fn a_forbidden_tool_is_not_among_the_childs() {
    let mut kit = Kit::new();
    let mut careful = agent("careful", "Only looks.");
    careful.tools = Some(vec!["Bash".to_string(), "Read".to_string()]);
    careful.disallowed_tools = vec!["Bash".to_string()];
    kit.deps.catalog = Arc::new(Agents(vec![careful.clone()]));
    kit.hosts.push_text("seen");
    let input = json!({"prompt": "Look.", "agent": "careful"});
    kit.tool().call(input, &kit.ctx()).await.unwrap();
    let requests = kit.hosts.requests();
    let child = requests[0].child.as_ref().unwrap();
    assert_eq!(child.parent_tools, ["Grep", "Read"]);
    assert_eq!(child.def.disallowed_tools, careful.disallowed_tools);
}

#[tokio::test]
async fn an_unknown_agent_is_answered_with_the_known_ones() {
    let mut kit = Kit::new();
    let out = kit
        .tool()
        .call(json!({"prompt": "x", "agent": "wizard"}), &kit.ctx())
        .await
        .unwrap();
    assert!(out.is_error);
    assert_eq!(
        out.text_content(),
        "no agent named \"wizard\"; the agents are: explore, general, review"
    );

    kit.deps.catalog = Arc::new(Agents(Vec::new()));
    let out = kit
        .tool()
        .call(json!({"prompt": "x"}), &kit.ctx())
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.text_content().contains("there are none"));
    assert!(kit.hosts.requests().is_empty());
}

#[tokio::test]
async fn bad_input_is_refused_before_anything_starts() {
    let kit = Kit::new();
    for input in [
        json!({}),
        json!({"prompt": "  "}),
        json!({"prompt": "x", "isolation": "container"}),
    ] {
        let err = kit.tool().call(input, &kit.ctx()).await.unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput(_)), "{err}");
    }
    assert!(kit.hosts.requests().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_second_task_waits_for_the_first() {
    for max_parallel in [1, 0] {
        let mut kit = Kit::new();
        kit.deps.config.max_parallel = max_parallel;
        kit.hosts.push_turn(waiting_turn());
        kit.hosts.push_text("second");
        let tool = kit.tool();

        let (first_ctx, working) = noticed(kit.ctx());
        let (first_tool, ctx) = (tool.clone(), first_ctx.clone());
        let first =
            tokio::spawn(async move { first_tool.call(json!({"prompt": "one"}), &ctx).await });
        working.notified().await;

        // The paused clock moves only when nothing else can: running out of
        // it means that the second call really waits.
        let second_ctx = kit.ctx();
        let mut second = std::pin::pin!(tool.call(json!({"prompt": "two"}), &second_ctx));
        let waited = tokio::time::timeout(Duration::from_secs(60), &mut second).await;
        assert!(waited.is_err());

        // A third gives up its wait at once.
        let third_ctx = kit.ctx();
        third_ctx.cancel.cancel();
        let third = tool.call(json!({"prompt": "three"}), &third_ctx).await;
        assert_eq!(third, Err(ToolError::Cancelled));
        assert_eq!(kit.hosts.requests().len(), 1);

        first_ctx.cancel.cancel();
        assert_eq!(first.await.unwrap(), Err(ToolError::Cancelled));
        let out = second.await.unwrap();
        assert!(out.text_content().ends_with("second"));
        assert!(kit.hosts.hosts().iter().all(|h| h.is_closed()));
    }
}

#[tokio::test(start_paused = true)]
async fn two_run_at_once_when_two_may() {
    let mut kit = Kit::new();
    kit.deps.config.max_parallel = 2;
    kit.hosts.push_turn(waiting_turn());
    kit.hosts.push_text("second");
    let tool = kit.tool();
    let (ctx, working) = noticed(kit.ctx());
    let first_tool = tool.clone();
    let cancel = ctx.cancel.clone();
    let first = tokio::spawn(async move { first_tool.call(json!({"prompt": "one"}), &ctx).await });
    working.notified().await;
    let out = tool.call(json!({"prompt": "two"}), &kit.ctx()).await;
    assert!(out.unwrap().text_content().ends_with("second"));
    cancel.cancel();
    first.await.unwrap().unwrap_err();
}

#[tokio::test]
async fn cancelling_the_call_cancels_and_closes_the_child() {
    let kit = Kit::new();
    kit.hosts.push_turn(waiting_turn());
    let tool = kit.tool();
    let (ctx, working) = noticed(kit.ctx());
    let input = json!({"prompt": "one"});
    let (out, ()) = tokio::join!(tool.call(input, &ctx), async {
        working.notified().await;
        ctx.cancel.cancel();
    });
    assert_eq!(out, Err(ToolError::Cancelled));
    assert!(kit.hosts.host(0).unwrap().is_closed());
}

#[tokio::test]
async fn a_call_nobody_waits_for_still_closes_its_child() {
    let kit = Kit::new();
    kit.hosts.push_turn(waiting_turn());
    kit.hosts.push_text("second");
    let tool = kit.tool();
    let (ctx, working) = noticed(kit.ctx());
    // Drop the call half way, as the loop does; nothing cancels the context.
    tokio::select! {
        _ = tool.call(json!({"prompt": "one"}), &ctx) => panic!("it should still be waiting"),
        () = working.notified() => {}
    }
    // The one place is free again only once the first task has cleaned up.
    tool.call(json!({"prompt": "two"}), &kit.ctx())
        .await
        .unwrap();
    assert!(kit.hosts.host(0).unwrap().is_closed());
}

/// Opens a session only when told to, and tells when it was asked.
struct SlowHosts {
    inner: Arc<ScriptedHosts>,
    asked: Notify,
    go: Notify,
}

#[async_trait]
impl HostFactory for SlowHosts {
    async fn open(&self, request: OpenRequest) -> Result<Arc<dyn SessionHost>, HostError> {
        self.asked.notify_one();
        self.go.notified().await;
        let host = self.inner.open(request).await;
        self.asked.notify_one();
        host
    }

    async fn list(&self, cwd: Option<&Path>) -> Result<Vec<SessionMeta>, HostError> {
        self.inner.list(cwd).await
    }
}

#[tokio::test]
async fn a_task_cancelled_while_its_child_opens_gives_up_its_place() {
    let mut kit = Kit::new();
    kit.hosts.push_text("second");
    let slow = Arc::new(SlowHosts {
        inner: kit.hosts.clone(),
        asked: Notify::new(),
        go: Notify::new(),
    });
    let factory: Arc<dyn HostFactory> = slow.clone();
    kit.deps.hosts = Arc::downgrade(&factory);
    let tool = kit.tool();
    let ctx = kit.ctx();
    let (out, ()) = tokio::join!(tool.call(json!({"prompt": "one"}), &ctx), async {
        slow.asked.notified().await;
        ctx.cancel.cancel();
    });
    assert_eq!(out, Err(ToolError::Cancelled));

    // The only place is free although the first session never opened.
    let ctx = kit.ctx();
    let (out, ()) = tokio::join!(tool.call(json!({"prompt": "two"}), &ctx), async {
        slow.asked.notified().await;
        // Both open now: the first, which nobody wants, and the second.
        slow.go.notify_one();
        slow.asked.notified().await;
        slow.go.notify_one();
    });
    assert!(out.unwrap().text_content().ends_with("second"));
    // On this one thread the clean-up runs as soon as the test gives way.
    tokio::task::yield_now().await;
    let hosts = kit.hosts.hosts();
    assert_eq!(hosts.len(), 2);
    assert!(hosts.iter().all(|h| h.is_closed()));
    assert_eq!(hosts.iter().map(|h| h.prompts().len()).sum::<usize>(), 1);
}

#[tokio::test]
async fn a_crash_in_the_childs_turn_still_closes_it() {
    let kit = Kit::new();
    kit.hosts.push_turn(waiting_turn());
    let ctx = ToolContext {
        progress: ProgressSink::new(|_| panic!("a bug in the front end")),
        ..kit.ctx()
    };
    let out = kit.tool().call(json!({"prompt": "x"}), &ctx).await.unwrap();
    assert!(out.is_error);
    assert!(out.text_content().contains("its session crashed"));
    assert!(kit.hosts.host(0).unwrap().is_closed());
}

#[tokio::test]
async fn a_long_answer_is_cut_in_the_middle() {
    let mut kit = Kit::new();
    kit.deps.config.report_chars = 11;
    kit.hosts.push_text("startXXXXXXXXXXXXend!!");
    let out = kit
        .tool()
        .call(json!({"prompt": "x"}), &kit.ctx())
        .await
        .unwrap();
    let text = out.text_content();
    let parts: Vec<&str> = text.split("\n\n").collect();
    assert_eq!(parts[1], "start…end!!");
    assert_eq!(
        parts[2],
        "[the answer had 22 characters; its middle is left out]"
    );
}

#[tokio::test]
async fn every_bad_end_is_an_error_that_says_which() {
    for (reason, says) in [
        (TurnEnd::Interrupted, "was interrupted"),
        (TurnEnd::Error, "an error ended it (the server went away)"),
        (TurnEnd::MaxTurns, "ran out of turns"),
        (TurnEnd::Refusal, "declined"),
        (TurnEnd::Stuck, "stuck"),
        (TurnEnd::Stopped, "a hook stopped it"),
    ] {
        let kit = Kit::new();
        let mut turn = ScriptedTurn::steps(
            vec![HostStep::Emit(EventKind::Error {
                message: "the server went away".to_string(),
                fatal: true,
            })],
            "half of it",
        );
        turn.report.reason = reason;
        kit.hosts.push_turn(turn);
        let out = kit
            .tool()
            .call(json!({"prompt": "x"}), &kit.ctx())
            .await
            .unwrap();
        let text = out.text_content();
        assert!(out.is_error, "{text}");
        assert!(text.contains(says), "{text}");
        assert!(text.contains("half of it"), "{text}");
        assert!(text.contains("1 model call, cost unknown"), "{text}");
        assert!(kit.hosts.host(0).unwrap().is_closed());
    }
}

#[tokio::test]
async fn a_session_that_fails_is_an_error_result() {
    let kit = Kit::new();
    kit.hosts
        .refuse_next_open(HostError::Failed("no such model".to_string()));
    let tool = kit.tool();
    let out = tool.call(json!({"prompt": "x"}), &kit.ctx()).await.unwrap();
    assert!(out.is_error);
    assert_eq!(
        out.text_content(),
        "the general subagent could not start: no such model"
    );

    // It opens, but its turn fails: nothing is queued.
    let out = tool.call(json!({"prompt": "x"}), &kit.ctx()).await.unwrap();
    assert!(out.is_error);
    assert!(out.text_content().contains("failed: scripted host"));
    assert!(kit.hosts.host(0).unwrap().is_closed());

    let mut kit = Kit::new();
    let gone: Weak<ScriptedHosts> = Weak::new();
    kit.deps.hosts = gone;
    let out = kit
        .tool()
        .call(json!({"prompt": "x"}), &kit.ctx())
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.text_content().contains("keel is shutting down"));
}

#[tokio::test]
async fn progress_is_the_childs_tool_calls_and_not_its_text() {
    let kit = Kit::new();
    kit.hosts.push_turn(ScriptedTurn::steps(
        vec![
            started("Read src/main.rs"),
            HostStep::Emit(EventKind::TextDelta {
                text: "thinking aloud".to_string(),
            }),
            started("Bash cat <<EOF\n  two\nEOF"),
            started(""),
            started(&"x".repeat(500)),
        ],
        "done",
    ));
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let ctx = ToolContext {
        progress: ProgressSink::new(move |line| sink.lock().unwrap().push(line.to_string())),
        ..kit.ctx()
    };
    let input = json!({"prompt": "x", "agent": "explore"});
    kit.tool().call(input, &ctx).await.unwrap();
    let lines = lines.lock().unwrap();
    assert_eq!(
        lines[..3],
        [
            "explore: Read src/main.rs",
            "explore: Bash cat <<EOF two EOF",
            "explore: Read"
        ]
    );
    assert_eq!(lines.len(), 4);
    assert!(lines[3].chars().count() < 140);
}

#[tokio::test]
async fn the_childs_questions_go_to_the_parents_approver() {
    let kit = Kit::new();
    kit.hosts.push_turn(ScriptedTurn::steps(
        vec![HostStep::Ask(PermissionRequest::new(
            "Bash",
            "Bash make",
            AccessKind::Execute,
            json!({"command": "make"}),
        ))],
        "done",
    ));
    kit.tool()
        .call(json!({"prompt": "x"}), &kit.ctx())
        .await
        .unwrap();
    assert_eq!(kit.approver.asked().len(), 1);
    assert_eq!(kit.hosts.host(0).unwrap().answers(), [Approval::AllowOnce]);
}

#[test]
fn a_call_reads_as_one_line() {
    let tool = Kit::new().tool();
    let input = json!({"prompt": "Find\n  the parser", "agent": "explore"});
    assert_eq!(tool.describe(&input), "Task explore: Find the parser");
    let long = tool.describe(&json!({"prompt": "é".repeat(200)}));
    assert_eq!(long, format!("Task general: {}…", "é".repeat(80)));
    assert_eq!(tool.access(&input), AccessKind::Read);
}

/// The loop copies the parent's files before a call that may change them.
#[test]
fn only_a_task_in_the_parents_folder_changes_its_files() {
    let tool = Kit::new().tool();
    for (input, changes) in [
        (json!({"prompt": "x"}), true),
        (json!({"prompt": "x", "isolation": ""}), true),
        (json!({"prompt": "x", "isolation": "worktree"}), false),
        (json!({"prompt": "x", "isolation": " worktree "}), false),
    ] {
        assert_eq!(tool.changes_files(&input), changes, "{input}");
    }
}

fn tokens(tool: &TaskTool) -> u64 {
    estimate_tokens(&serde_json::to_string(&tool.spec()).unwrap())
}

#[test]
fn the_spec_stays_in_its_budget() {
    let mut kit = Kit::new();
    let tool = kit.tool();
    let spec = tool.spec();
    println!(
        "three agents, {} tokens: {}",
        tokens(&tool),
        spec.description
    );
    assert!(tokens(&tool) <= MAX_TOKENS, "{}", tokens(&tool));
    assert_eq!(spec.name, tool.name());
    assert!(
        spec.description.contains("general: Any task"),
        "{}",
        spec.description
    );
    assert!(spec.description.contains("explore: Finds where"));
    assert!(spec.description.contains("review: Reads a"));
    let valid = |input: Value| validate_input(&spec.input_schema, &input);
    assert!(valid(json!({"prompt": "x", "isolation": "worktree"})).is_ok());
    assert!(valid(json!({"agent": "general"})).is_err());

    // Forty: names only, the default first, and a sign that there are more.
    let mut many: Vec<AgentDef> = (0..39)
        .map(|i| {
            agent(
                &format!("specialist-{i}"),
                "Knows \"one\" thing\nvery well.",
            )
        })
        .collect();
    many.push(agent("general", "Any task."));
    kit.deps.catalog = Arc::new(Agents(many));
    let tool = kit.tool();
    assert!(tokens(&tool) <= MAX_TOKENS, "{}", tokens(&tool));
    let description = tool.spec().description;
    println!("forty agents, {} tokens: {description}", tokens(&tool));
    assert!(
        description.contains("Agents: general, specialist-0, "),
        "{description}"
    );
    assert!(description.ends_with('…'), "{description}");

    // Forty short names fit whole or not at all, never past the budget.
    let short: Vec<AgentDef> = (0..40).map(|i| agent(&format!("a{i}"), "x")).collect();
    let spec = spec::build(&short);
    assert!(estimate_tokens(&serde_json::to_string(&spec).unwrap()) <= MAX_TOKENS);
}

/// Write `text` to `name` in the folder the last opened child works in, as
/// its own tools would.
pub(crate) fn write_in_child(hosts: &ScriptedHosts, name: &str, text: &str) {
    let requests = hosts.requests();
    let cwd: &Path = &requests.last().expect("a child was opened").cwd;
    std::fs::write(cwd.join(name), text).expect("the child writes");
}
