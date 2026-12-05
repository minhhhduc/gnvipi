//! Anthropic Messages response parsing: body → IR response.

use serde_json::Value;

use crate::error::invalid;
pub use crate::error::AdapterError;

use super::decode::decode_blocks;
use gnvipi_protocol::ir::{Response, Role, Usage};

/// Parses a Messages response body into the IR.
pub fn parse_response(body: &Value) -> Result<Response, AdapterError> {
    if body.get("type").and_then(Value::as_str) != Some("message") {
        return Err(invalid("expected a message response"));
    }
    let content = decode_blocks(body.get("content"), "assistant")?;
    Ok(Response {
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
        stop_reason: body
            .get("stop_reason")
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
        input_tokens: usage
            .get("input_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        output_tokens: usage
            .get("output_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        cache_read_tokens: usage
            .get("cache_read_input_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        cache_write_tokens: usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        reasoning_tokens: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gnvipi_protocol::ir::BlockType;
    use serde_json::json;

    #[test]
    fn parses_content_stop_reason_and_cache_usage() {
        let response = parse_response(&json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "claude",
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "thinking", "thinking": "plan", "signature": "sig"},
                {"type": "tool_use", "id": "call_1", "name": "lookup", "input": {"q": 1}}
            ],
            "stop_reason": "tool_use",
            "usage": {
                "input_tokens": 10, "output_tokens": 4,
                "cache_read_input_tokens": 6, "cache_creation_input_tokens": 2
            }
        }))
        .expect("parse");
        assert_eq!(response.id, "msg_1");
        assert_eq!(response.model, "claude");
        assert_eq!(response.stop_reason, "tool_use");
        assert_eq!(response.text(), "hello");
        assert!(response
            .content
            .iter()
            .any(|block| block.block_type == BlockType::Reasoning));
        assert_eq!(response.usage.input_tokens, 10);
        assert_eq!(response.usage.output_tokens, 4);
        assert_eq!(response.usage.cache_read_tokens, 6);
        assert_eq!(response.usage.cache_write_tokens, 2);
    }

    #[test]
    fn rejects_non_message_bodies() {
        assert!(parse_response(&json!({"type": "error"})).is_err());
        assert!(parse_response(&Value::Null).is_err());
    }
}
