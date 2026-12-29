//! A client that follows a script. It reads raw lines, so a test sees the
//! order in which answers and updates arrive.
#![allow(dead_code)]

pub mod odd;

use keel_acp::{AcpError, AcpOptions, serve};
use keel_core::host::HostFactory;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf, duplex,
    split,
};
use tokio::task::JoinHandle;

/// An existing folder of this crate, by its true path: keel opens a session
/// in no other kind. The tests open sessions in it and write nothing there.
fn folder(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
    let path = path.canonicalize().unwrap();
    path.to_str().unwrap().to_string()
}

/// The project folder the tests use.
pub fn cwd() -> String {
    folder("tests")
}

/// Another project's.
pub fn elsewhere() -> String {
    folder("src")
}

/// Where keel was started.
pub fn started_in() -> String {
    folder(".")
}

pub struct Client {
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    out: WriteHalf<DuplexStream>,
    next: u64,
    served: JoinHandle<Result<(), AcpError>>,
}

impl Client {
    /// Connect, without `initialize`.
    pub fn connect(hosts: Arc<dyn HostFactory>) -> Self {
        let (ours, theirs) = duplex(1 << 20);
        let (their_in, their_out) = split(theirs);
        let opts = AcpOptions {
            name: "keel".into(),
            version: "1.2.3".into(),
            cwd: PathBuf::from(started_in()),
        };
        let served = tokio::spawn(serve(hosts, opts, their_in, their_out));
        let (read, out) = split(ours);
        Self {
            lines: BufReader::new(read).lines(),
            out,
            next: 0,
            served,
        }
    }

    /// Connect and say hello, with these client capabilities.
    pub async fn with(hosts: Arc<dyn HostFactory>, capabilities: Value) -> Self {
        let mut client = Self::connect(hosts);
        let hello = json!({"protocolVersion": 1, "clientCapabilities": capabilities});
        client.call("initialize", hello).await.1.unwrap();
        client
    }

    pub async fn start(hosts: Arc<dyn HostFactory>) -> Self {
        Self::with(hosts, json!({})).await
    }

    pub async fn line(&mut self, line: &str) {
        self.out.write_all(line.as_bytes()).await.unwrap();
        self.out.write_all(b"\n").await.unwrap();
    }

    /// Send a request and give its id.
    pub async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.line(&message.to_string()).await;
        id
    }

    pub async fn notify(&mut self, method: &str, params: Value) {
        let message = json!({"jsonrpc": "2.0", "method": method, "params": params});
        self.line(&message.to_string()).await;
    }

    pub async fn reply(&mut self, id: &Value, result: Value) {
        let message = json!({"jsonrpc": "2.0", "id": id, "result": result});
        self.line(&message.to_string()).await;
    }

    /// The next message. The limit only ends a test that would hang.
    pub async fn read(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(60), self.lines.next_line())
            .await
            .expect("a message in time")
            .unwrap()
            .expect("the connection is open");
        let message: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(message["jsonrpc"], "2.0");
        message
    }

    /// The next message, which must be an update: its session and itself.
    pub async fn update(&mut self) -> (String, Value) {
        let message = self.read().await;
        assert_eq!(message["method"], "session/update", "{message}");
        let session = message["params"]["sessionId"].as_str().unwrap().to_string();
        (session, message["params"]["update"].clone())
    }

    /// The next message, which must be a permission question: id and params.
    pub async fn question(&mut self) -> (Value, Value) {
        let message = self.read().await;
        assert_eq!(message["method"], "session/request_permission", "{message}");
        (message["id"].clone(), message["params"].clone())
    }

    /// Everything up to the answer to `id`: the updates, then the answer, an
    /// error object as `Err`.
    pub async fn answer(&mut self, id: u64) -> (Vec<Value>, Result<Value, Value>) {
        let mut updates = Vec::new();
        loop {
            let message = self.read().await;
            if message["method"] == "session/update" {
                updates.push(message["params"]["update"].clone());
                continue;
            }
            assert_eq!(message["id"], id, "{message}");
            let answer = match message.get("error") {
                Some(error) => Err(error.clone()),
                None => Ok(message["result"].clone()),
            };
            return (updates, answer);
        }
    }

    pub async fn call(
        &mut self,
        method: &str,
        params: Value,
    ) -> (Vec<Value>, Result<Value, Value>) {
        let id = self.send(method, params).await;
        self.answer(id).await
    }

    /// Open a session and read past its commands.
    pub async fn open(&mut self) -> String {
        let (_, answer) = self
            .call("session/new", json!({"cwd": cwd(), "mcpServers": []}))
            .await;
        let id = answer.unwrap()["sessionId"].as_str().unwrap().to_string();
        let (_, commands) = self.update().await;
        assert_eq!(commands["sessionUpdate"], "available_commands_update");
        id
    }

    pub async fn say(&mut self, session: &str, text: &str) -> u64 {
        self.send("session/prompt", said(session, text)).await
    }

    /// What a load or a resume of `session` in the project folder asks for.
    pub fn setup_of(session: &str) -> Value {
        json!({"sessionId": session, "cwd": cwd(), "mcpServers": []})
    }

    /// Close the input, give every message that still comes, and what `serve`
    /// came to.
    pub async fn finish(self) -> (Vec<Value>, Result<(), AcpError>) {
        let Self {
            mut lines,
            mut out,
            served,
            ..
        } = self;
        out.shutdown().await.unwrap();
        let mut last = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            last.push(serde_json::from_str(&line).unwrap());
        }
        (last, served.await.unwrap())
    }

    /// Close the input, and give what `serve` came to.
    pub async fn leave(self) -> Result<(), AcpError> {
        let Self {
            lines, out, served, ..
        } = self;
        drop((lines, out));
        served.await.unwrap()
    }
}

pub fn said(session: &str, text: &str) -> Value {
    json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]})
}

/// The updates' kinds, in order.
pub fn kinds(updates: &[Value]) -> Vec<&str> {
    updates
        .iter()
        .map(|u| u["sessionUpdate"].as_str().unwrap())
        .collect()
}
