//! Inbound OpenAI Responses parsing: request → IR, response items → IR blocks.

use serde_json::Value;

pub use crate::error::AdapterError;
use crate::error::{invalid, unsupported};

use gnvipi_protocol::ir::{
    Block, Instruction, InstructionRole, JsonSchema, Message, ReasoningConfig, ResponseFormat,
    ResponseFormatType, Role, Tool, ToolChoice, ToolChoiceMode,
};

fn as_str(value: &Value, field: &str) -> Result<String, AdapterError> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("{field} must be a string")))
}

fn as_i64(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_f64().map(|n| n as i64))
}

/// Decodes a Responses request body into the IR.
pub fn decode_request(body: &Value) -> Result<gnvipi_protocol::ir::Request, AdapterError> {
    let model = body
        .get("model")
        .ok_or_else(|| invalid("model is required"))
        .and_then(|value| as_str(value, "model"))?;

    let mut request = gnvipi_protocol::ir::Request {
        model,
        ..Default::default()
    };

    if let Some(instructions) = body.get("instructions") {
        let text = as_str(instructions, "instructions")?;
        if !text.is_empty() {
            request.instructions.push(Instruction {
                role: InstructionRole::System,
                content: vec![Block::text(text)],
            });
        }
    }

    match body.get("input") {
        Some(Value::String(text)) => request.messages.push(Message {
            role: Role::User,
            content: vec![Block::text(text.clone())],
            ..Message::default()
        }),
        Some(Value::Array(items)) => {
            for item in items {
                decode_input_item(item, &mut request)?;
            }
        }
        Some(Value::Null) | None => {}
        _ => return Err(invalid("input must be a string or an array of items")),
    }

    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for tool in tools {
            if tool.get("type").and_then(Value::as_str) != Some("function") {
                continue;
            }
            // Accept both the flat Responses shape and the nested Chat shape.
            let function = tool.get("function").unwrap_or(tool);
            let Some(name) = function.get("name").and_then(Value::as_str) else {
                continue;
            };
            request.tools.push(Tool {
                name: name.to_owned(),
                description: function
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                schema: function.get("parameters").cloned(),
            });
        }
    }

    if let Some(choice) = body.get("tool_choice") {
        request.tool_choice = Some(decode_tool_choice(choice)?);
    }

    if let Some(temp) = body.get("temperature").and_then(Value::as_f64) {
        request.sampling.temperature = Some(temp);
    }
    if let Some(top_p) = body.get("top_p").and_then(Value::as_f64) {
        request.sampling.top_p = Some(top_p);
    }
    if let Some(max) = body.get("max_output_tokens").and_then(as_i64) {
        request.sampling.max_output_tokens = Some(max as i32);
    }
    if body.get("stream").and_then(Value::as_bool) == Some(true) {
        request.stream = true;
        request.stream_include_usage = true;
    }
    if let Some(parallel) = body.get("parallel_tool_calls").and_then(Value::as_bool) {
        request.parallel_tool_calls = Some(parallel);
    }
    if let Some(previous) = body.get("previous_response_id").and_then(Value::as_str) {
        request.previous_response_id = previous.to_owned();
    }
    if let Some(metadata) = body.get("metadata").and_then(Value::as_object) {
        if let Some(user_id) = metadata.get("user_id").and_then(Value::as_str) {
            request.metadata = Some(gnvipi_protocol::ir::Metadata {
                user_id: user_id.to_owned(),
            });
        }
    }
    if let Some(format) = body.get("text").and_then(|text| text.get("format")) {
        request.response_format = Some(decode_text_format(format)?);
    }
    if let Some(reasoning) = body.get("reasoning") {
        request.reasoning = Some(ReasoningConfig {
            enabled: Some(true),
            effort: reasoning
                .get("effort")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            max_tokens: None,
        });
    }

    // Pass-through fields the IR does not model, so a proxied request keeps
    // them when the egress encoder merges extensions.
    for key in ["store", "truncation", "include", "service_tier"] {
        if let Some(value) = body.get(key) {
            request.extensions.insert(key.to_owned(), value.clone());
        }
    }

    Ok(request)
}

fn decode_input_item(
    item: &Value,
    request: &mut gnvipi_protocol::ir::Request,
) -> Result<(), AdapterError> {
    match item.get("type").and_then(Value::as_str) {
        Some("message") | None => {
            let role = item
                .get("role")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("input message requires a role"))?;
            match role {
                "system" | "developer" => {
                    let blocks = decode_content(item.get("content"), Role::User)?;
                    request.instructions.push(Instruction {
                        role: if role == "system" {
                            InstructionRole::System
                        } else {
                            InstructionRole::Developer
                        },
                        content: blocks,
                    });
                }
                "user" => request.messages.push(Message {
                    role: Role::User,
                    content: decode_content(item.get("content"), Role::User)?,
                    ..Message::default()
                }),
                "assistant" => request.messages.push(Message {
                    role: Role::Assistant,
                    content: decode_content(item.get("content"), Role::Assistant)?,
                    ..Message::default()
                }),
                other => return Err(unsupported(format!("input role {other:?}"))),
            }
        }
        Some("function_call") => {
            let call_id = as_str(
                item.get("call_id")
                    .or_else(|| item.get("id"))
                    .ok_or_else(|| invalid("function_call requires call_id"))?,
                "function_call.call_id",
            )?;
            let name = as_str(
                item.get("name")
                    .ok_or_else(|| invalid("function_call requires a name"))?,
                "function_call.name",
            )?;
            let arguments = item.get("arguments").cloned().unwrap_or(Value::Null);
            let input = match arguments {
                Value::String(raw) => serde_json::from_str::<Value>(&raw)
                    .ok()
                    .or(Some(Value::String(raw))),
                Value::Null => None,
                other => Some(other),
            };
            request.messages.push(Message {
                role: Role::Assistant,
                content: vec![Block::tool_use(call_id, name, input)],
                ..Message::default()
            });
        }
        Some("function_call_output") => {
            let call_id = as_str(
                item.get("call_id")
                    .ok_or_else(|| invalid("function_call_output requires call_id"))?,
                "function_call_output.call_id",
            )?;
            let content = match item.get("output") {
                Some(Value::String(text)) => vec![Block::text(text.clone())],
                Some(Value::Array(parts)) => {
                    let mut blocks = Vec::with_capacity(parts.len());
                    for part in parts {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            blocks.push(Block::text(text));
                        }
                    }
                    blocks
                }
                _ => Vec::new(),
            };
            request.messages.push(Message {
                role: Role::Tool,
                content: vec![Block::tool_result(call_id, content, false)],
                ..Message::default()
            });
        }
        Some("reasoning") => {
            let mut summary = String::new();
            for part in item
                .get("summary")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice)
            {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    summary.push_str(text);
                }
            }
            let signature = item
                .get("encrypted_content")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !summary.is_empty() || !signature.is_empty() {
                request.messages.push(Message {
                    role: Role::Assistant,
                    content: vec![Block::reasoning(summary, signature)],
                    ..Message::default()
                });
            }
        }
        Some("item_reference") => {}
        Some(other) => return Err(unsupported(format!("input item {other:?}"))),
    }
    Ok(())
}

fn decode_content(content: Option<&Value>, role: Role) -> Result<Vec<Block>, AdapterError> {
    let Some(content) = content else {
        return Ok(Vec::new());
    };
    match content {
        Value::Null => Ok(Vec::new()),
        Value::String(text) => Ok(vec![Block::text(text.clone())]),
        Value::Array(parts) => {
            let mut blocks = Vec::with_capacity(parts.len());
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("input_text" | "output_text" | "text") => {
                        blocks.push(Block::text(
                            part.get("text").and_then(Value::as_str).unwrap_or(""),
                        ));
                    }
                    Some("input_image") => {
                        if role != Role::User {
                            return Err(unsupported(format!(
                                "image content is not valid for role {role:?}"
                            )));
                        }
                        let url = match part.get("image_url") {
                            Some(Value::String(url)) => url.clone(),
                            Some(Value::Object(object)) => object
                                .get("url")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            _ => return Err(invalid("input_image requires image_url")),
                        };
                        blocks.push(Block::image_url(url));
                    }
                    Some(other) => return Err(unsupported(format!("content part {other:?}"))),
                    None => return Err(invalid("content part requires a type")),
                }
            }
            Ok(blocks)
        }
        _ => Err(invalid("message content must be a string or an array")),
    }
}

fn decode_tool_choice(choice: &Value) -> Result<ToolChoice, AdapterError> {
    match choice {
        Value::String(mode) => Ok(ToolChoice {
            mode: match mode.as_str() {
                "auto" => ToolChoiceMode::Auto,
                "none" => ToolChoiceMode::None,
                "required" => ToolChoiceMode::Any,
                other => return Err(unsupported(format!("tool_choice {other:?}"))),
            },
            ..ToolChoice::default()
        }),
        Value::Object(_) => {
            if choice.get("type").and_then(Value::as_str) != Some("function") {
                return Err(unsupported("tool_choice object type"));
            }
            Ok(ToolChoice {
                mode: ToolChoiceMode::Tool,
                name: as_str(
                    choice
                        .get("name")
                        .or_else(|| choice.get("function").and_then(|f| f.get("name")))
                        .ok_or_else(|| invalid("tool_choice requires a name"))?,
                    "tool_choice.name",
                )?,
                disable_parallel_tool_use: None,
            })
        }
        _ => Err(invalid("tool_choice must be a string or object")),
    }
}

fn decode_text_format(format: &Value) -> Result<ResponseFormat, AdapterError> {
    let kind = format
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("text.format.type is required"))?;
    match kind {
        "text" => Ok(ResponseFormat {
            format_type: ResponseFormatType::Text,
            json_schema: None,
        }),
        "json_object" => Ok(ResponseFormat {
            format_type: ResponseFormatType::JsonObject,
            json_schema: None,
        }),
        "json_schema" => Ok(ResponseFormat {
            format_type: ResponseFormatType::JsonSchema,
            json_schema: Some(JsonSchema {
                name: format
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("response")
                    .to_owned(),
                strict: format.get("strict").and_then(Value::as_bool) == Some(true),
                schema: format.get("schema").cloned(),
            }),
        }),
        other => Err(unsupported(format!("text.format {other:?}"))),
    }
}

/// Decodes one response output item into IR blocks.
pub(crate) fn decode_output_item(item: &Value) -> Result<Vec<Block>, AdapterError> {
    match item.get("type").and_then(Value::as_str) {
        Some("message") => decode_content(item.get("content"), Role::Assistant),
        Some("function_call") => {
            let arguments = item.get("arguments").cloned().unwrap_or(Value::Null);
            let input = match arguments {
                Value::String(raw) => serde_json::from_str::<Value>(&raw)
                    .ok()
                    .or(Some(Value::String(raw))),
                Value::Null => None,
                other => Some(other),
            };
            Ok(vec![Block::tool_use(
                item.get("call_id").and_then(Value::as_str).unwrap_or(""),
                item.get("name").and_then(Value::as_str).unwrap_or(""),
                input,
            )])
        }
        Some("reasoning") => {
            let mut summary = String::new();
            for part in item
                .get("summary")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice)
            {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    summary.push_str(text);
                }
            }
            let signature = item
                .get("encrypted_content")
                .and_then(Value::as_str)
                .unwrap_or("");
            if summary.is_empty() && signature.is_empty() {
                return Ok(Vec::new());
            }
            Ok(vec![Block::reasoning(summary, signature)])
        }
        _ => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gnvipi_protocol::ir::BlockType;
    use serde_json::json;

    #[test]
    fn decodes_instructions_input_and_sampling() {
        let request = decode_request(&json!({
            "model": "gpt-5",
            "instructions": "be nice",
            "input": "hi",
            "max_output_tokens": 128,
            "temperature": 0.1,
            "top_p": 0.8,
            "stream": true,
            "parallel_tool_calls": false,
            "previous_response_id": "resp_0",
            "metadata": {"user_id": "u1"}
        }))
        .expect("decode");
        assert_eq!(request.model, "gpt-5");
        assert_eq!(request.instructions[0].content[0].text, "be nice");
        assert_eq!(request.messages.len(), 1);
        assert_eq!(request.messages[0].content[0].text, "hi");
        assert_eq!(request.sampling.max_output_tokens, Some(128));
        assert_eq!(request.sampling.temperature, Some(0.1));
        assert_eq!(request.sampling.top_p, Some(0.8));
        assert!(request.stream);
        assert!(request.stream_include_usage);
        assert_eq!(request.parallel_tool_calls, Some(false));
        assert_eq!(request.previous_response_id, "resp_0");
        assert_eq!(request.metadata.as_ref().unwrap().user_id, "u1");
    }

    #[test]
    fn decodes_input_items_with_images_and_system_messages() {
        let request = decode_request(&json!({
            "model": "gpt-5",
            "input": [
                {"type": "message", "role": "developer", "content": "rules"},
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "look"},
                    {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
                ]}
            ]
        }))
        .expect("decode");
        assert_eq!(request.instructions[0].role, InstructionRole::Developer);
        let blocks = &request.messages[0].content;
        assert_eq!(blocks[0].text, "look");
        assert_eq!(blocks[1].block_type, BlockType::Image);
        assert!(blocks[1].image.as_ref().unwrap().is_base64());
    }

    #[test]
    fn decodes_function_calls_outputs_and_reasoning() {
        let request = decode_request(&json!({
            "model": "gpt-5",
            "input": [
                {"type": "reasoning", "summary": [{"type": "summary_text", "text": "plan"}],
                 "encrypted_content": "sig"},
                {"type": "function_call", "call_id": "call_1", "name": "lookup",
                 "arguments": "{\"q\":1}"},
                {"type": "function_call_output", "call_id": "call_1", "output": "ok"}
            ]
        }))
        .expect("decode");
        assert_eq!(
            request.messages[0].content[0].block_type,
            BlockType::Reasoning
        );
        assert_eq!(
            request.messages[0].content[0]
                .reasoning
                .as_ref()
                .unwrap()
                .signature,
            "sig"
        );
        let call = &request.messages[1].content[0];
        assert_eq!(call.tool_use.as_ref().unwrap().name, "lookup");
        assert_eq!(call.tool_use.as_ref().unwrap().input, Some(json!({"q": 1})));
        let result = &request.messages[2].content[0];
        assert_eq!(result.tool_result.as_ref().unwrap().tool_use_id, "call_1");
        assert_eq!(result.tool_result.as_ref().unwrap().content[0].text, "ok");
    }

    #[test]
    fn decodes_tools_formats_and_reasoning_effort() {
        let request = decode_request(&json!({
            "model": "gpt-5",
            "input": "hi",
            "tools": [{"type": "function", "name": "lookup", "description": "d",
                       "parameters": {"type": "object"}, "strict": true}],
            "tool_choice": "required",
            "text": {"format": {"type": "json_schema", "name": "out",
                                "strict": true, "schema": {"type": "object"}}},
            "reasoning": {"effort": "high"},
            "store": true
        }))
        .expect("decode");
        assert_eq!(request.tools[0].name, "lookup");
        assert_eq!(
            request.tool_choice.as_ref().unwrap().mode,
            ToolChoiceMode::Any
        );
        assert_eq!(
            request.response_format.as_ref().unwrap().format_type,
            ResponseFormatType::JsonSchema
        );
        assert_eq!(request.response_format.as_ref().unwrap().name(), "out");
        assert_eq!(request.reasoning.as_ref().unwrap().effort, "high");
        assert_eq!(request.extensions.get("store"), Some(&json!(true)));
    }

    #[test]
    fn rejects_invalid_shapes() {
        assert!(decode_request(&json!({"input": "hi"})).is_err());
        assert!(decode_request(&json!({"model": "m", "input": 3})).is_err());
        assert!(decode_request(&json!({
            "model": "m",
            "input": [{"type": "message", "role": "wizard", "content": "x"}]
        }))
        .is_err());
        assert!(decode_request(&json!({
            "model": "m",
            "input": [{"type": "message", "role": "assistant", "content": [
                {"type": "input_image", "image_url": "https://x/y.png"}]}]
        }))
        .is_err());
    }
}
