//! Inbound OpenAI Chat Completions parsing: request → IR, response → IR.

use serde_json::Value;

use gnvipi_protocol::ir::{
    Block, Instruction, InstructionRole, Message, ReasoningConfig, ResponseFormat,
    ResponseFormatType, Role, Tool, ToolChoice, ToolChoiceMode, Usage,
};

/// Parsing failure: the payload is malformed (`Invalid`) or uses a shape the
/// adapter cannot represent (`Unsupported`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterError {
    Invalid(String),
    Unsupported(String),
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(problem) => write!(f, "invalid OpenAI Chat payload: {problem}"),
            Self::Unsupported(problem) => write!(f, "unsupported OpenAI Chat payload: {problem}"),
        }
    }
}

impl std::error::Error for AdapterError {}

fn invalid(problem: impl Into<String>) -> AdapterError {
    AdapterError::Invalid(problem.into())
}

fn unsupported(problem: impl Into<String>) -> AdapterError {
    AdapterError::Unsupported(problem.into())
}

fn as_str(value: &Value, field: &str) -> Result<String, AdapterError> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("{field} must be a string")))
}

fn as_i64(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_f64().map(|n| n as i64))
}

fn as_f64(value: &Value) -> Option<f64> {
    value.as_f64()
}

/// Decodes a Chat Completions request body into the IR.
pub fn decode_request(body: &Value) -> Result<gnvipi_protocol::ir::Request, AdapterError> {
    let model = body
        .get("model")
        .ok_or_else(|| invalid("model is required"))
        .and_then(|value| as_str(value, "model"))?;
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("messages must be an array"))?;

    let mut request = gnvipi_protocol::ir::Request {
        model,
        ..Default::default()
    };

    for message in messages {
        let role = message
            .get("role")
            .ok_or_else(|| invalid("message role is required"))
            .and_then(|value| as_str(value, "role"))?;
        match role.as_str() {
            "system" => {
                let content = decode_content(message.get("content"), Role::System)?;
                request.instructions.push(Instruction {
                    role: InstructionRole::System,
                    content,
                });
            }
            "developer" => {
                let content = decode_content(message.get("content"), Role::Developer)?;
                request.instructions.push(Instruction {
                    role: InstructionRole::Developer,
                    content,
                });
            }
            "user" => request.messages.push(Message {
                role: Role::User,
                content: decode_content(message.get("content"), Role::User)?,
                ..Message::default()
            }),
            "assistant" => {
                let mut content = decode_content(message.get("content"), Role::Assistant)?;
                for call in message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice)
                {
                    let function = call
                        .get("function")
                        .ok_or_else(|| invalid("tool_call.function is required"))?;
                    let id = as_str(
                        call.get("id")
                            .ok_or_else(|| invalid("tool_call.id is required"))?,
                        "tool_call.id",
                    )?;
                    let name = as_str(
                        function
                            .get("name")
                            .ok_or_else(|| invalid("tool_call.function.name is required"))?,
                        "tool_call.function.name",
                    )?;
                    let arguments = function.get("arguments").cloned().unwrap_or(Value::Null);
                    let input = match arguments {
                        Value::String(raw) => serde_json::from_str::<Value>(&raw)
                            .ok()
                            .or(Some(Value::String(raw))),
                        Value::Null => None,
                        other => Some(other),
                    };
                    content.push(Block::tool_use(id, name, input));
                }
                if let Some(reasoning) = message.get("reasoning_content").and_then(Value::as_str) {
                    if !reasoning.is_empty() {
                        content.push(Block::reasoning(reasoning, ""));
                    }
                }
                request.messages.push(Message {
                    role: Role::Assistant,
                    content,
                    ..Message::default()
                });
            }
            "tool" => {
                let id = as_str(
                    message
                        .get("tool_call_id")
                        .ok_or_else(|| invalid("tool message requires tool_call_id"))?,
                    "tool_call_id",
                )?;
                let content = decode_content(message.get("content"), Role::Tool)?;
                request.messages.push(Message {
                    role: Role::Tool,
                    content: vec![Block::tool_result(id, content, false)],
                    ..Message::default()
                });
            }
            other => return Err(unsupported(format!("role {other:?}"))),
        }
    }

    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for tool in tools {
            let function = tool
                .get("function")
                .ok_or_else(|| invalid("tool.function is required"))?;
            request.tools.push(Tool {
                name: as_str(
                    function
                        .get("name")
                        .ok_or_else(|| invalid("tool.function.name is required"))?,
                    "tool.function.name",
                )?,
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

    if let Some(sampling) = body.get("temperature") {
        request.sampling.temperature = as_f64(sampling);
    }
    if let Some(sampling) = body.get("top_p") {
        request.sampling.top_p = as_f64(sampling);
    }
    if let Some(sampling) = body.get("top_k") {
        request.sampling.top_k = as_i64(sampling).map(|n| n as i32);
    }
    if let Some(stop) = body.get("stop") {
        request.sampling.stop = match stop {
            Value::String(text) => vec![text.clone()],
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => return Err(invalid("stop must be a string or array of strings")),
        };
    }
    if let Some(max_tokens) = body.get("max_tokens").and_then(as_i64) {
        request.sampling.max_output_tokens = Some(max_tokens as i32);
    }
    if let Some(seed) = body.get("seed").and_then(as_i64) {
        request.sampling.seed = Some(seed);
    }
    if let Some(n) = body.get("n").and_then(as_i64) {
        request.sampling.n = Some(n as i32);
    }
    if let Some(effort) = body.get("reasoning_effort").and_then(Value::as_str) {
        request.reasoning_effort = effort.to_owned();
    }
    if body.get("stream").and_then(Value::as_bool) == Some(true) {
        request.stream = true;
        request.stream_include_usage = body
            .get("stream_options")
            .and_then(|options| options.get("include_usage"))
            .and_then(Value::as_bool)
            == Some(true);
    }
    if let Some(parallel) = body.get("parallel_tool_calls").and_then(Value::as_bool) {
        request.parallel_tool_calls = Some(parallel);
    }
    if let Some(user) = body.get("user").and_then(Value::as_str) {
        if !user.is_empty() {
            request.metadata = Some(gnvipi_protocol::ir::Metadata {
                user_id: user.to_owned(),
            });
        }
    }
    if let Some(format) = body.get("response_format") {
        request.response_format = Some(decode_response_format(format)?);
    }
    if let Some(reasoning) = body.get("reasoning") {
        let mut config = ReasoningConfig::default();
        if let Some(enabled) = reasoning.get("enabled").and_then(Value::as_bool) {
            config.enabled = Some(enabled);
        }
        if let Some(effort) = reasoning.get("effort").and_then(Value::as_str) {
            config.effort = effort.to_owned();
        }
        if let Some(max_tokens) = reasoning.get("max_tokens").and_then(as_i64) {
            config.max_tokens = Some(max_tokens as i32);
        }
        request.reasoning = Some(config);
    }

    Ok(request)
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
                let kind = part
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("content part requires a type"))?;
                match kind {
                    "text" => {
                        blocks.push(Block::text(
                            part.get("text").and_then(Value::as_str).unwrap_or(""),
                        ));
                    }
                    "image_url" => {
                        let url = part
                            .get("image_url")
                            .and_then(|image| image.get("url"))
                            .and_then(Value::as_str)
                            .ok_or_else(|| invalid("image_url requires a url"))?;
                        if role != Role::User {
                            return Err(unsupported(format!(
                                "image content is not valid for role {role:?}"
                            )));
                        }
                        blocks.push(Block::image_url(url));
                    }
                    other => return Err(unsupported(format!("content part {other:?}"))),
                }
            }
            Ok(blocks)
        }
        _ => Err(invalid("content must be a string or an array of parts")),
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
            let function = choice
                .get("function")
                .ok_or_else(|| invalid("tool_choice.function is required"))?;
            Ok(ToolChoice {
                mode: ToolChoiceMode::Tool,
                name: as_str(
                    function
                        .get("name")
                        .ok_or_else(|| invalid("tool_choice.function.name is required"))?,
                    "tool_choice.function.name",
                )?,
                disable_parallel_tool_use: None,
            })
        }
        _ => Err(invalid("tool_choice must be a string or object")),
    }
}

fn decode_response_format(format: &Value) -> Result<ResponseFormat, AdapterError> {
    let kind = format
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("response_format.type is required"))?;
    match kind {
        "text" => Ok(ResponseFormat {
            format_type: ResponseFormatType::Text,
            json_schema: None,
        }),
        "json_object" => Ok(ResponseFormat {
            format_type: ResponseFormatType::JsonObject,
            json_schema: None,
        }),
        "json_schema" => {
            let schema = format
                .get("json_schema")
                .ok_or_else(|| invalid("response_format.json_schema is required"))?;
            Ok(ResponseFormat {
                format_type: ResponseFormatType::JsonSchema,
                json_schema: Some(gnvipi_protocol::ir::JsonSchema {
                    name: as_str(
                        schema
                            .get("name")
                            .ok_or_else(|| invalid("json_schema.name is required"))?,
                        "json_schema.name",
                    )?,
                    strict: schema.get("strict").and_then(Value::as_bool) == Some(true),
                    schema: schema.get("schema").cloned(),
                }),
            })
        }
        other => Err(unsupported(format!("response_format {other:?}"))),
    }
}

/// Parses a Chat Completions response body into the IR.
pub fn parse_response(body: &Value) -> Result<gnvipi_protocol::ir::Response, AdapterError> {
    let choice = body
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or_else(|| invalid("choices must contain at least one entry"))?;
    let message = choice
        .get("message")
        .ok_or_else(|| invalid("choice.message is required"))?;

    let mut content = Vec::new();
    match message.get("content") {
        Some(Value::String(text)) if !text.is_empty() => content.push(Block::text(text)),
        Some(Value::Array(parts)) => {
            for part in parts {
                if part.get("type").and_then(Value::as_str) == Some("text") {
                    content.push(Block::text(
                        part.get("text").and_then(Value::as_str).unwrap_or(""),
                    ));
                }
            }
        }
        _ => {}
    }
    if let Some(reasoning) = message.get("reasoning_content").and_then(Value::as_str) {
        if !reasoning.is_empty() {
            content.push(Block::reasoning(reasoning, ""));
        }
    }
    for call in message
        .get("tool_calls")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
    {
        let function = call
            .get("function")
            .ok_or_else(|| invalid("tool_call.function is required"))?;
        let arguments = function.get("arguments").cloned().unwrap_or(Value::Null);
        let input = match arguments {
            Value::String(raw) => serde_json::from_str::<Value>(&raw)
                .ok()
                .or(Some(Value::String(raw))),
            Value::Null => None,
            other => Some(other),
        };
        content.push(Block::tool_use(
            call.get("id").and_then(Value::as_str).unwrap_or(""),
            function.get("name").and_then(Value::as_str).unwrap_or(""),
            input,
        ));
    }

    Ok(gnvipi_protocol::ir::Response {
        id: body
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        model: body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        role: Role::Assistant,
        content,
        stop_reason: choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        usage: parse_usage(body.get("usage")),
    })
}

pub(crate) fn parse_usage(usage: Option<&Value>) -> Usage {
    let Some(usage) = usage else {
        return Usage::default();
    };
    Usage {
        input_tokens: usage.get("prompt_tokens").and_then(as_i64).unwrap_or(0),
        output_tokens: usage.get("completion_tokens").and_then(as_i64).unwrap_or(0),
        cache_read_tokens: usage
            .get("prompt_tokens_details")
            .and_then(|details| details.get("cached_tokens"))
            .and_then(as_i64)
            .unwrap_or(0),
        cache_write_tokens: 0,
        reasoning_tokens: usage
            .get("completion_tokens_details")
            .and_then(|details| details.get("reasoning_tokens"))
            .and_then(as_i64)
            .unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gnvipi_protocol::ir::{BlockType, Role};
    use serde_json::json;

    #[test]
    fn decodes_text_system_and_tools() {
        let request = decode_request(&json!({
            "model": "m",
            "messages": [
                {"role": "system", "content": "be nice"},
                {"role": "user", "content": "hi"}
            ],
            "temperature": 0.2,
            "max_tokens": 64,
            "stream": true,
            "stream_options": {"include_usage": true},
            "tools": [{"type": "function", "function": {
                "name": "lookup", "description": "d", "parameters": {"type": "object"}
            }}],
            "tool_choice": "required",
            "response_format": {"type": "json_object"},
            "user": "u1"
        }))
        .expect("decode");
        assert_eq!(request.model, "m");
        assert_eq!(request.instructions.len(), 1);
        assert_eq!(request.instructions[0].content[0].text, "be nice");
        assert_eq!(request.messages.len(), 1);
        assert_eq!(request.messages[0].role, Role::User);
        assert_eq!(request.sampling.temperature, Some(0.2));
        assert_eq!(request.sampling.max_output_tokens, Some(64));
        assert!(request.stream);
        assert!(request.stream_include_usage);
        assert_eq!(request.tools[0].name, "lookup");
        assert_eq!(
            request.tool_choice.as_ref().unwrap().mode,
            ToolChoiceMode::Any
        );
        assert_eq!(
            request.response_format.as_ref().unwrap().format_type,
            ResponseFormatType::JsonObject
        );
        assert_eq!(request.metadata.as_ref().unwrap().user_id, "u1");
    }

    #[test]
    fn decodes_assistant_tool_calls_and_tool_results() {
        let request = decode_request(&json!({
            "model": "m",
            "messages": [
                {"role": "assistant", "content": null, "tool_calls": [{
                    "id": "call_1", "type": "function",
                    "function": {"name": "lookup", "arguments": "{\"q\":1}"}
                }]},
                {"role": "tool", "tool_call_id": "call_1", "content": "ok"}
            ]
        }))
        .expect("decode");
        let call = &request.messages[0].content[0];
        assert_eq!(call.block_type, BlockType::ToolUse);
        assert_eq!(call.tool_use.as_ref().unwrap().input, Some(json!({"q": 1})));
        let result = &request.messages[1].content[0];
        assert_eq!(result.block_type, BlockType::ToolResult);
        assert_eq!(result.tool_result.as_ref().unwrap().tool_use_id, "call_1");
    }

    #[test]
    fn decodes_image_parts_only_for_users() {
        let request = decode_request(&json!({
            "model": "m",
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "look"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
            ]}]
        }))
        .expect("decode");
        let blocks = &request.messages[0].content;
        assert_eq!(blocks[1].block_type, BlockType::Image);
        assert!(blocks[1].image.as_ref().unwrap().is_base64());

        let error = decode_request(&json!({
            "model": "m",
            "messages": [{"role": "assistant", "content": [
                {"type": "image_url", "image_url": {"url": "https://x/y.png"}}
            ]}]
        }))
        .unwrap_err();
        assert!(matches!(error, AdapterError::Unsupported(_)));
    }

    #[test]
    fn rejects_missing_model_and_unknown_roles() {
        assert!(decode_request(&json!({"messages": []})).is_err());
        assert!(decode_request(&json!({
            "model": "m",
            "messages": [{"role": "wizard", "content": "x"}]
        }))
        .is_err());
    }

    #[test]
    fn parses_responses_with_tools_reasoning_and_usage() {
        let response = parse_response(&json!({
            "id": "chatcmpl-1",
            "model": "m",
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "role": "assistant",
                    "content": "thinking done",
                    "reasoning_content": "plan",
                    "tool_calls": [{"id": "call_1", "type": "function",
                        "function": {"name": "lookup", "arguments": "{\"q\":2}"}}]
                }
            }],
            "usage": {
                "prompt_tokens": 10, "completion_tokens": 5,
                "prompt_tokens_details": {"cached_tokens": 4},
                "completion_tokens_details": {"reasoning_tokens": 2}
            }
        }))
        .expect("parse");
        assert_eq!(response.id, "chatcmpl-1");
        assert_eq!(response.stop_reason, "tool_calls");
        assert_eq!(response.text(), "thinking done");
        assert!(response
            .content
            .iter()
            .any(|block| block.block_type == BlockType::Reasoning));
        assert!(response
            .content
            .iter()
            .any(|block| block.block_type == BlockType::ToolUse));
        assert_eq!(response.usage.input_tokens, 10);
        assert_eq!(response.usage.output_tokens, 5);
        assert_eq!(response.usage.cache_read_tokens, 4);
        assert_eq!(response.usage.reasoning_tokens, 2);
    }

    #[test]
    fn parse_errors_are_typed() {
        assert!(matches!(
            parse_response(&Value::Null),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            parse_response(&json!({"choices": []})),
            Err(AdapterError::Invalid(_))
        ));
    }

    #[test]
    fn tool_choice_object_and_unknown_modes() {
        let request = decode_request(&json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "tool_choice": {"type": "function", "function": {"name": "lookup"}}
        }))
        .expect("decode");
        let choice = request.tool_choice.unwrap();
        assert_eq!(choice.mode, ToolChoiceMode::Tool);
        assert_eq!(choice.name, "lookup");

        assert!(decode_request(&json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "tool_choice": "sometimes"
        }))
        .is_err());
    }

    #[test]
    fn stop_accepts_string_or_array() {
        let single = decode_request(&json!({
            "model": "m", "messages": [{"role": "user", "content": "hi"}], "stop": "END"
        }))
        .expect("decode");
        assert_eq!(single.sampling.stop, vec!["END"]);

        let many = decode_request(&json!({
            "model": "m", "messages": [{"role": "user", "content": "hi"}],
            "stop": ["A", "B"]
        }))
        .expect("decode");
        assert_eq!(many.sampling.stop, vec!["A", "B"]);
    }

    #[test]
    fn extensions_are_not_invented() {
        let request = decode_request(&json!({
            "model": "m", "messages": [{"role": "user", "content": "hi"}],
            "unknown_field": json!({"x": 1})
        }))
        .expect("decode");
        assert!(request.extensions.is_empty());
    }
}
