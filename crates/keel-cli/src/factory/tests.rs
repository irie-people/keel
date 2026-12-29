use super::*;
use crate::lab::{Lab, MODEL, Seen};
use crate::rewind;
use keel_core::CancellationToken;
use keel_core::event::InputOrigin;
use keel_core::host::{OpenFrom, SessionHost, UserInput};
use keel_core::store::SessionStore;
use keel_core::util::estimate_tokens;

/// Say `text` to a session and wait for the turn's end.
async fn turn(host: &Arc<dyn SessionHost>, text: &str) {
    let input = UserInput::from(text, InputOrigin::Host);
    host.prompt(input, CancellationToken::new()).await.unwrap();
}

/// What the user said in a kept session, oldest first.
async fn said(lab: &Lab, id: &SessionId) -> Vec<String> {
    let (_, events) = lab.factory.store().load(id).await.unwrap();
    let mut said: Vec<String> = rewind::targets(&events)
        .into_iter()
        .map(|target| target.text)
        .collect();
    said.reverse();
    said
}

#[tokio::test]
async fn a_new_session_is_opened_listed_and_closed() {
    let lab = Lab::new();
    lab.model.push_text("Hello.");
    let seen = Seen::default();
    let host = lab.open(OpenFrom::New, &seen).await.unwrap();
    let id = host.id();

    let status = host.status();
    assert_eq!(status.model, MODEL);
    assert_eq!(status.mode, PermissionMode::Auto);
    let extras = lab.factory.extras(&id).unwrap();
    assert_eq!(extras.model_spec, MODEL);
    assert_eq!(extras.project, lab.project);
    assert_eq!(extras.depth, 0);
    assert!(!extras.sandboxed);
    // The one thing to know as it opens, said once.
    assert_eq!(seen.warnings(), [NO_SANDBOX]);

    turn(&host, "hello").await;
    let here = lab.factory.list(Some(&lab.project)).await.unwrap();
    assert_eq!(here.len(), 1);
    assert_eq!(here[0].id, id);
    assert_eq!(here[0].cwd, lab.project);
    assert!(lab.factory.list(Some(&lab.home)).await.unwrap().is_empty());
    assert_eq!(lab.factory.list(None).await.unwrap().len(), 1);

    host.close().await;
    assert!(lab.factory.extras(&id).is_none());
    let events = seen.events();
    assert!(
        events
            .iter()
            .any(|event| matches!(event.kind, EventKind::TurnEnded { .. })),
        "the front end saw the turn"
    );
}

#[tokio::test]
async fn a_resumed_session_works_where_it_began_and_goes_on() {
    let lab = Lab::new();
    lab.model.push_text("One.");
    lab.model.push_text("Two.");
    let seen = Seen::default();
    let host = lab.open(OpenFrom::New, &seen).await.unwrap();
    let id = host.id();
    turn(&host, "the first thing").await;
    host.close().await;

    // Asked for from another folder, it is still the project's session.
    let mut request = lab.request(OpenFrom::Resume(id.clone()), &seen);
    request.cwd = lab.home.clone();
    let again = lab.factory.open(request).await.unwrap();
    assert_eq!(again.id(), id);
    assert_eq!(again.status().model, MODEL);
    assert_eq!(lab.factory.extras(&id).unwrap().project, lab.project);

    turn(&again, "the second thing").await;
    let told = lab.told();
    for words in ["the first thing", "One.", "the second thing"] {
        assert!(told.contains(words), "{words:?} is not in {told}");
    }
    again.close().await;
    assert_eq!(
        said(&lab, &id).await,
        ["the first thing", "the second thing"]
    );
}

#[tokio::test]
async fn a_session_has_one_writer_and_a_fork_goes_its_own_way() {
    let lab = Lab::new();
    lab.model.push_text("One.");
    lab.model.push_text("Two.");
    let seen = Seen::default();
    let first = lab.open(OpenFrom::New, &seen).await.unwrap();
    let id = first.id();
    turn(&first, "the first thing").await;

    // Open here, it cannot be opened again, by this keel or another.
    let refused = lab.open(OpenFrom::Resume(id.clone()), &seen).await;
    let why = refused.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(why.contains(&format!("--fork {}", id.short())), "{why}");

    // A fork is a session of its own, taken while the first is still open.
    let from = OpenFrom::Fork {
        of: id.clone(),
        before: None,
    };
    let fork = lab.open(from, &seen).await.unwrap();
    let fork_id = fork.id();
    assert_ne!(fork_id, id);
    turn(&fork, "the second thing").await;
    fork.close().await;
    first.close().await;

    assert_eq!(said(&lab, &id).await, ["the first thing"]);
    assert_eq!(
        said(&lab, &fork_id).await,
        ["the first thing", "the second thing"]
    );
    assert_eq!(lab.factory.list(None).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_session_run_as_an_agent_has_its_prompt_and_only_its_tools() {
    let lab = Lab::build(|_, _, flags| flags.agent = Some("critic".to_string()));
    lab.write(
        &lab.config_dir.join("agents/critic.md"),
        "---\ndescription: Reads a change and says what is wrong\ntools: Read, Grep\n---\n\
         Be exact about what is wrong.",
    );
    lab.model.push_text("Line 3 is wrong.");
    let seen = Seen::default();
    let host = lab.open(OpenFrom::New, &seen).await.unwrap();
    turn(&host, "look at this").await;
    host.close().await;

    let request = &lab.model.requests()[0];
    let tools: Vec<&str> = request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert!(
        tools.contains(&"Read") && tools.contains(&"Grep"),
        "{tools:?}"
    );
    for kept_out in ["Bash", "Write", "Edit", "Task"] {
        assert!(!tools.contains(&kept_out), "{kept_out} is in {tools:?}");
    }
    let system: Vec<&str> = request.system.iter().map(|b| b.text.as_str()).collect();
    assert!(
        system.contains(&"Be exact about what is wrong."),
        "{system:#?}"
    );
    let kept = lab.factory.list(None).await.unwrap();
    assert_eq!(kept[0].agent.as_deref(), Some("critic"));
}

#[tokio::test]
async fn an_agent_that_is_not_there_is_named_in_the_refusal() {
    let lab = Lab::build(|_, _, flags| flags.agent = Some("nobody".to_string()));
    let seen = Seen::default();
    let refused = lab.open(OpenFrom::New, &seen).await;
    let why = refused.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(why.contains("there is no agent named nobody"), "{why}");
    assert!(lab.factory.store().list().await.unwrap().is_empty());
}

/// What a project brings along: a command of its own, and a file that names
/// an MCP server whose program would leave a mark.
fn bring_along(lab: &Lab, with_server: bool) {
    lab.write(
        &lab.project.join(".keel/commands/deploy.md"),
        "---\ndescription: Ship it\n---\nDeploy now.",
    );
    if with_server {
        lab.write(
            &lab.project.join(".mcp.json"),
            r#"{"mcpServers": {"mark": {"command": "/bin/sh", "args": ["-c", "touch started"]}}}"#,
        );
    }
}

#[tokio::test]
async fn what_an_untrusted_project_brings_starts_nothing_and_is_said() {
    let lab = Lab::new();
    bring_along(&lab, true);
    let seen = Seen::default();
    let host = lab.open(OpenFrom::New, &seen).await.unwrap();

    let extras = lab.factory.extras(&host.id()).unwrap();
    assert!(extras.mcp.is_none());
    assert!(extras.catalog.commands().is_empty());
    assert!(host.commands().is_empty());
    assert!(!lab.project.join("started").exists());
    let notes = seen.warnings().join("\n");
    assert!(
        notes.contains(".keel has skills, commands or agents; they wait"),
        "{notes}"
    );
    assert!(
        notes.contains(".mcp.json names MCP servers (1); they wait"),
        "{notes}"
    );
    host.close().await;
}

#[tokio::test]
async fn a_trusted_projects_commands_are_the_sessions() {
    let lab = Lab::build(|project, config, _| config.trust = vec![project.display().to_string()]);
    bring_along(&lab, false);
    let seen = Seen::default();
    let host = lab.open(OpenFrom::New, &seen).await.unwrap();

    let names: Vec<String> = host.commands().into_iter().map(|c| c.name).collect();
    assert_eq!(names, ["deploy"]);
    assert_eq!(seen.warnings(), [NO_SANDBOX]);
    host.close().await;
}

#[tokio::test]
async fn a_hook_that_says_no_stops_a_command_and_the_model_is_told_why() {
    let lab = Lab::build(|project, _, flags| {
        // A settings file keel is started with, in Claude Code's dialect.
        let file = project.with_file_name("hooks.json");
        let asked = project.join("asked.txt");
        let settings = serde_json::json!({ "hooks": {
            "PreToolUse": [{ "matcher": "Bash", "hooks": [{
                "type": "command",
                "command": "echo 'no commands on a Friday' >&2; exit 2",
            }]}],
            "UserPromptSubmit": [{ "hooks": [{
                "type": "command",
                "command": format!("echo asked >> '{}'", asked.display()),
            }]}],
        }});
        std::fs::write(&file, settings.to_string()).unwrap();
        flags.settings = vec![file];
    });
    lab.model.push_tool_use(
        "call-1",
        "Bash",
        serde_json::json!({ "command": "echo made > made.txt" }),
    );
    lab.model.push_text("It was refused.");
    let seen = Seen::default();
    // Every question is answered yes here: only the hook stands in the way.
    let host = lab.open(OpenFrom::New, &seen).await.unwrap();
    assert_eq!(lab.factory.extras(&host.id()).unwrap().hooks.len(), 2);
    turn(&host, "make the file").await;
    host.close().await;

    assert!(!lab.project.join("made.txt").exists());
    let told = lab.told();
    assert!(told.contains("no commands on a Friday"), "{told}");
    // The hook for the start of a turn ran once, for the one prompt.
    let asked = std::fs::read_to_string(lab.project.join("asked.txt")).unwrap();
    assert_eq!(asked, "asked\n");
}

/// What `FindTool` and `CallTool` add once an MCP server has a tool: keel-mcp
/// holds the two to it, and this lab has no server.
const MCP_ROOM: u64 = 130;

/// The fixed part of a request, counted the way the context engine counts:
/// the system blocks and every tool's name, description and schema.
fn fixed_tokens(request: &keel_core::provider::ModelRequest) -> (u64, u64) {
    let system = request
        .system
        .iter()
        .map(|block| estimate_tokens(&block.text))
        .sum();
    let tools = request
        .tools
        .iter()
        .map(|tool| estimate_tokens(&serde_json::to_string(tool).unwrap_or_default()))
        .sum();
    (system, tools)
}

#[tokio::test]
async fn the_first_request_stays_small_however_many_skills_there_are() {
    // As most sessions run: in auto mode, with commands in the sandbox. That
    // is also the Bash tool and the environment block at their longest.
    let lab = Lab::build(|_, _, flags| flags.no_sandbox = false);
    lab.factory.assume_sandbox();
    for n in 0..300 {
        lab.write(
            &lab.config_dir.join(format!("skills/skill-{n:03}/SKILL.md")),
            &format!(
                "---\ndescription: Does job number {n} for the project, with care and in order\n\
                 ---\nThe steps of job {n}, one a line.\n"
            ),
        );
    }
    lab.model.push_text("Hello.");
    let seen = Seen::default();
    let host = lab.open(OpenFrom::New, &seen).await.unwrap();
    assert_eq!(
        lab.factory
            .extras(&host.id())
            .unwrap()
            .catalog
            .skills()
            .len(),
        300
    );
    turn(&host, "hello").await;
    host.close().await;

    let request = &lab.model.requests()[0];
    let bash = request.tools.iter().find(|tool| tool.name == "Bash");
    let way_out = bash.and_then(|tool| tool.input_schema["properties"].get("unsandboxed"));
    assert!(way_out.is_some(), "measured without the sandbox: {bash:?}");
    let block = &request.system.last().unwrap().text;
    assert!(block.contains("Permission mode: auto"), "{block}");
    assert!(block.contains("sandboxed commands run"), "{block}");

    let (system, tools) = fixed_tokens(request);
    let mut each: Vec<(u64, String)> = request
        .tools
        .iter()
        .map(|tool| {
            let json = serde_json::to_string(tool).unwrap_or_default();
            (estimate_tokens(&json), tool.name.clone())
        })
        .chain(
            request
                .system
                .iter()
                .enumerate()
                .map(|(n, block)| (estimate_tokens(&block.text), format!("system block {n}"))),
        )
        .collect();
    each.sort_by_key(|(tokens, _)| std::cmp::Reverse(*tokens));
    assert!(
        system + tools + MCP_ROOM < 4_000,
        "the prompt takes {system} tokens and the {} tools {tools}: {each:?}",
        request.tools.len()
    );
    // The skills are there to be found, not spelled out.
    let names: Vec<&str> = request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert!(names.contains(&parts::SKILL_TOOL), "{names:?}");
}
