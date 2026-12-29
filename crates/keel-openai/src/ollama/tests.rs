use super::*;
use crate::testutil::{Reply, serve};
use keel_core::message::ImageSource;
use keel_core::provider::SystemBlock;
use keel_core::{ToolSpec, tool::INVALID_INPUT_KEY};
use serde_json::json;

fn opts() -> Options {
    Options {
        num_ctx: 8192,
        think: None,
    }
}

fn names() -> BTreeMap<String, String> {
    BTreeMap::new()
}

fn tool_use(id: &str, name: &str, input: Value) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
    }
}

#[test]
fn body_always_sends_num_ctx_and_num_predict() {
    let mut req = ModelRequest::simple("m", vec![Message::user("hi")]);
    req.max_tokens = 16_000;
    let body = build_body(&req, &opts(), &names());
    assert_eq!(body["options"]["num_ctx"], 8192);
    assert_eq!(
        body["options"]["num_predict"], 2048,
        "capped at a quarter of num_ctx"
    );
    assert_eq!(body["stream"], true);
    assert_eq!(body["keep_alive"], "30m");
    req.max_tokens = 100;
    let body = build_body(&req, &opts(), &names());
    assert_eq!(body["options"]["num_predict"], 100);
    assert!(body.get("tools").is_none());
    assert!(body.get("think").is_none());
}

#[test]
fn body_joins_system_blocks_and_keeps_inline_system() {
    let mut req = ModelRequest::simple(
        "m",
        vec![
            Message::user("a"),
            Message::system("note"),
            Message::user("b"),
        ],
    );
    req.system = vec![SystemBlock::new("one"), SystemBlock::cached("two")];
    let body = build_body(&req, &opts(), &names());
    let m = body["messages"].as_array().unwrap();
    assert_eq!(m[0], json!({"role": "system", "content": "one\n\ntwo"}));
    assert_eq!(m[1]["role"], "user");
    assert_eq!(m[2], json!({"role": "system", "content": "note"}));
    assert_eq!(m[3]["content"], "b");
}

#[test]
fn body_user_text_joined_and_images_are_bare_base64() {
    let msg = Message::new(
        Role::User,
        vec![
            ContentBlock::text("a"),
            ContentBlock::Image {
                source: ImageSource {
                    media_type: "image/png".into(),
                    data: "QUJD".into(),
                },
            },
            ContentBlock::text("b"),
        ],
    );
    let body = build_body(&ModelRequest::simple("m", vec![msg]), &opts(), &names());
    assert_eq!(
        body["messages"][0],
        json!({"role": "user", "content": "a\nb", "images": ["QUJD"]})
    );
}

#[test]
fn body_tool_calls_arguments_are_objects() {
    let msgs = vec![
        Message::user("go"),
        Message::new(
            Role::Assistant,
            vec![
                ContentBlock::Thinking {
                    thinking: "hmm".into(),
                    signature: None,
                },
                ContentBlock::text("reading"),
                tool_use("t1", "Read", json!({"file_path": "/a"})),
            ],
        ),
    ];
    let mut req = ModelRequest::simple("m", msgs);
    req.tools = vec![ToolSpec::new(
        "Read",
        "Read a file",
        json!({"type": "object", "properties": {}}),
    )];
    let body = build_body(&req, &opts(), &names());
    let a = &body["messages"][1];
    assert_eq!(a["role"], "assistant");
    assert_eq!(a["content"], "reading");
    assert_eq!(a["thinking"], "hmm");
    assert_eq!(
        a["tool_calls"],
        json!([{"function": {"name": "Read", "arguments": {"file_path": "/a"}}}])
    );
    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][0]["function"]["name"], "Read");
    assert_eq!(
        body["tools"][0]["function"]["parameters"],
        json!({"type": "object", "properties": {}})
    );
}

#[test]
fn body_tool_results_become_tool_messages_in_order_with_names() {
    let msgs = vec![
        Message::user("go"),
        Message::new(
            Role::Assistant,
            vec![
                tool_use("t1", "Read", json!({"file_path": "/a"})),
                tool_use("t2", "Bash", json!({"command": "ls"})),
            ],
        ),
        Message::new(
            Role::User,
            vec![
                ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: vec![
                        ToolResultContent::text("line1"),
                        ToolResultContent::text("line2"),
                    ],
                    is_error: false,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "t2".into(),
                    content: vec![ToolResultContent::Image {
                        source: ImageSource {
                            media_type: "image/png".into(),
                            data: "QUJD".into(),
                        },
                    }],
                    is_error: false,
                },
                ContentBlock::text("and then?"),
            ],
        ),
    ];
    let body = build_body(&ModelRequest::simple("m", msgs), &opts(), &names());
    let m = body["messages"].as_array().unwrap();
    assert_eq!(
        m[2],
        json!({"role": "tool", "tool_name": "Read", "content": "line1\nline2"})
    );
    assert_eq!(
        m[3],
        json!({"role": "tool", "tool_name": "Bash", "content": "[image omitted]"})
    );
    assert_eq!(m[4], json!({"role": "user", "content": "and then?"}));
}

#[test]
fn body_tool_name_falls_back_to_the_supplied_map() {
    let msgs = vec![Message::new(
        Role::User,
        vec![ContentBlock::tool_result("old", "x", false)],
    )];
    let mut known = BTreeMap::new();
    known.insert("old".to_string(), "Grep".to_string());
    let body = build_body(&ModelRequest::simple("m", msgs), &opts(), &known);
    assert_eq!(body["messages"][0]["tool_name"], "Grep");
}

#[test]
fn body_drops_signed_thinking_and_opaque() {
    let msgs = vec![
        Message::user("go"),
        Message::new(
            Role::Assistant,
            vec![
                ContentBlock::Thinking {
                    thinking: "secret".into(),
                    signature: Some("sig".into()),
                },
                ContentBlock::RedactedThinking { data: "zzz".into() },
                ContentBlock::Opaque {
                    provider: "anthropic".into(),
                    raw: json!({"a": 1}),
                },
                ContentBlock::text("answer"),
            ],
        ),
    ];
    let body = build_body(&ModelRequest::simple("m", msgs), &opts(), &names());
    assert_eq!(
        body["messages"][1],
        json!({"role": "assistant", "content": "answer"})
    );
}

#[test]
fn body_think_follows_capability_and_mode() {
    use ThinkingMode::{Auto, Off};
    assert_eq!(resolve_think(Some(false), true, Auto), Some(false));
    assert_eq!(resolve_think(Some(true), false, Off), Some(true));
    assert_eq!(resolve_think(None, true, Auto), Some(true));
    assert_eq!(resolve_think(None, true, Off), Some(false));
    assert_eq!(resolve_think(None, false, Auto), None);
    assert_eq!(resolve_think(None, false, Off), None);
    let req = ModelRequest::simple("m", vec![Message::user("hi")]);
    let with = |think| Options {
        num_ctx: 8192,
        think,
    };
    assert_eq!(build_body(&req, &with(Some(true)), &names())["think"], true);
    assert_eq!(
        build_body(&req, &with(Some(false)), &names())["think"],
        false
    );
    assert!(
        build_body(&req, &with(None), &names())
            .get("think")
            .is_none()
    );
}

#[test]
fn base_url_resolution() {
    assert_eq!(resolve_base_url(None, None), "http://127.0.0.1:11434");
    assert_eq!(
        resolve_base_url(None, Some("0.0.0.0:11434")),
        "http://0.0.0.0:11434"
    );
    assert_eq!(
        resolve_base_url(None, Some("https://example.com/")),
        "https://example.com"
    );
    assert_eq!(
        resolve_base_url(Some("http://example.com:1"), Some("elsewhere")),
        "http://example.com:1"
    );
    assert_eq!(resolve_base_url(Some(" "), None), "http://127.0.0.1:11434");
}

const REPLY: &str = concat!(
    r#"{"model":"m1","message":{"role":"assistant","content":"","thinking":"Let me"},"done":false}"#,
    "\n",
    r#"{"model":"m1","message":{"role":"assistant","content":"","thinking":" think."},"done":false}"#,
    "\n",
    r#"{"model":"m1","message":{"role":"assistant","content":"Hel"},"done":false}"#,
    "\n",
    r#"{"model":"m1","message":{"role":"assistant","content":"lo é"},"done":false}"#,
    "\n",
    r#"{"model":"m1","message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":"Read","arguments":{"file_path":"/a"}}}]},"done":false}"#,
    "\n",
    r#"{"model":"m1","message":{"role":"assistant","content":""},"done":true,"done_reason":"stop","prompt_eval_count":12,"eval_count":7}"#,
    "\n",
);

fn run(chunks: &[&[u8]]) -> Vec<Result<StreamEvent, ProviderError>> {
    let mut a = Assembler::new("ollama", "m1", Arc::new(IdGen::with_seed(0xab)));
    let mut out = Vec::new();
    for c in chunks {
        out.extend(a.push(c));
    }
    out.extend(a.finish());
    out
}

fn completed(events: &[Result<StreamEvent, ProviderError>]) -> ModelResponse {
    events
        .iter()
        .find_map(|e| match e {
            Ok(StreamEvent::Completed(r)) => Some(r.clone()),
            _ => None,
        })
        .expect("a Completed event")
}

#[test]
fn ndjson_split_across_chunks() {
    let whole = run(&[REPLY.as_bytes()]);
    assert!(whole.iter().all(Result::is_ok));
    let bytes = REPLY.as_bytes();
    for i in 0..=bytes.len() {
        let split = run(&[&bytes[..i], &bytes[i..]]);
        assert_eq!(split, whole, "split at byte {i}");
    }
}

#[test]
fn stream_thinking_text_and_usage() {
    let events = run(&[REPLY.as_bytes()]);
    let ev: Vec<StreamEvent> = events.iter().cloned().map(Result::unwrap).collect();
    assert_eq!(
        ev[0],
        StreamEvent::MessageStart {
            id: None,
            model: "m1".into()
        }
    );
    assert!(ev.contains(&StreamEvent::ThinkingDelta {
        index: 0,
        text: "Let me".into()
    }));
    assert!(ev.contains(&StreamEvent::TextDelta {
        index: 1,
        text: "Hel".into()
    }));
    assert!(ev.contains(&StreamEvent::ToolUseStart {
        index: 2,
        id: "ollama_ab_0".into(),
        name: "Read".into()
    }));
    assert!(ev.contains(&StreamEvent::ToolInputDelta {
        index: 2,
        partial_json: r#"{"file_path":"/a"}"#.into()
    }));
    let stops: Vec<usize> = ev
        .iter()
        .filter_map(|e| match e {
            StreamEvent::BlockStop { index } => Some(*index),
            _ => None,
        })
        .collect();
    assert_eq!(stops, vec![0, 1, 2]);
    let usage = Usage {
        input_tokens: 12,
        output_tokens: 7,
        ..Usage::default()
    };
    let n = ev.len();
    assert_eq!(ev[n - 2], StreamEvent::Usage(usage));
    let r = completed(&events);
    assert_eq!(r.stop, StopReason::ToolUse);
    assert_eq!(r.usage, usage);
    assert_eq!(r.model, "m1");
    assert_eq!(r.provider, "ollama");
    assert_eq!(
        r.message.content,
        vec![
            ContentBlock::Thinking {
                thinking: "Let me think.".into(),
                signature: None
            },
            ContentBlock::text("Hello é"),
            tool_use("ollama_ab_0", "Read", json!({"file_path": "/a"})),
        ]
    );
}

#[test]
fn text_without_thinking_is_block_zero() {
    let line = concat!(
        r#"{"model":"m","message":{"content":"hi"},"done":false}"#,
        "\n",
        r#"{"model":"m","message":{"content":""},"done":true,"done_reason":"stop"}"#,
        "\n",
    );
    let events = run(&[line.as_bytes()]);
    assert!(events.contains(&Ok(StreamEvent::TextDelta {
        index: 0,
        text: "hi".into()
    })));
    assert_eq!(completed(&events).stop, StopReason::EndTurn);
}

#[test]
fn stream_tool_call_gets_unique_ids_across_requests() {
    let line = concat!(
        r#"{"message":{"tool_calls":[{"function":{"name":"A","arguments":{}}},{"function":{"name":"B","arguments":{}}}]},"done":true}"#,
        "\n"
    );
    let ids = Arc::new(IdGen::with_seed(7));
    let mut seen = Vec::new();
    for _ in 0..2 {
        let mut a = Assembler::new("ollama", "m", ids.clone());
        let mut events = a.push(line.as_bytes());
        events.extend(a.finish());
        for e in events {
            if let Ok(StreamEvent::ToolUseStart { id, .. }) = e {
                seen.push(id);
            }
        }
    }
    assert_eq!(
        seen,
        vec!["ollama_7_0", "ollama_7_1", "ollama_7_2", "ollama_7_3"]
    );
    assert_ne!(IdGen::with_seed(1).next_id(), IdGen::with_seed(2).next_id());
}

#[test]
fn stream_arguments_as_string_are_parsed_and_invalid_gets_marker() {
    let line = concat!(
        r#"{"message":{"tool_calls":[{"function":{"name":"A","arguments":"{\"x\": 1}"}},{"function":{"name":"B","arguments":"{\"x\": "}}]},"done":true}"#,
        "\n"
    );
    let r = completed(&run(&[line.as_bytes()]));
    assert_eq!(
        r.message.content,
        vec![
            tool_use("ollama_ab_0", "A", json!({"x": 1})),
            tool_use("ollama_ab_1", "B", json!({INVALID_INPUT_KEY: "{\"x\": "})),
        ]
    );
}

#[test]
fn stream_done_reason_length_is_max_tokens() {
    let line = concat!(
        r#"{"message":{"content":"cut"},"done":false}"#,
        "\n",
        r#"{"message":{"content":""},"done":true,"done_reason":"length"}"#,
        "\n",
    );
    assert_eq!(
        completed(&run(&[line.as_bytes()])).stop,
        StopReason::MaxTokens
    );
}

#[test]
fn stream_error_line_not_found_is_unknown_model() {
    let events = run(&[br#"{"error":"model 'zzz' not found"}"#, b"\n"]);
    assert_eq!(
        events,
        vec![Err(ProviderError::UnknownModel(
            "m1: run `ollama pull m1`".into()
        ))]
    );
    let other = run(&[b"{\"error\":\"out of memory\"}\n"]);
    assert_eq!(
        other,
        vec![Err(ProviderError::Stream("out of memory".into()))]
    );
}

/// A line in front of the server keeps a waiting request alive with empty
/// lines, and says so in the stream when it gives one up.
#[test]
fn empty_lines_while_waiting_are_skipped_and_a_late_error_is_told() {
    let events = run(&[b"\n", b"\r\n\n", b"{\"error\":\"the line is full\"}\n"]);
    assert_eq!(
        events,
        vec![Err(ProviderError::Stream("the line is full".into()))]
    );
}

#[test]
fn stream_ending_before_done_is_an_error() {
    let events = run(&[b"{\"message\":{\"content\":\"hi\"},\"done\":false}\n"]);
    assert!(matches!(events.last(), Some(Err(ProviderError::Stream(_)))));
}

// ---- against a fake server ----

fn provider(base: &str, num_ctx: impl Into<Option<u32>>) -> OllamaProvider {
    OllamaProvider::new(
        "ollama",
        &ProviderConfig::Ollama {
            base_url: Some(base.to_string()),
            num_ctx: num_ctx.into(),
            think: None,
            at_once: None,
        },
    )
    .unwrap()
    .with_retry(RetryPolicy::immediate())
}

async fn collect(
    p: &OllamaProvider,
    model: &str,
) -> Result<Vec<Result<StreamEvent, ProviderError>>, ProviderError> {
    let req = ModelRequest::simple(model, vec![Message::user("hi")]);
    let mut s = match p.stream(req, CancellationToken::new()).await {
        Ok(s) => s,
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    while let Some(ev) = s.next().await {
        out.push(ev);
    }
    Ok(out)
}

const SHOW: &str = r#"{"capabilities":["completion","tools","thinking"],
  "model_info":{"general.architecture":"qwen4exp","qwen4exp.context_length":1048576}}"#;

#[tokio::test]
async fn discover_reads_context_length_and_capabilities_and_caps_window() {
    let (fake, base) = serve().await;
    fake.script("/api/show", vec![Reply::ok(SHOW)]);
    let p = provider(&base, 65_536);
    let info = p.discover("q").await.unwrap();
    assert_eq!(info.context_window, 65_536, "capped by num_ctx");
    assert!(info.supports_thinking && info.supports_tools && !info.supports_images);
    assert_eq!(info.pricing, Some(Pricing::FREE));
    p.discover("q").await.unwrap();
    assert_eq!(
        fake.bodies("/api/show"),
        vec![json!({"model": "q"})],
        "cached after the first call"
    );
    assert!(p.model_info("q").unwrap().supports_thinking);

    // A model shorter than num_ctx keeps its own length.
    fake.script(
        "/api/show",
        vec![Reply::ok(
            r#"{"capabilities":["completion","vision"],"model_info":{"general.architecture":"x","x.context_length":4096}}"#,
        )],
    );
    let small = p.discover("small").await.unwrap();
    assert_eq!(small.context_window, 4096);
    assert!(small.supports_images && !small.supports_tools);

    // Before discovery: the default.
    let d = p.model_info("never-seen").unwrap();
    assert_eq!(d.context_window, 65_536);
    assert_eq!(d.max_output_tokens, 32_000);
    assert!(d.supports_tools && !d.supports_thinking);
}

#[tokio::test]
async fn stream_sends_discovered_think_and_context() {
    let (fake, base) = serve().await;
    fake.script("/api/show", vec![Reply::ok(SHOW)]);
    fake.script("/api/chat", vec![Reply::ok(REPLY)]);
    let p = provider(&base, 8192);
    let events = collect(&p, "q").await.unwrap();
    assert!(events.iter().all(Result::is_ok));
    let body = &fake.bodies("/api/chat")[0];
    assert_eq!(body["think"], true);
    assert_eq!(body["options"]["num_ctx"], 8192);
    assert_eq!(body["model"], "q");
}

#[tokio::test]
async fn a_compaction_does_not_think_here() {
    let (fake, base) = serve().await;
    fake.script("/api/show", vec![Reply::ok(SHOW)]);
    fake.script("/api/chat", vec![Reply::ok(REPLY)]);
    let request = ModelRequest {
        purpose: RequestPurpose::Compaction,
        ..ModelRequest::simple("q", vec![Message::user("sum up")])
    };
    let p = provider(&base, 8192);
    keel_core::provider::complete(&p, request, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(fake.bodies("/api/chat")[0]["think"], false);
}

#[tokio::test]
async fn a_loaded_model_keeps_the_context_it_was_loaded_with() {
    for (ps, want) in [
        (
            r#"{"models":[{"name":"q:latest","context_length":131072}]}"#,
            131_072,
        ),
        (
            r#"{"models":[{"name":"other","context_length":131072}]}"#,
            65_536,
        ),
        (r#"{"models":[{"name":"q","context_length":4096}]}"#, 65_536),
        (r#"{"models":[{"name":"q"}]}"#, 65_536),
    ] {
        let (fake, base) = serve().await;
        fake.script("/api/show", vec![Reply::ok(SHOW)]);
        fake.script("/api/ps", vec![Reply::ok(ps)]);
        fake.script("/api/chat", vec![Reply::ok(REPLY)]);
        let p = provider(&base, None);
        collect(&p, "q").await.unwrap();
        let body = &fake.bodies("/api/chat")[0];
        assert_eq!(body["options"]["num_ctx"], want, "{ps}");
        assert_eq!(
            p.model_info("q").unwrap().context_window,
            u64::from(want as u32)
        );
    }
    // What the config says wins, and nothing is asked.
    let (fake, base) = serve().await;
    fake.script("/api/show", vec![Reply::ok(SHOW)]);
    fake.script("/api/chat", vec![Reply::ok(REPLY)]);
    collect(&provider(&base, 8192), "q").await.unwrap();
    assert!(fake.bodies("/api/ps").is_empty());
}

#[tokio::test]
async fn stream_without_discovery_still_works() {
    let (fake, base) = serve().await;
    fake.script("/api/chat", vec![Reply::ok(REPLY)]);
    let p = provider(&base, 8192);
    let events = collect(&p, "q").await.unwrap();
    assert_eq!(completed(&events).stop, StopReason::ToolUse);
    assert!(fake.bodies("/api/chat")[0].get("think").is_none());
}

#[tokio::test]
async fn http_404_is_unknown_model_with_pull_hint() {
    let (fake, base) = serve().await;
    fake.script(
        "/api/chat",
        vec![Reply::status(404, r#"{"error":"model not found"}"#)],
    );
    let p = provider(&base, 8192);
    let err = collect(&p, "ghost").await.err().unwrap();
    assert_eq!(
        err,
        ProviderError::UnknownModel("ghost: run `ollama pull ghost`".into())
    );
    assert_eq!(fake.bodies("/api/chat").len(), 1, "a 404 is not retried");
}

#[tokio::test]
async fn connection_refused_names_ollama_serve() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let p = provider(&base, 8192);
    match collect(&p, "q").await.err().unwrap() {
        ProviderError::Network(m) => {
            assert!(m.contains("Ollama is not reachable"), "{m}");
            assert!(m.contains("ollama serve"), "{m}");
            assert!(m.contains(&base), "{m}");
        }
        other => panic!("wrong error: {other:?}"),
    }
}

#[tokio::test]
async fn retries_503_then_succeeds() {
    let (fake, base) = serve().await;
    fake.script(
        "/api/chat",
        vec![
            Reply::status(503, r#"{"error":"busy"}"#),
            Reply::status(503, r#"{"error":"busy"}"#),
            Reply::ok(REPLY),
        ],
    );
    let p = provider(&base, 8192);
    let events = collect(&p, "q").await.unwrap();
    assert_eq!(completed(&events).stop, StopReason::ToolUse);
    assert_eq!(fake.bodies("/api/chat").len(), 3);
}

#[tokio::test]
async fn gives_up_after_three_tries() {
    let (fake, base) = serve().await;
    fake.script(
        "/api/chat",
        vec![Reply::status(500, r#"{"error":"broken"}"#)],
    );
    let p = provider(&base, 8192);
    let err = collect(&p, "q").await.err().unwrap();
    assert_eq!(
        err,
        ProviderError::Server {
            status: 500,
            message: "broken".into()
        }
    );
    assert_eq!(fake.bodies("/api/chat").len(), 3);
}

#[tokio::test]
async fn cancel_ends_stream_with_cancelled() {
    let (fake, base) = serve().await;
    fake.script(
        "/api/chat",
        vec![Reply::hanging(
            "{\"message\":{\"content\":\"hi\"},\"done\":false}\n",
        )],
    );
    let p = provider(&base, 8192);
    let cancel = CancellationToken::new();
    let req = ModelRequest::simple("q", vec![Message::user("hi")]);
    let mut s = p.stream(req, cancel.clone()).await.ok().unwrap();
    assert!(matches!(
        s.next().await,
        Some(Ok(StreamEvent::MessageStart { .. }))
    ));
    assert!(matches!(
        s.next().await,
        Some(Ok(StreamEvent::TextDelta { .. }))
    ));
    cancel.cancel();
    assert_eq!(s.next().await, Some(Err(ProviderError::Cancelled)));
}

#[tokio::test]
async fn list_models_from_tags() {
    let (fake, base) = serve().await;
    fake.script(
        "/api/tags",
        vec![Reply::ok(r#"{"models":[{"name":"a:1b"},{"name":"b:2b"}]}"#)],
    );
    let p = provider(&base, 8192);
    let models = p.list_models().await.unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["a:1b", "b:2b"]);
    assert!(
        models
            .iter()
            .all(|m| m.pricing == Some(Pricing::FREE) && m.provider == "ollama")
    );
}

#[test]
fn wrong_config_kind_is_rejected() {
    let cfg = ProviderConfig::OpenAiCompat {
        base_url: "http://example.com".into(),
        api_key_env: None,
        at_once: None,
    };
    assert!(matches!(
        OllamaProvider::new("x", &cfg),
        Err(ProviderError::InvalidRequest(_))
    ));
}
