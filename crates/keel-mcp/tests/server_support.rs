//! A caller of `keel mcp` for the server's tests: the real `serve` on one end
//! of an in-memory pipe, `ScriptedHosts` behind it.

// Each test file uses its own part of this.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use keel_core::host::HostFactory;
use keel_core::rpc::{Incoming, Peer, RpcError};
use keel_core::testing::{HostStep, ScriptedHosts, ScriptedTurn};
use keel_mcp::{McpServeError, ServeOptions, serve};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;

/// The server's folder, `project`, inside a temporary one, so that there is
/// somewhere beside it to be refused.
pub struct Folder {
    pub temp: TempDir,
    /// Canonical, as the server passes folders on.
    pub project: PathBuf,
}

pub fn folder() -> Folder {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let project = project.canonicalize().unwrap();
    Folder { temp, project }
}

pub fn options(folder: &Folder) -> ServeOptions {
    ServeOptions {
        name: "keel".to_string(),
        version: "1.2.3".to_string(),
        cwd: folder.temp.path().join("project"),
    }
}

pub struct Caller {
    pub peer: Peer,
    pub incoming: UnboundedReceiver<Incoming>,
    pub hosts: Arc<ScriptedHosts>,
    pub folder: Folder,
    server: JoinHandle<Result<(), McpServeError>>,
}

/// A server with nothing said to it yet.
pub fn connect() -> Caller {
    let hosts = Arc::new(ScriptedHosts::new());
    over(hosts.clone(), hosts)
}

/// One over `factory`, which opens its sessions from `hosts`.
pub fn over(factory: Arc<dyn HostFactory>, hosts: Arc<ScriptedHosts>) -> Caller {
    let folder = folder();
    let (ours, theirs) = tokio::io::duplex(64 * 1024);
    let (input, output) = tokio::io::split(theirs);
    let server = tokio::spawn(serve(factory, options(&folder), input, output));
    let (read, write) = tokio::io::split(ours);
    let (peer, incoming) = Peer::start(read, write);
    Caller {
        peer,
        incoming,
        hosts,
        folder,
        server,
    }
}

/// A server that has had a legacy client's `initialize`.
pub async fn initialized() -> Caller {
    let caller = connect();
    caller.initialize().await;
    caller
}

/// The metadata a modern request carries.
pub fn meta(version: &str) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": version,
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

/// A turn that runs until it is cancelled.
pub fn endless() -> ScriptedTurn {
    ScriptedTurn::steps(vec![HostStep::WaitCancel], "never")
}

impl Caller {
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.peer.request(method, params).await
    }

    /// Call a tool: its text, and whether the result is marked as an error.
    pub async fn call(&self, name: &str, arguments: Value) -> (String, bool) {
        let result = self
            .request("tools/call", json!({"name": name, "arguments": arguments}))
            .await
            .unwrap();
        let text = result["content"][0]["text"].as_str().unwrap().to_string();
        (text, result["isError"].as_bool().unwrap())
    }

    /// Call a tool that must succeed.
    pub async fn ok(&self, name: &str, arguments: Value) -> Value {
        let (text, is_error) = self.call(name, arguments).await;
        assert!(!is_error, "{text}");
        serde_json::from_str(&text).unwrap()
    }

    /// Call a tool that must fail, and say how.
    pub async fn fails(&self, name: &str, arguments: Value) -> String {
        let (text, is_error) = self.call(name, arguments).await;
        assert!(is_error, "{text}");
        text
    }

    pub async fn launch(&self, prompt: &str) -> String {
        let answer = self.ok("launch", json!({"prompt": prompt})).await;
        answer["session_id"].as_str().unwrap().to_string()
    }

    pub async fn initialize(&self) {
        self.request("initialize", json!({"protocolVersion": "2025-11-25"}))
            .await
            .unwrap();
    }

    /// Close the server's input and see it end well.
    pub async fn hang_up(self) -> Arc<ScriptedHosts> {
        self.peer.close();
        self.server.await.unwrap().unwrap();
        self.hosts
    }
}
