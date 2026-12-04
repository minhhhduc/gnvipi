//! Port of `internal/gateway/outbound/openaichat/request.go`: encodes an IR
//! request as an OpenAI Chat Completions payload.
//!
//! Covers message roles, tool calls/results, image rescue, tools and
//! tool_choice, sampling, response_format and reasoning. Streaming request
//! flags are carried by the caller; response parsing lives with the inbound
//! adapters.

use serde_json::{json, Map, Value};

use gnvipi_protocol::ir::{Block, BlockType, Message, Request, Role, ToolChoiceMode};

/// Encodes one IR request into the Chat Completions wire object.
pub fn encode_request(request: &Request) -> Value {
    let mut messages: Vec<Value> = Vec::new();

    for instruction in &request.instructions {
        if let Some(content) = encode_visible_content(&instruction.content, false) {
            messages.push(json!({
                "role": match instruction.role {
                    gnvipi_protocol::ir::InstructionRole::System => "system",
                    gnvipi_protocol::ir::InstructionRole::Developer => "developer",
                },
                "content": content,
            }));
        }
    }

    for message in &request.messages {
        encode_message(message, &mut messages);
    }

    let mut out = Map::new();
    out.insert("model".into(), Value::String(request.model.clone()));
    out.insert("messages".into(), Value::Array(messages));
    if !request.tools.is_empty() {
        out.insert("tools".into(), encode_tools(request));
    }
    if let Some(choice) = &request.tool_choice {
        out.insert("tool_choice".into(), encode_tool_choice(choice));
    }
    encode_sampling(request, &mut out);
    if let Some(format) = &request.response_format {
        out.insert("response_format".into(), encode_response_format(format));
    }
    if request.stream {
        out.insert("stream".into(), Value::Bool(true));
        if request.stream_include_usage {
            out.insert("stream_options".into(), json!({"include_usage": true}));
        }
    }
    if let Some(parallel) = request.parallel_tool_calls {
        out.insert("parallel_tool_calls".into(), Value::Bool(parallel));
    }
    if let Some(metadata) = &request.metadata {
        if !metadata.user_id.is_empty() {
            out.insert("user".into(), Value::String(metadata.user_id.clone()));
        }
    }
    for (key, value) in &request.extensions {
        out.entry(key.clone()).or_insert_with(|| value.clone());
    }
    Value::Object(out)
}

fn encode_message(message: &Message, out: &mut Vec<Value>) {
    match message.role {
        Role::User => {
            if let Some(content) = encode_visible_content(&message.content, true) {
                out.push(json!({"role": "user", "content": content}));
            }
        }
        Role::System | Role::Developer => {
            if let Some(content) = encode_visible_content(&message.content, false) {
                out.push(json!({
                    "role": if message.role == Role::System { "system" } else { "developer" },
                    "content": content,
                }));
            }
        }
        Role::Assistant => {
            let mut content: Option<Value> = None;
            let mut tool_calls: Vec<Value> = Vec::new();
            let mut reasoning = String::new();
            let mut visible: Vec<Block> = Vec::new();
            for block in &message.content {
                match block.block_type {
                    BlockType::Text => visible.push(block.clone()),
                    BlockType::Reasoning => {
                        if let Some(reasoning_block) = &block.reasoning {
                            reasoning.push_str(&reasoning_block.content);
                        }
                    }
                    BlockType::ToolUse => {
                        if let Some(tool_use) = &block.tool_use {
                            let arguments = tool_use
                                .input
                                .as_ref()
                                .map_or_else(|| "{}".to_owned(), |input| input.to_string());
                            tool_calls.push(json!({
                                "id": tool_use.id,
                                "type": "function",
                                "function": {"name": tool_use.name, "arguments": arguments},
                            }));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(encoded) = encode_visible_content(&visible, false) {
                content = Some(encoded);
            }
            if content.is_none() && tool_calls.is_empty() {
                // A turn holding nothing but reasoning has no answer to reply to.
                if reasoning.is_empty() {
                    return;
                }
                content = Some(Value::String(String::new()));
            }
            let mut message = Map::new();
            message.insert("role".into(), Value::String("assistant".into()));
            message.insert("content".into(), content.unwrap_or(Value::Null));
            if !tool_calls.is_empty() {
                message.insert("tool_calls".into(), Value::Array(tool_calls));
            }
            if !reasoning.is_empty() {
                message.insert("reasoning_content".into(), Value::String(reasoning));
            }
            out.push(Value::Object(message));
        }
        Role::Tool => {
            let mut rescued: Vec<Block> = Vec::new();
            let mut rescued_calls: Vec<String> = Vec::new();
            for block in &message.content {
                let Some(result) = &block.tool_result else {
                    continue;
                };
                let mut text_parts: Vec<String> = Vec::new();
                for item in &result.content {
                    match item.block_type {
                        BlockType::Text => text_parts.push(item.text.clone()),
                        BlockType::Image => {
                            let media_type = item
                                .image
                                .as_ref()
                                .map_or("image", |image| image.media_type.as_str());
                            text_parts.push(format!("[image: {media_type}]"));
                            rescued.push(item.clone());
                        }
                        _ => {}
                    }
                }
                rescued_calls.push(result.tool_use_id.clone());
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": result.tool_use_id,
                    "content": text_parts.join("\n"),
                }));
            }
            if !rescued.is_empty() {
                // Chat accepts images only in a user message: re-deliver the
                // tool's images, named after the call they came from.
                let note = format!(
                    "Images returned by tool call(s) {}:",
                    rescued_calls.join(", ")
                );
                let mut blocks = vec![Block::text(note)];
                blocks.extend(rescued);
                if let Some(content) = encode_visible_content(&blocks, true) {
                    out.push(json!({"role": "user", "content": content}));
                }
            }
        }
    }
}

fn encode_visible_content(blocks: &[Block], allow_images: bool) -> Option<Value> {
    if blocks.is_empty() {
        return None;
    }
    if blocks.len() == 1 && blocks[0].block_type == BlockType::Text {
        return Some(Value::String(blocks[0].text.clone()));
    }
    let mut parts = Vec::new();
    for block in blocks {
        match block.block_type {
            BlockType::Text => parts.push(json!({"type": "text", "text": block.text})),
            BlockType::Image if allow_images => {
                if let Some(image) = &block.image {
                    if image.is_url() {
                        parts.push(json!({"type": "image_url", "image_url": {"url": image.url}}));
                    } else {
                        parts.push(json!({
                            "type": "image_url",
                            "image_url": {"url": image.data_url()},
                        }));
                    }
                }
            }
            _ => {}
        }
    }
    Some(Value::Array(parts))
}

fn encode_tools(request: &Request) -> Value {
    let tools: Vec<Value> = request
        .tools
        .iter()
        .map(|tool| {
            let mut function = Map::new();
            function.insert("name".into(), Value::String(tool.name.clone()));
            if !tool.description.is_empty() {
                function.insert(
                    "description".into(),
                    Value::String(tool.description.clone()),
                );
            }
            if let Some(schema) = &tool.schema {
                function.insert("parameters".into(), schema.clone());
            }
            json!({"type": "function", "function": Value::Object(function)})
        })
        .collect();
    Value::Array(tools)
}

fn encode_tool_choice(choice: &gnvipi_protocol::ir::ToolChoice) -> Value {
    match choice.mode {
        ToolChoiceMode::Auto => Value::String("auto".into()),
        ToolChoiceMode::None => Value::String("none".into()),
        ToolChoiceMode::Any => Value::String("required".into()),
        ToolChoiceMode::Tool => json!({
            "type": "function",
            "function": {"name": choice.name},
        }),
    }
}

fn encode_sampling(request: &Request, out: &mut Map<String, Value>) {
    let sampling = &request.sampling;
    if let Some(temperature) = sampling.temperature {
        out.insert("temperature".into(), json!(temperature));
    }
    if let Some(top_p) = sampling.top_p {
        out.insert("top_p".into(), json!(top_p));
    }
    if let Some(top_k) = sampling.top_k {
        out.insert("top_k".into(), json!(top_k));
    }
    if !sampling.stop.is_empty() {
        out.insert("stop".into(), json!(sampling.stop));
    }
    if let Some(max_tokens) = sampling.max_output_tokens {
        out.insert("max_tokens".into(), json!(max_tokens));
    }
    if let Some(seed) = sampling.seed {
        out.insert("seed".into(), json!(seed));
    }
    if let Some(n) = sampling.n {
        out.insert("n".into(), json!(n));
    }
    let effort = request.reasoning_effort();
    if !effort.is_empty() {
        out.insert("reasoning_effort".into(), Value::String(effort));
    }
}

fn encode_response_format(format: &gnvipi_protocol::ir::ResponseFormat) -> Value {
    match format.format_type {
        gnvipi_protocol::ir::ResponseFormatType::Text => json!({"type": "text"}),
        gnvipi_protocol::ir::ResponseFormatType::JsonObject => json!({"type": "json_object"}),
        gnvipi_protocol::ir::ResponseFormatType::JsonSchema => {
            let mut schema = Map::new();
            if let Some(inner) = &format.json_schema {
                schema.insert("name".into(), Value::String(inner.name.clone()));
                if inner.strict {
                    schema.insert("strict".into(), Value::Bool(true));
                }
                if let Some(raw) = &inner.schema {
                    schema.insert("schema".into(), raw.clone());
                }
            }
            json!({"type": "json_schema", "json_schema": Value::Object(schema)})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gnvipi_protocol::ir::{Block, Message, Role, Tool, ToolChoice};
    use serde_json::json;

    fn user(content: Vec<Block>) -> Message {
        Message {
            role: Role::User,
            content,
            ..Message::default()
        }
    }

    #[test]
    fn encodes_text_messages_and_hides_absent_fields() {
        let request = Request {
            model: "m".into(),
            messages: vec![user(vec![Block::text("hi")])],
            ..Request::default()
        };
        assert_eq!(
            encode_request(&request),
            json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]})
        );
    }

    #[test]
    fn encodes_tool_calls_and_results() {
        let request = Request {
            model: "m".into(),
            messages: vec![
                Message {
                    role: Role::Assistant,
                    content: vec![Block::tool_use("call_1", "lookup", Some(json!({"q": "x"})))],
                    ..Message::default()
                },
                Message {
                    role: Role::Tool,
                    content: vec![Block::tool_result("call_1", vec![Block::text("ok")], false)],
                    ..Message::default()
                },
            ],
            ..Request::default()
        };
        assert_eq!(
            encode_request(&request),
            json!({
                "model": "m",
                "messages": [
                    {"role": "assistant", "content": null, "tool_calls": [{
                        "id": "call_1", "type": "function",
                        "function": {"name": "lookup", "arguments": "{\"q\":\"x\"}"}
                    }]},
                    {"role": "tool", "tool_call_id": "call_1", "content": "ok"}
                ]
            })
        );
    }

    #[test]
    fn rescues_images_from_tool_results_into_a_user_message() {
        let request = Request {
            model: "m".into(),
            messages: vec![Message {
                role: Role::Tool,
                content: vec![Block::tool_result(
                    "call_img",
                    vec![
                        Block::text("screenshot"),
                        Block::image_base64("image/png", "AAAA"),
                    ],
                    false,
                )],
                ..Message::default()
            }],
            ..Request::default()
        };
        let value = encode_request(&request);
        assert_eq!(
            value["messages"][0],
            json!({"role": "tool", "tool_call_id": "call_img", "content": "screenshot\n[image: image/png]"})
        );
        assert_eq!(value["messages"][1]["role"], "user");
        assert_eq!(
            value["messages"][1]["content"][0]["text"],
            "Images returned by tool call(s) call_img:"
        );
        assert_eq!(
            value["messages"][1]["content"][1]["image_url"]["url"],
            "data:image/png;base64,AAAA"
        );
    }

    #[test]
    fn encodes_tools_choices_and_sampling() {
        let request = Request {
            model: "m".into(),
            messages: vec![user(vec![Block::text("hi")])],
            tools: vec![Tool {
                name: "lookup".into(),
                description: "Look up".into(),
                schema: Some(json!({"type": "object"})),
            }],
            tool_choice: Some(ToolChoice {
                mode: ToolChoiceMode::Any,
                ..ToolChoice::default()
            }),
            sampling: gnvipi_protocol::ir::Sampling {
                temperature: Some(0.2),
                max_output_tokens: Some(64),
                stop: vec!["END".into()],
                ..Default::default()
            },
            reasoning_effort: "high".into(),
            ..Request::default()
        };
        let value = encode_request(&request);
        assert_eq!(value["tools"][0]["function"]["name"], "lookup");
        assert_eq!(
            value["tools"][0]["function"]["parameters"],
            json!({"type": "object"})
        );
        assert_eq!(value["tool_choice"], "required");
        assert_eq!(value["temperature"], 0.2);
        assert_eq!(value["max_tokens"], 64);
        assert_eq!(value["reasoning_effort"], "high");
    }

    #[test]
    fn encodes_response_format_and_stream_options() {
        let request = Request {
            model: "m".into(),
            messages: vec![user(vec![Block::text("hi")])],
            stream: true,
            stream_include_usage: true,
            response_format: Some(gnvipi_protocol::ir::ResponseFormat {
                format_type: gnvipi_protocol::ir::ResponseFormatType::JsonSchema,
                json_schema: Some(gnvipi_protocol::ir::JsonSchema {
                    name: "out".into(),
                    strict: true,
                    schema: Some(json!({"type": "object"})),
                }),
            }),
            ..Request::default()
        };
        let value = encode_request(&request);
        assert_eq!(value["stream"], true);
        assert_eq!(value["stream_options"]["include_usage"], true);
        assert_eq!(value["response_format"]["type"], "json_schema");
        assert_eq!(value["response_format"]["json_schema"]["name"], "out");
        assert_eq!(value["response_format"]["json_schema"]["strict"], true);
    }

    #[test]
    fn instructions_become_system_and_developer_messages() {
        let request = Request {
            model: "m".into(),
            instructions: vec![
                gnvipi_protocol::ir::Instruction {
                    role: gnvipi_protocol::ir::InstructionRole::System,
                    content: vec![Block::text("be nice")],
                },
                gnvipi_protocol::ir::Instruction {
                    role: gnvipi_protocol::ir::InstructionRole::Developer,
                    content: vec![Block::text("answer in json")],
                },
            ],
            messages: vec![user(vec![Block::text("hi")])],
            ..Request::default()
        };
        let value = encode_request(&request);
        assert_eq!(
            value["messages"][0],
            json!({"role": "system", "content": "be nice"})
        );
        assert_eq!(
            value["messages"][1],
            json!({"role": "developer", "content": "answer in json"})
        );
    }
}

/// Encodes an IR response as a Chat Completions body.
pub fn encode_response(response: &gnvipi_protocol::ir::Response) -> Value {
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    for block in &response.content {
        match block.block_type {
            BlockType::Text => text.push_str(&block.text),
            BlockType::Reasoning => {
                if let Some(block) = &block.reasoning {
                    reasoning.push_str(&block.content);
                }
            }
            BlockType::ToolUse => {
                if let Some(call) = &block.tool_use {
                    let arguments = call
                        .input
                        .as_ref()
                        .map_or_else(|| "{}".to_owned(), |input| input.to_string());
                    tool_calls.push(json!({
                        "id": call.id,
                        "type": "function",
                        "function": {"name": call.name, "arguments": arguments},
                    }));
                }
            }
            _ => {}
        }
    }
    let finish_reason = if !tool_calls.is_empty() {
        "tool_calls"
    } else {
        match response.stop_reason.as_str() {
            "length" | "max_tokens" => "length",
            "content_filter" => "content_filter",
            _ => "stop",
        }
    };
    let mut message = Map::new();
    message.insert("role".into(), Value::String("assistant".into()));
    message.insert(
        "content".into(),
        if text.is_empty() {
            Value::Null
        } else {
            Value::String(text)
        },
    );
    if !tool_calls.is_empty() {
        message.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    if !reasoning.is_empty() {
        message.insert("reasoning_content".into(), Value::String(reasoning));
    }
    json!({
        "id": response.id,
        "object": "chat.completion",
        "model": response.model,
        "choices": [{"index": 0, "finish_reason": finish_reason, "message": message}],
        "usage": {
            "prompt_tokens": response.usage.input_tokens,
            "completion_tokens": response.usage.output_tokens,
            "prompt_tokens_details": {"cached_tokens": response.usage.cache_read_tokens},
            "completion_tokens_details": {"reasoning_tokens": response.usage.reasoning_tokens},
        }
    })
}

#[cfg(test)]
mod response_tests {
    use super::*;
    use gnvipi_protocol::ir::{Block, Response, Role, Usage};
    use serde_json::json;

    #[test]
    fn encodes_text_and_usage() {
        let response = Response {
            id: "c1".into(),
            model: "m".into(),
            role: Role::Assistant,
            content: vec![Block::text("hello")],
            stop_reason: "end_turn".into(),
            usage: Usage {
                input_tokens: 3,
                output_tokens: 4,
                cache_read_tokens: 2,
                reasoning_tokens: 1,
                ..Usage::default()
            },
        };
        let value = encode_response(&response);
        assert_eq!(value["choices"][0]["message"]["content"], "hello");
        assert_eq!(value["choices"][0]["finish_reason"], "stop");
        assert_eq!(value["usage"]["prompt_tokens"], 3);
        assert_eq!(value["usage"]["completion_tokens"], 4);
        assert_eq!(value["usage"]["prompt_tokens_details"]["cached_tokens"], 2);
        assert_eq!(
            value["usage"]["completion_tokens_details"]["reasoning_tokens"],
            1
        );
    }

    #[test]
    fn encodes_tool_calls_and_reasoning() {
        let response = Response {
            id: "c1".into(),
            model: "m".into(),
            role: Role::Assistant,
            content: vec![
                Block::reasoning("plan", ""),
                Block::tool_use("call_1", "lookup", Some(json!({"q": 1}))),
            ],
            stop_reason: "end_turn".into(),
            usage: Usage::default(),
        };
        let value = encode_response(&response);
        assert_eq!(value["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(value["choices"][0]["message"]["content"], Value::Null);
        assert_eq!(
            value["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            "{\"q\":1}"
        );
        assert_eq!(value["choices"][0]["message"]["reasoning_content"], "plan");
    }
}
