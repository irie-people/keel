//! What keel looks like: a made-up session, drawn as at a terminal and
//! written to stdout with its colours. `tools/look.py` makes pictures of it.
//!
//! `cargo run -p keel-tui --example look -- [WIDTH] [plain]`

use keel_core::Message;
use keel_core::context::ContextBudget;
use keel_core::event::{Event, EventKind, TurnEnd};
use keel_core::money::Usd;
use keel_core::permission::PermissionRequest;
use keel_core::provider::{ModelResponse, StopReason, Usage};
use keel_core::tool::AccessKind;
use keel_tui::approve::question_rows;
use keel_tui::theme::{Role, mark};
use keel_tui::{Console, Renderer, turn_line, welcome};
use serde_json::{Value, json};
use std::time::Duration;

/// The reply that ends what was said.
fn response(text: &str) -> ModelResponse {
    ModelResponse {
        message: Message::assistant(text),
        stop: StopReason::EndTurn,
        usage: Usage::default(),
        model: String::new(),
        provider: String::new(),
        id: None,
    }
}

fn main() {
    let mut width = 92;
    let mut color = true;
    for arg in std::env::args().skip(1) {
        match arg.parse() {
            Ok(n) => width = n,
            Err(_) => color = arg != "plain",
        }
    }
    let console = Console::recording(width, color);
    welcome(
        &console,
        "ollama/qwen4:35b-a3b",
        "garden",
        "It works on its own, and asks before it leaves this folder.",
    );
    console.writeln(&format!(
        "{} make the watering reminder friendlier, and check it still works",
        console.paint(Role::Accent, mark::PROMPT)
    ));
    let draw = Renderer::new(console.clone(), false, false).into_sink();
    let show = |kind: EventKind| draw(&Event::new(0, kind));
    let step = |name: &str, input: Value, said: &str, gave: &str, ms: u64, failed: bool| {
        show(EventKind::ToolStarted {
            call_id: "c".into(),
            name: name.into(),
            input,
            description: said.into(),
        });
        show(EventKind::ToolFinished {
            call_id: "c".into(),
            name: name.into(),
            is_error: failed,
            duration_ms: ms,
            display: Some(gave.into()),
        });
    };
    let say = |text: &str| {
        for piece in text.split_inclusive(' ') {
            show(EventKind::TextDelta { text: piece.into() });
        }
        show(EventKind::AssistantMessage {
            response: response(text),
        });
    };
    show(EventKind::TurnStarted);
    say("I'll find where the reminder is written, change its words, then run the tests.");
    let plan = |a: &str, b: &str, c: &str| {
        json!({"todos": [
            {"content": "Find the reminder", "status": a},
            {"content": "Make it friendlier", "status": b},
            {"content": "Run the tests", "status": c},
        ]})
    };
    let (done, now, later) = ("completed", "in_progress", "pending");
    step("TodoWrite", plan(done, now, later), "", "", 1, false);
    for file in ["reminder.rs", "plants.rs", "clock.rs", "main.rs"] {
        step(
            "Read",
            json!({"file_path": format!("src/{file}")}),
            "",
            "",
            1,
            false,
        );
    }
    step("Grep", json!({"pattern": "water"}), "", "", 1, false);
    let edit = json!({
        "file_path": "src/reminder.rs",
        "old_string": "    let text = \"WARNING: plant not watered\";\n",
        "new_string": "    let text = format!(\"{name} is thirsty. A glass of water?\");\n",
    });
    step("Edit", edit, "", "", 3, false);
    step(
        "Bash",
        json!({}),
        "Bash Run the tests",
        "exit 1",
        5_200,
        true,
    );
    step(
        "Bash",
        json!({}),
        "Bash Run the tests again",
        "31 passed",
        4_100,
        false,
    );
    say(
        "The reminder is **friendlier** now, and all 31 tests pass.\n\n\
         | Before | After |\n|---|---|\n\
         | WARNING: plant not watered | Fern is thirsty. A glass of water? |\n\n\
         One test looked for the old words, so I changed it too. To see it, run:\n\n\
         ```sh\ncargo run -- remind fern\n```\n\n\
         - It says the plant's own name.\n- The time it comes has *not* changed: `clock.rs` is as it was.\n",
    );
    show(EventKind::TurnEnded {
        reason: TurnEnd::Completed,
        usage: Usage::default(),
        cost: None,
        model_calls: 4,
    });
    console.writeln("");
    console.writeln(&turn_line(
        &console,
        &TurnEnd::Completed,
        Duration::from_secs(74),
        &ContextBudget::new(36_000, 131_072),
        Some(Usd::ZERO),
    ));
    console.writeln("");
    let mut request = PermissionRequest::new(
        "Bash",
        "Bash Put the new version on the phone",
        AccessKind::Execute,
        json!({
            "command": "./install.sh --device phone --release",
            "description": "Put the new version on the phone",
            "unsandboxed": true,
        }),
    );
    request.always = Some("Bash(./install.sh:*)".into());
    for row in question_rows(&request, console.measure(), color) {
        console.writeln(&row);
    }
    let ask = console.paint(Role::Needs, &format!("y, a or n {}", mark::PROMPT));
    console.write(&format!("  {ask} "));
    print!("{}", console.recorded());
}
