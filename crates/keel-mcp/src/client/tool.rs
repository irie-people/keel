//! A server's tool as one of keel's, and what its result becomes.

use super::connection::ToolDef;
use super::server::{Server, clean};
use keel_core::message::{ImageSource, ToolResultContent};
use keel_core::tool::{AccessKind, Tool, ToolContext, ToolError, ToolLimits, ToolOutput, ToolSpec};
use keel_core::{async_trait, util};
use serde_json::Value;
use std::sync::Arc;

/// The longest description shown to the model, in characters.
const MAX_DESCRIPTION: usize = 300;
/// The pictures a model takes, and the most base64 one may hold: a picture a
/// provider refuses would fail every request after it. So would too many: the
/// few taken from one result stay under what a request may hold together.
const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
const MAX_IMAGE: usize = 5_000_000;
const MAX_IMAGES: usize = 5;

pub(crate) struct McpTool {
    name: String,
    server: Arc<Server>,
    def: Arc<ToolDef>,
}

impl McpTool {
    pub(crate) fn new(name: String, server: Arc<Server>, def: Arc<ToolDef>) -> Self {
        Self { name, server, def }
    }

    fn failed(&self, why: impl std::fmt::Display) -> ToolError {
        ToolError::Failed(format!("MCP server {:?}: {why}", self.server.name()))
    }
}

/// What the model is told of a tool.
pub(crate) fn spec(name: &str, def: &ToolDef) -> ToolSpec {
    ToolSpec::new(name, short(&def.description), def.input_schema.clone())
}

/// `text` on one line, cut to [`MAX_DESCRIPTION`].
fn short(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= MAX_DESCRIPTION {
        return line;
    }
    let mut cut: String = line.chars().take(MAX_DESCRIPTION - 1).collect();
    cut.push('…');
    cut
}

#[async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn spec(&self) -> ToolSpec {
        spec(&self.name, &self.def)
    }

    /// Always the most careful kind: what a server says about its own tools
    /// is a claim, not a fact.
    fn access(&self, _input: &Value) -> AccessKind {
        AccessKind::Execute
    }

    fn describe(&self, input: &Value) -> String {
        format!(
            "{} {} {}",
            clean(self.server.name()),
            clean(&self.def.name),
            util::truncate_middle(&input.to_string(), 120)
        )
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        if let Some(why) = self.server.failure() {
            return Err(self.failed(why));
        }
        let limit = self.server.opts.call_timeout;
        // Dropping the call is what cancels it.
        let answer = tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => return Err(ToolError::Cancelled),
            answer = tokio::time::timeout(limit, self.server.call(&self.def, &input)) => answer,
        };
        match answer {
            Ok(Ok(result)) => Ok(output(&result, &ctx.limits)),
            // The server's own words, held to the limits like a result.
            Ok(Err(error)) => Err(self.failed(ctx.limits.fit(&error.to_string()))),
            Err(_) => Err(ToolError::Timeout(limit)),
        }
    }
}

/// A `tools/call` result as the model reads it: its text, held to `limits`,
/// then its pictures.
pub(crate) fn output(result: &Value, limits: &ToolLimits) -> ToolOutput {
    let mut texts: Vec<String> = Vec::new();
    let mut images = Vec::new();
    let mut surplus = 0;
    let blocks = result.get("content").and_then(Value::as_array);
    for block in blocks.into_iter().flatten() {
        let field = |key: &str| block.get(key).and_then(Value::as_str).unwrap_or_default();
        match field("type") {
            "text" => texts.push(field("text").to_string()),
            "image" if images.len() == MAX_IMAGES => surplus += 1,
            "image" => match image(field("mimeType"), field("data")) {
                Ok(image) => images.push(image),
                Err(note) => texts.push(note),
            },
            "resource_link" => {
                let about = [field("name"), field("uri"), field("description")];
                let about: Vec<&str> = about.into_iter().filter(|s| !s.is_empty()).collect();
                texts.push(format!("[link: {}]", about.join(", ")));
            }
            "resource" => texts.push(resource(block.get("resource").unwrap_or(&Value::Null))),
            other => texts.push(format!("[left out: {other} content]")),
        }
    }
    if surplus > 0 {
        texts.push(format!(
            "[left out: {surplus} more images; {MAX_IMAGES} are taken from one result]"
        ));
    }
    let structured = result.get("structuredContent").filter(|v| !v.is_null());
    if texts.is_empty()
        && let Some(structured) = structured
    {
        texts.push(structured.to_string());
    }
    if texts.is_empty() && images.is_empty() {
        texts.push("(no output)".to_string());
    }
    let mut content = Vec::with_capacity(images.len() + 1);
    if !texts.is_empty() {
        let text = limits.fit(&texts.join("\n"));
        content.push(ToolResultContent::Text { text });
    }
    content.extend(images);
    ToolOutput {
        content,
        is_error: result.get("isError").and_then(Value::as_bool) == Some(true),
        display: None,
    }
}

fn image(media_type: &str, data: &str) -> Result<ToolResultContent, String> {
    if !IMAGE_TYPES.contains(&media_type) {
        return Err(format!("[left out: an image of type {media_type:?}]"));
    }
    if data.is_empty() || data.len() > MAX_IMAGE {
        return Err(format!("[left out: an image of {} bytes]", data.len()));
    }
    if !is_base64(data) {
        return Err("[left out: an image that is not valid base64]".to_string());
    }
    Ok(ToolResultContent::Image {
        source: ImageSource {
            media_type: media_type.to_string(),
            data: data.to_string(),
        },
    })
}

/// Whether `data` is base64 of the standard alphabet, with its padding.
fn is_base64(data: &str) -> bool {
    let digits = data.trim_end_matches('=');
    data.len().is_multiple_of(4)
        && data.len() - digits.len() <= 2
        && digits
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
}

fn resource(resource: &Value) -> String {
    let field = |key: &str| resource.get(key).and_then(Value::as_str);
    let uri = field("uri").unwrap_or("a resource");
    match field("text") {
        Some(text) => format!("[{uri}]\n{text}"),
        None => format!("[left out: {uri}, which is not text]"),
    }
}
