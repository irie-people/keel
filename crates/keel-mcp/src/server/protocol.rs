//! The protocol's two generations on one connection.
//!
//! From revision 2026-07-28 every request names its version in `_meta`; up to
//! 2025-11-25 a client opens with `initialize` and then sends bare requests.
//! Which one a request belongs to is read from the request itself.

use super::tools::{self, Call};
use keel_core::rpc::RpcError;
use serde_json::{Map, Value, json};

/// The revision served with per-request metadata.
const MODERN: &str = "2026-07-28";
/// The revisions that open with `initialize`, newest first. Nothing a
/// tools-only server says differs between them.
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_KEY: &str = "io.modelcontextprotocol/serverInfo";
const UNSUPPORTED_VERSION: i64 = -32022;
/// How long a client may keep what only a new build of keel changes.
const TTL_MS: u64 = 3_600_000;

/// What to do with a request.
pub(super) enum Reply {
    Now(Result<Value, RpcError>),
    /// A tool call, which may take long and so runs beside the reading.
    Call(Call),
}

pub(super) struct Protocol {
    server: Value,
    /// An `initialize` was answered, so bare requests mean something.
    initialized: bool,
}

impl Protocol {
    pub(super) fn new(name: &str, version: &str) -> Self {
        Self {
            server: json!({"name": name, "version": version}),
            initialized: false,
        }
    }

    pub(super) fn handle(&mut self, id: &Value, method: &str, params: Value) -> Reply {
        match self.route(id, method, params) {
            Ok(reply) => reply,
            Err(error) => Reply::Now(Err(error)),
        }
    }

    fn route(&mut self, id: &Value, method: &str, params: Value) -> Result<Reply, RpcError> {
        if !(id.is_string() || id.is_number()) {
            return Err(RpcError::new(
                RpcError::INVALID_REQUEST,
                "id must be a string or a number",
            ));
        }
        let mut params = match params {
            Value::Null => Map::new(),
            Value::Object(params) => params,
            _ => return Err(RpcError::invalid_params("params must be an object")),
        };
        let modern = modern(&params)?;
        let result = match method {
            "initialize" if !modern => self.initialize(&params)?,
            // Gone from the modern revision, but harmless to answer.
            "ping" => json!({}),
            "server/discover" if modern => json!({
                "supportedVersions": [MODERN],
                "capabilities": {"tools": {}},
                "ttlMs": TTL_MS,
                "cacheScope": "public",
            }),
            "tools/list" | "tools/call" if !modern && !self.initialized => {
                return Err(RpcError::invalid_params(format!(
                    "send initialize first, or name {VERSION_KEY} in _meta"
                )));
            }
            "tools/list" => {
                // The list is one page, so there is no cursor to hand back.
                if params.contains_key("cursor") {
                    return Err(RpcError::invalid_params("unknown cursor"));
                }
                let mut result = json!({"tools": tools::list()});
                if modern {
                    result["ttlMs"] = json!(TTL_MS);
                    result["cacheScope"] = json!("public");
                }
                result
            }
            "tools/call" => {
                let Some(Value::String(name)) = params.remove("name") else {
                    return Err(RpcError::invalid_params("name must be a string"));
                };
                let arguments = match params.remove("arguments") {
                    None => json!({}),
                    Some(arguments @ Value::Object(_)) => arguments,
                    Some(_) => {
                        return Err(RpcError::invalid_params("arguments must be an object"));
                    }
                };
                let server = modern.then(|| self.server.clone());
                return Ok(Reply::Call(Call::new(&name, arguments, server)?));
            }
            _ => return Err(RpcError::method_not_found(method)),
        };
        let server = modern.then_some(&self.server);
        Ok(Reply::Now(Ok(complete(result, server))))
    }

    fn initialize(&mut self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        let Some(asked) = params.get("protocolVersion").and_then(Value::as_str) else {
            return Err(RpcError::invalid_params("protocolVersion must be a string"));
        };
        let version = if LEGACY.contains(&asked) {
            asked
        } else {
            LEGACY[0]
        };
        self.initialized = true;
        Ok(json!({
            "protocolVersion": version,
            "capabilities": {"tools": {}},
            "serverInfo": self.server,
        }))
    }
}

/// Whether the request carries the modern per-request metadata, and that
/// metadata is whole and of a revision served here.
fn modern(params: &Map<String, Value>) -> Result<bool, RpcError> {
    let Some(meta) = params.get("_meta") else {
        return Ok(false);
    };
    let Some(version) = meta.get(VERSION_KEY) else {
        return Ok(false);
    };
    let Some(version) = version.as_str() else {
        return Err(RpcError::invalid_params(format!(
            "{VERSION_KEY} must be a string"
        )));
    };
    if version != MODERN {
        return Err(
            RpcError::new(UNSUPPORTED_VERSION, "Unsupported protocol version")
                .with_data(json!({"supported": [MODERN], "requested": version})),
        );
    }
    if !meta.get(CAPABILITIES_KEY).is_some_and(Value::is_object) {
        return Err(RpcError::invalid_params(format!(
            "_meta needs {CAPABILITIES_KEY}"
        )));
    }
    Ok(true)
}

/// A modern result says it is complete and who sent it; `server` is `None`
/// for a legacy client, which gets the result as it is.
pub(super) fn complete(mut result: Value, server: Option<&Value>) -> Value {
    if let Some(server) = server {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({SERVER_KEY: server});
    }
    result
}
