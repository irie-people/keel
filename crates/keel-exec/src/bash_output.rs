//! The `BashOutput` tool: what a background command printed since the last
//! read, and how to stop it.

use crate::bash::spill;
use crate::output::{self, Exit};
use crate::shells::{End, KEEP, Shells};
use keel_core::{AccessKind, Tool, ToolContext, ToolError, ToolOutput, ToolSpec, async_trait};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

/// Reads and stops the background commands `Bash` started.
pub struct BashOutputTool {
    shells: Shells,
    spill_dir: Option<PathBuf>,
}

impl BashOutputTool {
    /// Over the commands in `shells`; output too long for the model is also
    /// written whole under `spill_dir`, since a read is not repeated.
    pub fn new(shells: Shells, spill_dir: Option<PathBuf>) -> Self {
        Self { shells, spill_dir }
    }
}

#[derive(Deserialize)]
struct Input {
    id: String,
    #[serde(default)]
    kill: bool,
}

#[async_trait]
impl Tool for BashOutputTool {
    fn name(&self) -> &str {
        "BashOutput"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "BashOutput",
            "New output and state of a background command.",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "kill": { "type": "boolean", "description": "Stop it." }
                },
                "required": ["id"]
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Read
    }

    /// Reading a running command again is how it is waited for.
    fn polls(&self, _input: &Value) -> bool {
        true
    }

    fn describe(&self, input: &Value) -> String {
        let id = input.get("id").and_then(Value::as_str).unwrap_or("");
        let kill = input.get("kill") == Some(&json!(true));
        format!("BashOutput {id}{}", if kill { " (stop)" } else { "" })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let input: Input =
            serde_json::from_value(input).map_err(|e| ToolError::InvalidInput(e.to_string()))?;
        let job = self.shells.get(&input.id)?;
        if input.kill {
            job.kill();
            tokio::select! {
                () = job.ended() => {}
                () = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
            }
        }
        let read = job.read();

        let mut text = String::new();
        if read.dropped > 0 {
            text.push_str(&format!(
                "[{} bytes dropped: unread output is held to {} KiB, and only the newest ended commands keep theirs]\n",
                read.dropped,
                KEEP / 1024
            ));
        }
        let new = read.text.trim_end_matches('\n');
        text.push_str(if new.is_empty() {
            "(no new output)"
        } else {
            new
        });
        let status = match &read.end {
            Some(end) => end.words(),
            None => format!("running for {} s", read.elapsed.as_secs()),
        };
        text.push_str(&format!("\n[{status}]"));

        let failed = matches!(&read.end, Some(End::Exited(e)) if *e != Exit::Code(0));
        let hint = job
            .sandbox
            .as_ref()
            .filter(|_| failed)
            .and_then(|s| s.hint(&text));
        let max = ctx.limits.max_output_bytes;
        // 0 is no limit.
        if max > 0 && text.len() > max {
            let whole = spill(self.spill_dir.as_deref(), &ctx.call_id, &text).await;
            text = output::cut(&text, max, whole.as_deref());
        }
        if let Some(hint) = hint {
            text.push_str(hint);
        }
        Ok(ToolOutput::text(text).with_display(status))
    }
}
