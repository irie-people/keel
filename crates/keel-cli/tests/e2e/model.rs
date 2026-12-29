//! The fake model server: the OpenAI chat-completions wire, and the parts of
//! Ollama's own wire keel asks about. It keeps every request and answers from a
//! script. A request it has no answer for is remembered, and fails the test.

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{oneshot, watch};

/// The limit on every wait: only so that a broken test ends.
pub const PATIENCE: Duration = Duration::from_secs(60);

pub enum Reply {
    Text(String),
    /// Tool calls, by name and input.
    Calls(Vec<(String, Value)>),
}

struct Step {
    /// Taken only by a request whose body holds this.
    when: Option<String>,
    reply: Reply,
    hold: Option<oneshot::Receiver<()>>,
}

#[derive(Default)]
struct Script {
    steps: Vec<Step>,
    /// The chat requests' bodies, in the order they came.
    chats: Vec<Value>,
    /// The path and body of everything else that was asked.
    others: Vec<(String, Value)>,
    /// Every chat request is refused with this status.
    broken: Option<u16>,
    unanswered: Vec<String>,
    /// Ollama's own wire: the models it has, and the one it has loaded.
    ollama_has: Vec<String>,
    ollama_loaded: Option<String>,
}

#[derive(Clone)]
pub struct Model {
    script: Arc<Mutex<Script>>,
    arrived: Arc<watch::Sender<usize>>,
    pub url: String,
}

impl Model {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let model = Self {
            script: Arc::default(),
            arrived: Arc::new(watch::Sender::new(0)),
            url,
        };
        let app = Router::new().fallback(handle).with_state(model.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        model
    }

    fn push(&self, when: Option<&str>, reply: Reply, hold: Option<oneshot::Receiver<()>>) {
        self.script.lock().unwrap().steps.push(Step {
            when: when.map(str::to_string),
            reply,
            hold,
        });
    }

    pub fn text(&self, text: &str) {
        self.push(None, Reply::Text(text.into()), None);
    }

    pub fn call(&self, name: &str, input: Value) {
        self.push(None, Reply::Calls(vec![(name.into(), input)]), None);
    }

    /// Refuse every chat request from now on, however often it is tried.
    pub fn broken(&self, status: u16) {
        self.script.lock().unwrap().broken = Some(status);
    }

    /// For when two agents talk at once: the step of a request holding `when`.
    pub fn text_when(&self, when: &str, text: &str) {
        self.push(Some(when), Reply::Text(text.into()), None);
    }

    pub fn call_when(&self, when: &str, name: &str, input: Value) {
        self.push(Some(when), Reply::Calls(vec![(name.into(), input)]), None);
    }

    /// An answer that waits until the test sends on the channel. Dropping the
    /// sender lets it go too.
    pub fn held(&self, text: &str) -> oneshot::Sender<()> {
        let (release, hold) = oneshot::channel();
        self.push(None, Reply::Text(text.into()), Some(hold));
        release
    }

    /// Ollama has these models, with this one in memory.
    pub fn ollama(&self, has: &[&str], loaded: Option<&str>) {
        let mut script = self.script.lock().unwrap();
        script.ollama_has = has.iter().map(|m| m.to_string()).collect();
        script.ollama_loaded = loaded.map(str::to_string);
    }

    pub fn requests(&self) -> Vec<Value> {
        self.script.lock().unwrap().chats.clone()
    }

    pub fn others(&self) -> Vec<(String, Value)> {
        self.script.lock().unwrap().others.clone()
    }

    /// Wait until the `n`th chat request has come.
    pub async fn asked(&self, n: usize) {
        let mut seen = self.arrived.subscribe();
        tokio::time::timeout(PATIENCE, seen.wait_for(|count| *count >= n))
            .await
            .unwrap_or_else(|_| panic!("the model was not asked {n} times"))
            .unwrap();
    }

    pub fn assert_all_answered(&self) {
        let unanswered = self.script.lock().unwrap().unanswered.clone();
        assert!(
            unanswered.is_empty(),
            "the model server was asked what it has no answer for: {unanswered:#?}"
        );
    }

    /// Every step was taken.
    pub fn assert_used_up(&self) {
        let left = self.script.lock().unwrap().steps.len();
        assert_eq!(left, 0, "steps of the script nobody asked for");
    }
}

/// The text of the message at `request` that answers the call `id`.
pub fn tool_result(request: &Value, id: &str) -> String {
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == id)
        .unwrap_or_else(|| panic!("no result of {id} in {request:#}"))["content"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The names of the tools a request offers.
pub fn tool_names(request: &Value) -> Vec<String> {
    request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| t["function"]["name"].as_str().unwrap().to_string())
        .collect()
}

/// The id the fake gives the `n`th call (from 0) of the `m`th chat request.
pub fn call_id(request: usize, call: usize) -> String {
    format!("call-{request}-{call}")
}

fn sse(chunks: Vec<Value>) -> Response {
    let mut body = String::new();
    for chunk in chunks {
        body.push_str(&format!("data: {chunk}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    ([("content-type", "text/event-stream")], body).into_response()
}

fn chunk(delta: Value, finish: Option<&str>) -> Value {
    json!({"id": "chatcmpl-test", "model": "test-model",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
}

fn answer(reply: Reply, request: usize) -> Response {
    let usage = json!({"id": "chatcmpl-test", "model": "test-model", "choices": [],
        "usage": {"prompt_tokens": 100, "completion_tokens": 10}});
    match reply {
        Reply::Text(text) => sse(vec![
            chunk(json!({"content": text}), None),
            chunk(json!({}), Some("stop")),
            usage,
        ]),
        Reply::Calls(calls) => {
            let mut chunks = Vec::new();
            for (n, (name, input)) in calls.into_iter().enumerate() {
                let arguments = input.to_string();
                let (head, tail) = arguments.split_at(arguments.len() / 2);
                chunks.push(chunk(
                    json!({"tool_calls": [{"index": n, "id": call_id(request, n), "type": "function",
                        "function": {"name": name, "arguments": head}}]}),
                    None,
                ));
                chunks.push(chunk(
                    json!({"tool_calls": [{"index": n, "function": {"arguments": tail}}]}),
                    None,
                ));
            }
            chunks.push(chunk(json!({}), Some("tool_calls")));
            chunks.push(usage);
            sse(chunks)
        }
    }
}

/// An Ollama reply to `/api/chat`: NDJSON, one line of text and one of the end.
fn ollama_answer(model: &Value, text: &str) -> Response {
    let lines = format!(
        "{}\n{}\n",
        json!({"model": model, "message": {"role": "assistant", "content": text}, "done": false}),
        json!({"model": model, "message": {"role": "assistant", "content": ""}, "done": true,
            "done_reason": "stop", "prompt_eval_count": 100, "eval_count": 10}),
    );
    ([("content-type", "application/x-ndjson")], lines).into_response()
}

async fn handle(State(model): State<Model>, uri: Uri, body: Bytes) -> Response {
    let path = uri.path().to_string();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if path == "/v1/chat/completions" || path == "/api/chat" {
        let (step, request) = {
            let mut script = model.script.lock().unwrap();
            let text = body.to_string();
            let request = script.chats.len();
            script.chats.push(body.clone());
            if let Some(status) = script.broken {
                drop(script);
                model.arrived.send_modify(|count| *count += 1);
                // The server's own words, so that a test can find them.
                let said = json!({"error": {"message": "the fake server is broken on purpose"}});
                return (StatusCode::from_u16(status).unwrap(), said.to_string()).into_response();
            }
            let found = script
                .steps
                .iter()
                .position(|s| s.when.as_ref().is_none_or(|w| text.contains(w.as_str())));
            let step = found.map(|n| script.steps.remove(n));
            if step.is_none() {
                script.unanswered.push(format!("{path}: {body:#}"));
            }
            (step, request)
        };
        model.arrived.send_modify(|count| *count += 1);
        // 400, which keel does not try again.
        let Some(step) = step else {
            return (StatusCode::BAD_REQUEST, "no answer in the script").into_response();
        };
        if let Some(hold) = step.hold {
            let _ = hold.await;
        }
        return match step.reply {
            Reply::Text(text) if path == "/api/chat" => ollama_answer(&body["model"], &text),
            reply => answer(reply, request),
        };
    }
    let mut script = model.script.lock().unwrap();
    script.others.push((path.clone(), body));
    let named = |name: &String| json!({"name": name, "model": name});
    match path.as_str() {
        "/api/tags" => {
            axum::Json(json!({"models": script.ollama_has.iter().map(named).collect::<Vec<_>>()}))
                .into_response()
        }
        "/api/ps" => {
            let loaded: Vec<Value> = script
                .ollama_loaded
                .iter()
                .map(|name| json!({"name": name, "model": name, "context_length": 32768}))
                .collect();
            axum::Json(json!({"models": loaded})).into_response()
        }
        "/api/show" => axum::Json(json!({"capabilities": ["completion", "tools"],
            "model_info": {"general.architecture": "test", "test.context_length": 32768}}))
        .into_response(),
        _ => {
            script.unanswered.push(path);
            (StatusCode::NOT_FOUND, "no such route").into_response()
        }
    }
}
