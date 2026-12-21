//! The `TodoWrite` tool: the model's own checklist for a task.

use keel_core::tool::{
    AccessKind, TodoItem, TodoStatus, Tool, ToolContext, ToolError, ToolOutput, ToolSpec,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Mutex, PoisonError};

/// The tool the model keeps its todo list with. Each call replaces the whole
/// list; the terminal reads it back with [`TodoWriteTool::todos`].
#[derive(Debug, Default)]
pub struct TodoWriteTool {
    todos: Mutex<Vec<TodoItem>>,
}

#[derive(Deserialize)]
struct Input {
    todos: Vec<TodoItem>,
}

impl TodoWriteTool {
    /// A tool with an empty list.
    pub fn new() -> Self {
        Self::default()
    }

    /// The list as the model last wrote it.
    pub fn todos(&self) -> Vec<TodoItem> {
        self.todos
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The list as a checklist for the terminal.
fn checklist(todos: &[TodoItem]) -> String {
    todos
        .iter()
        .map(|t| {
            let mark = match t.status {
                TodoStatus::Completed => "[x]",
                TodoStatus::InProgress => "[~]",
                TodoStatus::Pending => "[ ]",
            };
            format!("{mark} {}", t.content)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[keel_core::async_trait]
impl Tool for TodoWriteTool {
    fn name(&self) -> &str {
        "TodoWrite"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "TodoWrite",
            "Replace your todo list for the current task with the list given. Use it for \
             work of three or more steps: write the steps down at the start, mark one \
             in_progress before you begin it, and mark it completed as soon as it is \
             done. Send the whole list each time; items left out are dropped.",
            json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "description": "The whole list, in order.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": {
                                    "type": "string",
                                    "description": "What to do, as an instruction: \"Run the tests\"."
                                },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed"]
                                },
                                "activeForm": {
                                    "type": "string",
                                    "description": "The same step while it runs: \"Running the tests\"."
                                }
                            },
                            "required": ["content", "status", "activeForm"]
                        }
                    }
                },
                "required": ["todos"]
            }),
        )
    }

    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Read
    }

    fn describe(&self, input: &Value) -> String {
        let n = input
            .get("todos")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        format!("TodoWrite {n} items")
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let Input { todos } =
            serde_json::from_value(input).map_err(|e| ToolError::InvalidInput(e.to_string()))?;
        let done = todos
            .iter()
            .filter(|t| t.status == TodoStatus::Completed)
            .count();
        let running = todos
            .iter()
            .filter(|t| t.status == TodoStatus::InProgress)
            .count();
        let summary = format!("{} todos: {done} done, {running} in progress", todos.len());
        let display = checklist(&todos);
        *self.todos.lock().unwrap_or_else(PoisonError::into_inner) = todos;
        Ok(ToolOutput::text(summary).with_display(display))
    }
}
