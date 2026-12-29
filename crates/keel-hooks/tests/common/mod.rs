#![allow(dead_code)]

use keel_core::hooks::{HookCall, HookEvent, HookOutcome, HookRunner, HooksConfig};
use keel_core::{CancellationToken, PermissionMode, SessionId};
use keel_hooks::{CommandHooks, HookEnv};
use serde_json::{Map, Value, json};
use std::path::Path;
use tempfile::TempDir;

/// A table with one event and one group per `(matcher, hooks)`.
pub fn table(event: &str, groups: &[(Option<&str>, Vec<Value>)]) -> HooksConfig {
    let groups: Vec<Value> = groups
        .iter()
        .map(|(matcher, hooks)| json!({ "matcher": matcher, "hooks": hooks }))
        .collect();
    serde_json::from_value(json!({ event: groups })).unwrap()
}

pub fn cmd(command: &str) -> Value {
    json!({ "type": "command", "command": command })
}

pub struct Bed {
    pub dir: TempDir,
}

impl Bed {
    pub fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn hooks(&self, config: &HooksConfig) -> CommandHooks {
        let env = HookEnv {
            project_dir: self.path().to_path_buf(),
            shell: None,
            ..HookEnv::default()
        };
        CommandHooks::new(config, env).unwrap()
    }

    pub fn call(&self, event: HookEvent) -> HookCall {
        let mut fields = Map::new();
        fields.insert("tool_name".into(), json!("Bash"));
        fields.insert("tool_input".into(), json!({ "command": "ls" }));
        HookCall {
            event,
            session_id: SessionId::parse("session-1").unwrap(),
            cwd: self.path().to_path_buf(),
            mode: PermissionMode::AcceptEdits,
            transcript_path: Some("/home/alice/log.jsonl".into()),
            agent: None,
            subject: Some("Bash".into()),
            fields,
        }
    }

    /// Run `hooks` (no matcher) at `event`.
    pub async fn run(&self, event: HookEvent, hooks: Vec<Value>) -> HookOutcome {
        let config = table(event.as_str(), &[(None, hooks)]);
        self.hooks(&config)
            .run(self.call(event), &CancellationToken::new())
            .await
    }

    /// A command that prints `value` and exits with `code`.
    pub fn answer(&self, name: &str, value: &Value, code: i32) -> Value {
        std::fs::write(self.path().join(name), value.to_string()).unwrap();
        cmd(&format!("cat {name}; exit {code}"))
    }
}

pub fn specific(event: &str, mut body: Value) -> Value {
    body["hookEventName"] = json!(event);
    json!({ "hookSpecificOutput": body })
}
