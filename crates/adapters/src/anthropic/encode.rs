//! Outbound Anthropic Messages encoding: IR → request body.

use serde_json::{json, Map, Value};

use gnvipi_protocol::ir::{Block, BlockType, Request, Role, ToolChoiceMode};

/// IR reasoning budgets below Anthropic's minimum are clamped up; below this
/// the API rejects the request.
const MIN_THINKING_BUDGET: i32 = 1024;
const DEFAULT_MAX_TOKENS: i32 = 4096;

/// Encodes an IR request as an Anthropic Messages payload.
pub fn encode_request(request: &Request) -> Value {
    let max_tokens = request
        .sampling
        .max_output_tokens
        .unwrap_or(DEFAULT_MAX_TOKENS);

    let mut out = Map::new();
    out.insert("model".into(), Value::String(request.model.clone()));
    out.insert("max_tokens".into(), json!(max_tokens));

    let mut system_blocks: Vec<Value> = Vec::new();
    for instruction in &request.instructions {
        for block in &instruction.content {
            if block.block_type == BlockType::Text {
                system_blocks.push(json!({"type": "text", "text": block.text}));
            }
        }
    }
    let mut messages: Vec<Value> = Vec::new();
    for message in &request.messages {
        match message.role {
            Role::System | Role::Developer => {
                for block in &message.content {
                    if block.block_type == BlockType::Text {
                        system_blocks.push(json!({"type": "text", "text": block.text}));
                    }
                }
            }
            Role::User => {
                push_parts(
                    &mut messages,
                    "user",
                    encode_parts(&message.content, Role::User),
                );
            }
            Role::Assistant => {
                push_parts(
                    &mut messages,
                    "assistant",
                    encode_parts(&message.content, Role::Assistant),
                );
            }
            Role::Tool => {
                let mut results: Vec<Value> = Vec::new();
                for block in &message.content {
                    if let Some(result) = &block.tool_result {
                        let content = content_value(encode_parts(&result.content, Role::Tool));
                        let mut wire = Map::new();
                        wire.insert("type".into(), Value::String("tool_result".into()));
                        wire.insert(
                            "tool_use_id".into(),
                            Value::String(result.tool_use_id.clone()),
                        );
                        wire.insert("content".into(), content);
                        if result.is_error {
                            wire.insert("is_error".into(), Value::Bool(true));
                        }
                        results.push(Value::Object(wire));
                    }
                }
                push_parts(&mut messages, "user", results);
            }
        }
    }
    if !system_blocks.is_empty() {
        out.insert("system".into(), Value::Array(system_blocks));
    }
    out.insert("messages".into(), Value::Array(messages));

    if !request.tools.is_empty()
        && request.tool_choice.as_ref().map(|c| c.mode) != Some(ToolChoiceMode::None)
    {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                let mut wire = Map::new();
                wire.insert("name".into(), Value::String(tool.name.clone()));
                if !tool.description.is_empty() {
                    wire.insert(
                        "description".into(),
                        Value::String(tool.description.clone()),
                    );
                }
                wire.insert(
                    "input_schema".into(),
                    tool.schema
                        .clone()
                        .unwrap_or_else(|| json!({"type": "object"})),
                );
                Value::Object(wire)
            })
            .collect();
        out.insert("tools".into(), Value::Array(tools));
    }
    if let Some(choice) = &request.tool_choice {
        let disable = choice.disable_parallel_tool_use;
        match choice.mode {
            ToolChoiceMode::Auto => out.insert("tool_choice".into(), json!({"type": "auto"})),
            ToolChoiceMode::Any => {
                let mut wire = Map::new();
                wire.insert("type".into(), Value::String("any".into()));
                if let Some(disable) = disable {
                    wire.insert("disable_parallel_tool_use".into(), Value::Bool(disable));
                }
                out.insert("tool_choice".into(), Value::Object(wire))
            }
            ToolChoiceMode::Tool => {
                let mut wire = Map::new();
                wire.insert("type".into(), Value::String("tool".into()));
                wire.insert("name".into(), Value::String(choice.name.clone()));
                if let Some(disable) = disable {
                    wire.insert("disable_parallel_tool_use".into(), Value::Bool(disable));
                }
                out.insert("tool_choice".into(), Value::Object(wire))
            }
            ToolChoiceMode::None => None,
        };
    }

    if let Some(temperature) = request.sampling.temperature {
        out.insert("temperature".into(), json!(temperature));
    }
    if let Some(top_p) = request.sampling.top_p {
        out.insert("top_p".into(), json!(top_p));
    }
    if let Some(top_k) = request.sampling.top_k {
        out.insert("top_k".into(), json!(top_k));
    }
    if !request.sampling.stop.is_empty() {
        out.insert("stop_sequences".into(), json!(request.sampling.stop));
    }

    if let Some(reasoning) = &request.reasoning {
        if reasoning.enabled == Some(false) {
            out.insert("thinking".into(), json!({"type": "disabled"}));
        }
    }
    if request.reasoning.as_ref().and_then(|r| r.enabled) != Some(false) {
        if let Some(budget) = request.budget_tokens() {
            out.insert(
                "thinking".into(),
                json!({"type": "enabled", "budget_tokens": budget.max(MIN_THINKING_BUDGET)}),
            );
        }
    }

    if request.stream {
        out.insert("stream".into(), Value::Bool(true));
    }
    if let Some(metadata) = &request.metadata {
        if !metadata.user_id.is_empty() {
            out.insert("metadata".into(), json!({"user_id": metadata.user_id}));
        }
    }
    for (key, value) in &request.extensions {
        out.entry(key.clone()).or_insert_with(|| value.clone());
    }
    Value::Object(out)
}

/// Messages must alternate roles; merge adjacent turns of the same speaker.
fn push_parts(messages: &mut Vec<Value>, role: &str, parts: Vec<Value>) {
    if parts.is_empty() {
        return;
    }
    if let Some(last) = messages.last_mut() {
        if last.get("role").and_then(Value::as_str) == Some(role) {
            let content = last.get_mut("content").expect("message content");
            let mut merged = match content.take() {
                Value::Array(items) => items,
                Value::String(text) => vec![json!({"type": "text", "text": text})],
                other => vec![other],
            };
            merged.extend(parts);
            *content = Value::Array(merged);
            return;
        }
    }
    let content =
        if parts.len() == 1 && parts[0].get("type").and_then(Value::as_str) == Some("text") {
            parts[0].get("text").cloned().unwrap_or(Value::Null)
        } else {
            Value::Array(parts)
        };
    messages.push(json!({"role": role, "content": content}));
}

/// Single text parts stay plain strings, matching the wire's compact form.
fn content_value(mut parts: Vec<Value>) -> Value {
    if parts.len() == 1 && parts[0].get("type").and_then(Value::as_str) == Some("text") {
        return parts.remove(0).get("text").cloned().unwrap_or(Value::Null);
    }
    Value::Array(parts)
}

fn encode_parts(blocks: &[Block], role: Role) -> Vec<Value> {
    let mut parts: Vec<Value> = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block.block_type {
            BlockType::Text => parts.push(json!({"type": "text", "text": block.text})),
            BlockType::Image => {
                if role == Role::Assistant {
                    continue;
                }
                if let Some(image) = &block.image {
                    if image.is_url() {
                        parts.push(json!({
                            "type": "image",
                            "source": {"type": "url", "url": image.url},
                        }));
                    } else {
                        parts.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": image.media_type,
                                "data": image.base64_data(),
                            },
                        }));
                    }
                }
            }
            BlockType::Reasoning => {
                if let Some(reasoning) = &block.reasoning {
                    parts.push(json!({
                        "type": "thinking",
                        "thinking": reasoning.content,
                        "signature": reasoning.signature,
                    }));
                }
            }
            BlockType::ToolUse => {
                if let Some(tool_use) = &block.tool_use {
                    parts.push(json!({
                        "type": "tool_use",
                        "id": tool_use.id,
                        "name": tool_use.name,
                        "input": tool_use.input.clone().unwrap_or_else(|| json!({})),
                    }));
                }
            }
            BlockType::ToolResult => {
                if let Some(result) = &block.tool_result {
                    let content = content_value(encode_parts(&result.content, Role::Tool));
                    let mut wire = Map::new();
                    wire.insert("type".into(), Value::String("tool_result".into()));
                    wire.insert(
                        "tool_use_id".into(),
                        Value::String(result.tool_use_id.clone()),
                    );
                    wire.insert("content".into(), content);
                    if result.is_error {
                        wire.insert("is_error".into(), Value::Bool(true));
                    }
                    parts.push(Value::Object(wire));
                }
            }
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use gnvipi_protocol::ir::{
        Block, Message, ReasoningConfig, Request, Role, Sampling, Tool, ToolChoice,
    };
    use serde_json::json;

    fn request() -> Request {
        Request {
            model: "claude".into(),
            messages: vec![Message {
                role: Role::User,
                content: vec![Block::text("hi")],
                ..Message::default()
            }],
            sampling: Sampling {
                max_output_tokens: Some(256),
                ..Sampling::default()
            },
            ..Request::default()
        }
    }

    #[test]
    fn encodes_text_defaults_and_stream() {
        let mut req = request();
        req.stream = true;
        let value = encode_request(&req);
        assert_eq!(value["model"], "claude");
        assert_eq!(value["max_tokens"], 256);
        assert_eq!(
            value["messages"],
            json!([{"role": "user", "content": "hi"}])
        );
        assert_eq!(value["stream"], true);
        assert!(value.get("system").is_none());
    }

    #[test]
    fn folds_instructions_and_in_band_system_into_system() {
        let mut req = request();
        req.instructions = vec![gnvipi_protocol::ir::Instruction {
            role: gnvipi_protocol::ir::InstructionRole::System,
            content: vec![Block::text("be nice")],
        }];
        req.messages.push(Message {
            role: Role::Developer,
            content: vec![Block::text("answer in json")],
            ..Message::default()
        });
        let value = encode_request(&req);
        assert_eq!(
            value["system"],
            json!([{"type": "text", "text": "be nice"}, {"type": "text", "text": "answer in json"}])
        );
        assert_eq!(value["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn encodes_tool_use_and_tool_results_in_user_messages() {
        let mut req = request();
        req.messages.push(Message {
            role: Role::Assistant,
            content: vec![Block::tool_use("call_1", "lookup", Some(json!({"q": 1})))],
            ..Message::default()
        });
        req.messages.push(Message {
            role: Role::Tool,
            content: vec![Block::tool_result("call_1", vec![Block::text("ok")], true)],
            ..Message::default()
        });
        let value = encode_request(&req);
        assert_eq!(
            value["messages"][1],
            json!({"role": "assistant", "content": [{
                "type": "tool_use", "id": "call_1", "name": "lookup", "input": {"q": 1}
            }]})
        );
        assert_eq!(
            value["messages"][2],
            json!({"role": "user", "content": [{
                "type": "tool_result", "tool_use_id": "call_1",
                "content": "ok", "is_error": true
            }]})
        );
    }

    #[test]
    fn maps_tools_and_choices() {
        let mut req = request();
        req.tools = vec![Tool {
            name: "lookup".into(),
            description: "d".into(),
            schema: Some(json!({"type": "object"})),
        }];
        req.tool_choice = Some(ToolChoice {
            mode: ToolChoiceMode::Any,
            disable_parallel_tool_use: Some(true),
            ..ToolChoice::default()
        });
        let value = encode_request(&req);
        assert_eq!(value["tools"][0]["name"], "lookup");
        assert_eq!(value["tools"][0]["input_schema"], json!({"type": "object"}));
        assert_eq!(
            value["tool_choice"],
            json!({"type": "any", "disable_parallel_tool_use": true})
        );

        req.tool_choice = Some(ToolChoice {
            mode: ToolChoiceMode::Tool,
            name: "lookup".into(),
            ..ToolChoice::default()
        });
        assert_eq!(
            encode_request(&req)["tool_choice"],
            json!({"type": "tool", "name": "lookup"})
        );

        req.tool_choice = Some(ToolChoice {
            mode: ToolChoiceMode::None,
            ..ToolChoice::default()
        });
        let value = encode_request(&req);
        assert!(value.get("tools").is_none());
        assert!(value.get("tool_choice").is_none());
    }

    #[test]
    fn encodes_thinking_budgets_and_disabled_state() {
        let mut req = request();
        req.reasoning = Some(ReasoningConfig {
            enabled: Some(true),
            max_tokens: Some(512),
            ..ReasoningConfig::default()
        });
        assert_eq!(
            encode_request(&req)["thinking"],
            json!({"type": "enabled", "budget_tokens": 1024})
        );

        req.reasoning = Some(ReasoningConfig {
            enabled: Some(false),
            ..ReasoningConfig::default()
        });
        assert_eq!(
            encode_request(&req)["thinking"],
            json!({"type": "disabled"})
        );
    }

    #[test]
    fn encodes_images_and_sampling() {
        let mut req = request();
        req.messages[0].content = vec![
            Block::text("look"),
            Block::image_base64("image/png", "AAAA"),
        ];
        req.sampling.temperature = Some(0.2);
        req.sampling.top_p = Some(0.9);
        req.sampling.top_k = Some(3);
        req.sampling.stop = vec!["END".into()];
        let value = encode_request(&req);
        assert_eq!(
            value["messages"][0]["content"][1],
            json!({"type": "image", "source": {
                "type": "base64", "media_type": "image/png", "data": "AAAA"
            }})
        );
        assert_eq!(value["temperature"], 0.2);
        assert_eq!(value["top_p"], 0.9);
        assert_eq!(value["top_k"], 3);
        assert_eq!(value["stop_sequences"], json!(["END"]));
    }
}

/// Encodes an IR response as an Anthropic Messages body.
pub fn encode_response(response: &gnvipi_protocol::ir::Response) -> Value {
    let mut content: Vec<Value> = Vec::new();
    let mut has_tool_use = false;
    for block in &response.content {
        match block.block_type {
            BlockType::Text => content.push(json!({"type": "text", "text": block.text})),
            BlockType::Reasoning => {
                if let Some(reasoning) = &block.reasoning {
                    content.push(json!({
                        "type": "thinking",
                        "thinking": reasoning.content,
                        "signature": reasoning.signature,
                    }));
                }
            }
            BlockType::ToolUse => {
                if let Some(tool_use) = &block.tool_use {
                    has_tool_use = true;
                    content.push(json!({
                        "type": "tool_use",
                        "id": tool_use.id,
                        "name": tool_use.name,
                        "input": tool_use.input.clone().unwrap_or_else(|| json!({})),
                    }));
                }
            }
            _ => {}
        }
    }
    let stop_reason = if has_tool_use {
        "tool_use"
    } else {
        match response.stop_reason.as_str() {
            "length" | "max_tokens" => "max_tokens",
            "tool_calls" | "tool_use" => "tool_use",
            "content_filter" => "refusal",
            "stop" | "stop_sequence" => "end_turn",
            "" | "end_turn" | "completed" => "end_turn",
            other => other,
        }
    };
    json!({
        "id": response.id,
        "type": "message",
        "role": "assistant",
        "model": response.model,
        "content": content,
        "stop_reason": stop_reason,
        "usage": {
            "input_tokens": response.usage.input_tokens,
            "output_tokens": response.usage.output_tokens,
            "cache_read_input_tokens": response.usage.cache_read_tokens,
            "cache_creation_input_tokens": response.usage.cache_write_tokens,
        }
    })
}

#[cfg(test)]
mod response_tests {
    use super::*;
    use gnvipi_protocol::ir::{Block, Response, Role, Usage};
    use serde_json::json;

    #[test]
    fn encodes_text_stop_reason_and_cache_usage() {
        let response = Response {
            id: "msg_1".into(),
            model: "m".into(),
            role: Role::Assistant,
            content: vec![Block::text("hello")],
            stop_reason: "length".into(),
            usage: Usage {
                input_tokens: 3,
                output_tokens: 4,
                cache_read_tokens: 2,
                cache_write_tokens: 1,
                ..Usage::default()
            },
        };
        let value = encode_response(&response);
        assert_eq!(
            value["content"][0],
            json!({"type": "text", "text": "hello"})
        );
        assert_eq!(value["stop_reason"], "max_tokens");
        assert_eq!(value["usage"]["input_tokens"], 3);
        assert_eq!(value["usage"]["cache_read_input_tokens"], 2);
        assert_eq!(value["usage"]["cache_creation_input_tokens"], 1);
    }

    #[test]
    fn encodes_tool_use_and_thinking() {
        let response = Response {
            id: "msg_1".into(),
            model: "m".into(),
            role: Role::Assistant,
            content: vec![
                Block::reasoning("plan", "sig"),
                Block::tool_use("call_1", "lookup", Some(json!({"q": 1}))),
            ],
            stop_reason: "end_turn".into(),
            usage: Usage::default(),
        };
        let value = encode_response(&response);
        assert_eq!(value["stop_reason"], "tool_use");
        assert_eq!(value["content"][0]["signature"], "sig");
        assert_eq!(value["content"][1]["input"], json!({"q": 1}));
    }
}
