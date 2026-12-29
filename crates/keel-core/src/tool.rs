//! Tools: what the model can call, how a call runs and what comes back.
//!
//! A tool is a name, a JSON Schema for its input and an async `call`. Tools
//! never see a provider or the terminal: they get a [`ToolContext`] and give
//! back a [`ToolOutput`] (or a [`ToolError`], which the loop turns into an
//! error result the model can read). Tool names follow Claude Code's (`Read`,
//! `Edit`, `Bash`) so permission rules and hook matchers written for it work.

use crate::CancellationToken;
use crate::ids::SessionId;
use crate::inbox::Inbox;
use crate::message::ToolResultContent;
use crate::permission::PermissionMode;
use crate::util;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// What the model sees of a tool: its name, what it does and the JSON Schema
/// of its input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// A JSON Schema object: `{"type": "object", "properties": {...}}`.
    pub input_schema: Value,
}

impl ToolSpec {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
        }
    }
}

/// What a call does to the world. The permission mode decides which kinds run
/// without asking (see [`crate::permission::decide`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessKind {
    /// Reads files or state; changes nothing.
    Read,
    /// Writes files under the project.
    Write,
    /// Runs a command or reaches the network: anything could happen.
    Execute,
}

/// Something the model can call.
#[async_trait]
pub trait Tool: Send + Sync {
    /// The name the model calls it by. Must match `spec().name`.
    fn name(&self) -> &str;

    /// The spec sent to the model.
    fn spec(&self) -> ToolSpec;

    /// What this particular call does, judged from its input.
    fn access(&self, input: &Value) -> AccessKind;

    /// One line for the terminal and the permission prompt, such as
    /// `Read src/main.rs` or `Bash cargo test`. The default shows the input.
    fn describe(&self, input: &Value) -> String {
        let compact = serde_json::to_string(input).unwrap_or_default();
        format!("{} {}", self.name(), util::truncate_middle(&compact, 120))
    }

    /// The files this call touches, absolute (resolve relative ones against
    /// `cwd`), for permission decisions: `acceptEdits` runs writes inside the
    /// working directory unasked and asks for others. Empty when the call
    /// names no file.
    fn paths(&self, _input: &Value, _cwd: &Path) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Whether this call runs in a sandbox that holds its writes and its
    /// network, so a policy may let it run without asking.
    fn contained(&self, _input: &Value) -> bool {
        false
    }

    /// Whether this call may change files of the work tree, so that the loop
    /// takes a checkpoint before it. Every call that is not a read, unless
    /// the tool knows better: one that starts an agent is a read for the
    /// rules, and the agent may still edit.
    fn changes_files(&self, input: &Value) -> bool {
        !matches!(self.access(input), AccessKind::Read)
    }

    /// Whether making this call again with the same input is ordinary work,
    /// as for a tool that reads what a running command has printed so far.
    /// The loop's guard against a model that repeats itself leaves such
    /// calls out of its count.
    fn polls(&self, _input: &Value) -> bool {
        false
    }

    /// Run the call. Cancelling `ctx.cancel` must end it promptly with
    /// `Err(ToolError::Cancelled)`.
    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError>;
}

/// The key a provider puts in a tool input whose JSON could not be parsed
/// (`{"__keel_invalid_input": "<the raw text>"}`), so the loop answers with an
/// error result instead of running the tool. [`validate_input`] rejects it.
pub const INVALID_INPUT_KEY: &str = "__keel_invalid_input";

/// Check `input` against the parts of JSON Schema a tool spec uses: the
/// invalid-input marker, that it is an object, the `required` keys, and the
/// `type` of each declared property (`string`, `integer`, `number`,
/// `boolean`, `array`, `object`, `null`, or a list of those). Anything the
/// schema does not say is allowed, so a streamed input that was cut short
/// fails here rather than inside the tool.
pub fn validate_input(schema: &Value, input: &Value) -> Result<(), String> {
    if let Some(raw) = input.get(INVALID_INPUT_KEY) {
        let raw = raw
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| raw.to_string());
        return Err(format!(
            "the tool input was not valid JSON: {}",
            util::truncate_middle(&raw, 200)
        ));
    }
    let Some(fields) = input.as_object() else {
        return Err("the tool input must be a JSON object".to_string());
    };
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for key in required.iter().filter_map(Value::as_str) {
            if !fields.contains_key(key) {
                return Err(format!("missing required field {key:?}"));
            }
        }
    }
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (key, prop) in props {
            let Some(value) = fields.get(key) else {
                continue;
            };
            let names: Vec<&str> = match prop.get("type") {
                Some(Value::String(t)) => vec![t.as_str()],
                Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect(),
                _ => continue,
            };
            if !names.iter().any(|t| type_matches(t, value)) {
                return Err(format!(
                    "field {key:?} should be {}, not {}",
                    names.join(" or "),
                    type_name(value)
                ));
            }
        }
    }
    Ok(())
}

fn type_matches(expected: &str, value: &Value) -> bool {
    match expected {
        "string" => value.is_string(),
        "integer" => {
            value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|f| f.fract() == 0.0)
        }
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// What a tool call runs with.
#[derive(Clone)]
pub struct ToolContext {
    pub session_id: SessionId,
    /// The `tool_use` block's id.
    pub call_id: String,
    /// Relative paths in tool inputs resolve against this directory.
    pub cwd: PathBuf,
    pub cancel: CancellationToken,
    pub files: Arc<dyn FileTracker>,
    pub limits: ToolLimits,
    pub progress: ProgressSink,
    /// Files a search must leave out of what it finds.
    pub guard: Arc<dyn PathGuard>,
    /// Where a tool leaves news for the model that comes after its result,
    /// such as a background command that ended.
    pub inbox: Inbox,
    /// The session's permission mode when the call started.
    pub mode: PermissionMode,
}

/// Which files the tools may show. The gate refuses a call that names a closed
/// file; this keeps a search of the folder above from finding one.
pub trait PathGuard: Send + Sync {
    fn readable(&self, path: &Path) -> bool;
}

/// Closes nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpenGuard;

impl PathGuard for OpenGuard {
    fn readable(&self, _path: &Path) -> bool {
        true
    }
}

impl ToolContext {
    /// A path from a tool input, absolute against `cwd` with `~` expanded.
    pub fn resolve(&self, path: &str) -> PathBuf {
        util::absolute(&self.cwd, path)
    }
}

impl fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolContext")
            .field("session_id", &self.session_id)
            .field("call_id", &self.call_id)
            .field("cwd", &self.cwd)
            .field("limits", &self.limits)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

/// What a tool gives back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// What the model reads.
    pub content: Vec<ToolResultContent>,
    #[serde(default)]
    pub is_error: bool,
    /// A short line for the terminal (`12 lines`, `exit 1`); the model never sees it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
}

impl ToolOutput {
    /// A successful text result.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolResultContent::Text { text: text.into() }],
            is_error: false,
            display: None,
        }
    }

    /// A failed result whose text tells the model what went wrong.
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolResultContent::Text { text: text.into() }],
            is_error: true,
            display: None,
        }
    }

    pub fn with_display(mut self, display: impl Into<String>) -> Self {
        self.display = Some(display.into());
        self
    }

    /// The text blocks joined with newlines.
    pub fn text_content(&self) -> String {
        let mut out = String::new();
        for c in &self.content {
            if let ToolResultContent::Text { text } = c {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(text);
            }
        }
        out
    }
}

/// Why a tool call failed. The loop sends the message to the model as an
/// error result; the kinds let the terminal and the log tell them apart.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ToolError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("timed out after {}s", .0.as_secs())]
    Timeout(Duration),
    #[error("cancelled")]
    Cancelled,
    #[error("i/o error: {0}")]
    Io(String),
    #[error("{0}")]
    Failed(String),
}

impl ToolError {
    /// The error as a result the model can read.
    pub fn into_output(self) -> ToolOutput {
        ToolOutput::error(self.to_string())
    }
}

impl From<std::io::Error> for ToolError {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::NotFound => ToolError::NotFound(e.to_string()),
            std::io::ErrorKind::PermissionDenied => ToolError::PermissionDenied(e.to_string()),
            _ => ToolError::Io(e.to_string()),
        }
    }
}

/// How much a tool may give back and how long it may run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolLimits {
    /// Output over this many bytes keeps its head and tail.
    pub max_output_bytes: usize,
    /// Output over this many lines keeps its head and tail.
    pub max_lines: usize,
    /// A line over this many characters is cut.
    pub max_line_chars: usize,
    /// For a call that names no timeout.
    pub default_timeout: Duration,
    /// The longest timeout a call may ask for.
    pub max_timeout: Duration,
}

impl Default for ToolLimits {
    fn default() -> Self {
        Self {
            max_output_bytes: 30_000,
            max_lines: 2_000,
            max_line_chars: 2_000,
            default_timeout: Duration::from_secs(120),
            max_timeout: Duration::from_secs(600),
        }
    }
}

impl ToolLimits {
    /// The timeout a call gets: what it asked for, clamped to `max_timeout`,
    /// or `default_timeout` when it asked for none.
    pub fn timeout(&self, requested: Option<Duration>) -> Duration {
        match requested {
            Some(d) if d > self.max_timeout => self.max_timeout,
            Some(d) if d.is_zero() => self.default_timeout,
            Some(d) => d,
            None => self.default_timeout,
        }
    }

    /// Fit `text` to these limits. Long lines are cut with a note; too many
    /// lines or bytes keep the head and the tail around an elision line that
    /// says how much was left out. Text within the limits is unchanged.
    pub fn fit(&self, text: &str) -> String {
        let mut lines: Vec<String> = text
            .split('\n')
            .map(|line| cut_line(line, self.max_line_chars))
            .collect();
        let total_lines = lines.len();
        if total_lines > self.max_lines && self.max_lines > 0 {
            let head = (self.max_lines * 2).div_ceil(3);
            let tail = self.max_lines.saturating_sub(head);
            let left_out = total_lines - head - tail;
            let mut kept = Vec::with_capacity(self.max_lines + 1);
            kept.extend(lines.iter().take(head).cloned());
            kept.push(format!("… [{left_out} lines left out] …"));
            kept.extend(lines.iter().skip(total_lines - tail).cloned());
            lines = kept;
        }
        let joined = lines.join("\n");
        if joined.len() <= self.max_output_bytes || self.max_output_bytes == 0 {
            return joined;
        }
        let head_bytes = (self.max_output_bytes * 2).div_ceil(3);
        let tail_bytes = self.max_output_bytes.saturating_sub(head_bytes);
        let head_end = char_floor(&joined, head_bytes);
        let tail_start = char_ceil(&joined, joined.len().saturating_sub(tail_bytes));
        let left_out = tail_start.saturating_sub(head_end);
        format!(
            "{}\n… [{} bytes left out] …\n{}",
            &joined[..head_end],
            left_out,
            &joined[tail_start..]
        )
    }
}

fn cut_line(line: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return line.to_string();
    }
    let count = line.chars().count();
    if count <= max_chars {
        return line.to_string();
    }
    let kept: String = line.chars().take(max_chars).collect();
    format!("{kept}… [{} more chars]", count - max_chars)
}

/// The largest char boundary at or below `i`.
fn char_floor(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The smallest char boundary at or above `i`.
fn char_ceil(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// A file's state when a tool last read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSnapshot {
    /// Modification time in nanoseconds since the Unix epoch (0 when unknown).
    pub mtime_ns: u128,
    pub len: u64,
}

impl FileSnapshot {
    /// The file's current state.
    pub fn of(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Ok(Self {
            mtime_ns,
            len: meta.len(),
        })
    }
}

/// Remembers which files the model read, so `Edit` and `Write` can refuse a
/// file it never read or one that changed since.
pub trait FileTracker: Send + Sync {
    fn record_read(&self, path: &Path, snapshot: FileSnapshot);

    fn last_read(&self, path: &Path) -> Option<FileSnapshot>;

    /// Forget a file (after a tool wrote it, it records the new state instead).
    fn forget(&self, path: &Path);

    /// `Ok` when the model read `path` and it is unchanged since. The errors
    /// tell the model what to do next.
    fn check_before_edit(&self, path: &Path) -> Result<(), ToolError> {
        let Some(seen) = self.last_read(path) else {
            return Err(ToolError::Failed(format!(
                "{} has not been read in this session: read it before editing it",
                path.display()
            )));
        };
        let now = FileSnapshot::of(path)?;
        if now != seen {
            return Err(ToolError::Failed(format!(
                "{} changed since it was read: read it again before editing it",
                path.display()
            )));
        }
        Ok(())
    }
}

/// A [`FileTracker`] in memory, for one session.
#[derive(Debug, Default)]
pub struct InMemoryFileTracker {
    seen: Mutex<BTreeMap<PathBuf, FileSnapshot>>,
}

impl InMemoryFileTracker {
    pub fn new() -> Self {
        Self::default()
    }
}

impl FileTracker for InMemoryFileTracker {
    fn record_read(&self, path: &Path, snapshot: FileSnapshot) {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_path_buf(), snapshot);
    }

    fn last_read(&self, path: &Path) -> Option<FileSnapshot> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            .copied()
    }

    fn forget(&self, path: &Path) {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(path);
    }
}

/// Where a running tool reports progress lines (a long command's output as it
/// comes). The terminal shows them; they are never persisted.
#[derive(Clone)]
pub struct ProgressSink(Arc<dyn Fn(&str) + Send + Sync>);

impl ProgressSink {
    pub fn new(f: impl Fn(&str) + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    /// Drops every line.
    pub fn noop() -> Self {
        Self::new(|_| {})
    }

    pub fn report(&self, line: &str) {
        (self.0)(line);
    }
}

impl fmt::Debug for ProgressSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgressSink")
    }
}

/// A to-do the model keeps for itself (the `TodoWrite` tool).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
    /// The item in progress form, e.g. "Running the tests".
    #[serde(rename = "activeForm", default)]
    pub active_form: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

/// Tools the model is not shown up front: an MCP server may offer hundreds,
/// and listing them all would cost every request their schemas. The model
/// searches a source with [`FIND_TOOL`] and calls what it finds with
/// [`CALL_TOOL`], so the request's own tool list never changes in a session.
#[async_trait]
pub trait ToolSource: Send + Sync {
    /// A short name for messages (`mcp`).
    fn name(&self) -> &str;

    /// The specs that best match `query`, at most `limit`, best first. An
    /// empty query lists what there is.
    async fn find(&self, query: &str, limit: usize) -> Vec<ToolSpec>;

    /// The tool of exactly that name.
    async fn get(&self, name: &str) -> Option<Arc<dyn Tool>>;
}

/// The tool that searches the registry's sources. Input: `{query, limit?}`.
pub const FIND_TOOL: &str = "FindTool";

/// The tool that calls a tool found with [`FIND_TOOL`]. Input:
/// `{name, input}`. The loop never runs it as itself: [`ToolRegistry::resolve`]
/// turns the call into the tool it names before any rule or hook sees it.
pub const CALL_TOOL: &str = "CallTool";

/// The tools of a session, by name. A `BTreeMap`, so the specs sent to the
/// model are in the same order every call and the prompt cache holds.
#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    sources: Vec<Arc<dyn ToolSource>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a tool; a tool of the same name is replaced.
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn remove(&mut self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.remove(name)
    }

    /// The specs, in name order.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.values().map(|t| t.spec()).collect()
    }

    pub fn names(&self) -> Vec<&str> {
        self.tools.keys().map(String::as_str).collect()
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Add a source of tools that are found on demand.
    pub fn add_source(&mut self, source: Arc<dyn ToolSource>) {
        self.sources.push(source);
    }

    pub fn sources(&self) -> &[Arc<dyn ToolSource>] {
        &self.sources
    }

    /// The tool a call really means, and its input: a registered tool, else
    /// one a source has. A [`CALL_TOOL`] call is unwrapped to the tool it
    /// names, so rules, hooks and the log see `mcp__server__tool` and never
    /// the wrapper. It may not name itself or [`FIND_TOOL`].
    pub async fn resolve(
        &self,
        name: &str,
        input: Value,
    ) -> Result<(Arc<dyn Tool>, Value), ToolError> {
        if name != CALL_TOOL {
            let tool = self.lookup(name).await?;
            return Ok((tool, input));
        }
        if let Some(raw) = input.get(INVALID_INPUT_KEY) {
            return Err(ToolError::InvalidInput(format!(
                "the tool input was not valid JSON: {}",
                util::truncate_middle(&raw.to_string(), 200)
            )));
        }
        let Some(inner) = input.get("name").and_then(Value::as_str) else {
            return Err(ToolError::InvalidInput(format!(
                "{CALL_TOOL} needs \"name\", the tool to call, and \"input\", its input"
            )));
        };
        if inner == CALL_TOOL || inner == FIND_TOOL {
            return Err(ToolError::InvalidInput(format!(
                "{CALL_TOOL} cannot call {inner}: call it directly"
            )));
        }
        let inner_input = match input.get("input") {
            None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
            Some(value) => value.clone(),
        };
        let tool = self.lookup(inner).await?;
        Ok((tool, inner_input))
    }

    async fn lookup(&self, name: &str) -> Result<Arc<dyn Tool>, ToolError> {
        if let Some(tool) = self.tools.get(name) {
            return Ok(tool.clone());
        }
        for source in &self.sources {
            if let Some(tool) = source.get(name).await {
                return Ok(tool);
            }
        }
        Err(ToolError::NotFound(format!("no tool named {name:?}")))
    }
}

impl fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.tools.keys()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_leaves_short_text_alone() {
        let limits = ToolLimits::default();
        assert_eq!(limits.fit("hello\nworld"), "hello\nworld");
        assert_eq!(limits.fit(""), "");
    }

    #[test]
    fn fit_cuts_long_lines() {
        let limits = ToolLimits {
            max_line_chars: 5,
            ..ToolLimits::default()
        };
        assert_eq!(limits.fit("abcdefgh\nok"), "abcde… [3 more chars]\nok");
    }

    #[test]
    fn fit_keeps_head_and_tail_of_many_lines() {
        let limits = ToolLimits {
            max_lines: 6,
            ..ToolLimits::default()
        };
        let text: String = (1..=20).map(|i| format!("line {i}\n")).collect();
        let out = limits.fit(text.trim_end());
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "line 1");
        assert_eq!(lines[3], "line 4");
        assert_eq!(lines[4], "… [14 lines left out] …");
        assert_eq!(lines[5], "line 19");
        assert_eq!(lines[6], "line 20");
        assert_eq!(lines.len(), 7);
    }

    #[test]
    fn fit_keeps_head_and_tail_of_many_bytes() {
        let limits = ToolLimits {
            max_output_bytes: 30,
            ..ToolLimits::default()
        };
        let text = "é".repeat(100);
        let out = limits.fit(&text);
        assert!(out.starts_with("éééééééééé"));
        assert!(out.contains("bytes left out"));
        assert!(out.ends_with("ééééé"));
        assert!(out.len() < 100);
    }

    #[test]
    fn timeout_is_clamped() {
        let limits = ToolLimits::default();
        assert_eq!(limits.timeout(None), Duration::from_secs(120));
        assert_eq!(
            limits.timeout(Some(Duration::from_secs(5))),
            Duration::from_secs(5)
        );
        assert_eq!(
            limits.timeout(Some(Duration::from_secs(5000))),
            Duration::from_secs(600)
        );
        assert_eq!(
            limits.timeout(Some(Duration::ZERO)),
            Duration::from_secs(120)
        );
    }

    #[test]
    fn tracker_requires_a_read_first() {
        let dir = std::env::temp_dir().join(format!("keel-core-tracker-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, "one").unwrap();
        let tracker = InMemoryFileTracker::new();
        let err = tracker.check_before_edit(&file).unwrap_err();
        assert!(matches!(err, ToolError::Failed(ref m) if m.contains("has not been read")));
        tracker.record_read(&file, FileSnapshot::of(&file).unwrap());
        assert_eq!(tracker.check_before_edit(&file), Ok(()));
        // A change of length is seen even when the mtime is the same.
        std::fs::write(&file, "one two").unwrap();
        let err = tracker.check_before_edit(&file).unwrap_err();
        assert!(matches!(err, ToolError::Failed(ref m) if m.contains("changed since")));
        tracker.forget(&file);
        assert!(tracker.last_read(&file).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn io_errors_are_classified() {
        let e = std::io::Error::new(std::io::ErrorKind::NotFound, "gone");
        assert!(matches!(ToolError::from(e), ToolError::NotFound(_)));
        let e = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "no");
        assert!(matches!(ToolError::from(e), ToolError::PermissionDenied(_)));
        let e = std::io::Error::other("other");
        assert!(matches!(ToolError::from(e), ToolError::Io(_)));
    }

    #[test]
    fn error_becomes_an_error_output() {
        let out = ToolError::Timeout(Duration::from_secs(3)).into_output();
        assert!(out.is_error);
        assert_eq!(out.text_content(), "timed out after 3s");
    }

    /// A source with one tool, `mcp__files__stat`.
    struct OneTool;

    #[async_trait]
    impl ToolSource for OneTool {
        fn name(&self) -> &str {
            "one"
        }

        async fn find(&self, query: &str, limit: usize) -> Vec<ToolSpec> {
            let spec = ToolSpec::new("mcp__files__stat", "Stats a file.", serde_json::json!({}));
            if limit > 0 && spec.name.contains(query) {
                vec![spec]
            } else {
                Vec::new()
            }
        }

        async fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
            (name == "mcp__files__stat").then(|| Arc::new(Stat) as Arc<dyn Tool>)
        }
    }

    struct Stat;

    #[async_trait]
    impl Tool for Stat {
        fn name(&self) -> &str {
            "mcp__files__stat"
        }

        fn spec(&self) -> ToolSpec {
            ToolSpec::new(self.name(), "Stats a file.", serde_json::json!({}))
        }

        fn access(&self, _input: &Value) -> AccessKind {
            AccessKind::Execute
        }

        async fn call(&self, _input: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
            Ok(ToolOutput::text("ok"))
        }
    }

    #[tokio::test]
    async fn resolve_finds_registered_and_sourced_tools_and_unwraps_call_tool() {
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(Stat));
        registry.remove("mcp__files__stat");
        assert!(registry.is_empty());
        let missing = registry
            .resolve("mcp__files__stat", serde_json::json!({}))
            .await
            .err();
        assert_eq!(
            missing,
            Some(ToolError::NotFound(
                "no tool named \"mcp__files__stat\"".into()
            ))
        );

        registry.add_source(Arc::new(OneTool));
        assert_eq!(registry.sources().len(), 1);
        assert_eq!(registry.sources()[0].find("stat", 5).await.len(), 1);
        // Sources add nothing to the specs the model is sent.
        assert!(registry.specs().is_empty());

        let (tool, input) = registry
            .resolve("mcp__files__stat", serde_json::json!({"path": "a"}))
            .await
            .unwrap();
        assert_eq!(tool.name(), "mcp__files__stat");
        assert_eq!(input, serde_json::json!({"path": "a"}));

        let wrapped = serde_json::json!({"name": "mcp__files__stat", "input": {"path": "b"}});
        let (tool, input) = registry.resolve(CALL_TOOL, wrapped).await.unwrap();
        assert_eq!(tool.name(), "mcp__files__stat");
        assert_eq!(input, serde_json::json!({"path": "b"}));

        // No input is an empty object, as a tool with no arguments expects.
        let bare = serde_json::json!({"name": "mcp__files__stat"});
        let (_, input) = registry.resolve(CALL_TOOL, bare).await.unwrap();
        assert_eq!(input, serde_json::json!({}));
    }

    #[tokio::test]
    async fn call_tool_cannot_wrap_itself_or_go_without_a_name() {
        let mut registry = ToolRegistry::new();
        registry.add_source(Arc::new(OneTool));
        for inner in [CALL_TOOL, FIND_TOOL] {
            let nested = serde_json::json!({"name": inner, "input": {}});
            let err = registry.resolve(CALL_TOOL, nested).await.err();
            assert!(
                matches!(err, Some(ToolError::InvalidInput(ref m)) if m.contains("directly")),
                "{err:?}"
            );
        }
        let err = registry
            .resolve(CALL_TOOL, serde_json::json!({"input": {}}))
            .await
            .err();
        assert!(matches!(err, Some(ToolError::InvalidInput(_))), "{err:?}");
        let err = registry
            .resolve(CALL_TOOL, serde_json::json!({"name": "nope"}))
            .await
            .err();
        assert!(matches!(err, Some(ToolError::NotFound(_))), "{err:?}");
        let err = registry
            .resolve(CALL_TOOL, serde_json::json!({INVALID_INPUT_KEY: "{\"name"}))
            .await
            .err();
        assert!(
            matches!(err, Some(ToolError::InvalidInput(ref m)) if m.contains("not valid JSON")),
            "{err:?}"
        );
    }

    #[test]
    fn validate_input_checks_marker_required_and_types() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "file_path": {"type": "string"},
                "offset": {"type": "integer"},
                "replace_all": {"type": "boolean"},
                "limit": {"type": ["integer", "null"]},
            },
            "required": ["file_path"],
        });
        assert_eq!(
            validate_input(&schema, &serde_json::json!({"file_path": "a", "offset": 3})),
            Ok(())
        );
        assert_eq!(
            validate_input(
                &schema,
                &serde_json::json!({"file_path": "a", "limit": null})
            ),
            Ok(())
        );
        let missing = validate_input(&schema, &serde_json::json!({"offset": 3})).unwrap_err();
        assert!(missing.contains("file_path"), "{missing}");
        let wrong = validate_input(
            &schema,
            &serde_json::json!({"file_path": "a", "offset": "3"}),
        )
        .unwrap_err();
        assert!(
            wrong.contains("integer") && wrong.contains("a string"),
            "{wrong}"
        );
        let marker = validate_input(
            &schema,
            &serde_json::json!({INVALID_INPUT_KEY: "{\"file_path\": \"a"}),
        )
        .unwrap_err();
        assert!(marker.contains("not valid JSON"), "{marker}");
        let not_object = validate_input(&schema, &serde_json::json!("text")).unwrap_err();
        assert!(not_object.contains("object"), "{not_object}");
        // What the schema does not mention is allowed.
        assert_eq!(
            validate_input(
                &schema,
                &serde_json::json!({"file_path": "a", "extra": [1]})
            ),
            Ok(())
        );
    }
}
