use super::*;
use crate::testutil::{Reply, serve};
use keel_core::provider::SystemBlock;
use keel_core::{ToolSpec, tool::INVALID_INPUT_KEY};

fn sse(chunks: &[Value]) -> String {
    let mut s = String::new();
    for c in chunks {
        s.push_str(&format!("data: {c}\n\n"));
    }
    s.push_str("data: [DONE]\n\n");
    s
}

fn provider(base: &str) -> OpenAiProvider {
    OpenAiProvider::new(
        "oai",
        &ProviderConfig::OpenAiCompat {
            base_url: base.to_string(),
            api_key_env: Some("KEEL_TEST_KEY_THAT_IS_NOT_SET".into()),
            at_once: None,
        },
    )
    .unwrap()
    .with_retry(RetryPolicy::immediate())
}

async fn collect(p: &OpenAiProvider, req: ModelRequest) -> Vec<Result<StreamEvent, ProviderError>> {
    let mut s = p.stream(req, CancellationToken::new()).await.ok().unwrap();
    let mut out = Vec::new();
    while let Some(ev) = s.next().await {
        out.push(ev);
    }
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
fn base_url_with_v1_suffix() {
    assert_eq!(
        chat_url("http://x.example.com/v1"),
        "http://x.example.com/v1/chat/completions"
    );
    assert_eq!(
        chat_url("http://x.example.com/v1/"),
        "http://x.example.com/v1/chat/completions"
    );
    assert_eq!(
        chat_url("http://x.example.com"),
        "http://x.example.com/v1/chat/completions"
    );
    assert_eq!(
        models_url("http://x.example.com"),
        "http://x.example.com/v1/models"
    );
}

#[tokio::test]
async fn requests_go_to_the_right_path_with_auth() {
    let (fake, base) = serve().await;
    let reply = sse(&[json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]})]);
    fake.script("/v1/chat/completions", vec![Reply::ok(&reply)]);
    let req = ModelRequest::simple("m", vec![Message::user("hi")]);
    let p = provider(&format!("{base}/v1")).with_api_key("sk-test");
    let events = collect(&p, req.clone()).await;
    assert_eq!(completed(&events).message.text(), "ok");
    let p2 = provider(&base);
    collect(&p2, req).await;
    let seen = fake.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].authorization.as_deref(), Some("Bearer sk-test"));
    assert_eq!(seen[1].authorization, None);
    assert!(seen.iter().all(|s| s.path == "/v1/chat/completions"));
}

#[test]
fn tool_results_carry_tool_call_id() {
    let msgs = vec![
        Message::user("go"),
        Message::new(
            Role::Assistant,
            vec![
                ContentBlock::text("on it"),
                ContentBlock::ToolUse {
                    id: "c1".into(),
                    name: "Read".into(),
                    input: json!({"file_path": "/a"}),
                },
            ],
        ),
        Message::new(
            Role::User,
            vec![ContentBlock::tool_result("c1", "contents", false)],
        ),
    ];
    let mut req = ModelRequest::simple("m", msgs);
    req.system = vec![SystemBlock::new("s1"), SystemBlock::new("s2")];
    req.effort = Some(Effort::XHigh);
    req.tools = vec![ToolSpec::new("Read", "d", json!({"type": "object"}))];
    let b = build_body(&req);
    let m = b["messages"].as_array().unwrap();
    assert_eq!(m[0], json!({"role": "system", "content": "s1\n\ns2"}));
    assert_eq!(
        m[2],
        json!({"role": "assistant", "content": "on it", "tool_calls": [
            {"id": "c1", "type": "function",
             "function": {"name": "Read", "arguments": "{\"file_path\":\"/a\"}"}}]})
    );
    assert_eq!(
        m[3],
        json!({"role": "tool", "tool_call_id": "c1", "content": "contents"})
    );
    assert_eq!(b["reasoning_effort"], "high");
    assert_eq!(b["tools"][0]["function"]["name"], "Read");
    assert_eq!(b["max_tokens"], 16_000);
}

#[test]
fn sse_tool_call_argument_fragments_assemble() {
    let chunks = sse(&[
        json!({"id":"r1","model":"m","choices":[{"delta":{"role":"assistant","content":"hm"}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"Read","arguments":""}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"file_"}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":1,"id":"c2","type":"function","function":{"name":"Bash","arguments":"{\"command\":\"ls\"}"}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"path\":\"/a\"}"}}]}}]}),
        json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
    ]);
    let mut a = SseAssembler::new("oai", "m");
    let mut events = a.push(chunks.as_bytes());
    events.extend(a.finish());
    let ev: Vec<StreamEvent> = events.into_iter().map(Result::unwrap).collect();
    assert!(ev.contains(&StreamEvent::ToolUseStart {
        index: 1,
        id: "c1".into(),
        name: "Read".into()
    }));
    let frags: Vec<&str> = ev
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ToolInputDelta {
                index: 1,
                partial_json,
            } => Some(partial_json.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(frags, vec!["{\"file_", "path\":\"/a\"}"]);
    let Some(StreamEvent::Completed(r)) = ev.last() else {
        panic!("no Completed last: {ev:?}")
    };
    assert_eq!(r.stop, StopReason::ToolUse);
    assert_eq!(r.id.as_deref(), Some("r1"));
    assert_eq!(
        r.message.content,
        vec![
            ContentBlock::text("hm"),
            ContentBlock::ToolUse {
                id: "c1".into(),
                name: "Read".into(),
                input: json!({"file_path": "/a"})
            },
            ContentBlock::ToolUse {
                id: "c2".into(),
                name: "Bash".into(),
                input: json!({"command": "ls"})
            },
        ]
    );
}

#[test]
fn bad_tool_arguments_get_the_marker() {
    let chunks = sse(&[
        json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"Read","arguments":"{\"fi"}}]}}]}),
        json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
    ]);
    let mut a = SseAssembler::new("oai", "m");
    let events = a.push(chunks.as_bytes());
    let r = completed(&events);
    assert_eq!(
        r.message.content,
        vec![ContentBlock::ToolUse {
            id: "c1".into(),
            name: "Read".into(),
            input: json!({INVALID_INPUT_KEY: "{\"fi"})
        }]
    );
}

#[tokio::test]
async fn include_usage_requested_and_cached_tokens_split() {
    let (fake, base) = serve().await;
    let reply = sse(&[
        json!({"choices":[{"delta":{"reasoning_content":"think"}}]}),
        json!({"choices":[{"delta":{"content":"hi"},"finish_reason":"length"}]}),
        json!({"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":9,
               "prompt_tokens_details":{"cached_tokens":60}}}),
    ]);
    fake.script("/v1/chat/completions", vec![Reply::ok(&reply)]);
    let p = provider(&base);
    let events = collect(&p, ModelRequest::simple("m", vec![Message::user("hi")])).await;
    let body = &fake.bodies("/v1/chat/completions")[0];
    assert_eq!(body["stream_options"], json!({"include_usage": true}));
    assert_eq!(body["stream"], true);
    let r = completed(&events);
    assert_eq!(
        r.usage,
        Usage {
            input_tokens: 40,
            output_tokens: 9,
            cache_read_tokens: 60,
            cache_write_tokens: 0
        }
    );
    assert_eq!(r.stop, StopReason::MaxTokens);
    assert_eq!(
        r.message.content,
        vec![
            ContentBlock::Thinking {
                thinking: "think".into(),
                signature: None
            },
            ContentBlock::text("hi")
        ]
    );
    assert!(events.contains(&Ok(StreamEvent::ThinkingDelta {
        index: 0,
        text: "think".into()
    })));
    assert!(events.contains(&Ok(StreamEvent::TextDelta {
        index: 1,
        text: "hi".into()
    })));
}

#[tokio::test]
async fn done_marker_ends_stream() {
    let (fake, base) = serve().await;
    let mut reply = sse(&[json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]})]);
    reply.push_str("data: this is not json and must never be read\n\n");
    fake.script("/v1/chat/completions", vec![Reply::hanging(&reply)]);
    let p = provider(&base);
    let events = collect(&p, ModelRequest::simple("m", vec![Message::user("hi")])).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert!(matches!(events.last(), Some(Ok(StreamEvent::Completed(_)))));
    assert_eq!(completed(&events).stop, StopReason::EndTurn);
}

#[tokio::test]
async fn comments_while_waiting_are_skipped_and_a_late_error_is_told() {
    let (fake, base) = serve().await;
    let waiting = ": waiting\n\n: waiting\n\n";
    let answer = sse(&[json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]})]);
    let error = sse(&[json!({"error":{"message":"the line is full"}})]);
    fake.script(
        "/v1/chat/completions",
        vec![
            Reply::hanging(&format!("{waiting}{answer}")),
            Reply::hanging(&format!("{waiting}{error}")),
        ],
    );
    let p = provider(&base);
    let req = ModelRequest::simple("m", vec![Message::user("hi")]);
    let events = collect(&p, req.clone()).await;
    assert!(events.iter().all(Result::is_ok), "{events:?}");
    assert_eq!(completed(&events).stop, StopReason::EndTurn);
    let events = collect(&p, req).await;
    assert_eq!(
        events.last(),
        Some(&Err(ProviderError::Stream("the line is full".into())))
    );
}

#[tokio::test]
async fn errors_are_classified() {
    let (fake, base) = serve().await;
    let p = provider(&base);
    let req = ModelRequest::simple("m", vec![Message::user("hi")]);
    for (status, body, check) in [
        (401, r#"{"error":{"message":"bad key"}}"#, "auth"),
        (404, r#"{"error":{"message":"no such model"}}"#, "unknown"),
        (
            400,
            r#"{"error":{"message":"maximum context length is 10"}}"#,
            "long",
        ),
    ] {
        fake.script("/v1/chat/completions", vec![Reply::status(status, body)]);
        let err = p
            .stream(req.clone(), CancellationToken::new())
            .await
            .err()
            .unwrap();
        let ok = match check {
            "auth" => matches!(err, ProviderError::Auth(_)),
            "unknown" => matches!(err, ProviderError::UnknownModel(_)),
            _ => matches!(err, ProviderError::ContextTooLong(_)),
        };
        assert!(ok, "{status}: {err:?}");
    }
}

#[tokio::test]
async fn list_models_reads_data_ids() {
    let (fake, base) = serve().await;
    fake.script(
        "/v1/models",
        vec![Reply::ok(r#"{"data":[{"id":"a"},{"id":"b"}]}"#)],
    );
    let p = provider(&base);
    let ids: Vec<String> = p
        .list_models()
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(ids, vec!["a", "b"]);
}
