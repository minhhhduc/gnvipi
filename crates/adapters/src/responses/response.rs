//! OpenAI Responses response parsing: body → IR.

use serde_json::Value;

use crate::error::invalid;
pub use crate::error::AdapterError;

use super::decode::decode_output_item;
use gnvipi_protocol::ir::{Role, Usage};

/// Parses a Responses body into the IR.
pub fn parse_response(body: &Value) -> Result<gnvipi_protocol::ir::Response, AdapterError> {
    let output = body
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("output must be an array"))?;
    let mut content = Vec::new();
    for item in output {
        content.extend(decode_output_item(item)?);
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
        stop_reason: stop_reason(body),
        usage: parse_usage(body.get("usage")),
    })
}

/// Terminal status, refined by the incomplete reason when present.
pub(crate) fn stop_reason(body: &Value) -> String {
    let status = body.get("status").and_then(Value::as_str).unwrap_or("");
    if status == "incomplete" {
        if let Some(reason) = body
            .get("incomplete_details")
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str)
        {
            return reason.to_owned();
        }
    }
    status.to_owned()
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
            .get("input_tokens_details")
            .and_then(|details| details.get("cached_tokens"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
        cache_write_tokens: 0,
        reasoning_tokens: usage
            .get("output_tokens_details")
            .and_then(|details| details.get("reasoning_tokens"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gnvipi_protocol::ir::BlockType;
    use serde_json::json;

    #[test]
    fn parses_messages_calls_and_usage() {
        let response = parse_response(&json!({
            "id": "resp_1",
            "object": "response",
            "model": "gpt-5",
            "status": "completed",
            "output": [
                {"type": "reasoning", "summary": [{"type": "summary_text", "text": "plan"}]},
                {"type": "message", "role": "assistant", "content": [
                    {"type": "output_text", "text": "hello"}
                ]},
                {"type": "function_call", "call_id": "call_1", "name": "lookup",
                 "arguments": "{\"q\":1}"}
            ],
            "usage": {
                "input_tokens": 10, "output_tokens": 5,
                "input_tokens_details": {"cached_tokens": 4},
                "output_tokens_details": {"reasoning_tokens": 2}
            }
        }))
        .expect("parse");
        assert_eq!(response.id, "resp_1");
        assert_eq!(response.model, "gpt-5");
        assert_eq!(response.stop_reason, "completed");
        assert_eq!(response.text(), "hello");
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
    fn incomplete_status_uses_reason() {
        let response = parse_response(&json!({
            "id": "resp_2",
            "status": "incomplete",
            "incomplete_details": {"reason": "max_output_tokens"},
            "output": []
        }))
        .expect("parse");
        assert_eq!(response.stop_reason, "max_output_tokens");
    }

    #[test]
    fn rejects_bodies_without_output() {
        assert!(matches!(
            parse_response(&json!({"id": "x"})),
            Err(AdapterError::Invalid(_))
        ));
        assert!(parse_response(&Value::Null).is_err());
    }
}
