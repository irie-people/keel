//! The five tools: what a caller is told about them, and what each does.

use super::protocol::complete;
use super::sessions::{Sessions, ToolFailure};
use futures::FutureExt;
use futures::future::BoxFuture;
use keel_core::CancellationToken;
use keel_core::rpc::RpcError;
use keel_core::tool::ToolSpec;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone, Copy)]
enum Tool {
    Launch,
    Send,
    Wait,
    Read,
    Stop,
}

impl Tool {
    const ALL: [Tool; 5] = [Tool::Launch, Tool::Send, Tool::Wait, Tool::Read, Tool::Stop];

    fn spec(self) -> ToolSpec {
        let text = json!({"type": "string"});
        let count = json!({"type": "integer"});
        let (name, description, mut properties, required): (_, _, Value, &[&str]) = match self {
            Tool::Launch => (
                "launch",
                "Start a coding agent on a task in the background.",
                json!({
                    "prompt": text, "cwd": text, "model": text,
                    "mode": {"enum": ["default", "acceptEdits", "auto", "plan"]},
                }),
                &["prompt"],
            ),
            Tool::Send => (
                "send",
                "Message a session: steers a running turn, else starts one.",
                json!({"text": text}),
                &["session_id", "text"],
            ),
            Tool::Wait => (
                "wait",
                "Wait for the turn and its answer. Default 60 s, max 600.",
                json!({"timeout_s": count}),
                &["session_id"],
            ),
            Tool::Read => (
                "read",
                "Page through a session's events.",
                json!({"after_seq": count, "limit": count}),
                &["session_id"],
            ),
            Tool::Stop => (
                "stop",
                "Cancel the running turn; close ends the session.",
                json!({"close": {"type": "boolean"}}),
                &["session_id"],
            ),
        };
        if required.contains(&"session_id") {
            properties["session_id"] = text;
        }
        ToolSpec::new(
            name,
            description,
            json!({"type": "object", "properties": properties, "required": required}),
        )
    }
}

/// The tools as `tools/list` gives them, always in the same order.
pub(super) fn list() -> Vec<Value> {
    Tool::ALL
        .iter()
        .map(|tool| {
            let spec = tool.spec();
            json!({
                "name": spec.name,
                "description": spec.description,
                "inputSchema": spec.input_schema,
            })
        })
        .collect()
}

/// One `tools/call`, ready to run.
pub(super) struct Call {
    tool: Tool,
    arguments: Value,
    /// Set for a modern caller, whose results name the server.
    server: Option<Value>,
}

impl Call {
    pub(super) fn new(
        name: &str,
        arguments: Value,
        server: Option<Value>,
    ) -> Result<Self, RpcError> {
        let tool = Tool::ALL
            .into_iter()
            .find(|tool| tool.spec().name == name)
            .ok_or_else(|| RpcError::invalid_params(format!("unknown tool: {name}")))?;
        Ok(Self {
            tool,
            arguments,
            server,
        })
    }

    /// Do what has to happen in the order the calls came, and give back the
    /// rest: the answer, or `None` when the caller gave up on a `wait`.
    pub(super) fn start(
        self,
        sessions: &Arc<Sessions>,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Option<Result<Value, RpcError>>> {
        let arguments = self.arguments;
        let answer = match self.tool {
            Tool::Launch => sessions.launch(parse(arguments)),
            Tool::Send => sessions.send(parse(arguments)),
            Tool::Wait => sessions.wait(parse(arguments), cancel),
            Tool::Read => sessions.read(parse(arguments)),
            Tool::Stop => sessions.stop(parse(arguments)),
        };
        let server = self.server;
        async move {
            let (text, is_error) = match answer.await? {
                Ok(value) => (value.to_string(), false),
                Err(error) => (error.to_string(), true),
            };
            let result = json!({
                "content": [{"type": "text", "text": text}],
                "isError": is_error,
            });
            Some(Ok(complete(result, server.as_ref())))
        }
        .boxed()
    }
}

/// A tool's arguments. What is wrong with them is for the calling model to
/// read and put right, so it is a failed call and not a protocol error.
fn parse<T: DeserializeOwned>(arguments: Value) -> Result<T, ToolFailure> {
    T::deserialize(arguments).map_err(|e| ToolFailure::Arguments(e.to_string()))
}
