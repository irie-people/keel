//! What the protocol's messages look like: the parameters keel reads, the
//! results it builds, and the errors it answers with.

use crate::AcpOptions;
use futures::FutureExt;
use keel_core::config::McpServerConfig;
use keel_core::ext::CommandInfo;
use keel_core::host::HostError;
use keel_core::permission::PermissionMode;
use keel_core::rpc::RpcError;
use keel_core::util;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};

/// The protocol version keel speaks, whatever the client asks for.
pub const PROTOCOL_VERSION: u16 = 1;

/// The protocol's code for a session (or a file) that does not exist.
pub const NOT_FOUND: i64 = -32002;
/// keel's own code, outside the ranges the protocol reserves: a turn is
/// running, or the session is still opening.
pub const BUSY: i64 = 409;

/// Read a request's parameters; none at all reads as an empty object.
pub fn params<T: DeserializeOwned>(value: Value) -> Result<T, RpcError> {
    let value = if value.is_null() { json!({}) } else { value };
    serde_json::from_value(value).map_err(|e| RpcError::invalid_params(e.to_string()))
}

pub fn unknown_session(id: &str) -> RpcError {
    RpcError::new(NOT_FOUND, format!("unknown session: {id}")).with_data(json!({"sessionId": id}))
}

/// The session was opened, but its client is gone or going.
pub fn closed() -> RpcError {
    RpcError::new(NOT_FOUND, "the session is closed: the client has left")
}

/// Run `work`; a panic in it becomes an error, so that the request it works
/// for still has an answer.
pub async fn caught<T>(work: impl Future<Output = T>) -> Result<T, RpcError> {
    AssertUnwindSafe(work)
        .catch_unwind()
        .await
        .map_err(|_| RpcError::internal("keel failed unexpectedly"))
}

pub fn busy(id: &str) -> RpcError {
    RpcError::new(BUSY, format!("session {id} is busy with a turn"))
        .with_data(json!({"sessionId": id}))
}

/// A host's error for the client. `id` is the session it was asked about.
pub fn host_error(error: HostError, id: Option<&str>) -> RpcError {
    match (error, id) {
        (HostError::NotFound(_) | HostError::Closed, Some(id)) => unknown_session(id),
        (HostError::NotFound(id), None) => unknown_session(&id),
        (HostError::Busy, Some(id)) => busy(id),
        (error, _) => RpcError::internal(error.to_string()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Initialize {
    /// Read to check the shape: the answer is version 1 either way.
    #[serde(rename = "protocolVersion")]
    pub _protocol_version: u16,
    #[serde(default)]
    pub client_capabilities: Value,
}

/// The optional updates the client said it can take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientCaps {
    pub notices: bool,
    pub compaction: bool,
}

impl ClientCaps {
    /// A capability is an object; absent and `null` both mean no.
    pub fn read(capabilities: &Value) -> Self {
        let has = |name: &str| capabilities["session"][name].is_object();
        Self {
            notices: has("notices"),
            compaction: has("compaction"),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Authenticate {
    #[serde(rename = "methodId")]
    pub _method_id: String,
}

/// `session/new`, and with a session id `session/load` and `session/resume`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Setup {
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Read by [`mcp_servers`], whose errors never repeat a value.
    #[serde(default)]
    pub mcp_servers: Value,
    #[serde(default)]
    pub system_prompt: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfSession {
    pub session_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prompt {
    pub session_id: String,
    pub prompt: Vec<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetMode {
    pub session_id: String,
    pub mode_id: String,
}

#[derive(Debug, Deserialize)]
pub struct ListSessions {
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelRequest {
    pub request_id: Value,
}

/// The protocol's paths are absolute.
pub fn absolute(path: &Path) -> Result<(), RpcError> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(RpcError::invalid_params("cwd must be an absolute path"))
    }
}

/// Where the path of an existing folder leads: trust and rules go by that,
/// not by the name a client gave it.
pub async fn folder(path: &Path) -> Result<PathBuf, RpcError> {
    let real = util::real(path);
    match tokio::fs::metadata(&real).await {
        Ok(found) if found.is_dir() => Ok(real),
        _ => Err(RpcError::invalid_params(format!(
            "cwd is not a folder: {}",
            path.display()
        ))),
    }
}

#[derive(Deserialize)]
struct McpServer {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    name: String,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: Vec<Pair>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: Vec<Pair>,
}

#[derive(Deserialize)]
struct Pair {
    name: String,
    value: String,
}

fn pairs(list: Vec<Pair>) -> BTreeMap<String, String> {
    list.into_iter().map(|p| (p.name, p.value)).collect()
}

/// The client's MCP servers as keel's. `env` and `headers` hold credentials,
/// so an error names the entry and never repeats what is in it.
pub fn mcp_servers(value: Value) -> Result<BTreeMap<String, McpServerConfig>, RpcError> {
    let list = match value {
        Value::Null => return Ok(BTreeMap::new()),
        Value::Array(list) => list,
        _ => return Err(RpcError::invalid_params("mcpServers must be a list")),
    };
    let mut out = BTreeMap::new();
    for (i, entry) in list.into_iter().enumerate() {
        let bad = |why: &str| RpcError::invalid_params(format!("mcpServers[{i}]: {why}"));
        let server: McpServer =
            serde_json::from_value(entry).map_err(|_| bad("not a stdio or http server"))?;
        if server.name.is_empty() {
            return Err(bad("the name is empty"));
        }
        let config = match server.kind.as_deref() {
            None | Some("stdio") => McpServerConfig {
                kind: Some("stdio".to_string()),
                command: Some(
                    server
                        .command
                        .filter(|c| !c.is_empty())
                        .ok_or_else(|| bad("a stdio server needs a command"))?,
                ),
                args: server.args,
                env: pairs(server.env),
                // What a client sends is meant as it stands: `${NAME}` in it
                // must not read keel's environment.
                literal: true,
                ..McpServerConfig::default()
            },
            Some("http") => McpServerConfig {
                kind: Some("http".to_string()),
                url: Some(
                    server
                        .url
                        .filter(|u| !u.is_empty())
                        .ok_or_else(|| bad("an http server needs a url"))?,
                ),
                headers: pairs(server.headers),
                // What a client sends is meant as it stands: `${NAME}` in it
                // must not read keel's environment.
                literal: true,
                ..McpServerConfig::default()
            },
            Some(_) => return Err(bad("keel connects over stdio and http only")),
        };
        if out.insert(server.name, config).is_some() {
            return Err(bad("an earlier server has the same name"));
        }
    }
    Ok(out)
}

/// The answer to `initialize`.
pub fn initialized(opts: &AcpOptions) -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "agentCapabilities": {
            "loadSession": true,
            "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
            "mcpCapabilities": {"http": true, "sse": false},
            "sessionCapabilities": {"list": {}, "resume": {}, "close": {}},
        },
        "agentInfo": {"name": opts.name, "version": opts.version},
        "authMethods": [],
    })
}

/// The modes any client may choose: the mode, its name, what it does.
const MODES: [(PermissionMode, &str, &str); 4] = [
    (
        PermissionMode::Default,
        "Ask",
        "Reads run; edits and commands ask first",
    ),
    (
        PermissionMode::AcceptEdits,
        "Accept edits",
        "File edits in the project run; commands ask first",
    ),
    (
        PermissionMode::Auto,
        "Auto",
        "What stays in the project and the sandbox runs; the rest asks",
    ),
    (
        PermissionMode::Plan,
        "Plan",
        "Only reads run, to plan without changing anything",
    ),
];

/// Offered only by a session that opened in it.
const BYPASS: (PermissionMode, &str, &str) = (
    PermissionMode::BypassPermissions,
    "Bypass permissions",
    "Everything runs and nothing asks",
);

fn on_offer(bypass: bool) -> impl Iterator<Item = (PermissionMode, &'static str, &'static str)> {
    MODES.into_iter().chain(bypass.then_some(BYPASS))
}

/// The mode a client named, when it is one on offer.
pub fn offered_mode(id: &str, bypass: bool) -> Option<PermissionMode> {
    on_offer(bypass)
        .map(|(mode, _, _)| mode)
        .find(|mode| mode.as_str() == id)
}

pub fn modes(current: PermissionMode, bypass: bool) -> Value {
    let available: Vec<Value> = on_offer(bypass)
        .map(|(mode, name, what)| json!({"id": mode.as_str(), "name": name, "description": what}))
        .collect();
    json!({"currentModeId": current.as_str(), "availableModes": available})
}

pub fn commands_update(commands: &[CommandInfo]) -> Value {
    let list: Vec<Value> = commands
        .iter()
        .map(|c| {
            let mut out = Map::new();
            out.insert("name".into(), json!(c.name));
            out.insert("description".into(), json!(c.description));
            if let Some(hint) = &c.argument_hint {
                out.insert("input".into(), json!({"hint": hint}));
            }
            Value::Object(out)
        })
        .collect();
    json!({"sessionUpdate": "available_commands_update", "availableCommands": list})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_servers_become_keels_own() {
        let servers = mcp_servers(json!([
            {"name": "files", "command": "/bin/files", "args": ["--stdio"],
             "env": [{"name": "TOKEN", "value": "abc"}]},
            {"type": "http", "name": "api", "url": "https://api.example.com/mcp",
             "headers": [{"name": "X-Key", "value": "k"}]},
        ]))
        .unwrap();
        let files = &servers["files"];
        assert_eq!(files.kind.as_deref(), Some("stdio"));
        assert_eq!(files.command.as_deref(), Some("/bin/files"));
        assert_eq!(files.args, ["--stdio"]);
        assert_eq!(files.env["TOKEN"], "abc");
        assert!(files.enabled);
        let api = &servers["api"];
        assert_eq!(api.kind.as_deref(), Some("http"));
        assert_eq!(api.url.as_deref(), Some("https://api.example.com/mcp"));
        assert_eq!(api.headers["X-Key"], "k");
        assert!(mcp_servers(Value::Null).unwrap().is_empty());
    }

    #[test]
    fn a_bad_mcp_server_is_named_without_its_secrets() {
        let cases = [
            json!([{"name": "a", "command": "x", "env": "hunter2"}]),
            json!([{"name": "a", "command": "x", "env": [{"name": "K", "value": ["hunter2"]}]}]),
            json!([{"type": "sse", "name": "a", "url": "https://hunter2.example.com"}]),
            json!([{"type": "http", "name": "a", "headers": [{"name": "K", "value": "hunter2"}]}]),
            json!([{"name": "a", "args": ["hunter2"]}]),
            json!([{"name": "", "command": "hunter2"}]),
            json!([{"name": "a", "command": "x"}, {"name": "a", "command": "hunter2"}]),
            json!("hunter2"),
        ];
        for case in cases {
            let error = mcp_servers(case.clone()).unwrap_err();
            assert_eq!(error.code, RpcError::INVALID_PARAMS, "{case}");
            assert!(!error.message.contains("hunter2"), "{}", error.message);
        }
    }

    #[test]
    fn capabilities_are_objects_or_nothing() {
        let caps = ClientCaps::read(&json!({"session": {"notices": {}, "compaction": null}}));
        assert!(caps.notices && !caps.compaction);
        assert_eq!(ClientCaps::read(&Value::Null), ClientCaps::default());
        assert_eq!(
            ClientCaps::read(&json!({"session": null})),
            ClientCaps::default()
        );
    }

    #[test]
    fn bypass_is_on_offer_only_to_a_session_that_opened_in_it() {
        assert_eq!(offered_mode("bypassPermissions", false), None);
        assert_eq!(offered_mode("bypass", true), None);
        assert_eq!(
            offered_mode("bypassPermissions", true),
            Some(PermissionMode::BypassPermissions)
        );
        assert_eq!(offered_mode("plan", false), Some(PermissionMode::Plan));
        let ids = |bypass| -> Vec<String> {
            modes(PermissionMode::Auto, bypass)["availableModes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(ids(false), ["default", "acceptEdits", "auto", "plan"]);
        assert_eq!(ids(true)[4], "bypassPermissions");
    }

    #[tokio::test]
    async fn a_panic_is_an_error() {
        let ended: Result<(), RpcError> = caught(async { panic!("on purpose") }).await;
        let error = ended.unwrap_err();
        assert_eq!(error.code, RpcError::INTERNAL_ERROR);
    }

    #[test]
    fn errors_carry_the_protocols_codes() {
        let gone = host_error(HostError::Closed, Some("abc"));
        assert_eq!(gone.code, NOT_FOUND);
        assert_eq!(gone.data, Some(json!({"sessionId": "abc"})));
        assert_eq!(host_error(HostError::Busy, Some("abc")).code, BUSY);
        let failed = host_error(HostError::Failed("no model".into()), None);
        assert_eq!(failed.code, RpcError::INTERNAL_ERROR);
        assert_eq!(failed.message, "no model");
    }
}
