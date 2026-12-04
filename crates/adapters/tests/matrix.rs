//! Cross-protocol matrix: every source fixture is decoded into the IR and
//! re-encoded for each destination protocol, then decoded again with the
//! destination decoder. This exercises all 9 decode/encode combinations and
//! proves no adapter drops text, images, tools or tool results.

use serde_json::{json, Value};

use gnvipi_adapters::{anthropic, openaichat, responses};
use gnvipi_protocol::ir::{BlockType, Protocol, Request, Role};

fn decode(protocol: Protocol, body: &Value) -> Request {
    match protocol {
        Protocol::OpenAIChat => openaichat::decode_request(body),
        Protocol::AnthropicMessages => anthropic::decode_request(body),
        Protocol::OpenAIResponses => responses::decode_request(body),
    }
    .unwrap_or_else(|err| panic!("decode {protocol} failed: {err}"))
}

fn encode(protocol: Protocol, request: &Request) -> Value {
    match protocol {
        Protocol::OpenAIChat => openaichat::encode_request(request),
        Protocol::AnthropicMessages => anthropic::encode_request(request),
        Protocol::OpenAIResponses => responses::encode_request(request),
    }
}

fn chat_fixture() -> Value {
    json!({
        "model": "m",
        "messages": [
            {"role": "system", "content": "be nice"},
            {"role": "user", "content": [
                {"type": "text", "text": "look"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
            ]},
            {"role": "assistant", "content": "calling", "tool_calls": [
                {"id": "call_1", "type": "function",
                 "function": {"name": "lookup", "arguments": "{\"q\":1}"}}
            ]},
            {"role": "tool", "tool_call_id": "call_1", "content": "ok"}
        ],
        "tools": [{"type": "function", "function": {
            "name": "lookup", "description": "d", "parameters": {"type": "object"}
        }}],
        "tool_choice": "auto",
        "max_tokens": 64,
        "temperature": 0.2
    })
}

fn anthropic_fixture() -> Value {
    json!({
        "model": "m",
        "max_tokens": 64,
        "system": "be nice",
        "messages": [
            {"role": "user", "content": [
                {"type": "text", "text": "look"},
                {"type": "image", "source": {
                    "type": "base64", "media_type": "image/png", "data": "AAAA"
                }}
            ]},
            {"role": "assistant", "content": [
                {"type": "text", "text": "calling"},
                {"type": "tool_use", "id": "call_1", "name": "lookup", "input": {"q": 1}}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_1", "content": "ok"}
            ]}
        ],
        "tools": [{"name": "lookup", "description": "d",
                   "input_schema": {"type": "object"}}],
        "tool_choice": {"type": "auto"},
        "temperature": 0.2
    })
}

fn responses_fixture() -> Value {
    json!({
        "model": "m",
        "instructions": "be nice",
        "input": [
            {"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "look"},
                {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
            ]},
            {"type": "message", "role": "assistant", "content": [
                {"type": "output_text", "text": "calling"}
            ]},
            {"type": "function_call", "call_id": "call_1", "name": "lookup",
             "arguments": "{\"q\":1}"},
            {"type": "function_call_output", "call_id": "call_1", "output": "ok"}
        ],
        "tools": [{"type": "function", "name": "lookup", "description": "d",
                   "parameters": {"type": "object"}}],
        "tool_choice": "auto",
        "max_output_tokens": 64,
        "temperature": 0.2
    })
}

fn fixture(protocol: Protocol) -> Value {
    match protocol {
        Protocol::OpenAIChat => chat_fixture(),
        Protocol::AnthropicMessages => anthropic_fixture(),
        Protocol::OpenAIResponses => responses_fixture(),
    }
}

fn assert_invariants(request: &Request, combo: &str) {
    assert_eq!(request.model, "m", "{combo}: model");

    let mut text = String::new();
    for instruction in &request.instructions {
        for block in &instruction.content {
            text.push_str(&block.text);
        }
    }
    for message in &request.messages {
        for block in &message.content {
            text.push_str(&block.text);
        }
    }
    assert!(text.contains("be nice"), "{combo}: system text lost");
    assert!(text.contains("look"), "{combo}: user text lost");

    let images = request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter(|block| block.block_type == BlockType::Image)
        .count();
    assert_eq!(images, 1, "{combo}: image lost");

    assert_eq!(request.tools.len(), 1, "{combo}: tool lost");
    assert_eq!(request.tools[0].name, "lookup", "{combo}: tool name");
    assert!(
        request.tools[0].schema.is_some(),
        "{combo}: tool schema lost"
    );

    let tool_use = request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .find(|block| block.block_type == BlockType::ToolUse)
        .unwrap_or_else(|| panic!("{combo}: tool_use lost"))
        .tool_use
        .clone()
        .expect("tool_use payload");
    assert_eq!(tool_use.name, "lookup", "{combo}: tool_use name");
    assert_eq!(tool_use.id, "call_1", "{combo}: tool_use id");
    assert_eq!(
        tool_use.input,
        Some(json!({"q": 1})),
        "{combo}: tool_use input"
    );

    let result = request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .find(|block| block.block_type == BlockType::ToolResult)
        .unwrap_or_else(|| panic!("{combo}: tool_result lost"))
        .tool_result
        .clone()
        .expect("tool_result payload");
    assert_eq!(result.tool_use_id, "call_1", "{combo}: tool_result id");
    assert_eq!(
        result.content.first().map(|block| block.text.as_str()),
        Some("ok"),
        "{combo}: tool_result text"
    );

    let tool_message = request
        .messages
        .iter()
        .find(|message| message.role == Role::Tool);
    assert!(tool_message.is_some(), "{combo}: tool role lost");
}

#[test]
fn all_nine_protocol_combinations_preserve_the_conversation() {
    let protocols = [
        Protocol::OpenAIChat,
        Protocol::AnthropicMessages,
        Protocol::OpenAIResponses,
    ];
    let mut checked = 0;
    for source in protocols {
        let ir = decode(source, &fixture(source));
        for destination in protocols {
            let combo = format!("{source} -> {destination}");
            let wire = encode(destination, &ir);
            let round_tripped = decode(destination, &wire);
            assert_invariants(&round_tripped, &combo);
            checked += 1;
        }
    }
    assert_eq!(checked, 9);
}

#[test]
fn anthropic_encoding_alternates_roles() {
    // The Responses fixture splits assistant text and its function call into
    // two input items; the Anthropic encoder must merge them into one turn.
    let ir = decode(Protocol::OpenAIResponses, &responses_fixture());
    let wire = anthropic::encode_request(&ir);
    let messages = wire["messages"].as_array().expect("messages");
    let mut previous: Option<&str> = None;
    for message in messages {
        let role = message["role"].as_str().expect("role");
        assert_ne!(Some(role), previous, "adjacent {role} messages");
        previous = Some(role);
    }
    let again = anthropic::decode_request(&wire).expect("decode");
    assert_invariants(&again, "responses -> anthropic (merged)");
}

#[test]
fn responses_encoding_keeps_flat_item_order() {
    let ir = decode(Protocol::OpenAIChat, &chat_fixture());
    let wire = responses::encode_request(&ir);
    let items = wire["input"].as_array().expect("input");
    let kinds: Vec<&str> = items
        .iter()
        .map(|item| item.get("type").and_then(Value::as_str).unwrap_or(""))
        .collect();
    assert!(kinds.contains(&"function_call"), "items: {kinds:?}");
    assert!(kinds.contains(&"function_call_output"), "items: {kinds:?}");
    assert_eq!(wire["instructions"], "be nice");
}
