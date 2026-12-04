//! Outbound OpenAI Responses encoding: IR → request body.

use serde_json::{json, Map, Value};

use gnvipi_protocol::ir::{Block, BlockType, Request, ResponseFormatType, Role, ToolChoiceMode};

/// Encodes an IR request as an OpenAI Responses payload.
pub fn encode_request(request: &Request) -> Value {
    let mut out = Map::new();
    out.insert("model".into(), Value::String(request.model.clone()));

    // Responses carries out-of-band text in `instructions`; in-band system
    // turns stay inside `input` as message items so ordering survives.
    let instructions: Vec<&str> = request
        .instructions
        .iter()
        .flat_map(|instruction| instruction.content.iter())
        .filter(|block| block.block_type == BlockType::Text)
        .map(|block| block.text.as_str())
        .collect();
    if !instructions.is_empty() {
        out.insert(
            "instructions".into(),
            Value::String(instructions.join("\n\n")),
        );
    }

    let mut input: Vec<Value> = Vec::new();
    for message in &request.messages {
        match message.role {
            Role::System | Role::Developer => {
                let role = if message.role == Role::System {
                    "system"
                } else {
                    "developer"
                };
                input.extend(encode_items(role, &message.content, Role::User));
            }
            Role::User | Role::Assistant => {
                let role = if message.role == Role::User {
                    "user"
                } else {
                    "assistant"
                };
                input.extend(encode_items(role, &message.content, message.role));
            }
            Role::Tool => {
                for block in &message.content {
                    if let Some(result) = &block.tool_result {
                        let output = result
                            .content
                            .iter()
                            .filter(|b| b.block_type == BlockType::Text)
                            .map(|b| b.text.as_str())
                            .collect::<Vec<_>>()
                            .join("\n");
                        input.push(json!({
                            "type": "function_call_output",
                            "call_id": result.tool_use_id,
                            "output": output,
                        }));
                    }
                }
            }
        }
    }
    if input.is_empty() {
        input.push(json!({"type": "message", "role": "user", "content": []}));
    }
    out.insert("input".into(), Value::Array(input));

    if let Some(max) = request.sampling.max_output_tokens {
        out.insert("max_output_tokens".into(), json!(max));
    }
    if let Some(temperature) = request.sampling.temperature {
        out.insert("temperature".into(), json!(temperature));
    }
    if let Some(top_p) = request.sampling.top_p {
        out.insert("top_p".into(), json!(top_p));
    }

    if !request.tools.is_empty()
        && request.tool_choice.as_ref().map(|c| c.mode) != Some(ToolChoiceMode::None)
    {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                let mut wire = Map::new();
                wire.insert("type".into(), Value::String("function".into()));
                wire.insert("name".into(), Value::String(tool.name.clone()));
                if !tool.description.is_empty() {
                    wire.insert(
                        "description".into(),
                        Value::String(tool.description.clone()),
                    );
                }
                wire.insert(
                    "parameters".into(),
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
        match choice.mode {
            ToolChoiceMode::Auto => out.insert("tool_choice".into(), Value::String("auto".into())),
            ToolChoiceMode::None => out.insert("tool_choice".into(), Value::String("none".into())),
            ToolChoiceMode::Any => {
                out.insert("tool_choice".into(), Value::String("required".into()))
            }
            ToolChoiceMode::Tool => out.insert(
                "tool_choice".into(),
                json!({"type": "function", "name": choice.name}),
            ),
        };
    }
    if let Some(parallel) = request.parallel_tool_calls {
        out.insert("parallel_tool_calls".into(), Value::Bool(parallel));
    }

    if let Some(format) = &request.response_format {
        let text = match format.format_type {
            ResponseFormatType::Text => None,
            ResponseFormatType::JsonObject => Some(json!({"format": {"type": "json_object"}})),
            ResponseFormatType::JsonSchema => {
                let mut schema = Map::new();
                schema.insert("type".into(), Value::String("json_schema".into()));
                schema.insert("name".into(), Value::String(format.name().into()));
                schema.insert("strict".into(), Value::Bool(format.strict()));
                if let Some(raw) = format.schema() {
                    schema.insert("schema".into(), raw.clone());
                }
                Some(json!({"format": Value::Object(schema)}))
            }
        };
        if let Some(text) = text {
            out.insert("text".into(), text);
        }
    }

    let effort = request.reasoning_effort();
    if !effort.is_empty() {
        out.insert("reasoning".into(), json!({"effort": effort}));
    }

    if request.stream {
        out.insert("stream".into(), Value::Bool(true));
    }
    if !request.previous_response_id.is_empty() {
        out.insert(
            "previous_response_id".into(),
            Value::String(request.previous_response_id.clone()),
        );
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

fn encode_items(role: &str, blocks: &[Block], source_role: Role) -> Vec<Value> {
    let mut items: Vec<Value> = Vec::new();
    let mut message_parts: Vec<Value> = Vec::new();

    fn flush_message(role: &str, parts: &mut Vec<Value>, items: &mut Vec<Value>) {
        if parts.is_empty() {
            return;
        }
        items.push(json!({
            "type": "message",
            "role": role,
            "content": Value::Array(std::mem::take(parts)),
        }));
    }

    for block in blocks {
        match block.block_type {
            BlockType::Text => {
                if !block.text.is_empty() {
                    message_parts.push(json!({
                        "type": if source_role == Role::Assistant { "output_text" } else { "input_text" },
                        "text": block.text,
                    }));
                }
            }
            BlockType::Image => {
                if source_role == Role::Assistant {
                    continue;
                }
                if let Some(image) = &block.image {
                    let url = if image.is_url() {
                        image.url.clone()
                    } else {
                        image.data_url()
                    };
                    if !url.is_empty() {
                        message_parts.push(json!({"type": "input_image", "image_url": url}));
                    }
                }
            }
            BlockType::Reasoning => {
                flush_message(role, &mut message_parts, &mut items);
                if let Some(reasoning) = &block.reasoning {
                    let mut item = Map::new();
                    item.insert("type".into(), Value::String("reasoning".into()));
                    item.insert(
                        "summary".into(),
                        json!([{"type": "summary_text", "text": reasoning.content}]),
                    );
                    if !reasoning.signature.is_empty() {
                        item.insert(
                            "encrypted_content".into(),
                            Value::String(reasoning.signature.clone()),
                        );
                    }
                    items.push(Value::Object(item));
                }
            }
            BlockType::ToolUse => {
                flush_message(role, &mut message_parts, &mut items);
                if let Some(tool_use) = &block.tool_use {
                    let arguments = match &tool_use.input {
                        Some(input) => {
                            serde_json::to_string(input).unwrap_or_else(|_| "{}".to_owned())
                        }
                        None => "{}".to_owned(),
                    };
                    items.push(json!({
                        "type": "function_call",
                        "call_id": tool_use.id,
                        "name": tool_use.name,
                        "arguments": arguments,
                    }));
                }
            }
            BlockType::ToolResult => {
                flush_message(role, &mut message_parts, &mut items);
                if let Some(result) = &block.tool_result {
                    let output = result
                        .content
                        .iter()
                        .filter(|b| b.block_type == BlockType::Text)
                        .map(|b| b.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    items.push(json!({
                        "type": "function_call_output",
                        "call_id": result.tool_use_id,
                        "output": output,
                    }));
                }
            }
        }
    }
    flush_message(role, &mut message_parts, &mut items);
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use gnvipi_protocol::ir::{
        JsonSchema, Message, ReasoningConfig, ResponseFormat, Sampling, Tool, ToolChoice,
    };
    use serde_json::json;

    fn request() -> Request {
        Request {
            model: "gpt-5".into(),
            messages: vec![Message {
                role: Role::User,
                content: vec![Block::text("hi")],
                ..Message::default()
            }],
            ..Request::default()
        }
    }

    #[test]
    fn encodes_text_instructions_and_sampling() {
        let mut req = request();
        req.instructions = vec![gnvipi_protocol::ir::Instruction {
            role: gnvipi_protocol::ir::InstructionRole::System,
            content: vec![Block::text("be nice")],
        }];
        req.sampling.max_output_tokens = Some(64);
        req.sampling.temperature = Some(0.3);
        req.stream = true;
        let value = encode_request(&req);
        assert_eq!(value["model"], "gpt-5");
        assert_eq!(value["instructions"], "be nice");
        assert_eq!(
            value["input"],
            json!([{"type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": "hi"}]}])
        );
        assert_eq!(value["max_output_tokens"], 64);
        assert_eq!(value["temperature"], 0.3);
        assert_eq!(value["stream"], true);
    }

    #[test]
    fn encodes_tool_calls_outputs_and_tools() {
        let mut req = request();
        req.messages.push(Message {
            role: Role::Assistant,
            content: vec![Block::tool_use("call_1", "lookup", Some(json!({"q": 1})))],
            ..Message::default()
        });
        req.messages.push(Message {
            role: Role::Tool,
            content: vec![Block::tool_result("call_1", vec![Block::text("ok")], false)],
            ..Message::default()
        });
        req.tools = vec![Tool {
            name: "lookup".into(),
            description: "d".into(),
            schema: Some(json!({"type": "object"})),
        }];
        req.tool_choice = Some(ToolChoice {
            mode: ToolChoiceMode::Tool,
            name: "lookup".into(),
            ..ToolChoice::default()
        });
        let value = encode_request(&req);
        assert_eq!(
            value["input"][1],
            json!({"type": "function_call", "call_id": "call_1",
                   "name": "lookup", "arguments": "{\"q\":1}"})
        );
        assert_eq!(
            value["input"][2],
            json!({"type": "function_call_output", "call_id": "call_1", "output": "ok"})
        );
        assert_eq!(value["tools"][0]["name"], "lookup");
        assert_eq!(value["tools"][0]["parameters"], json!({"type": "object"}));
        assert_eq!(
            value["tool_choice"],
            json!({"type": "function", "name": "lookup"})
        );
    }

    #[test]
    fn encodes_text_formats_and_reasoning() {
        let mut req = request();
        req.response_format = Some(ResponseFormat {
            format_type: ResponseFormatType::JsonSchema,
            json_schema: Some(JsonSchema {
                name: "out".into(),
                strict: true,
                schema: Some(json!({"type": "object"})),
            }),
        });
        req.reasoning = Some(ReasoningConfig {
            enabled: Some(true),
            effort: "high".into(),
            max_tokens: None,
        });
        let value = encode_request(&req);
        assert_eq!(value["text"]["format"]["type"], "json_schema");
        assert_eq!(value["text"]["format"]["name"], "out");
        assert_eq!(value["text"]["format"]["strict"], true);
        assert_eq!(value["text"]["format"]["schema"], json!({"type": "object"}));
        assert_eq!(value["reasoning"], json!({"effort": "high"}));
    }

    #[test]
    fn encodes_images_and_extensions() {
        let mut req = request();
        req.messages[0].content = vec![
            Block::text("look"),
            Block::image_base64("image/png", "AAAA"),
        ];
        req.extensions.insert("store".into(), json!(true));
        let value = encode_request(&req);
        assert_eq!(
            value["input"][0]["content"][1],
            json!({"type": "input_image",
                   "image_url": "data:image/png;base64,AAAA"})
        );
        assert_eq!(value["store"], true);
        assert_eq!(value["messages"], Value::Null);
    }

    #[test]
    fn omits_tools_when_choice_is_none() {
        let mut req = request();
        req.tools = vec![Tool {
            name: "lookup".into(),
            description: String::new(),
            schema: None,
        }];
        req.tool_choice = Some(ToolChoice {
            mode: ToolChoiceMode::None,
            ..ToolChoice::default()
        });
        let value = encode_request(&req);
        assert!(value.get("tools").is_none());
        assert_eq!(value["tool_choice"], "none");
        assert_eq!(req.sampling, Sampling::default());
    }
}

/// Encodes an IR response as an OpenAI Responses body.
pub fn encode_response(response: &gnvipi_protocol::ir::Response) -> Value {
    fn flush(output: &mut Vec<Value>, parts: &mut Vec<Value>) {
        if parts.is_empty() {
            return;
        }
        output.push(json!({
            "type": "message",
            "role": "assistant",
            "content": Value::Array(std::mem::take(parts)),
        }));
    }

    let mut output: Vec<Value> = Vec::new();
    let mut message_content: Vec<Value> = Vec::new();
    for block in &response.content {
        match block.block_type {
            BlockType::Text => message_content.push(json!({
                "type": "output_text",
                "text": block.text,
                "annotations": [],
            })),
            BlockType::Reasoning => {
                flush(&mut output, &mut message_content);
                if let Some(reasoning) = &block.reasoning {
                    let mut item = Map::new();
                    item.insert("type".into(), Value::String("reasoning".into()));
                    item.insert(
                        "summary".into(),
                        json!([{"type": "summary_text", "text": reasoning.content}]),
                    );
                    if !reasoning.signature.is_empty() {
                        item.insert(
                            "encrypted_content".into(),
                            Value::String(reasoning.signature.clone()),
                        );
                    }
                    output.push(Value::Object(item));
                }
            }
            BlockType::ToolUse => {
                flush(&mut output, &mut message_content);
                if let Some(tool_use) = &block.tool_use {
                    let arguments = tool_use
                        .input
                        .as_ref()
                        .map_or_else(|| "{}".to_owned(), |input| input.to_string());
                    output.push(json!({
                        "type": "function_call",
                        "call_id": tool_use.id,
                        "name": tool_use.name,
                        "arguments": arguments,
                    }));
                }
            }
            _ => {}
        }
    }
    flush(&mut output, &mut message_content);

    let incomplete = matches!(response.stop_reason.as_str(), "length" | "max_tokens");
    let mut body = Map::new();
    body.insert("id".into(), Value::String(response.id.clone()));
    body.insert("object".into(), Value::String("response".into()));
    body.insert("model".into(), Value::String(response.model.clone()));
    body.insert(
        "status".into(),
        Value::String(
            if incomplete {
                "incomplete"
            } else {
                "completed"
            }
            .into(),
        ),
    );
    body.insert("output".into(), Value::Array(output));
    body.insert(
        "usage".into(),
        json!({
            "input_tokens": response.usage.input_tokens,
            "output_tokens": response.usage.output_tokens,
            "input_tokens_details": {"cached_tokens": response.usage.cache_read_tokens},
            "output_tokens_details": {"reasoning_tokens": response.usage.reasoning_tokens},
        }),
    );
    if incomplete {
        body.insert(
            "incomplete_details".into(),
            json!({"reason": "max_output_tokens"}),
        );
    }
    Value::Object(body)
}

#[cfg(test)]
mod response_tests {
    use super::*;
    use gnvipi_protocol::ir::{Block, Response, Role, Usage};
    use serde_json::json;

    #[test]
    fn encodes_message_output_and_usage() {
        let response = Response {
            id: "resp_1".into(),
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
        assert_eq!(value["status"], "completed");
        assert_eq!(value["output"][0]["type"], "message");
        assert_eq!(value["output"][0]["content"][0]["text"], "hello");
        assert_eq!(value["usage"]["input_tokens_details"]["cached_tokens"], 2);
        assert_eq!(
            value["usage"]["output_tokens_details"]["reasoning_tokens"],
            1
        );
    }

    #[test]
    fn encodes_incomplete_and_tool_outputs() {
        let response = Response {
            id: "resp_1".into(),
            model: "m".into(),
            role: Role::Assistant,
            content: vec![
                Block::reasoning("plan", "sig"),
                Block::tool_use("call_1", "lookup", Some(json!({"q": 1}))),
            ],
            stop_reason: "max_tokens".into(),
            usage: Usage::default(),
        };
        let value = encode_response(&response);
        assert_eq!(value["status"], "incomplete");
        assert_eq!(value["incomplete_details"]["reason"], "max_output_tokens");
        assert_eq!(value["output"][1]["type"], "function_call");
        assert_eq!(value["output"][1]["arguments"], "{\"q\":1}");
        assert_eq!(value["output"][0]["encrypted_content"], "sig");
    }
}
