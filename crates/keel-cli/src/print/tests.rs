use super::*;
use crate::lab::Lab;
use keel_core::ids::SessionId;
use keel_core::provider::ProviderError;
use keel_core::store::SessionStore;
use serde_json::{Value, json};
use std::sync::PoisonError;

type Buffer = Arc<Mutex<Vec<u8>>>;

fn text(buffer: &Buffer) -> String {
    String::from_utf8_lossy(&buffer.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
}

fn code(code: ExitCode) -> String {
    format!("{code:?}")
}

fn start(lab: &Lab, format: OutputFormat) -> Start {
    Start {
        cwd: lab.project.clone(),
        from: OpenFrom::New,
        task: None,
        show_thinking: false,
        format,
    }
}

/// What a run left behind: how it ended, what the console got (standard
/// output and error together), and a program's lines on each.
struct Ran {
    code: String,
    console: String,
    out: String,
    err: String,
}

impl Ran {
    /// The lines a program reads, each of them JSON.
    fn lines(&self) -> Vec<Value> {
        self.out
            .lines()
            .map(|line| {
                serde_json::from_str(line)
                    .unwrap_or_else(|e| panic!("{line:?} is not JSON ({e}), in:\n{}", self.out))
            })
            .collect()
    }
}

/// Print mode with its lines kept in memory and no interrupt to hear.
async fn run_it(lab: &Lab, start: Start, task: &str) -> Ran {
    let console = Console::recording(100, false);
    let (out, err) = (Buffer::default(), Buffer::default());
    let io = Io {
        out: out.clone(),
        err: err.clone(),
        interrupts: Interrupts::none(),
    };
    let ended = run_task(&console, &lab.factory, start, task.to_string(), io).await;
    Ran {
        code: code(ended),
        console: console.recorded(),
        out: text(&out),
        err: text(&err),
    }
}

#[tokio::test]
async fn the_answer_is_printed_and_the_exit_says_it_went_well() {
    let lab = Lab::new();
    lab.model.push_text("All fixed.");

    let ran = run_it(&lab, start(&lab, OutputFormat::Text), "fix the test").await;

    assert_eq!(ran.code, code(ExitCode::SUCCESS), "{}", ran.console);
    assert!(ran.console.contains("All fixed."), "{}", ran.console);
    assert!(
        ran.console.contains("── scripted/scripted-model · "),
        "the line for a person says what it took:\n{}",
        ran.console
    );
    assert_eq!(ran.out, "", "a program's lines are for the JSON formats");
    let requests = lab.model.requests();
    assert_eq!(requests.len(), 1);
    assert!(lab.told().contains("fix the test"), "{}", lab.told());
    // The session is kept, and closed: another keel may take it up.
    let kept = lab.factory.store().list().await.unwrap();
    assert_eq!(kept.len(), 1);
    assert!(lab.factory.extras(&kept[0].id).is_none());
}

#[tokio::test]
async fn a_file_is_written_in_the_project_without_a_question() {
    let lab = Lab::new();
    let file = lab.project.join("hello.txt");
    lab.model.push_tool_use(
        "call-1",
        "Write",
        json!({"file_path": file, "content": "hi\n"}),
    );
    lab.model.push_text("Written.");

    let ran = run_it(&lab, start(&lab, OutputFormat::Text), "write hello.txt").await;

    assert_eq!(ran.code, code(ExitCode::SUCCESS), "{}", ran.console);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hi\n");
    assert!(ran.console.contains("Written."), "{}", ran.console);
}

#[tokio::test]
async fn what_no_one_is_there_to_allow_is_refused_and_the_model_is_told() {
    let lab = Lab::new();
    // No sandbox in a lab, so auto mode asks before a command.
    lab.model
        .push_tool_use("call-1", "Bash", json!({"command": "echo made > made.txt"}));
    lab.model.push_text("I could not run it.");

    let ran = run_it(&lab, start(&lab, OutputFormat::Text), "make the file").await;

    assert_eq!(ran.code, code(ExitCode::SUCCESS), "{}", ran.console);
    assert!(!lab.project.join("made.txt").exists());
    assert_eq!(lab.model.requests().len(), 2);
    let told = lab.told();
    assert!(
        told.contains("no one is at the terminal to allow this"),
        "{told}"
    );
}

#[tokio::test]
async fn json_is_one_line_that_says_everything() {
    let lab = Lab::new();
    lab.model.push_text("All fixed.");

    let ran = run_it(&lab, start(&lab, OutputFormat::Json), "fix the test").await;

    assert_eq!(ran.code, code(ExitCode::SUCCESS), "{}", ran.console);
    let lines = ran.lines();
    assert_eq!(lines.len(), 1, "{}", ran.out);
    let result = &lines[0];
    assert_eq!(result["kind"], "result");
    assert_eq!(result["reason"], "completed");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["result"], "All fixed.");
    assert_eq!(result["model"], "scripted/scripted-model");
    assert_eq!(result["mode"], "auto");
    assert_eq!(result["turns"], 1);
    assert_eq!(result["model_calls"], 1);
    let kept = lab.factory.store().list().await.unwrap();
    assert_eq!(result["session"], kept[0].id.as_str());
    // Standard output carries nothing else: the answer is in the result,
    // and what keel has to say to a person went to standard error.
    assert_eq!(ran.console, "");
    assert!(ran.err.starts_with("keel: no sandbox here"), "{}", ran.err);
}

#[tokio::test]
async fn stream_json_tells_the_session_from_its_start() {
    let lab = Lab::new();
    lab.model.push_text("All fixed.");

    let ran = run_it(&lab, start(&lab, OutputFormat::StreamJson), "fix the test").await;

    assert_eq!(ran.code, code(ExitCode::SUCCESS), "{}", ran.console);
    let lines = ran.lines();
    let kinds: Vec<&str> = lines
        .iter()
        .map(|line| line["kind"].as_str().unwrap_or("?"))
        .collect();
    assert_eq!(kinds.first(), Some(&"session_started"), "{kinds:?}");
    assert_eq!(kinds.last(), Some(&"result"), "{kinds:?}");
    for kind in [
        "user_message",
        "turn_started",
        "assistant_message",
        "turn_ended",
    ] {
        assert!(kinds.contains(&kind), "{kind} is missing from {kinds:?}");
    }
    // Only what is kept is written, in the order it was kept.
    let seqs: Vec<u64> = lines[..lines.len() - 1]
        .iter()
        .map(|line| line["seq"].as_u64().unwrap_or(0))
        .collect();
    assert!(seqs.iter().all(|seq| *seq > 0), "{seqs:?}");
    assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]), "{seqs:?}");
    assert_eq!(lines[lines.len() - 1]["result"], "All fixed.");
    assert_eq!(ran.console, "");
}

#[tokio::test]
async fn a_turn_that_fails_ends_with_one_and_says_why() {
    let lab = Lab::new();
    lab.model
        .push_error(ProviderError::Auth("no key".to_string()));

    let ran = run_it(&lab, start(&lab, OutputFormat::Json), "fix the test").await;

    assert_eq!(ran.code, code(ExitCode::from(1)), "{}", ran.console);
    let lines = ran.lines();
    assert_eq!(lines.len(), 1, "{}", ran.out);
    assert_eq!(lines[0]["is_error"], true);
    assert_eq!(lines[0]["reason"], "error");
    let error = lines[0]["error"].as_str().unwrap_or_default();
    assert!(error.contains("no key"), "{}", ran.out);
}

#[tokio::test]
async fn a_session_that_is_not_there_ends_with_two() {
    let lab = Lab::new();
    let mut gone = start(&lab, OutputFormat::Json);
    gone.from = OpenFrom::Resume(SessionId::new());

    let ran = run_it(&lab, gone, "go on").await;

    assert_eq!(ran.code, code(ExitCode::from(2)), "{}", ran.console);
    assert!(ran.console.starts_with("keel: "), "{}", ran.console);
    let lines = ran.lines();
    assert_eq!(lines.len(), 1, "{}", ran.out);
    assert_eq!(lines[0]["kind"], "result");
    assert_eq!(lines[0]["is_error"], true);
    assert_eq!(lines[0]["session"], Value::Null);
    assert!(lab.model.requests().is_empty());
}

#[tokio::test]
async fn an_empty_task_is_refused_before_a_session_is_made() {
    let lab = Lab::new();

    let ran = run_it(&lab, start(&lab, OutputFormat::Text), " \n").await;

    assert_eq!(ran.code, code(ExitCode::from(2)));
    assert_eq!(ran.console, "keel: the task is empty\n");
    assert!(lab.factory.store().list().await.unwrap().is_empty());
}

#[test]
fn what_is_piped_in_comes_after_the_task() {
    let task = || "why does it fail".to_string();
    assert_eq!(
        with_input(task(), "\nerror: no such file\n  at line 3\n\n"),
        format!("why does it fail\n\n{INPUT_LABEL}\n\nerror: no such file\n  at line 3")
    );
    // The first line keeps the space it begins with.
    assert!(with_input(task(), "  indented\n").ends_with("\n\n  indented"));
    // Nothing piped in, or nothing but space: the task alone.
    assert_eq!(with_input(task(), ""), task());
    assert_eq!(with_input(task(), " \n\t\n"), task());
}
