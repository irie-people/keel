//! Tool calls a model wrote as text.
//!
//! Some local models, or the chat templates they are served with, answer with
//! the JSON or the tags of a tool call in place of a call. [`TextCalls`] wraps
//! any [`Provider`] and turns such a reply into the call it stands for, so the
//! loop, its permission rules and its hooks see a call like any other.
//!
//! It is strict on purpose: the reply must be nothing but calls, each to a tool
//! the request offered. Prose around a call leaves the reply as it came, so a
//! file the model quotes, or explains, never runs.

use crate::ollama::IdGen;
use async_stream::stream;
use async_trait::async_trait;
use futures::StreamExt;
use keel_core::provider::ResponseStream;
use keel_core::tool::{INVALID_INPUT_KEY, ToolSpec};
use keel_core::{
    CancellationToken, ContentBlock, ModelInfo, ModelRequest, ModelResponse, Provider,
    ProviderError, StopReason, StreamEvent,
};
use serde_json::{Map, Value, json};
use std::sync::Arc;

const CALL: &str = "<tool_call>";
const CALL_END: &str = "</tool_call>";
const FUNCTION: &str = "<function=";
const FUNCTION_END: &str = "</function>";
const PARAMETER: &str = "<parameter=";
const PARAMETER_END: &str = "</parameter>";
const FENCE: &str = "```";

/// The keys a call's object may start with, and so the only ones worth
/// holding a reply back for.
const KEYS: &[&str] = &[
    "name",
    "tool",
    "function",
    "arguments",
    "parameters",
    "input",
    "args",
    "type",
    "id",
    "index",
    "tool_calls",
];
const ARGUMENT_KEYS: &[&str] = &["arguments", "parameters", "input", "args"];

/// One call read from text.
#[derive(Clone, Debug, PartialEq)]
pub struct TextCall {
    /// The tool's name as the request spelled it.
    pub name: String,
    pub input: Value,
}

/// Read `text` as tool calls. `None` unless all of it is calls to `tools`.
///
/// Understood: a JSON object with a name and its arguments, bare, in a list, in
/// a code fence or in `<tool_call>` tags; OpenAI's `{"function": {...}}` and
/// `{"tool_calls": [...]}`; and `<function=NAME><parameter=KEY>` tags.
pub fn parse_calls(text: &str, tools: &[ToolSpec]) -> Option<Vec<TextCall>> {
    let mut rest = unfence(text.trim())?;
    let mut calls = Vec::new();
    while !rest.is_empty() {
        rest = if let Some(inner) = rest.strip_prefix(CALL) {
            let after = one(inner.trim_start(), tools, &mut calls)?.trim_start();
            match after.strip_prefix(CALL_END) {
                Some(after) => after,
                // The closing tag is often the model's stop token.
                None if after.is_empty() => after,
                None => return None,
            }
        } else {
            one(rest, tools, &mut calls)?
        }
        .trim_start();
    }
    (!calls.is_empty()).then_some(calls)
}

/// The body of a reply that is one code fence, or the reply itself.
fn unfence(text: &str) -> Option<&str> {
    let Some(fenced) = text.strip_prefix(FENCE) else {
        return Some(text);
    };
    let (_language, body) = fenced.split_once('\n')?;
    Some(body.trim_end().strip_suffix(FENCE)?.trim())
}

/// Read one JSON value or one `<function=` element; returns what follows it.
fn one<'a>(text: &'a str, tools: &[ToolSpec], calls: &mut Vec<TextCall>) -> Option<&'a str> {
    if text.starts_with(FUNCTION) {
        return function_element(text, tools, calls);
    }
    if !text.starts_with(['{', '[']) {
        return None;
    }
    let mut values = serde_json::Deserializer::from_str(text).into_iter::<Value>();
    let value = values.next()?.ok()?;
    let end = values.byte_offset();
    json_calls(&value, tools, calls)?;
    text.get(end..)
}

fn json_calls(value: &Value, tools: &[ToolSpec], calls: &mut Vec<TextCall>) -> Option<()> {
    let object = match value {
        Value::Array(items) if !items.is_empty() => {
            return items.iter().try_for_each(|v| json_calls(v, tools, calls));
        }
        Value::Object(object) => object,
        _ => return None,
    };
    if let Some(list @ Value::Array(_)) = object.get("tool_calls") {
        return (object.len() == 1).then(|| json_calls(list, tools, calls))?;
    }
    if let Some(inner @ Value::Object(_)) = object.get("function") {
        let known = |k: &String| matches!(k.as_str(), "function" | "type" | "id" | "index");
        return object
            .keys()
            .all(known)
            .then(|| json_calls(inner, tools, calls))?;
    }
    let (mut name, mut input) = (None, None);
    for (key, v) in object {
        match key.as_str() {
            "name" | "tool" | "function" if name.is_none() => name = Some(v.as_str()?),
            k if ARGUMENT_KEYS.contains(&k) && input.is_none() => input = Some(arguments(v)?),
            "type" | "id" | "index" => {}
            _ => return None,
        }
    }
    calls.push(TextCall {
        name: tool_named(name?, tools)?.name.clone(),
        input: input?,
    });
    Some(())
}

/// The arguments: an object, or an object written as a JSON string.
fn arguments(v: &Value) -> Option<Value> {
    match v {
        Value::Object(_) => Some(v.clone()),
        Value::String(s) => Some(match serde_json::from_str::<Value>(s) {
            Ok(v @ Value::Object(_)) => v,
            // The loop answers this with an error the model can act on.
            _ => json!({ INVALID_INPUT_KEY: s }),
        }),
        _ => None,
    }
}

/// The tool called `name`: exactly, else ignoring case when only one fits.
fn tool_named<'a>(name: &str, tools: &'a [ToolSpec]) -> Option<&'a ToolSpec> {
    if let Some(tool) = tools.iter().find(|t| t.name == name) {
        return Some(tool);
    }
    let mut alike = tools.iter().filter(|t| t.name.eq_ignore_ascii_case(name));
    let tool = alike.next()?;
    alike.next().is_none().then_some(tool)
}

fn function_element<'a>(
    text: &'a str,
    tools: &[ToolSpec],
    calls: &mut Vec<TextCall>,
) -> Option<&'a str> {
    let (name, mut rest) = text.strip_prefix(FUNCTION)?.split_once('>')?;
    let tool = tool_named(name.trim(), tools)?;
    let mut input = Map::new();
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix(FUNCTION_END) {
            rest = after;
            break;
        }
        let (key, after) = rest.strip_prefix(PARAMETER)?.split_once('>')?;
        let (raw, after) = after.split_once(PARAMETER_END)?;
        let raw = raw.strip_prefix('\n').unwrap_or(raw);
        let raw = raw.strip_suffix('\n').unwrap_or(raw);
        let key = key.trim();
        input.insert(key.to_string(), typed(raw, key, tool));
        rest = after;
    }
    calls.push(TextCall {
        name: tool.name.clone(),
        input: Value::Object(input),
    });
    Some(rest)
}

/// A tag's text as the type the tool's schema gives `key`; text when the schema
/// says text, says nothing, or the text does not read as that type.
fn typed(raw: &str, key: &str, tool: &ToolSpec) -> Value {
    let kind = &tool.input_schema["properties"][key]["type"];
    let text = || Value::String(raw.to_string());
    if kind.is_null() || kind == "string" {
        return text();
    }
    let trimmed = raw.trim();
    // Python's spelling, which some templates use.
    match trimmed {
        "True" if kind == "boolean" => return Value::Bool(true),
        "False" if kind == "boolean" => return Value::Bool(false),
        _ => {}
    }
    serde_json::from_str(trimmed).unwrap_or_else(|_| text())
}

/// Whether a reply that begins with `text` could still turn out to be calls.
/// Once this says no, the reply streams as it arrives.
fn could_be_calls(text: &str) -> bool {
    let mut text = text.trim_start();
    if let Some(fenced) = text.strip_prefix(FENCE) {
        match fenced.split_once('\n') {
            Some((_, body)) => text = body.trim_start(),
            None => return fenced.len() < 20,
        }
    }
    let begins = |tag: &str| tag.starts_with(text) || text.starts_with(tag);
    if text.is_empty() || begins(CALL) || begins(FUNCTION) || begins(FENCE) {
        return true;
    }
    let text = text.trim_start_matches(|c: char| c == '[' || c.is_whitespace());
    if text.is_empty() {
        return true;
    }
    let Some(object) = text.strip_prefix('{').map(str::trim_start) else {
        return false;
    };
    if object.is_empty() {
        return true;
    }
    let Some(key) = object.strip_prefix('"') else {
        return false;
    };
    match key.split_once('"') {
        Some((key, _)) => KEYS.contains(&key),
        None => KEYS.iter().any(|k| k.starts_with(key)),
    }
}

/// Holds back the text of one reply while it could be calls.
struct Watch {
    tools: Vec<ToolSpec>,
    ids: Arc<IdGen>,
    text: String,
    held: Vec<StreamEvent>,
    /// The reply is plainly not a call: everything passes.
    open: bool,
    next_index: usize,
}

impl Watch {
    fn new(tools: Vec<ToolSpec>, ids: Arc<IdGen>) -> Self {
        Self {
            open: tools.is_empty(),
            tools,
            ids,
            text: String::new(),
            held: Vec::new(),
            next_index: 0,
        }
    }

    fn release(&mut self) -> Vec<StreamEvent> {
        self.open = true;
        std::mem::take(&mut self.held)
    }

    fn event(&mut self, event: StreamEvent) -> Vec<StreamEvent> {
        if self.open {
            return vec![event];
        }
        match &event {
            StreamEvent::TextDelta { text, .. } => {
                self.text.push_str(text);
                self.held.push(event);
                if could_be_calls(&self.text) {
                    Vec::new()
                } else {
                    self.release()
                }
            }
            StreamEvent::BlockStop { index } if self.holds(*index) => {
                self.held.push(event);
                Vec::new()
            }
            StreamEvent::ToolUseStart { .. } => {
                let mut out = self.release();
                out.push(event);
                out
            }
            StreamEvent::ThinkingDelta { index, .. } => {
                self.next_index = self.next_index.max(index + 1);
                vec![event]
            }
            StreamEvent::Completed(_) => {
                let StreamEvent::Completed(response) = event else {
                    return Vec::new();
                };
                self.complete(response)
            }
            _ => vec![event],
        }
    }

    fn holds(&self, index: usize) -> bool {
        self.held
            .iter()
            .any(|e| matches!(e, StreamEvent::TextDelta { index: i, .. } if *i == index))
    }

    fn complete(&mut self, mut response: ModelResponse) -> Vec<StreamEvent> {
        let Some(calls) = self.calls_in(&response) else {
            let mut out = self.release();
            out.push(StreamEvent::Completed(response));
            return out;
        };
        tracing::debug!(
            model = %response.model,
            calls = calls.len(),
            "read tool calls from a reply's text"
        );
        self.held.clear();
        self.open = true;
        let mut out = Vec::new();
        let content = &mut response.message.content;
        content.retain(|b| b.as_text().is_none());
        for TextCall { name, input } in calls {
            let index = self.next_index;
            self.next_index += 1;
            let id = self.ids.next_id();
            out.push(StreamEvent::ToolUseStart {
                index,
                id: id.clone(),
                name: name.clone(),
            });
            out.push(StreamEvent::ToolInputDelta {
                index,
                partial_json: input.to_string(),
            });
            out.push(StreamEvent::BlockStop { index });
            content.push(ContentBlock::ToolUse { id, name, input });
        }
        response.stop = StopReason::ToolUse;
        out.push(StreamEvent::Completed(response));
        out
    }

    /// The calls a finished reply stands for: none when it made real calls or
    /// was cut short.
    fn calls_in(&self, response: &ModelResponse) -> Option<Vec<TextCall>> {
        let ended = matches!(
            response.stop,
            StopReason::EndTurn | StopReason::StopSequence
        );
        if !ended || response.message.tool_uses().next().is_some() {
            return None;
        }
        let text: Vec<&str> = response
            .message
            .content
            .iter()
            .filter_map(ContentBlock::as_text)
            .collect();
        parse_calls(&text.join("\n"), &self.tools)
    }
}

/// A provider whose replies have their written-out tool calls made real.
pub struct TextCalls {
    inner: Arc<dyn Provider>,
    ids: Arc<IdGen>,
}

impl TextCalls {
    pub fn new(inner: Arc<dyn Provider>) -> Self {
        Self {
            inner,
            ids: Arc::new(IdGen::new().with_prefix("text")),
        }
    }
}

#[async_trait]
impl Provider for TextCalls {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn model_info(&self, model: &str) -> Option<ModelInfo> {
        self.inner.model_info(model)
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.inner.list_models().await
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ResponseStream, ProviderError> {
        let mut watch = Watch::new(request.tools.clone(), Arc::clone(&self.ids));
        let mut events = self.inner.stream(request, cancel).await?;
        Ok(Box::pin(stream! {
            while let Some(event) = events.next().await {
                match event {
                    Ok(event) => {
                        for event in watch.event(event) {
                            yield Ok(event);
                        }
                    }
                    Err(e) => {
                        for event in watch.release() {
                            yield Ok(event);
                        }
                        yield Err(e);
                    }
                }
            }
        }))
    }

    async fn count_tokens(&self, request: &ModelRequest) -> Result<Option<u64>, ProviderError> {
        self.inner.count_tokens(request).await
    }
}

#[cfg(test)]
mod tests;
