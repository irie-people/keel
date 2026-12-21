//! From SSE frames to [`StreamEvent`]s, assembling the final message.

use crate::errors::classify_stream_error;
use crate::sse::SseFrame;
use keel_core::ProviderError;
use keel_core::message::{ContentBlock, Message, Role};
use keel_core::provider::{ModelResponse, StopReason, StreamEvent, Usage};
use keel_core::tool::INVALID_INPUT_KEY;
use serde_json::{Value, json};
use std::collections::BTreeMap;

enum Block {
    Text(String),
    Thinking {
        text: String,
        signature: String,
    },
    Redacted(String),
    ToolUse {
        id: String,
        name: String,
        buf: String,
    },
    /// Server tool calls and results, and any block type keel does not know.
    Opaque {
        raw: Value,
        buf: String,
    },
}

impl Block {
    fn finish(self) -> ContentBlock {
        match self {
            Block::Text(text) => ContentBlock::Text { text },
            Block::Thinking { text, signature } => ContentBlock::Thinking {
                thinking: text,
                signature: (!signature.is_empty()).then_some(signature),
            },
            Block::Redacted(data) => ContentBlock::RedactedThinking { data },
            Block::ToolUse { id, name, buf } => ContentBlock::ToolUse {
                id,
                name,
                input: parse_input(&buf),
            },
            Block::Opaque { mut raw, buf } => {
                if !buf.is_empty()
                    && let Value::Object(o) = &mut raw
                {
                    o.insert("input".into(), parse_input(&buf));
                }
                ContentBlock::Opaque {
                    provider: "anthropic".into(),
                    raw,
                }
            }
        }
    }
}

/// A tool's streamed input: `{}` when empty, the marker object when invalid.
fn parse_input(buf: &str) -> Value {
    if buf.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(buf).unwrap_or_else(|_| json!({ INVALID_INPUT_KEY: buf }))
}

fn u64_at(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

fn str_at(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

fn index_of(v: &Value) -> Result<usize, ProviderError> {
    u64_at(v, "index")
        .and_then(|i| usize::try_from(i).ok())
        .ok_or_else(|| ProviderError::Stream("a content block event has no index".into()))
}

/// The state of one streamed response.
pub(crate) struct Assembler {
    provider: String,
    id: Option<String>,
    model: String,
    blocks: BTreeMap<usize, Block>,
    usage: Usage,
    stop: Option<StopReason>,
}

/// What one frame did.
pub(crate) enum Step {
    /// Events to pass on; the stream goes on.
    Events(Vec<StreamEvent>),
    /// The message is complete; these events end the stream.
    Done(Vec<StreamEvent>),
}

impl Assembler {
    pub(crate) fn new(provider: &str, model: &str) -> Self {
        Self {
            provider: provider.to_string(),
            id: None,
            model: model.to_string(),
            blocks: BTreeMap::new(),
            usage: Usage::default(),
            stop: None,
        }
    }

    /// Apply one frame.
    pub(crate) fn frame(&mut self, frame: &SseFrame) -> Result<Step, ProviderError> {
        if frame.event.as_deref() == Some("error") {
            return Err(classify_stream_error(&frame.data));
        }
        let v: Value = serde_json::from_str(&frame.data)
            .map_err(|e| ProviderError::Stream(format!("bad event data ({e}): {}", frame.data)))?;
        let kind = str_at(&v, "type")
            .or_else(|| frame.event.clone())
            .unwrap_or_default();
        let mut out = Vec::new();
        match kind.as_str() {
            "message_start" => {
                let m = v.get("message").unwrap_or(&Value::Null);
                self.id = str_at(m, "id");
                if let Some(model) = str_at(m, "model") {
                    self.model = model;
                }
                out.push(StreamEvent::MessageStart {
                    id: self.id.clone(),
                    model: self.model.clone(),
                });
                if let Some(u) = m.get("usage") {
                    self.take_usage(u);
                }
                out.push(StreamEvent::Usage(self.usage));
            }
            "content_block_start" => {
                let index = index_of(&v)?;
                let cb = v.get("content_block").cloned().unwrap_or(Value::Null);
                let block = match cb.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text" => {
                        let text = str_at(&cb, "text").unwrap_or_default();
                        if !text.is_empty() {
                            out.push(StreamEvent::TextDelta {
                                index,
                                text: text.clone(),
                            });
                        }
                        Block::Text(text)
                    }
                    "thinking" => {
                        let text = str_at(&cb, "thinking").unwrap_or_default();
                        if !text.is_empty() {
                            out.push(StreamEvent::ThinkingDelta {
                                index,
                                text: text.clone(),
                            });
                        }
                        Block::Thinking {
                            text,
                            signature: str_at(&cb, "signature").unwrap_or_default(),
                        }
                    }
                    "redacted_thinking" => Block::Redacted(str_at(&cb, "data").unwrap_or_default()),
                    "tool_use" => {
                        let id = str_at(&cb, "id").unwrap_or_default();
                        let name = str_at(&cb, "name").unwrap_or_default();
                        out.push(StreamEvent::ToolUseStart {
                            index,
                            id: id.clone(),
                            name: name.clone(),
                        });
                        Block::ToolUse {
                            id,
                            name,
                            buf: String::new(),
                        }
                    }
                    _ => Block::Opaque {
                        raw: cb,
                        buf: String::new(),
                    },
                };
                self.blocks.insert(index, block);
            }
            "content_block_delta" => {
                let index = index_of(&v)?;
                let d = v.get("delta").unwrap_or(&Value::Null);
                let dkind = d.get("type").and_then(Value::as_str).unwrap_or("");
                match (self.blocks.get_mut(&index), dkind) {
                    (Some(Block::Text(t)), "text_delta") => {
                        let text = str_at(d, "text").unwrap_or_default();
                        t.push_str(&text);
                        out.push(StreamEvent::TextDelta { index, text });
                    }
                    (Some(Block::Thinking { text: t, .. }), "thinking_delta") => {
                        let text = str_at(d, "thinking").unwrap_or_default();
                        t.push_str(&text);
                        out.push(StreamEvent::ThinkingDelta { index, text });
                    }
                    (Some(Block::Thinking { signature, .. }), "signature_delta") => {
                        signature.push_str(&str_at(d, "signature").unwrap_or_default());
                    }
                    (Some(Block::ToolUse { buf, .. }), "input_json_delta") => {
                        let partial_json = str_at(d, "partial_json").unwrap_or_default();
                        buf.push_str(&partial_json);
                        out.push(StreamEvent::ToolInputDelta {
                            index,
                            partial_json,
                        });
                    }
                    (Some(Block::Opaque { buf, .. }), "input_json_delta") => {
                        buf.push_str(&str_at(d, "partial_json").unwrap_or_default());
                    }
                    (None, _) => {
                        return Err(ProviderError::Stream(format!(
                            "a delta for block {index}, which never started"
                        )));
                    }
                    // Deltas keel does not use (citations and the like).
                    _ => {}
                }
            }
            "content_block_stop" => {
                out.push(StreamEvent::BlockStop {
                    index: index_of(&v)?,
                });
            }
            "message_delta" => {
                let d = v.get("delta").unwrap_or(&Value::Null);
                if let Some(reason) = str_at(d, "stop_reason") {
                    let details = d.get("stop_details").or_else(|| v.get("stop_details"));
                    self.stop = Some(stop_reason(&reason, details));
                }
                if let Some(u) = v.get("usage") {
                    self.take_usage(u);
                    out.push(StreamEvent::Usage(self.usage));
                }
            }
            "message_stop" => {
                out.push(StreamEvent::Completed(self.finish()));
                return Ok(Step::Done(out));
            }
            "error" => return Err(classify_stream_error(&frame.data)),
            // `ping` and event types added after this was written.
            _ => {}
        }
        Ok(Step::Events(out))
    }

    /// Usage fields are cumulative: each one present replaces the last.
    fn take_usage(&mut self, u: &Value) {
        if let Some(n) = u64_at(u, "input_tokens") {
            self.usage.input_tokens = n;
        }
        if let Some(n) = u64_at(u, "output_tokens") {
            self.usage.output_tokens = n;
        }
        if let Some(n) = u64_at(u, "cache_read_input_tokens") {
            self.usage.cache_read_tokens = n;
        }
        if let Some(n) = u64_at(u, "cache_creation_input_tokens") {
            self.usage.cache_write_tokens = n;
        }
    }

    fn finish(&mut self) -> ModelResponse {
        let content = std::mem::take(&mut self.blocks)
            .into_values()
            .map(Block::finish)
            .collect();
        ModelResponse {
            message: Message::new(Role::Assistant, content),
            stop: self.stop.take().unwrap_or(StopReason::Other {
                reason: "no stop reason".into(),
            }),
            usage: self.usage,
            model: self.model.clone(),
            provider: self.provider.clone(),
            id: self.id.clone(),
        }
    }
}

fn stop_reason(reason: &str, details: Option<&Value>) -> StopReason {
    match reason {
        "end_turn" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        "stop_sequence" => StopReason::StopSequence,
        "pause_turn" => StopReason::PauseTurn,
        "refusal" => StopReason::Refusal {
            category: details.and_then(|d| str_at(d, "category")),
            explanation: details.and_then(|d| str_at(d, "explanation")),
        },
        "model_context_window_exceeded" => StopReason::ContextWindowExceeded,
        other => StopReason::Other {
            reason: other.to_string(),
        },
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::sse::SseParser;

    /// A recorded stream: thinking with a signature, text, and a tool call.
    pub(crate) const RECORDED: &str = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":100,\"cache_creation_input_tokens\":5,\"output_tokens\":1}}}\n\n",
        ": a comment\n\n",
        "event: ping\ndata: {\"type\": \"ping\"}\n\n",
        "event: content_block_start\r\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\r\n\r\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"plan: read\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"EqQB\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"Cgw=\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Héllo → wörld\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Read\",\"input\":{}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\": \\\"a\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\".rs\\\"}\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":42}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );

    /// Run frames through an assembler, collecting events and the first error.
    pub(crate) fn run(text: &str) -> (Vec<StreamEvent>, Option<ProviderError>) {
        let mut p = SseParser::new();
        let mut a = Assembler::new("anthropic", "claude-opus-5-5");
        let mut events = Vec::new();
        for f in p.push(text.as_bytes()) {
            match a.frame(&f) {
                Ok(Step::Events(e)) => events.extend(e),
                Ok(Step::Done(e)) => {
                    events.extend(e);
                    return (events, None);
                }
                Err(e) => return (events, Some(e)),
            }
        }
        (events, None)
    }

    fn completed(events: &[StreamEvent]) -> &ModelResponse {
        match events.last() {
            Some(StreamEvent::Completed(r)) => r,
            other => panic!("not completed: {other:?}"),
        }
    }

    fn frames_of(chunks: &[&[u8]]) -> Vec<SseFrame> {
        let mut p = SseParser::new();
        chunks.iter().flat_map(|c| p.push(c)).collect()
    }

    #[test]
    fn sse_split_at_every_byte_boundary() {
        let bytes = RECORDED.as_bytes();
        let whole = frames_of(&[bytes]);
        assert_eq!(whole.len(), 17);
        let singles: Vec<&[u8]> = bytes.chunks(1).collect();
        assert_eq!(frames_of(&singles), whole);
        for split in 0..=bytes.len() {
            let (a, b) = bytes.split_at(split);
            assert_eq!(frames_of(&[a, b]), whole, "split at {split}");
        }
    }

    #[test]
    fn recorded_stream_assembles() {
        let (events, err) = run(RECORDED);
        assert!(err.is_none());
        assert_eq!(
            events[0],
            StreamEvent::MessageStart {
                id: Some("msg_1".into()),
                model: "claude-opus-5-5".into()
            }
        );
        let r = completed(&events);
        assert_eq!(r.stop, StopReason::ToolUse);
        assert_eq!(r.id.as_deref(), Some("msg_1"));
        assert_eq!(r.provider, "anthropic");
        assert_eq!(
            r.message.content,
            vec![
                ContentBlock::Thinking {
                    thinking: "plan: read".into(),
                    signature: Some("EqQBCgw=".into())
                },
                ContentBlock::text("Héllo → wörld"),
                ContentBlock::ToolUse {
                    id: "toolu_1".into(),
                    name: "Read".into(),
                    input: json!({"path": "a.rs"})
                },
            ]
        );
    }

    #[test]
    fn signature_delta_kept() {
        let (events, _) = run(RECORDED);
        // No event for the signature, but the block carries it.
        assert!(!events.iter().any(
            |e| matches!(e, StreamEvent::ThinkingDelta { text, .. } if text.contains("EqQB"))
        ));
        assert!(matches!(
            &completed(&events).message.content[0],
            ContentBlock::Thinking { signature: Some(s), .. } if s == "EqQBCgw="
        ));
    }

    fn wrap(body: &str, stop: &str) -> String {
        format!(
            "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"m\",\"model\":\"claude-opus-5-5\",\"usage\":{{\"input_tokens\":3,\"output_tokens\":1}}}}}}\n\n{body}event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{stop},\"usage\":{{\"output_tokens\":9}}}}\n\nevent: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
        )
    }

    fn block_frames(index: usize, start: &str, deltas: &[&str]) -> String {
        let mut s = format!(
            "event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":{index},\"content_block\":{start}}}\n\n"
        );
        for d in deltas {
            s.push_str(&format!(
                "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":{index},\"delta\":{d}}}\n\n"
            ));
        }
        s.push_str(&format!(
            "event: content_block_stop\ndata: {{\"type\":\"content_block_stop\",\"index\":{index}}}\n\n"
        ));
        s
    }

    const END: &str = r#"{"stop_reason":"end_turn"}"#;

    #[test]
    fn tool_input_deltas_assemble_and_empty_input_is_object() {
        let body = block_frames(
            0,
            r#"{"type":"tool_use","id":"t0","name":"List","input":{}}"#,
            &[r#"{"type":"input_json_delta","partial_json":""}"#],
        ) + &block_frames(
            1,
            r#"{"type":"tool_use","id":"t1","name":"Read","input":{}}"#,
            &[
                r#"{"type":"input_json_delta","partial_json":"{\"a\":"}"#,
                r#"{"type":"input_json_delta","partial_json":"[1,2]}"}"#,
            ],
        );
        let (events, err) = run(&wrap(&body, END));
        assert!(err.is_none());
        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::ToolInputDelta { partial_json, .. } => Some(partial_json.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["", "{\"a\":", "[1,2]}"]);
        let r = completed(&events);
        let inputs: Vec<&Value> = r.message.tool_uses().map(|(_, _, i)| i).collect();
        assert_eq!(inputs, vec![&json!({}), &json!({"a": [1, 2]})]);
        assert!(events.contains(&StreamEvent::ToolUseStart {
            index: 1,
            id: "t1".into(),
            name: "Read".into()
        }));
        assert!(events.contains(&StreamEvent::BlockStop { index: 1 }));
    }

    #[test]
    fn invalid_tool_json_gets_marker() {
        let body = block_frames(
            0,
            r#"{"type":"tool_use","id":"t0","name":"Edit","input":{}}"#,
            &[r#"{"type":"input_json_delta","partial_json":"{\"path\": \"a"}"#],
        );
        let (events, _) = run(&wrap(&body, r#"{"stop_reason":"max_tokens"}"#));
        let r = completed(&events);
        assert_eq!(r.stop, StopReason::MaxTokens);
        assert_eq!(
            r.message.tool_uses().next().unwrap().2,
            &json!({ INVALID_INPUT_KEY: "{\"path\": \"a" })
        );
    }

    #[test]
    fn open_tool_block_is_closed_at_message_stop() {
        let body = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"Read\",\"input\":{}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{}\"}}\n\n";
        let (events, err) = run(&wrap(body, r#"{"stop_reason":"tool_use"}"#));
        assert!(err.is_none());
        assert_eq!(completed(&events).message.tool_uses().count(), 1);
    }

    #[test]
    fn redacted_and_server_blocks_kept_opaque() {
        let body = block_frames(0, r#"{"type":"redacted_thinking","data":"EmwK"}"#, &[])
            + &block_frames(
                1,
                r#"{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{}}"#,
                &[
                    r#"{"type":"input_json_delta","partial_json":""}"#,
                    r#"{"type":"input_json_delta","partial_json":"{\"query\": \"rust\"}"}"#,
                ],
            )
            + &block_frames(
                2,
                r#"{"type":"web_search_tool_result","tool_use_id":"srvtoolu_1","content":[{"type":"web_search_result","url":"https://example.com"}]}"#,
                &[],
            );
        let (events, err) = run(&wrap(&body, END));
        assert!(err.is_none());
        // Server tool input is not a client tool call.
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, StreamEvent::ToolInputDelta { .. }))
        );
        let r = completed(&events);
        assert_eq!(
            r.message.content,
            vec![
                ContentBlock::RedactedThinking {
                    data: "EmwK".into()
                },
                ContentBlock::Opaque {
                    provider: "anthropic".into(),
                    raw: json!({"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{"query":"rust"}})
                },
                ContentBlock::Opaque {
                    provider: "anthropic".into(),
                    raw: json!({"type":"web_search_tool_result","tool_use_id":"srvtoolu_1","content":[{"type":"web_search_result","url":"https://example.com"}]})
                },
            ]
        );
    }

    #[test]
    fn usage_is_cumulative_not_summed() {
        let text = wrap("", END).replace(
            "event: message_stop",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{},\"usage\":{\"output_tokens\":30,\"input_tokens\":4}}\n\nevent: message_stop",
        );
        let (events, _) = run(&text);
        let usages: Vec<Usage> = events
            .iter()
            .filter_map(|e| match e {
                StreamEvent::Usage(u) => Some(*u),
                _ => None,
            })
            .collect();
        assert_eq!(usages.len(), 3);
        assert_eq!(usages[0].input_tokens, 3);
        assert_eq!(usages[1].output_tokens, 9);
        let last = Usage {
            input_tokens: 4,
            output_tokens: 30,
            ..Usage::default()
        };
        assert_eq!(usages[2], last);
        assert_eq!(completed(&events).usage, last);

        let (events, _) = run(RECORDED);
        let r = completed(&events);
        assert_eq!(
            r.usage,
            Usage {
                input_tokens: 10,
                output_tokens: 42,
                cache_read_tokens: 100,
                cache_write_tokens: 5
            }
        );
    }

    #[test]
    fn stop_reasons_map() {
        let stop = |delta: &str| completed(&run(&wrap("", delta)).0).stop.clone();
        assert_eq!(stop(END), StopReason::EndTurn);
        assert_eq!(
            stop(r#"{"stop_reason":"stop_sequence"}"#),
            StopReason::StopSequence
        );
        assert_eq!(
            stop(r#"{"stop_reason":"pause_turn"}"#),
            StopReason::PauseTurn
        );
        assert_eq!(
            stop(r#"{"stop_reason":"model_context_window_exceeded"}"#),
            StopReason::ContextWindowExceeded
        );
        assert_eq!(
            stop(
                r#"{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber","explanation":"declined"}}"#
            ),
            StopReason::Refusal {
                category: Some("cyber".into()),
                explanation: Some("declined".into())
            }
        );
        assert_eq!(
            stop(r#"{"stop_reason":"refusal"}"#),
            StopReason::Refusal {
                category: None,
                explanation: None
            }
        );
        assert_eq!(
            stop(r#"{"stop_reason":"something_new"}"#),
            StopReason::Other {
                reason: "something_new".into()
            }
        );
    }

    #[test]
    fn error_event_mid_stream_is_classified() {
        let text = wrap(
            "event: error\ndata: {\"type\": \"error\", \"error\": {\"type\": \"overloaded_error\", \"message\": \"Overloaded\"}}\n\n",
            END,
        );
        let (events, err) = run(&text);
        assert!(matches!(err, Some(ProviderError::Overloaded(m)) if m == "Overloaded"));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, StreamEvent::Completed(_)))
        );
    }
}
