use super::*;
use crate::factory::Flags;
use crate::lab::{Lab, Seen};
use crate::rewind;
use keel_core::Message;
use keel_core::provider::ProviderError;

/// A session at a console that records, seated as at a pipe: nothing reads
/// the keyboard, and no one is there to say yes.
async fn seat<'a>(lab: &Lab, console: &'a Console) -> Repl<'a> {
    let sink = Renderer::new(console.clone(), false, false).into_sink();
    let request = OpenRequest::new(lab.project.clone(), Arc::new(DenyAll), sink);
    let host = lab.factory.open(request).await.unwrap();
    let extras = lab.factory.extras(&host.id()).unwrap();
    Repl {
        console,
        host,
        extras,
        tty: false,
        interrupts: Interrupts::none(),
        queue: VecDeque::new(),
        undo: None,
        steer_hint: false,
    }
}

async fn say(repl: &mut Repl<'_>, line: &str) -> Flow {
    repl.line(line.to_string(), InputOrigin::Terminal).await
}

/// Fail with what was drawn when `words` are not in it.
#[track_caller]
fn shows(drawn: &str, words: &str) {
    assert!(
        drawn.contains(words),
        "{words:?} is not in what was drawn:\n{drawn}"
    );
}

/// What the model was last told by the user.
fn last_said(lab: &Lab) -> String {
    let requests = lab.model.requests();
    let last = requests.last().and_then(|request| request.messages.last());
    last.map(Message::text).unwrap_or_default()
}

#[test]
fn each_mode_makes_its_own_promise() {
    let modes = [
        PermissionMode::Default,
        PermissionMode::AcceptEdits,
        PermissionMode::Auto,
        PermissionMode::Plan,
        PermissionMode::BypassPermissions,
    ];
    let mut seen = std::collections::BTreeSet::new();
    for mode in modes {
        for sandboxed in [true, false] {
            let words = promise(mode, sandboxed);
            assert!(words.ends_with('.'), "{words}");
            seen.insert(words);
        }
    }
    // Only auto mode leans on the sandbox, so only it says two things.
    assert_eq!(seen.len(), modes.len() + 1);
    assert_ne!(
        promise(PermissionMode::Auto, true),
        promise(PermissionMode::Auto, false)
    );
}

#[tokio::test]
async fn words_run_a_turn_and_the_line_under_it_says_how_it_went() {
    let lab = Lab::new();
    lab.model.push_text("All fixed.");
    let console = Console::recording(100, false);
    let mut repl = seat(&lab, &console).await;

    assert!(matches!(
        say(&mut repl, "fix the test").await,
        Flow::Continue
    ));

    let drawn = console.recorded();
    shows(&drawn, "All fixed.");
    shows(&drawn, "✓ Done in ");
    shows(&drawn, "free");
    assert_eq!(lab.model.requests().len(), 1);
    assert!(last_said(&lab).contains("fix the test"));
    assert_eq!(repl.host.status().turns, 1);
}

#[tokio::test]
async fn a_turn_that_fails_says_so_and_the_prompt_comes_back() {
    let lab = Lab::new();
    lab.model
        .push_error(ProviderError::Auth("no key".to_string()));
    lab.model.push_text("Here again.");
    let console = Console::recording(100, false);
    let mut repl = seat(&lab, &console).await;

    assert!(matches!(say(&mut repl, "hello").await, Flow::Continue));
    let drawn = console.recorded();
    shows(&drawn, "no key");
    assert!(!drawn.contains("✓ Done"), "{drawn}");

    assert!(matches!(say(&mut repl, "and now?").await, Flow::Continue));
    shows(&console.recorded(), "Here again.");
}

#[tokio::test]
async fn keels_own_commands_answer_without_the_model() {
    let lab = Lab::new();
    let console = Console::recording(100, false);
    let mut repl = seat(&lab, &console).await;

    let lines = [
        "/help",
        "/status",
        "/skills",
        "/agents",
        "/mcp",
        "/hooks",
        "/permissions",
        "/rewind",
        "/rewind undo",
        "/mode",
        "/nope",
    ];
    for line in lines {
        assert!(
            matches!(say(&mut repl, line).await, Flow::Continue),
            "{line}"
        );
    }

    let drawn = console.recorded();
    let id = repl.host.id();
    let short = id.short();
    for words in [
        // /help
        "/compact [NOTE]",
        "/permissions",
        "While it works, type and press Enter to tell it something",
        // /status
        "scripted-model",
        "mode     auto: It changes files here on its own, and asks before each command.",
        &format!("session  {short} · 0 turns"),
        &format!("folder   {}", lab.project.display()),
        "sandbox  off",
        "hooks    none",
        "mcp      none",
        "skills   0 skills, 0 commands, 2 agents",
        // The rest, with nothing set up: keel brings two agents of its own.
        "This session has no skills or commands.",
        "explore  Searches and reads the code to answer a question; changes nothing.",
        "general  Carries out a self-contained task with every tool you have.",
        "No MCP servers are set up for this session.",
        "No hooks run in this session.",
        "No rules are set, so the mode decides.",
        "There is nothing to go back to yet.",
        "No rewind changed the files, so there is nothing to undo.",
        "/mode MODE changes it: auto, default, acceptEdits, plan, bypassPermissions.",
        "There is no command /nope; /help lists them.",
    ] {
        shows(&drawn, words);
    }
    assert!(lab.model.requests().is_empty());
}

#[tokio::test]
async fn mode_changes_the_mode_and_says_what_it_means() {
    let lab = Lab::new();
    let console = Console::recording(100, false);
    let mut repl = seat(&lab, &console).await;
    assert_eq!(repl.host.status().mode, PermissionMode::Auto);

    say(&mut repl, "/mode plan").await;
    assert_eq!(repl.host.status().mode, PermissionMode::Plan);
    say(&mut repl, "/mode yolo").await;
    assert_eq!(repl.host.status().mode, PermissionMode::Plan);

    let drawn = console.recorded();
    shows(
        &drawn,
        "Mode: plan. It reads and plans, and changes nothing.",
    );
    shows(&drawn, "There is no mode yolo.");
}

#[tokio::test]
async fn a_command_of_the_users_is_a_prompt_of_its_own() {
    let lab = Lab::new();
    lab.write(
        &lab.config_dir.join("commands/review.md"),
        "---\ndescription: Look a file over\nargument-hint: [file]\n---\n\
         Look $ARGUMENTS over, line by line.",
    );
    lab.write(
        &lab.config_dir.join("skills/ship/SKILL.md"),
        "---\ndescription: How a release is cut\n---\nTag it, then push the tag.",
    );
    lab.write(
        &lab.config_dir.join("agents/critic.md"),
        "---\ndescription: Reads a change and says what is wrong\n---\nBe exact.",
    );
    lab.model.push_text("It reads well.");
    let console = Console::recording(100, false);
    let mut repl = seat(&lab, &console).await;

    for line in ["/help", "/skills", "/agents", "/status"] {
        say(&mut repl, line).await;
    }
    let drawn = console.recorded();
    shows(&drawn, "And this session's own:");
    shows(&drawn, "/review [file]");
    shows(&drawn, "Look a file over");
    shows(&drawn, "/ship");
    shows(&drawn, "How a release is cut");
    shows(&drawn, "critic");
    shows(&drawn, "Reads a change and says what is wrong");
    shows(&drawn, "1 skill, 1 command, ");
    assert!(lab.model.requests().is_empty());

    assert!(matches!(
        say(&mut repl, "/review src/main.rs").await,
        Flow::Continue
    ));
    assert_eq!(lab.model.requests().len(), 1);
    let said = last_said(&lab);
    assert!(
        said.contains("Look src/main.rs over, line by line."),
        "{said}"
    );
    shows(&console.recorded(), "It reads well.");
}

#[tokio::test]
async fn rewind_lists_the_prompts_and_goes_back_before_one() {
    let lab = Lab::new();
    lab.model.push_text("One done.");
    lab.model.push_text("Two done.");
    let console = Console::recording(100, false);
    let mut repl = seat(&lab, &console).await;
    say(&mut repl, "the first thing").await;
    say(&mut repl, "the second thing").await;

    say(&mut repl, "/rewind").await;
    let drawn = console.recorded();
    shows(&drawn, "/rewind N goes back to before prompt N");
    let listed = &drawn[drawn.find("Two done.").unwrap()..];
    let (second, first) = (
        listed.find("the second thing").unwrap(),
        listed.find("the first thing").unwrap(),
    );
    assert!(second < first, "the newest prompt comes first:\n{listed}");

    // What cannot be meant changes nothing.
    say(&mut repl, "/rewind 7").await;
    say(&mut repl, "/rewind 1 everything").await;
    let drawn = console.recorded();
    shows(&drawn, "Not gone back: the list goes from 1 to 2.");
    shows(&drawn, "everything is not something /rewind knows");
    let history = repl.host.history().await.unwrap();
    assert_eq!(rewind::targets(&history).len(), 2);

    say(&mut repl, "/rewind 1 talk").await;
    shows(&console.recorded(), "You had said: the second thing");
    let history = repl.host.history().await.unwrap();
    let left: Vec<String> = rewind::targets(&history)
        .into_iter()
        .map(|target| target.text)
        .collect();
    assert_eq!(left, ["the first thing"]);
}

#[tokio::test]
async fn permissions_lists_the_rules_the_strictest_first() {
    let lab = Lab::build(|_, config, _| {
        config.permissions.deny = vec!["Read(~/.ssh/**)".to_string()];
        config.permissions.ask = vec!["Bash(git push *)".to_string()];
        config.permissions.allow = vec!["Bash(cargo test *)".to_string()];
    });
    let console = Console::recording(100, false);
    let mut repl = seat(&lab, &console).await;

    say(&mut repl, "/permissions").await;
    let drawn = console.recorded();
    let at = |words: &str| {
        drawn
            .find(words)
            .unwrap_or_else(|| panic!("{words:?} is not in what was drawn:\n{drawn}"))
    };
    let (deny, ask, allow) = (
        at("deny   Read(~/.ssh/**)"),
        at("ask    Bash(git push *)"),
        at("allow  Bash(cargo test *)"),
    );
    assert!(deny < ask && ask < allow, "{drawn}");
    shows(&drawn, "Where no rule speaks, the mode decides.");
    shows(&drawn, "Mode: auto.");
}

#[tokio::test]
async fn what_is_typed_during_a_turn_is_said_answered_or_kept() {
    let lab = Lab::new();
    let console = Console::recording(100, false);
    let mut repl = seat(&lab, &console).await;

    assert!(matches!(
        repl.during("use the other file").await,
        During::Said
    ));
    assert!(matches!(
        repl.during("and mind the tests").await,
        During::Said
    ));
    assert_eq!(
        repl.host.take_steers(),
        ["use the other file", "and mind the tests"]
    );
    assert!(matches!(repl.during("/status").await, During::Said));
    assert!(matches!(repl.during("/permissions").await, During::Said));
    assert!(matches!(repl.during("/mode plan").await, During::Said));
    assert_eq!(repl.host.status().mode, PermissionMode::Plan);
    assert!(matches!(repl.during("/compact").await, During::Later));
    assert!(matches!(repl.during("/nope").await, During::Later));
    assert!(matches!(repl.during("/exit").await, During::Leave));

    let drawn = console.recorded();
    let hint = "Sent. It reads this before its next step.";
    assert_eq!(drawn.matches(hint).count(), 1, "{drawn}");
    shows(&drawn, "That waits until this turn has ended.");
    assert!(lab.model.requests().is_empty());
}

#[tokio::test]
async fn leaving_closes_the_session_and_frees_it_for_another_keel() {
    let lab = Lab::new();
    lab.model.push_text("Noted.");
    let console = Console::recording(100, false);
    let mut repl = seat(&lab, &console).await;
    let id = repl.host.id();
    say(&mut repl, "remember this").await;

    // While it is open here, no other keel may write to it.
    let other = lab.another(Flags::default());
    let seen = Seen::default();
    let request = lab.request(OpenFrom::Resume(id.clone()), &seen);
    let refused = other.open(request).await.err().map(|e| e.to_string());
    let refused = refused.unwrap_or_default();
    assert!(refused.contains("--fork"), "{refused}");

    let Flow::Leave(leave) = say(&mut repl, "/quit").await else {
        panic!("/quit did not leave");
    };
    assert!(!leave.hurried);
    let code = repl.close(leave).await;
    assert_eq!(format!("{code:?}"), format!("{:?}", ExitCode::SUCCESS));
    assert!(lab.factory.extras(&id).is_none());

    let request = lab.request(OpenFrom::Resume(id.clone()), &seen);
    let again = other.open(request).await.unwrap();
    assert_eq!(again.id(), id);
    again.close().await;
}

/// What a `SessionEnd` hook is told when `line` is said at the prompt and
/// the session closes.
async fn end_told(tty: bool, line: &str) -> serde_json::Value {
    let lab = Lab::build(|project, _, flags| {
        let file = project.with_file_name("hooks.json");
        let told = project.with_file_name("told.json");
        let settings = serde_json::json!({ "hooks": { "SessionEnd": [{ "hooks": [{
            "type": "command",
            "command": format!("cat > '{}'", told.display()),
            "timeout": 60,
        }]}]}});
        std::fs::write(&file, settings.to_string()).unwrap();
        flags.settings = vec![file];
    });
    let console = Console::recording(100, false);
    let mut repl = seat(&lab, &console).await;
    repl.tty = tty;
    let Flow::Leave(leave) = say(&mut repl, line).await else {
        panic!("{line} did not leave");
    };
    let _ = repl.close(leave).await;
    let told = std::fs::read_to_string(lab.project.with_file_name("told.json")).unwrap();
    serde_json::from_str(&told).unwrap()
}

#[tokio::test]
async fn the_last_hooks_are_told_that_the_user_left_at_the_prompt() {
    let told = end_told(true, "/exit").await;
    assert_eq!(told["hook_event_name"], "SessionEnd");
    assert_eq!(told["reason"], "prompt_input_exit");
    // At a pipe nobody sat at a prompt: a line of the input said to leave.
    assert_eq!(end_told(false, "/exit").await["reason"], "other");
}
