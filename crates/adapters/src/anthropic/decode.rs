//! Inbound Anthropic Messages parsing: request → IR.

use serde_json::Value;

pub use crate::error::AdapterError;
use crate::error::{invalid, unsupported};

use gnvipi_protocol::ir::{
    Block, Instruction, InstructionRole, Message, ReasoningConfig, Role, Tool, ToolChoice,
    ToolChoiceMode,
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

/// Decodes an Anthropic Messages request body into the IR.
pub fn decode_request(body: &Value) -> Result<gnvipi_protocol::ir::Request, AdapterError> {
    let model = body
        .get("model")
        .ok_or_else(|| invalid("model is required"))
        .and_then(|value| as_str(value, "model"))?;
    let max_tokens = body
        .get("max_tokens")
        .and_then(as_i64)
        .ok_or_else(|| invalid("max_tokens is required"))?;

    let mut request = gnvipi_protocol::ir::Request {
        model,
        ..Default::default()
    };
    request.sampling.max_output_tokens = Some(max_tokens as i32);

    if let Some(system) = body.get("system") {
        request.instructions.push(Instruction {
            role: InstructionRole::System,
            content: decode_system(system)?,
        });
    }

    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("messages must be an array"))?;
    for message in messages {
        let role = message
            .get("role")
            .ok_or_else(|| invalid("message role is required"))
            .and_then(|value| as_str(value, "role"))?;
        let blocks = decode_blocks(message.get("content"), &role)?;
        match role.as_str() {
            "user" => {
                // tool_result blocks live inside user messages on the wire but
                // are a distinct IR role, so they split into tool messages that
                // precede the remaining user content.
                let (results, rest): (Vec<Block>, Vec<Block>) =
                    blocks.into_iter().partition(|block| {
                        block.block_type == gnvipi_protocol::ir::BlockType::ToolResult
                    });
                if !results.is_empty() {
                    request.messages.push(Message {
                        role: Role::Tool,
                        content: results,
                        ..Message::default()
                    });
                }
                if !rest.is_empty() {
                    request.messages.push(Message {
                        role: Role::User,
                        content: rest,
                        ..Message::default()
                    });
                }
            }
            "assistant" => request.messages.push(Message {
                role: Role::Assistant,
                content: blocks,
                ..Message::default()
            }),
            other => return Err(unsupported(format!("role {other:?}"))),
        }
    }

    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for tool in tools {
            request.tools.push(Tool {
                name: as_str(
                    tool.get("name")
                        .ok_or_else(|| invalid("tool.name is required"))?,
                    "tool.name",
                )?,
                description: tool
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                schema: tool.get("input_schema").cloned(),
            });
        }
    }

    if let Some(choice) = body.get("tool_choice") {
        let kind = choice
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("tool_choice.type is required"))?;
        let disable_parallel = choice
            .get("disable_parallel_tool_use")
            .and_then(Value::as_bool);
        request.tool_choice = Some(match kind {
            "auto" => ToolChoice {
                mode: ToolChoiceMode::Auto,
                disable_parallel_tool_use: disable_parallel,
                ..ToolChoice::default()
            },
            "any" => ToolChoice {
                mode: ToolChoiceMode::Any,
                disable_parallel_tool_use: disable_parallel,
                ..ToolChoice::default()
            },
            "tool" => ToolChoice {
                mode: ToolChoiceMode::Tool,
                name: as_str(
                    choice
                        .get("name")
                        .ok_or_else(|| invalid("tool_choice.name is required"))?,
                    "tool_choice.name",
                )?,
                disable_parallel_tool_use: disable_parallel,
            },
            other => return Err(unsupported(format!("tool_choice {other:?}"))),
        });
    }

    if let Some(temperature) = body.get("temperature").and_then(Value::as_f64) {
        request.sampling.temperature = Some(temperature);
    }
    if let Some(top_p) = body.get("top_p").and_then(Value::as_f64) {
        request.sampling.top_p = Some(top_p);
    }
    if let Some(top_k) = body.get("top_k").and_then(as_i64) {
        request.sampling.top_k = Some(top_k as i32);
    }
    if let Some(stop) = body.get("stop_sequences").and_then(Value::as_array) {
        request.sampling.stop = stop
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    if let Some(thinking) = body.get("thinking") {
        let kind = thinking
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("thinking.type is required"))?;
        request.reasoning = Some(match kind {
            "enabled" => {
                let budget = thinking
                    .get("budget_tokens")
                    .and_then(as_i64)
                    .ok_or_else(|| invalid("thinking.budget_tokens is required"))?;
                request.budget_tokens = Some(budget as i32);
                ReasoningConfig {
                    enabled: Some(true),
                    max_tokens: Some(budget as i32),
                    ..ReasoningConfig::default()
                }
            }
            "disabled" => ReasoningConfig {
                enabled: Some(false),
                ..ReasoningConfig::default()
            },
            other => return Err(unsupported(format!("thinking {other:?}"))),
        });
    }
    if let Some(user) = body
        .get("metadata")
        .and_then(|metadata| metadata.get("user_id"))
        .and_then(Value::as_str)
    {
        if !user.is_empty() {
            request.metadata = Some(gnvipi_protocol::ir::Metadata {
                user_id: user.to_owned(),
            });
        }
    }
    request.stream = body.get("stream").and_then(Value::as_bool) == Some(true);

    Ok(request)
}

fn decode_system(value: &Value) -> Result<Vec<Block>, AdapterError> {
    match value {
        Value::String(text) => Ok(vec![Block::text(text.clone())]),
        Value::Array(blocks) => {
            let mut out = Vec::with_capacity(blocks.len());
            for block in blocks {
                let kind = block
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("system block requires a type"))?;
                if kind != "text" {
                    return Err(unsupported(format!("system block {kind:?}")));
                }
                out.push(Block::text(
                    block.get("text").and_then(Value::as_str).unwrap_or(""),
                ));
            }
            Ok(out)
        }
        _ => Err(invalid(
            "system must be a string or an array of text blocks",
        )),
    }
}

pub(crate) fn decode_blocks(
    content: Option<&Value>,
    role: &str,
) -> Result<Vec<Block>, AdapterError> {
    let Some(content) = content else {
        return Ok(Vec::new());
    };
    match content {
        Value::String(text) => Ok(vec![Block::text(text.clone())]),
        Value::Array(blocks) => {
            let mut out = Vec::with_capacity(blocks.len());
            for block in blocks {
                out.push(decode_block(block, role)?);
            }
            Ok(out)
        }
        _ => Err(invalid("content must be a string or an array of blocks")),
    }
}

pub(crate) fn decode_block(block: &Value, role: &str) -> Result<Block, AdapterError> {
    let kind = block
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("content block requires a type"))?;
    match kind {
        "text" => Ok(Block::text(
            block.get("text").and_then(Value::as_str).unwrap_or(""),
        )),
        "image" => {
            if role == "assistant" {
                return Err(unsupported("image block in an assistant message"));
            }
            let source = block
                .get("source")
                .ok_or_else(|| invalid("image block requires a source"))?;
            match source.get("type").and_then(Value::as_str) {
                Some("base64") => Ok(Block::image_base64(
                    source
                        .get("media_type")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                    source.get("data").and_then(Value::as_str).unwrap_or(""),
                )),
                Some("url") => Ok(Block::image_url(
                    source.get("url").and_then(Value::as_str).unwrap_or(""),
                )),
                _ => Err(unsupported("image source type")),
            }
        }
        "tool_use" => Ok(Block::tool_use(
            block.get("id").and_then(Value::as_str).unwrap_or(""),
            block.get("name").and_then(Value::as_str).unwrap_or(""),
            block.get("input").cloned(),
        )),
        "tool_result" => {
            let id = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("tool_result requires tool_use_id"))?;
            let content = decode_blocks(block.get("content"), role)?;
            Ok(Block::tool_result(
                id,
                content,
                block.get("is_error").and_then(Value::as_bool) == Some(true),
            ))
        }
        "thinking" => Ok(Block::reasoning(
            block.get("thinking").and_then(Value::as_str).unwrap_or(""),
            block.get("signature").and_then(Value::as_str).unwrap_or(""),
        )),
        other => Err(unsupported(format!("content block {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gnvipi_protocol::ir::BlockType;
    use serde_json::json;

    #[test]
    fn decodes_system_max_tokens_and_sampling() {
        let request = decode_request(&json!({
            "model": "claude",
            "max_tokens": 256,
            "system": [{"type": "text", "text": "be nice"}],
            "messages": [{"role": "user", "content": "hi"}],
            "temperature": 0.3,
            "top_p": 0.9,
            "top_k": 5,
            "stop_sequences": ["END"],
            "stream": true
        }))
        .expect("decode");
        assert_eq!(request.model, "claude");
        assert_eq!(request.sampling.max_output_tokens, Some(256));
        assert_eq!(request.instructions[0].content[0].text, "be nice");
        assert_eq!(request.sampling.temperature, Some(0.3));
        assert_eq!(request.sampling.top_p, Some(0.9));
        assert_eq!(request.sampling.top_k, Some(5));
        assert_eq!(request.sampling.stop, vec!["END"]);
        assert!(request.stream);
    }

    #[test]
    fn splits_tool_results_into_tool_messages() {
        let request = decode_request(&json!({
            "model": "m", "max_tokens": 8,
            "messages": [{"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_1",
                 "content": [{"type": "text", "text": "ok"}], "is_error": true},
                {"type": "text", "text": "continue"}
            ]}]
        }))
        .expect("decode");
        assert_eq!(request.messages.len(), 2);
        assert_eq!(request.messages[0].role, Role::Tool);
        let result = request.messages[0].content[0].tool_result.as_ref().unwrap();
        assert_eq!(result.tool_use_id, "call_1");
        assert!(result.is_error);
        assert_eq!(request.messages[1].role, Role::User);
        assert_eq!(request.messages[1].content[0].text, "continue");
    }

    #[test]
    fn decodes_images_and_thinking() {
        let request = decode_request(&json!({
            "model": "m", "max_tokens": 8,
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "look"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}
                ]},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "plan", "signature": "sig"},
                    {"type": "tool_use", "id": "call_1", "name": "lookup", "input": {"q": 1}}
                ]}
            ]
        }))
        .expect("decode");
        let user = &request.messages[0].content;
        assert_eq!(user[1].block_type, BlockType::Image);
        assert_eq!(user[1].image.as_ref().unwrap().media_type, "image/png");
        let assistant = &request.messages[1].content;
        assert_eq!(assistant[0].block_type, BlockType::Reasoning);
        assert_eq!(assistant[0].reasoning.as_ref().unwrap().signature, "sig");
        assert_eq!(assistant[1].tool_use.as_ref().unwrap().id, "call_1");
    }

    #[test]
    fn decodes_tools_and_choices() {
        let request = decode_request(&json!({
            "model": "m", "max_tokens": 8,
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"name": "lookup", "description": "d", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "any", "disable_parallel_tool_use": true}
        }))
        .expect("decode");
        assert_eq!(request.tools[0].name, "lookup");
        let choice = request.tool_choice.unwrap();
        assert_eq!(choice.mode, ToolChoiceMode::Any);
        assert_eq!(choice.disable_parallel_tool_use, Some(true));
    }

    #[test]
    fn decodes_thinking_levels_and_metadata() {
        let enabled = decode_request(&json!({
            "model": "m", "max_tokens": 4096,
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "enabled", "budget_tokens": 2048},
            "metadata": {"user_id": "u1"}
        }))
        .expect("decode");
        assert_eq!(enabled.budget_tokens, Some(2048));
        assert_eq!(enabled.reasoning.as_ref().unwrap().enabled, Some(true));
        assert_eq!(enabled.metadata.as_ref().unwrap().user_id, "u1");

        let disabled = decode_request(&json!({
            "model": "m", "max_tokens": 8,
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"type": "disabled"}
        }))
        .expect("decode");
        assert_eq!(disabled.reasoning.as_ref().unwrap().enabled, Some(false));
    }

    #[test]
    fn rejects_missing_required_fields_and_unknown_shapes() {
        assert!(decode_request(&json!({"max_tokens": 8, "messages": []})).is_err());
        assert!(decode_request(&json!({"model": "m", "messages": []})).is_err());
        assert!(decode_request(&json!({
            "model": "m", "max_tokens": 8,
            "messages": [{"role": "user", "content": [{"type": "video"}]}]
        }))
        .is_err());
        assert!(decode_request(&json!({
            "model": "m", "max_tokens": 8,
            "system": [{"type": "image"}], "messages": []
        }))
        .is_err());
    }
}
