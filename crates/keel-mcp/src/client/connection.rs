//! One server's connection: which generation of the protocol it speaks, and
//! the few calls keel makes.
//!
//! Since revision 2026-07-28 there is no handshake: each request carries the
//! version, and `server/discover` says what the server offers. Earlier
//! revisions open with `initialize`. The connection asks to discover first and
//! falls back, as the specification's backward compatibility section says.

use super::error::McpError;
use super::http::HttpWire;
use super::negotiate::{
    HEADER_MISMATCH, LATEST, LEGACY, MODERN, Session, Verdict, judge, list_changed,
    no_common_version,
};
use super::params::{self, ParamHeader};
use super::wire::{Ask, Wire};
use http::{HeaderName, HeaderValue};
use keel_core::rpc::{Peer, RpcError};
use keel_core::util;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{PoisonError, RwLock};
use std::time::Duration;
use tokio::sync::Notify;

/// How long a server may leave `server/discover` unanswered before keel also
/// tries `initialize`: some older servers ignore what they do not know.
pub(crate) const PROBE_PATIENCE: Duration = Duration::from_secs(5);
/// More pages than this is a server that never ends its list.
const MAX_PAGES: usize = 1_000;
/// The most one server may list: its tools, and the bytes of them. Past either
/// the listing fails, so a server cannot fill keel's memory page by page.
const MAX_TOOLS: usize = 5_000;
const MAX_LISTED_BYTES: usize = 16 * 1024 * 1024;
/// The longest tool name taken, as the specification recommends.
const MAX_NAME: usize = 128;

/// A tool as the server describes it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// The arguments an HTTP server wants as headers too.
    pub marks: Vec<ParamHeader>,
}

pub(crate) struct Connection {
    pub(super) wire: Wire,
    /// Who keel says it is: `{name, version}`.
    client: Value,
    session: RwLock<Option<Session>>,
    /// Held while a lost HTTP session is opened again.
    reopening: tokio::sync::Mutex<()>,
    /// The HTTP session is lost and no new one is all the way open: opening it
    /// failed, or whoever did so stopped waiting.
    lost: AtomicBool,
    /// Notified when a lost HTTP session was replaced, for the one listener.
    pub(super) reopened: Notify,
    /// Notified when the server's tools may have changed.
    pub(crate) changed: Notify,
}

impl Connection {
    pub(crate) fn lines(peer: Peer, name: &str, version: &str) -> Self {
        Self::new(Wire::Lines(peer), name, version)
    }

    pub(crate) fn http(http: HttpWire, name: &str, version: &str) -> Self {
        Self::new(Wire::Http(http), name, version)
    }

    fn new(wire: Wire, name: &str, version: &str) -> Self {
        Self {
            wire,
            client: json!({"name": name, "version": version}),
            session: RwLock::new(None),
            reopening: tokio::sync::Mutex::new(()),
            lost: AtomicBool::new(false),
            reopened: Notify::new(),
            changed: Notify::new(),
        }
    }

    pub(crate) fn session(&self) -> Option<Session> {
        self.session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_session(&self, session: Session) {
        *self.session.write().unwrap_or_else(PoisonError::into_inner) = Some(session);
    }

    /// Find out what the server speaks and open the connection. With
    /// `legacy_only` it goes straight to `initialize`.
    pub(crate) async fn open(&self, legacy_only: bool) -> Result<(), McpError> {
        if legacy_only {
            return self.initialize(LATEST).await;
        }
        let discover = self.wire.ask(self.modern("server/discover", json!({})));
        tokio::pin!(discover);
        let offer = match tokio::time::timeout(PROBE_PATIENCE, &mut discover).await {
            Ok(answer) => match judge(answer) {
                Verdict::Modern(session) => {
                    self.set_session(session);
                    return Ok(());
                }
                Verdict::Legacy(version) => version,
                Verdict::Fail(error) => return Err(error),
            },
            // Silence: an older server that ignores the question, or one that
            // is still starting. Ask the older way too; the first answer that
            // settles it wins.
            Err(_) => {
                let initialize = self.initialize(LATEST);
                tokio::pin!(initialize);
                tokio::select! {
                    biased;
                    answer = &mut discover => match judge(answer) {
                        Verdict::Modern(session) => {
                            self.set_session(session);
                            return Ok(());
                        }
                        Verdict::Fail(error) => return Err(error),
                        Verdict::Legacy(_) => {}
                    },
                    opened = &mut initialize => {
                        let refused = match opened {
                            Err(error) if error != McpError::Closed => error,
                            settled => return settled,
                        };
                        // A server that is still starting may refuse a method
                        // it does not know before it answers the other.
                        return match judge(discover.await) {
                            Verdict::Modern(session) => {
                                self.set_session(session);
                                Ok(())
                            }
                            Verdict::Fail(error) => Err(error),
                            Verdict::Legacy(LATEST) => Err(refused),
                            Verdict::Legacy(version) => self.initialize(version).await,
                        };
                    }
                }
                return initialize.await;
            }
        };
        self.initialize(offer).await
    }

    async fn initialize(&self, offer: &str) -> Result<(), McpError> {
        let answer = self
            .wire
            .ask(Ask {
                method: "initialize",
                params: json!({
                    "protocolVersion": offer,
                    "capabilities": {},
                    "clientInfo": self.client,
                }),
                version: None,
                modern: false,
                headers: Vec::new(),
            })
            .await?;
        let version = answer
            .get("protocolVersion")
            .and_then(Value::as_str)
            .ok_or_else(|| McpError::Protocol("the server did not say its version".into()))?;
        if !LEGACY.contains(&version) {
            return Err(no_common_version(&[version]));
        }
        self.set_session(Session {
            modern: false,
            version: version.to_string(),
            list_changed: list_changed(&answer),
        });
        match self
            .wire
            .notify("notifications/initialized", Value::Null, version)
            .await
        {
            // Some HTTP servers answer a notification with an odd status.
            Err(McpError::Status { status, .. }) => {
                tracing::debug!(status, "an MCP server did not accept `initialized`");
                Ok(())
            }
            other => other,
        }
    }

    fn modern<'a>(&self, method: &'a str, params: Value) -> Ask<'a> {
        let mut params = match params {
            Value::Object(fields) => fields,
            _ => Map::new(),
        };
        params.insert(
            "_meta".to_string(),
            json!({
                "io.modelcontextprotocol/protocolVersion": MODERN,
                "io.modelcontextprotocol/clientInfo": self.client,
                "io.modelcontextprotocol/clientCapabilities": {},
            }),
        );
        Ask {
            method,
            params: Value::Object(params),
            version: Some(MODERN),
            modern: true,
            headers: Vec::new(),
        }
    }

    /// Send a request in the generation the server speaks.
    pub(super) async fn request(
        &self,
        method: &str,
        params: Value,
        headers: &[(HeaderName, HeaderValue)],
    ) -> Result<Value, McpError> {
        let Some(session) = self.session() else {
            return Err(McpError::Closed);
        };
        if session.modern {
            let mut ask = self.modern(method, params);
            ask.headers = headers.to_vec();
            return finished(self.wire.ask(ask).await?);
        }
        let Wire::Http(http) = &self.wire else {
            return self.legacy(method, params, &session).await;
        };
        if self.lost.load(Ordering::SeqCst) {
            self.reopen(http, None, &session.version).await?;
        }
        let used = http.session_id();
        let answer = self.legacy(method, params.clone(), &session).await;
        if used.is_none() || !matches!(answer, Err(McpError::Status { status: 404, .. })) {
            return answer;
        }
        // The server forgot the HTTP session, so it did not run the request:
        // open a new session and ask again.
        self.reopen(http, used, &session.version).await?;
        let session = self.session().ok_or(McpError::Closed)?;
        self.legacy(method, params, &session).await
    }

    async fn legacy(
        &self,
        method: &str,
        params: Value,
        session: &Session,
    ) -> Result<Value, McpError> {
        let ask = Ask {
            method,
            params,
            version: Some(&session.version),
            modern: false,
            headers: Vec::new(),
        };
        finished(self.wire.ask(ask).await?)
    }

    /// Replace the lost HTTP session, unless another call has done so. `used`
    /// is the session the server no longer knew. The future may be dropped
    /// anywhere: `lost` then has the next request start over.
    async fn reopen(
        &self,
        http: &HttpWire,
        used: Option<HeaderValue>,
        version: &str,
    ) -> Result<(), McpError> {
        let _one_at_a_time = self.reopening.lock().await;
        let replaced = used.is_none() || used != http.session_id();
        if replaced && !self.lost.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.lost.store(true, Ordering::SeqCst);
        let offer = LEGACY.iter().find(|v| **v == version);
        self.initialize(offer.unwrap_or(&LATEST)).await?;
        self.lost.store(false, Ordering::SeqCst);
        // Notices came on the old session, and some may have been missed.
        self.reopened.notify_one();
        self.changed.notify_one();
        Ok(())
    }

    /// Every tool the server offers, all pages.
    pub(crate) async fn list_tools(&self) -> Result<Vec<ToolDef>, McpError> {
        let mirrors =
            matches!(self.wire, Wire::Http(_)) && self.session().is_some_and(|s| s.modern);
        let mut tools = Vec::new();
        let mut bytes = 0;
        let mut cursors = BTreeSet::new();
        let mut params = json!({});
        for _ in 0..MAX_PAGES {
            let page = match self.request("tools/list", params, &[]).await {
                Ok(page) => page,
                // A server that offers no tools need not know the method.
                Err(e)
                    if e.rpc()
                        .is_some_and(|e| e.code == RpcError::METHOD_NOT_FOUND) =>
                {
                    return Ok(tools);
                }
                Err(e) => return Err(e),
            };
            let listed = page
                .get("tools")
                .and_then(Value::as_array)
                .ok_or_else(|| McpError::Protocol("the server's tool list has no tools".into()))?;
            bytes += listed.iter().map(|t| t.to_string().len()).sum::<usize>();
            tools.extend(listed.iter().filter_map(|tool| read_tool(tool, mirrors)));
            if tools.len() > MAX_TOOLS || bytes > MAX_LISTED_BYTES {
                return Err(McpError::Protocol(format!(
                    "the server lists more tools than keel takes ({MAX_TOOLS}, or {} MiB of them)",
                    MAX_LISTED_BYTES >> 20
                )));
            }
            // An empty cursor is a cursor; only its absence ends the list.
            let Some(cursor) = page.get("nextCursor").and_then(Value::as_str) else {
                return Ok(tools);
            };
            if !cursors.insert(cursor.to_string()) {
                break;
            }
            params = json!({"cursor": cursor});
        }
        Err(McpError::Protocol(
            "the server's tool list never ends".into(),
        ))
    }

    /// Call a tool. Dropping the future cancels the call where the transport
    /// can say so.
    pub(crate) async fn call_tool(
        &self,
        tool: &ToolDef,
        arguments: &Value,
    ) -> Result<Value, McpError> {
        let mut headers = params::headers(&tool.marks, arguments);
        if let Some(name) = params::encode(&tool.name) {
            headers.push((HeaderName::from_static("mcp-name"), name));
        }
        let params = json!({"name": tool.name, "arguments": arguments});
        self.request("tools/call", params, &headers).await
    }

    /// Whether the server refused the headers keel mirrored from a tool's
    /// schema, which means the schema is out of date.
    pub(crate) fn headers_are_stale(&self, error: &McpError) -> bool {
        // Only this revision over HTTP gives the code that meaning; an older
        // server may use it for a call that ran.
        matches!(self.wire, Wire::Http(_))
            && self.session().is_some_and(|s| s.modern)
            && error.rpc().is_some_and(|e| e.code == HEADER_MISMATCH)
    }

    /// Resolves once the connection is gone, to why. HTTP has none to lose,
    /// but keel gives up a server that floods it.
    pub(crate) async fn closed(&self) -> String {
        match &self.wire {
            Wire::Lines(peer) => {
                peer.closed().await;
                "the server closed its output".to_string()
            }
            Wire::Http(http) => http.flooded().await.to_string(),
        }
    }

    /// Say goodbye and stop.
    pub(crate) async fn close(&self) {
        match &self.wire {
            Wire::Lines(peer) => peer.close(),
            Wire::Http(http) => {
                if let Some(session) = self.session().filter(|s| !s.modern) {
                    http.end_session(&session.version).await;
                }
            }
        }
    }
}

/// A result that is the whole answer, not a request for more.
fn finished(result: Value) -> Result<Value, McpError> {
    match result.get("resultType").and_then(Value::as_str) {
        None | Some("complete") => Ok(result),
        Some("input_required") => Err(McpError::NeedsInput),
        Some(other) => Err(McpError::Protocol(format!(
            "the server sent a result keel does not know: {other:?}"
        ))),
    }
}

fn read_tool(tool: &Value, mirrors: bool) -> Option<ToolDef> {
    let text = |key: &str| tool.get(key).and_then(Value::as_str);
    let name = text("name").filter(|name| !name.is_empty())?;
    if name.chars().count() > MAX_NAME {
        let name = util::truncate_middle(name, 60);
        tracing::warn!(tool = name, "left out an MCP tool: its name is too long");
        return None;
    }
    // Arguments are always an object. A provider may refuse a schema that does
    // not say so, and with it every request that carries the tool.
    let mut input_schema = match tool.get("inputSchema") {
        Some(Value::Object(schema)) => schema.clone(),
        _ => Map::new(),
    };
    input_schema.insert("type".to_string(), json!("object"));
    let input_schema = Value::Object(input_schema);
    let marks = if mirrors {
        params::marked(&input_schema)
            .inspect_err(|why| tracing::warn!(tool = name, why, "left out an MCP tool"))
            .ok()?
    } else {
        Vec::new()
    };
    Some(ToolDef {
        name: name.to_string(),
        description: text("description")
            .or_else(|| text("title"))
            .unwrap_or_default()
            .to_string(),
        input_schema,
        marks,
    })
}
