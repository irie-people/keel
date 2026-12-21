//! The JSON body of one Messages API request.
//!
//! Pure and deterministic: the same request always renders the same bytes, so
//! the prompt cache sees a stable prefix. Keys live in `serde_json::Map`, whose
//! order is fixed, never a `HashMap`.

use keel_core::message::{ContentBlock, ImageSource, Message, Role, ToolResultContent};
use keel_core::provider::{Effort, ModelInfo, ModelRequest, Speed, ThinkingDisplay, ThinkingMode};
use serde_json::{Map, Value, json};

/// The JSON body for one streamed request to `POST /v1/messages`.
pub fn build_body(req: &ModelRequest, info: &ModelInfo) -> Value {
    let cache = req.cache.enabled.then(|| cache_control(req.cache.long_ttl));
    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    let max_tokens = if info.max_output_tokens > 0 {
        req.max_tokens.min(info.max_output_tokens)
    } else {
        req.max_tokens
    };
    body.insert("max_tokens".into(), json!(max_tokens));
    body.insert("stream".into(), json!(true));

    if !req.system.is_empty() {
        let flagged: Vec<usize> = req
            .system
            .iter()
            .enumerate()
            .filter(|(_, b)| b.cache)
            .map(|(i, _)| i)
            .collect();
        // Only the last two flagged blocks get a marker: the tools take one
        // and the newest message another, so four is never exceeded.
        let marked = &flagged[flagged.len().saturating_sub(2)..];
        let system: Vec<Value> = req
            .system
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let mut o = Map::new();
                o.insert("type".into(), json!("text"));
                o.insert("text".into(), json!(b.text));
                if let Some(cc) = &cache
                    && marked.contains(&i)
                {
                    o.insert("cache_control".into(), cc.clone());
                }
                Value::Object(o)
            })
            .collect();
        body.insert("system".into(), Value::Array(system));
    }

    if !req.tools.is_empty() {
        let last = req.tools.len() - 1;
        let tools: Vec<Value> = req
            .tools
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let mut o = Map::new();
                o.insert("name".into(), json!(t.name));
                o.insert("description".into(), json!(t.description));
                o.insert("input_schema".into(), t.input_schema.clone());
                o.insert("eager_input_streaming".into(), json!(true));
                if let Some(cc) = &cache
                    && i == last
                {
                    o.insert("cache_control".into(), cc.clone());
                }
                Value::Object(o)
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }

    let mut messages = render_messages(&req.messages);
    if let Some(cc) = &cache
        && let Some(Value::Object(last_msg)) = messages.last_mut()
        && let Some(Value::Array(blocks)) = last_msg.get_mut("content")
        && let Some(Value::Object(block)) = blocks.last_mut()
    {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        if kind != "thinking" && kind != "redacted_thinking" {
            block.insert("cache_control".into(), cc.clone());
        }
    }
    body.insert("messages".into(), Value::Array(messages));

    let (thinking, effort) = thinking_and_effort(req);
    if let Some(t) = thinking {
        body.insert("thinking".into(), t);
    }
    if let Some(e) = effort
        && info.supports_effort
    {
        body.insert("output_config".into(), json!({"effort": e.as_str()}));
    }
    if !req.stop_sequences.is_empty() {
        body.insert("stop_sequences".into(), json!(req.stop_sequences));
    }
    if req.speed == Speed::Fast {
        body.insert("speed".into(), json!("fast"));
    }
    Value::Object(body)
}

fn cache_control(long_ttl: bool) -> Value {
    if long_ttl {
        json!({"type": "ephemeral", "ttl": "1h"})
    } else {
        json!({"type": "ephemeral"})
    }
}

/// Models whose thinking is always on: "off" lowers effort instead.
fn cannot_disable_thinking(model: &str) -> bool {
    ["fable-5", "opus-5-6", "opus-5-5", "sonnet-5-6"]
        .iter()
        .any(|m| model.contains(m))
}

/// The `thinking` object and the effort to send, by the request's thinking
/// mode and the model's rules.
fn thinking_and_effort(req: &ModelRequest) -> (Option<Value>, Option<Effort>) {
    let model = req.model.as_str();
    let mut effort = req.effort;
    let thinking = match req.thinking {
        ThinkingMode::Auto => None,
        ThinkingMode::Adaptive { display } => {
            let display = match display {
                ThinkingDisplay::Omitted => "omitted",
                ThinkingDisplay::Summarized | ThinkingDisplay::Updates => "summarized",
            };
            Some(json!({"type": "adaptive", "display": display}))
        }
        ThinkingMode::Off => {
            if cannot_disable_thinking(model) {
                effort.get_or_insert(Effort::Low);
                None
            } else if model.contains("sonnet-5-5") {
                Some(json!({"type": "between_tools"}))
            } else if model.contains("haiku-5-5") || model == "claude-opus-5" {
                Some(json!({"type": "disabled"}))
            } else {
                None
            }
        }
    };
    (thinking, effort)
}

fn image(source: &ImageSource) -> Value {
    json!({
        "type": "image",
        "source": {"type": "base64", "media_type": source.media_type, "data": source.data}
    })
}

/// One content block as the API takes it; `None` for blocks it must not see.
fn render_block(block: &ContentBlock) -> Option<Value> {
    Some(match block {
        // The API refuses empty text blocks.
        ContentBlock::Text { text } if text.is_empty() => return None,
        ContentBlock::Text { text } => json!({"type": "text", "text": text}),
        ContentBlock::Image { source } => image(source),
        ContentBlock::Thinking {
            thinking,
            signature: Some(signature),
        } => json!({"type": "thinking", "thinking": thinking, "signature": signature}),
        ContentBlock::Thinking {
            signature: None, ..
        } => return None,
        ContentBlock::RedactedThinking { data } => {
            json!({"type": "redacted_thinking", "data": data})
        }
        ContentBlock::ToolUse { id, name, input } => {
            json!({"type": "tool_use", "id": id, "name": name, "input": input})
        }
        ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => {
            let parts: Vec<Value> = content
                .iter()
                .map(|c| match c {
                    ToolResultContent::Text { text } => json!({"type": "text", "text": text}),
                    ToolResultContent::Image { source } => image(source),
                })
                .collect();
            let mut o = Map::new();
            o.insert("type".into(), json!("tool_result"));
            o.insert("tool_use_id".into(), json!(tool_use_id));
            o.insert("content".into(), Value::Array(parts));
            if *is_error {
                o.insert("is_error".into(), json!(true));
            }
            Value::Object(o)
        }
        ContentBlock::Opaque { provider, raw } if provider == "anthropic" => raw.clone(),
        ContentBlock::Opaque { .. } => return None,
    })
}

/// The `messages` array: system notes folded into user turns, empty messages
/// skipped, and consecutive messages of one role merged.
fn render_messages(messages: &[Message]) -> Vec<Value> {
    let mut out: Vec<(&'static str, Vec<Value>)> = Vec::new();
    for m in messages {
        let (role, blocks) = match m.role {
            Role::System => {
                let text = m.text();
                if text.is_empty() {
                    continue;
                }
                (
                    "user",
                    vec![
                        json!({"type": "text", "text": format!("<keel-note>\n{text}\n</keel-note>")}),
                    ],
                )
            }
            Role::User => ("user", m.content.iter().filter_map(render_block).collect()),
            Role::Assistant => (
                "assistant",
                m.content.iter().filter_map(render_block).collect(),
            ),
        };
        if blocks.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some((last_role, last_blocks)) if *last_role == role => last_blocks.extend(blocks),
            _ => out.push((role, blocks)),
        }
    }
    out.into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::lookup;
    use keel_core::provider::{CacheHints, SystemBlock};
    use keel_core::{ImageSource, ToolSpec};

    fn info(model: &str) -> ModelInfo {
        lookup("anthropic", model).unwrap()
    }

    fn tool(name: &str) -> ToolSpec {
        ToolSpec::new(
            name,
            format!("{name} a thing"),
            json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        )
    }

    fn count_breakpoints(v: &Value) -> usize {
        match v {
            Value::Object(o) => {
                usize::from(o.contains_key("cache_control"))
                    + o.values().map(count_breakpoints).sum::<usize>()
            }
            Value::Array(a) => a.iter().map(count_breakpoints).sum(),
            _ => 0,
        }
    }

    #[test]
    fn body_golden_opus() {
        let mut req = ModelRequest::simple(
            "claude-opus-5-5",
            vec![
                Message::user("read a.rs"),
                Message::new(
                    Role::Assistant,
                    vec![
                        ContentBlock::Thinking {
                            thinking: "look first".into(),
                            signature: Some("sig==".into()),
                        },
                        ContentBlock::text("reading"),
                        ContentBlock::ToolUse {
                            id: "toolu_1".into(),
                            name: "Read".into(),
                            input: json!({"path": "a.rs"}),
                        },
                    ],
                ),
                Message::new(
                    Role::User,
                    vec![
                        ContentBlock::tool_result("toolu_1", "fn main() {}", false),
                        ContentBlock::ToolResult {
                            tool_use_id: "toolu_2".into(),
                            content: vec![ToolResultContent::Image {
                                source: ImageSource {
                                    media_type: "image/png".into(),
                                    data: "AAAA".into(),
                                },
                            }],
                            is_error: true,
                        },
                    ],
                ),
            ],
        );
        req.system = vec![
            SystemBlock::cached("You are keel."),
            SystemBlock::new("cwd: /home/alice"),
        ];
        req.tools = vec![tool("Edit"), tool("Read")];
        req.max_tokens = 200_000;
        req.effort = Some(Effort::XHigh);
        let body = build_body(&req, &info("claude-opus-5-5"));
        let expected = json!({
            "model": "claude-opus-5-5",
            "max_tokens": 128_000,
            "stream": true,
            "system": [
                {"type": "text", "text": "You are keel.", "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "cwd: /home/alice"}
            ],
            "tools": [
                {"name": "Edit", "description": "Edit a thing",
                 "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}},
                 "eager_input_streaming": true},
                {"name": "Read", "description": "Read a thing",
                 "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}},
                 "eager_input_streaming": true, "cache_control": {"type": "ephemeral"}}
            ],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "read a.rs"}]},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "look first", "signature": "sig=="},
                    {"type": "text", "text": "reading"},
                    {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"path": "a.rs"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1",
                     "content": [{"type": "text", "text": "fn main() {}"}]},
                    {"type": "tool_result", "tool_use_id": "toolu_2",
                     "content": [{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}],
                     "is_error": true, "cache_control": {"type": "ephemeral"}}
                ]}
            ],
            "output_config": {"effort": "xhigh"}
        });
        assert_eq!(body, expected);
        // Rendering is byte-stable.
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            serde_json::to_string(&build_body(&req, &info("claude-opus-5-5"))).unwrap()
        );
    }

    #[test]
    fn long_ttl_and_only_last_two_system_flags() {
        let mut req = ModelRequest::simple("claude-opus-5-5", vec![Message::user("hi")]);
        req.cache = CacheHints {
            enabled: true,
            long_ttl: true,
        };
        req.system = vec![
            SystemBlock::cached("a"),
            SystemBlock::cached("b"),
            SystemBlock::cached("c"),
        ];
        req.tools = vec![tool("Read")];
        let body = build_body(&req, &info("claude-opus-5-5"));
        assert_eq!(count_breakpoints(&body), 4);
        assert!(body["system"][0].get("cache_control").is_none());
        assert_eq!(body["system"][2]["cache_control"]["ttl"], "1h");
    }

    #[test]
    fn body_disabled_when_cache_off() {
        let mut req = ModelRequest::simple("claude-opus-5-5", vec![Message::user("hi")]);
        req.cache.enabled = false;
        req.system = vec![SystemBlock::cached("a")];
        req.tools = vec![tool("Read")];
        let body = build_body(&req, &info("claude-opus-5-5"));
        assert_eq!(count_breakpoints(&body), 0);
    }

    /// A small seeded generator (xorshift), so the property test needs no
    /// extra crate and replays the same cases every run.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn random_block(rng: &mut Rng) -> ContentBlock {
        match rng.below(7) {
            0 => ContentBlock::text("t"),
            1 => ContentBlock::Thinking {
                thinking: "th".into(),
                signature: Some("s".into()),
            },
            2 => ContentBlock::Thinking {
                thinking: "th".into(),
                signature: None,
            },
            3 => ContentBlock::RedactedThinking { data: "r".into() },
            4 => ContentBlock::ToolUse {
                id: "i".into(),
                name: "n".into(),
                input: json!({}),
            },
            5 => ContentBlock::tool_result("i", "out", rng.below(2) == 0),
            _ => ContentBlock::Opaque {
                provider: if rng.below(2) == 0 {
                    "anthropic"
                } else {
                    "openai"
                }
                .into(),
                raw: json!({"type": "server_tool_use", "id": "s", "name": "web_search", "input": {}}),
            },
        }
    }

    #[test]
    fn at_most_four_breakpoints_never_on_thinking() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for _ in 0..2_000 {
            let mut req = ModelRequest::simple("claude-opus-5-5", Vec::new());
            req.cache.enabled = rng.below(4) != 0;
            req.cache.long_ttl = rng.below(2) == 0;
            for i in 0..rng.below(6) {
                req.system.push(SystemBlock {
                    text: format!("s{i}"),
                    cache: rng.below(2) == 0,
                });
            }
            for i in 0..rng.below(4) {
                req.tools.push(tool(&format!("T{i}")));
            }
            for _ in 0..rng.below(8) {
                let role = match rng.below(3) {
                    0 => Role::User,
                    1 => Role::Assistant,
                    _ => Role::System,
                };
                let blocks = (0..rng.below(5)).map(|_| random_block(&mut rng)).collect();
                req.messages.push(Message::new(role, blocks));
            }
            let body = build_body(&req, &info("claude-opus-5-5"));
            let n = count_breakpoints(&body);
            assert!(n <= 4, "{n} breakpoints in {body}");
            if !req.cache.enabled {
                assert_eq!(n, 0);
            }
            for m in body["messages"].as_array().unwrap() {
                for b in m["content"].as_array().unwrap() {
                    let kind = b["type"].as_str().unwrap();
                    if kind == "thinking" || kind == "redacted_thinking" {
                        assert!(b.get("cache_control").is_none(), "{b}");
                    }
                }
                assert!(!m["content"].as_array().unwrap().is_empty());
            }
            // Roles alternate after merging.
            let roles: Vec<&str> = body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["role"].as_str().unwrap())
                .collect();
            assert!(roles.windows(2).all(|w| w[0] != w[1]), "{roles:?}");
        }
    }

    #[test]
    fn thinking_rules_per_model() {
        let body_for = |model: &str, thinking: ThinkingMode, effort: Option<Effort>| {
            let mut req = ModelRequest::simple(model, vec![Message::user("hi")]);
            req.thinking = thinking;
            req.effort = effort;
            build_body(&req, &info(model))
        };
        let auto = body_for("claude-opus-5-5", ThinkingMode::Auto, None);
        assert!(auto.get("thinking").is_none());
        assert!(auto.get("output_config").is_none());

        let b = body_for("claude-sonnet-5-5", ThinkingMode::Off, None);
        assert_eq!(b["thinking"], json!({"type": "between_tools"}));
        assert!(b.get("output_config").is_none());

        let b = body_for("claude-opus-5-6", ThinkingMode::Off, None);
        assert!(b.get("thinking").is_none());
        assert_eq!(b["output_config"], json!({"effort": "low"}));
        let b = body_for("claude-fable-5-2", ThinkingMode::Off, Some(Effort::High));
        assert!(b.get("thinking").is_none());
        assert_eq!(b["output_config"], json!({"effort": "high"}));

        let b = body_for("claude-haiku-5-5", ThinkingMode::Off, None);
        assert_eq!(b["thinking"], json!({"type": "disabled"}));
        let b = body_for("claude-opus-5", ThinkingMode::Off, None);
        assert_eq!(b["thinking"], json!({"type": "disabled"}));
        let b = body_for("claude-future-9", ThinkingMode::Off, None);
        assert!(b.get("thinking").is_none());

        let b = body_for(
            "claude-opus-5-5",
            ThinkingMode::Adaptive {
                display: ThinkingDisplay::Updates,
            },
            Some(Effort::Max),
        );
        assert_eq!(
            b["thinking"],
            json!({"type": "adaptive", "display": "summarized"})
        );
        assert_eq!(b["output_config"], json!({"effort": "max"}));

        // No effort for a model that does not take it.
        let mut req = ModelRequest::simple("claude-x", vec![Message::user("hi")]);
        req.effort = Some(Effort::High);
        let mut no_effort = info("claude-opus-5-5");
        no_effort.supports_effort = false;
        assert!(build_body(&req, &no_effort).get("output_config").is_none());
    }

    #[test]
    fn body_has_no_sampling_params() {
        let mut req = ModelRequest::simple("claude-opus-5-5", vec![Message::user("hi")]);
        req.stop_sequences = vec!["END".into()];
        req.speed = Speed::Fast;
        req.tools = vec![tool("Read")];
        let body = build_body(&req, &info("claude-opus-5-5"));
        for key in ["temperature", "top_p", "top_k", "tool_choice"] {
            assert!(body.get(key).is_none(), "{key} was sent");
        }
        assert_eq!(body["stop_sequences"], json!(["END"]));
        assert_eq!(body["speed"], "fast");
        // The last message is the user's: no assistant prefill.
        assert_eq!(body["messages"][0]["role"], "user");
    }

    #[test]
    fn body_folds_system_and_merges_consecutive_users() {
        let mut req = ModelRequest::simple(
            "claude-opus-5-5",
            vec![
                Message::user("first"),
                Message::system("tests are failing"),
                Message::user("second"),
                Message::assistant("ok"),
                Message::new(Role::User, vec![ContentBlock::text("")]),
                Message::user("third"),
            ],
        );
        req.cache.enabled = false;
        let body = build_body(&req, &info("claude-opus-5-5"));
        assert_eq!(
            body["messages"],
            json!([
                {"role": "user", "content": [
                    {"type": "text", "text": "first"},
                    {"type": "text", "text": "<keel-note>\ntests are failing\n</keel-note>"},
                    {"type": "text", "text": "second"}
                ]},
                {"role": "assistant", "content": [{"type": "text", "text": "ok"}]},
                {"role": "user", "content": [{"type": "text", "text": "third"}]}
            ])
        );
    }

    #[test]
    fn body_drops_unsigned_thinking_and_foreign_opaque() {
        let raw = json!({"type": "server_tool_use", "id": "srv_1", "name": "web_search", "input": {"query": "x"}});
        let mut req = ModelRequest::simple(
            "claude-opus-5-5",
            vec![
                Message::user("hi"),
                Message::new(
                    Role::Assistant,
                    vec![
                        ContentBlock::Thinking {
                            thinking: "local thoughts".into(),
                            signature: None,
                        },
                        ContentBlock::Opaque {
                            provider: "openai".into(),
                            raw: json!({"x": 1}),
                        },
                        ContentBlock::Opaque {
                            provider: "anthropic".into(),
                            raw: raw.clone(),
                        },
                        ContentBlock::RedactedThinking { data: "zzz".into() },
                    ],
                ),
                Message::new(
                    Role::Assistant,
                    vec![ContentBlock::Thinking {
                        thinking: "only this".into(),
                        signature: None,
                    }],
                ),
                Message::user("next"),
            ],
        );
        req.cache.enabled = false;
        let body = build_body(&req, &info("claude-opus-5-5"));
        assert_eq!(
            body["messages"],
            json!([
                {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                {"role": "assistant", "content": [raw, {"type": "redacted_thinking", "data": "zzz"}]},
                {"role": "user", "content": [{"type": "text", "text": "next"}]}
            ])
        );
    }

    #[test]
    fn no_breakpoint_on_a_trailing_thinking_block() {
        let req = ModelRequest::simple(
            "claude-opus-5-5",
            vec![
                Message::user("hi"),
                Message::new(
                    Role::Assistant,
                    vec![ContentBlock::RedactedThinking { data: "r".into() }],
                ),
            ],
        );
        let body = build_body(&req, &info("claude-opus-5-5"));
        assert_eq!(count_breakpoints(&body), 0);
    }
}
