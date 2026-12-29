//! The provider against a fake Messages API (axum on 127.0.0.1:0).

use super::*;
use crate::auth::tests::fake_chain;
use crate::stream::tests::RECORDED;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::Response;
use keel_core::Message;
use keel_core::provider::{StopReason, complete};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// One scripted answer of the fake server.
enum Reply {
    Full {
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: String,
    },
    /// A 200 that sends `body` and then never ends.
    Hang(String),
}

fn sse(body: &str) -> Reply {
    Reply::Full {
        status: 200,
        headers: vec![("content-type", "text/event-stream".into())],
        body: body.to_string(),
    }
}

fn error(status: u16, kind: &str, message: &str, headers: Vec<(&'static str, String)>) -> Reply {
    Reply::Full {
        status,
        headers,
        body: serde_json::json!({"type": "error", "error": {"type": kind, "message": message}})
            .to_string(),
    }
}

/// A request the fake server saw.
struct Seen {
    path: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

#[derive(Default)]
struct Script {
    replies: VecDeque<Reply>,
    seen: Vec<Seen>,
}

type Shared = Arc<Mutex<Script>>;

async fn handle(state: Shared, req: Request<Body>) -> Response {
    let path = req
        .uri()
        .path_and_query()
        .map(|p| p.to_string())
        .unwrap_or_default();
    let headers = req.headers().clone();
    let body = axum::body::to_bytes(req.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    let reply = {
        let mut s = state.lock().unwrap();
        s.seen.push(Seen {
            path,
            headers,
            body,
        });
        s.replies.pop_front()
    };
    match reply {
        Some(Reply::Full {
            status,
            headers,
            body,
        }) => {
            let mut b = Response::builder().status(StatusCode::from_u16(status).unwrap());
            for (k, v) in headers {
                b = b.header(k, v);
            }
            b.body(Body::from(body)).unwrap()
        }
        Some(Reply::Hang(first)) => {
            let chunks =
                futures::stream::iter(vec![Ok::<_, std::io::Error>(bytes::Bytes::from(first))])
                    .chain(futures::stream::pending());
            Response::builder()
                .status(200)
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(chunks))
                .unwrap()
        }
        None => Response::builder()
            .status(500)
            .body(Body::from("script ran out"))
            .unwrap(),
    }
}

/// Start a fake API with these replies; returns its base URL and its state.
async fn server(replies: Vec<Reply>) -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(Script {
        replies: replies.into(),
        seen: Vec::new(),
    }));
    let s = state.clone();
    let app = axum::Router::new().fallback(move |req: Request<Body>| handle(s.clone(), req));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), state)
}

/// A fixed API key that counts its lookups.
#[derive(Default)]
struct FixedKey {
    calls: AtomicUsize,
}

#[async_trait]
impl CredentialSource for FixedKey {
    async fn credential(&self) -> Result<Credential, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Credential::ApiKey("sk-test".into()))
    }
}

const FAST: RetryPolicy = RetryPolicy {
    attempts: 4,
    base: Duration::ZERO,
    cap: Duration::ZERO,
    retry_after_cap: Duration::ZERO,
};

fn provider(base: &str) -> AnthropicProvider {
    provider_with(base, Arc::new(FixedKey::default()))
}

fn provider_with(base: &str, creds: Arc<dyn CredentialSource>) -> AnthropicProvider {
    let cfg = ProviderConfig::Anthropic {
        base_url: Some(format!("{base}/")),
        api_key_env: None,
    };
    AnthropicProvider::new("anthropic", &cfg)
        .unwrap()
        .with_credentials(creds)
        .with_retry(FAST)
}

fn request() -> ModelRequest {
    ModelRequest::simple("claude-opus-5-5", vec![Message::user("hi")])
}

fn header<'a>(seen: &'a Seen, name: &str) -> Option<&'a str> {
    seen.headers.get(name).and_then(|v| v.to_str().ok())
}

#[test]
fn new_rejects_another_kind() {
    let cfg = ProviderConfig::Ollama {
        base_url: None,
        num_ctx: None,
        think: None,
        at_once: None,
    };
    assert!(matches!(
        AnthropicProvider::new("anthropic", &cfg),
        Err(ProviderError::InvalidRequest(_))
    ));
    let p = AnthropicProvider::new(
        "work",
        &ProviderConfig::Anthropic {
            base_url: None,
            api_key_env: None,
        },
    )
    .unwrap();
    assert_eq!(p.name(), "work");
    assert_eq!(p.base_url, "https://api.anthropic.com");
    assert_eq!(p.model_info("claude-opus-5-5").unwrap().provider, "work");
    assert!(p.model_info("llama").is_none());
}

#[tokio::test]
async fn headers_version_and_api_key() {
    let (base, state) = server(vec![sse(RECORDED)]).await;
    let p = provider(&base);
    let resp = complete(&p, request(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(resp.stop, StopReason::ToolUse);
    let s = state.lock().unwrap();
    let seen = &s.seen[0];
    assert_eq!(seen.path, "/v1/messages");
    assert_eq!(header(seen, "anthropic-version"), Some("2026-10-21"));
    assert_eq!(header(seen, "x-api-key"), Some("sk-test"));
    assert_eq!(header(seen, "authorization"), None);
    assert_eq!(header(seen, "accept"), Some("text/event-stream"));
    assert_eq!(header(seen, "content-type"), Some("application/json"));
    assert_eq!(
        header(seen, "user-agent"),
        Some(format!("keel/{}", keel_core::VERSION).as_str())
    );
    let body: Value = serde_json::from_slice(&seen.body).unwrap();
    assert_eq!(body["model"], "claude-opus-5-5");
    assert_eq!(body["stream"], true);
}

#[tokio::test]
async fn bearer_when_only_token() {
    let (base, state) = server(vec![sse(RECORDED)]).await;
    let runs = Arc::new(AtomicUsize::new(0));
    let chain = fake_chain(&[("ANTHROPIC_AUTH_TOKEN", "tok-env")], runs.clone());
    let p = provider_with(&base, Arc::new(chain));
    complete(&p, request(), CancellationToken::new())
        .await
        .unwrap();
    let s = state.lock().unwrap();
    assert_eq!(header(&s.seen[0], "authorization"), Some("Bearer tok-env"));
    assert_eq!(header(&s.seen[0], "x-api-key"), None);
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ant_token_used_last_and_refreshed_on_401() {
    let (base, state) = server(vec![
        error(401, "authentication_error", "token expired", vec![]),
        sse(RECORDED),
    ])
    .await;
    let runs = Arc::new(AtomicUsize::new(0));
    let p = provider_with(&base, Arc::new(fake_chain(&[], runs.clone())));
    complete(&p, request(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        runs.load(Ordering::SeqCst),
        2,
        "run once, then once more after the 401"
    );
    let s = state.lock().unwrap();
    assert_eq!(header(&s.seen[0], "authorization"), Some("Bearer tok1"));
    assert_eq!(header(&s.seen[1], "authorization"), Some("Bearer tok2"));
}

#[tokio::test]
async fn second_401_is_auth() {
    let (base, state) = server(vec![
        error(401, "authentication_error", "bad key", vec![]),
        error(401, "authentication_error", "bad key", vec![]),
    ])
    .await;
    let key = Arc::new(FixedKey::default());
    let p = provider_with(&base, key.clone());
    let err = p
        .stream(request(), CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert!(matches!(err, ProviderError::Auth(m) if m.contains("bad key")));
    assert_eq!(state.lock().unwrap().seen.len(), 2);
    assert_eq!(key.calls.load(Ordering::SeqCst), 2, "lookup, then refresh");
}

#[tokio::test]
async fn retries_429_529_500_then_succeeds_honouring_retry_after() {
    let (base, state) = server(vec![
        error(
            429,
            "rate_limit_error",
            "slow down",
            vec![("retry-after", "7".into())],
        ),
        error(529, "overloaded_error", "Overloaded", vec![]),
        error(500, "api_error", "oops", vec![]),
        sse(RECORDED),
    ])
    .await;
    let resp = complete(&provider(&base), request(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(resp.id.as_deref(), Some("msg_1"));
    assert_eq!(state.lock().unwrap().seen.len(), 4);

    // The wait the 429 asked for is read from its header (the policy above
    // caps it at zero so the test does not sleep; retry.rs checks the cap).
    let (base, _) = server(vec![error(
        429,
        "rate_limit_error",
        "slow down",
        vec![("retry-after", "7".into())],
    )])
    .await;
    let p = provider(&base).with_retry(RetryPolicy {
        attempts: 1,
        ..FAST
    });
    let err = p
        .stream(request(), CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert_eq!(err.retry_after(), Some(Duration::from_secs(7)));
    assert_eq!(
        RetryPolicy::default().delay(0, err.retry_after()),
        Duration::from_secs(7)
    );
}

#[tokio::test]
async fn gives_up_after_attempts() {
    let replies = (0..6)
        .map(|_| error(529, "overloaded_error", "Overloaded", vec![]))
        .collect();
    let (base, state) = server(replies).await;
    let err = provider(&base)
        .stream(request(), CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert!(matches!(err, ProviderError::Overloaded(_)));
    assert_eq!(state.lock().unwrap().seen.len(), 4);
}

#[tokio::test]
async fn network_errors_are_retried_then_network() {
    // Bind and drop a listener: its port refuses connections.
    let addr = {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap()
    };
    let err = provider(&format!("http://{addr}"))
        .stream(request(), CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert!(matches!(err, ProviderError::Network(_)), "{err:?}");
}

#[tokio::test]
async fn spend_limit_429_not_retried() {
    let body = serde_json::json!({
        "type": "error",
        "error": {"type": "rate_limit_error", "message": "You have reached your API usage limits",
                  "details": {"error_code": "enforced_spend_limit_reached"}}
    })
    .to_string();
    let (base, state) = server(vec![
        Reply::Full {
            status: 429,
            headers: vec![],
            body,
        },
        sse(RECORDED),
    ])
    .await;
    let err = provider(&base)
        .stream(request(), CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert!(matches!(&err, ProviderError::Other(m) if m.starts_with("spend limit reached")));
    assert_eq!(state.lock().unwrap().seen.len(), 1);
}

#[tokio::test]
async fn x_should_retry_false_not_retried() {
    let (base, state) = server(vec![
        error(
            500,
            "api_error",
            "do not retry",
            vec![
                ("x-should-retry", "false".into()),
                ("request-id", "req_9".into()),
            ],
        ),
        sse(RECORDED),
    ])
    .await;
    let err = provider(&base)
        .stream(request(), CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&err, ProviderError::Server { status: 500, message } if message.contains("req_9"))
    );
    assert_eq!(state.lock().unwrap().seen.len(), 1);
}

#[tokio::test]
async fn http_prompt_too_long_is_context_too_long() {
    let (base, _) = server(vec![error(
        400,
        "invalid_request_error",
        "prompt is too long: 1200000 tokens > 1000000 maximum",
        vec![],
    )])
    .await;
    let err = provider(&base)
        .stream(request(), CancellationToken::new())
        .await
        .err()
        .unwrap();
    assert!(matches!(err, ProviderError::ContextTooLong(_)));
}

#[tokio::test]
async fn stream_without_message_stop_is_stream_error() {
    let cut = RECORDED.split("event: message_delta").next().unwrap();
    let (base, _) = server(vec![sse(cut)]).await;
    let mut s = provider(&base)
        .stream(request(), CancellationToken::new())
        .await
        .unwrap();
    let mut last = None;
    while let Some(ev) = s.next().await {
        last = Some(ev);
    }
    assert_eq!(last, Some(Err(ProviderError::Stream("ended early".into()))));
}

#[tokio::test]
async fn cancel_ends_stream_with_cancelled() {
    let start = RECORDED.split("event: ping").next().unwrap();
    let (base, _) = server(vec![Reply::Hang(start.to_string())]).await;
    let cancel = CancellationToken::new();
    let mut s = provider(&base)
        .stream(request(), cancel.clone())
        .await
        .unwrap();
    assert!(matches!(
        s.next().await,
        Some(Ok(StreamEvent::MessageStart { .. }))
    ));
    assert!(matches!(s.next().await, Some(Ok(StreamEvent::Usage(_)))));
    cancel.cancel();
    assert_eq!(s.next().await, Some(Err(ProviderError::Cancelled)));
    assert_eq!(s.next().await, None);

    // Cancelled before anything is sent.
    let done = CancellationToken::new();
    done.cancel();
    let err = provider(&base).stream(request(), done).await.err();
    assert_eq!(err, Some(ProviderError::Cancelled));
}

#[tokio::test]
async fn list_models_fills_catalog() {
    let page1 = serde_json::json!({
        "data": [
            {"type": "model", "id": "claude-opus-5-5", "display_name": "Claude Opus 5.5",
             "max_input_tokens": 900_000, "max_tokens": 100_000},
        ],
        "has_more": true, "first_id": "claude-opus-5-5", "last_id": "claude-opus-5-5"
    });
    let page2 = serde_json::json!({
        "data": [{"type": "model", "id": "claude-newer-6", "display_name": "Claude Newer 6"}],
        "has_more": false, "last_id": "claude-newer-6"
    });
    let json = |v: Value| Reply::Full {
        status: 200,
        headers: vec![("content-type", "application/json".into())],
        body: v.to_string(),
    };
    let (base, state) = server(vec![json(page1), json(page2)]).await;
    let p = provider(&base);
    let models = p.list_models().await.unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].context_window, 900_000);
    assert_eq!(models[0].max_output_tokens, 100_000);
    assert!(models[0].pricing.is_some());
    assert_eq!(models[1].display_name, "Claude Newer 6");
    assert_eq!(models[1].context_window, 200_000);
    assert!(models[1].pricing.is_none());
    // What was learned now answers model_info.
    assert_eq!(
        p.model_info("claude-opus-5-5").unwrap().context_window,
        900_000
    );
    let s = state.lock().unwrap();
    assert_eq!(s.seen[0].path, "/v1/models?limit=1000");
    assert_eq!(
        s.seen[1].path,
        "/v1/models?limit=1000&after_id=claude-opus-5-5"
    );
    assert_eq!(header(&s.seen[0], "accept"), Some("application/json"));
}

#[tokio::test]
async fn count_tokens_drops_stream_and_max_tokens() {
    let (base, state) = server(vec![
        Reply::Full {
            status: 200,
            headers: vec![("content-type", "application/json".into())],
            body: r#"{"input_tokens": 1234}"#.into(),
        },
        error(500, "api_error", "down", vec![]),
    ])
    .await;
    let p = provider(&base);
    assert_eq!(p.count_tokens(&request()).await, Ok(Some(1234)));
    assert_eq!(p.count_tokens(&request()).await, Ok(None));
    let s = state.lock().unwrap();
    assert_eq!(s.seen.len(), 2, "count_tokens does not retry");
    assert_eq!(s.seen[0].path, "/v1/messages/count_tokens");
    let body: Value = serde_json::from_slice(&s.seen[0].body).unwrap();
    assert!(body.get("max_tokens").is_none() && body.get("stream").is_none());
    assert_eq!(body["model"], "claude-opus-5-5");
}

#[test]
fn source_never_reads_claude_code_credentials() {
    let sources = [
        include_str!("lib.rs"),
        include_str!("auth.rs"),
        include_str!("body.rs"),
        include_str!("catalog.rs"),
        include_str!("errors.rs"),
        include_str!("retry.rs"),
        include_str!("sse.rs"),
        include_str!("stream.rs"),
        include_str!("tests.rs"),
    ];
    let banned = [
        [".cla", "ude/"].concat(),
        ["key", "chain"].concat(),
        ["credentials", ".json"].concat(),
    ];
    for src in sources {
        for b in &banned {
            assert!(!src.to_lowercase().contains(b.as_str()), "found {b}");
        }
    }
}
