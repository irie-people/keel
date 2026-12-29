use super::*;
use keel_core::Message;
use keel_core::testing::ScriptedProvider;

fn tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new(
            "Read",
            "Read a file",
            json!({"type": "object", "required": ["file_path"], "properties": {
                "file_path": {"type": "string"},
                "limit": {"type": "integer"},
                "whole": {"type": "boolean"},
            }}),
        ),
        ToolSpec::new("Bash", "Run a command", json!({"type": "object"})),
    ]
}

fn read(path: &str) -> TextCall {
    TextCall {
        name: "Read".into(),
        input: json!({"file_path": path}),
    }
}

#[test]
fn every_way_of_writing_one_call() {
    for text in [
        r#"{"name": "Read", "arguments": {"file_path": "a.rs"}}"#,
        r#"{"name": "read", "parameters": {"file_path": "a.rs"}}"#,
        r#"{"tool": "Read", "input": {"file_path": "a.rs"}}"#,
        r#"{"name": "Read", "arguments": "{\"file_path\": \"a.rs\"}"}"#,
        r#"[{"name": "Read", "arguments": {"file_path": "a.rs"}}]"#,
        r#"{"type": "function", "function": {"name": "Read", "arguments": {"file_path": "a.rs"}}}"#,
        r#"{"tool_calls": [{"id": "1", "function": {"name": "Read", "arguments": {"file_path": "a.rs"}}}]}"#,
        "```json\n{\"name\": \"Read\", \"arguments\": {\"file_path\": \"a.rs\"}}\n```",
        "\n<tool_call>\n{\"name\": \"Read\", \"arguments\": {\"file_path\": \"a.rs\"}}\n</tool_call>\n",
        "<tool_call>{\"name\": \"Read\", \"arguments\": {\"file_path\": \"a.rs\"}}",
        "<tool_call>\n<function=Read>\n<parameter=file_path>\na.rs\n</parameter>\n</function>\n</tool_call>",
        "<function=Read><parameter=file_path>a.rs</parameter></function>",
    ] {
        assert_eq!(
            parse_calls(text, &tools()),
            Some(vec![read("a.rs")]),
            "{text}"
        );
        for end in (0..text.len()).filter(|i| text.is_char_boundary(*i)) {
            assert!(
                could_be_calls(&text[..end]),
                "let go early: {:?}",
                &text[..end]
            );
        }
    }
}

#[test]
fn anything_else_stays_text() {
    for text in [
        "",
        "I will read the file.",
        "{}",
        "[]",
        r#"{"name": "Alice", "arguments": {"file_path": "a.rs"}}"#,
        r#"{"name": "Read"}"#,
        r#"{"name": "Read", "description": "Read a file", "input": {}}"#,
        r#"{"name": "Read", "arguments": {"file_path": "a.rs""#,
        r#"Like this: {"name": "Read", "arguments": {"file_path": "a.rs"}}"#,
        r#"{"name": "Read", "arguments": {"file_path": "a.rs"}} reads it."#,
        "<tool_call>{\"name\": \"Read\", \"arguments\": {}}</tool_call>\nDone.",
        "```json\n{\"name\": \"Read\", \"arguments\": {}}\n```\nThat is the call.",
        "<function=Read><parameter=file_path>a</parameter>b</parameter></function>",
    ] {
        assert_eq!(parse_calls(text, &tools()), None, "{text}");
    }
}

#[test]
fn several_calls_keep_their_order() {
    let text = "<tool_call>{\"name\":\"Read\",\"arguments\":{\"file_path\":\"a\"}}</tool_call>\n\
                <tool_call>{\"name\":\"Read\",\"arguments\":{\"file_path\":\"</tool_call>\"}}</tool_call>";
    assert_eq!(
        parse_calls(text, &tools()),
        Some(vec![read("a"), read("</tool_call>")])
    );
}

#[test]
fn tags_take_the_schemas_types_and_keep_text_whole() {
    let text = "<function=Read><parameter=file_path>\n  12\n\n</parameter>\
                <parameter=limit>40</parameter><parameter=whole>True</parameter></function>";
    let calls = parse_calls(text, &tools()).unwrap();
    assert_eq!(
        calls[0].input,
        json!({"file_path": "  12\n", "limit": 40, "whole": true})
    );
}

#[test]
fn arguments_that_do_not_parse_are_marked_for_the_loop() {
    let calls = parse_calls(r#"{"name": "Read", "arguments": "a.rs"}"#, &tools()).unwrap();
    assert_eq!(calls[0].input, json!({INVALID_INPUT_KEY: "a.rs"}));
}

#[test]
fn an_ordinary_answer_is_let_go_at_once() {
    for text in [
        "H",
        "- a",
        "[link](x)",
        "{\"color",
        "<div>",
        "```rust\nfn",
        "{ x",
    ] {
        assert!(!could_be_calls(text), "{text}");
    }
}

fn deltas(texts: &[&str], stop: StopReason) -> Vec<StreamEvent> {
    let mut events: Vec<StreamEvent> = texts
        .iter()
        .map(|t| StreamEvent::TextDelta {
            index: 1,
            text: (*t).to_string(),
        })
        .collect();
    events.push(StreamEvent::BlockStop { index: 1 });
    let mut response = ScriptedProvider::new().text_response(&texts.concat());
    response.stop = stop;
    events.push(StreamEvent::Completed(response));
    events
}

fn watch(events: Vec<StreamEvent>) -> Vec<Vec<StreamEvent>> {
    let ids = Arc::new(IdGen::with_seed(1).with_prefix("text"));
    let mut w = Watch::new(tools(), ids);
    events.into_iter().map(|e| w.event(e)).collect()
}

#[test]
fn a_written_call_streams_as_a_real_one() {
    let out = watch(deltas(
        &[
            "{\"name\": \"Re",
            "ad\", \"arguments\": {\"file_path\": \"a\"}}",
        ],
        StopReason::EndTurn,
    ));
    assert!(out[..3].iter().all(Vec::is_empty), "{out:?}");
    let last = &out[3];
    assert!(
        matches!(&last[0], StreamEvent::ToolUseStart { name, id, .. } if name == "Read" && id == "text_1_0"),
        "{last:?}"
    );
    let StreamEvent::Completed(response) = last.last().unwrap() else {
        panic!("{last:?}");
    };
    assert_eq!(response.stop, StopReason::ToolUse);
    assert_eq!(response.message.content.len(), 1);
    let (id, name, input) = response.message.tool_uses().next().unwrap();
    assert_eq!((id, name), ("text_1_0", "Read"));
    assert_eq!(input, &json!({"file_path": "a"}));
}

#[test]
fn text_that_only_began_like_a_call_comes_out_unchanged() {
    for (texts, stop) in [
        (&["{\"name\"", ": \"Alice\"}"][..], StopReason::EndTurn),
        (&["{", "\"colour\": 1}"][..], StopReason::EndTurn),
        (
            &["{\"name\": \"Read\", \"arguments\": {}}"][..],
            StopReason::MaxTokens,
        ),
    ] {
        let events = deltas(texts, stop);
        assert_eq!(watch(events.clone()).concat(), events);
    }
}

#[tokio::test]
async fn it_wraps_any_provider_and_needs_tools_on_offer() {
    let inner = Arc::new(ScriptedProvider::named("local"));
    let call = r#"{"name": "Bash", "arguments": {"command": "ls"}}"#;
    inner.push_text(call);
    inner.push_text(call);
    let provider = TextCalls::new(inner);
    assert_eq!(provider.name(), "local");

    let mut request = ModelRequest::simple("m", vec![Message::user("list the files")]);
    let plain = keel_core::provider::complete(&provider, request.clone(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(plain.stop, StopReason::EndTurn);

    request.tools = tools();
    let called = keel_core::provider::complete(&provider, request, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(called.stop, StopReason::ToolUse);
    assert_eq!(called.message.tool_uses().count(), 1);
}
