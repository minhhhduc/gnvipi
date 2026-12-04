//! Port of `internal/gateway/gwerr` wire encoding: the error body each
//! protocol expects, its status, and the streaming error events.

use serde_json::{json, Value};

use crate::gwerr::{Error, Kind};
use crate::ir::Protocol;

/// Renders `error` as `(body, status)` for the given protocol.
pub fn encode(protocol: Protocol, error: &Error) -> Vec<u8> {
    match protocol {
        Protocol::AnthropicMessages => serde_json::to_vec(&json!({
            "type": "error",
            "error": {
                "type": anthropic_error_type(error.kind),
                "message": error.scrubbed_message(),
            }
        })),
        Protocol::OpenAIChat => serde_json::to_vec(&json!({
            "error": {
                "message": error.scrubbed_message(),
                "type": chat_error_type(error.kind),
                "param": Value::Null,
                "code": optional_code(error),
            }
        })),
        Protocol::OpenAIResponses => serde_json::to_vec(&json!({
            "error": {
                "code": optional_code(error),
                "message": error.scrubbed_message(),
                "param": Value::Null,
                "type": chat_error_type(error.kind),
            }
        })),
    }
    .unwrap_or_else(|_| br#"{"error":{"message":"internal error","type":"server_error"}}"#.to_vec())
}

/// Body plus the HTTP status to answer with.
pub fn encode_status(protocol: Protocol, error: &Error) -> (Vec<u8>, u16) {
    (encode(protocol, error), error.status_code())
}

/// Error type string for the Anthropic Messages protocol.
pub fn anthropic_error_type(kind: Kind) -> &'static str {
    match kind {
        Kind::InvalidRequest => "invalid_request_error",
        Kind::Authentication => "authentication_error",
        Kind::Permission => "permission_error",
        Kind::NotFound => "not_found_error",
        Kind::RateLimit => "rate_limit_error",
        Kind::Overloaded => "overloaded_error",
        Kind::Timeout => "timeout_error",
        Kind::UpstreamError | Kind::Internal => "api_error",
    }
}

/// Error type string shared by Chat Completions and Responses.
pub fn chat_error_type(kind: Kind) -> &'static str {
    match kind {
        Kind::InvalidRequest => "invalid_request_error",
        Kind::Authentication => "authentication_error",
        Kind::Permission => "permission_error",
        Kind::NotFound => "not_found_error",
        Kind::RateLimit => "rate_limit_error",
        _ => "server_error",
    }
}

fn optional_code(error: &Error) -> Value {
    if error.code.is_empty() {
        Value::Null
    } else {
        Value::String(error.scrubbed_value(&error.code))
    }
}

/// Terminal error event(s) for the protocol's streaming form, as raw SSE
/// bytes. Responses emits its error event and the `response.failed`
/// terminator; `response_id` names the in-flight stream and is ignored by
/// the other protocols.
pub fn encode_sse_error(protocol: Protocol, error: &Error, response_id: &str) -> Vec<u8> {
    let mut out = String::new();
    match protocol {
        Protocol::AnthropicMessages => {
            let body = encode(Protocol::AnthropicMessages, error);
            write_event(&mut out, Some("error"), &body);
        }
        Protocol::OpenAIChat => {
            let body = encode(Protocol::OpenAIChat, error);
            write_event(&mut out, None, &body);
        }
        Protocol::OpenAIResponses => {
            let code = if error.code.is_empty() {
                "server_error".to_owned()
            } else {
                error.scrubbed_value(&error.code)
            };
            let error_event = json!({
                "type": "error",
                "code": code,
                "message": error.scrubbed_message(),
                "param": Value::Null,
            });
            write_event(
                &mut out,
                Some("error"),
                &serde_json::to_vec(&error_event).unwrap_or_default(),
            );
            let failed = json!({
                "type": "response.failed",
                "response": {
                    "id": error.scrubbed_value(response_id),
                    "status": "failed",
                    "error": {
                        "code": code,
                        "message": error.scrubbed_message(),
                    },
                },
            });
            write_event(
                &mut out,
                Some("response.failed"),
                &serde_json::to_vec(&failed).unwrap_or_default(),
            );
        }
    }
    out.into_bytes()
}

fn write_event(out: &mut String, name: Option<&str>, data: &[u8]) {
    if let Some(name) = name {
        out.push_str("event: ");
        out.push_str(name);
        out.push('\n');
    }
    out.push_str("data: ");
    out.push_str(&String::from_utf8_lossy(data));
    out.push('\n');
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn error(kind: Kind) -> Error {
        Error::new(kind, "bad")
    }

    #[test]
    fn matches_the_go_golden_bodies() {
        let cases = [
            (
                Kind::InvalidRequest,
                json!({"type":"error","error":{"type":"invalid_request_error","message":"bad"}}),
                json!({"error":{"message":"bad","type":"invalid_request_error","param":null,"code":null}}),
                json!({"error":{"code":null,"message":"bad","param":null,"type":"invalid_request_error"}}),
            ),
            (
                Kind::Authentication,
                json!({"type":"error","error":{"type":"authentication_error","message":"bad"}}),
                json!({"error":{"message":"bad","type":"authentication_error","param":null,"code":null}}),
                json!({"error":{"code":null,"message":"bad","param":null,"type":"authentication_error"}}),
            ),
            (
                Kind::Permission,
                json!({"type":"error","error":{"type":"permission_error","message":"bad"}}),
                json!({"error":{"message":"bad","type":"permission_error","param":null,"code":null}}),
                json!({"error":{"code":null,"message":"bad","param":null,"type":"permission_error"}}),
            ),
            (
                Kind::NotFound,
                json!({"type":"error","error":{"type":"not_found_error","message":"bad"}}),
                json!({"error":{"message":"bad","type":"not_found_error","param":null,"code":null}}),
                json!({"error":{"code":null,"message":"bad","param":null,"type":"not_found_error"}}),
            ),
            (
                Kind::RateLimit,
                json!({"type":"error","error":{"type":"rate_limit_error","message":"bad"}}),
                json!({"error":{"message":"bad","type":"rate_limit_error","param":null,"code":null}}),
                json!({"error":{"code":null,"message":"bad","param":null,"type":"rate_limit_error"}}),
            ),
            (
                Kind::Overloaded,
                json!({"type":"error","error":{"type":"overloaded_error","message":"bad"}}),
                json!({"error":{"message":"bad","type":"server_error","param":null,"code":null}}),
                json!({"error":{"code":null,"message":"bad","param":null,"type":"server_error"}}),
            ),
            (
                Kind::Timeout,
                json!({"type":"error","error":{"type":"timeout_error","message":"bad"}}),
                json!({"error":{"message":"bad","type":"server_error","param":null,"code":null}}),
                json!({"error":{"code":null,"message":"bad","param":null,"type":"server_error"}}),
            ),
            (
                Kind::UpstreamError,
                json!({"type":"error","error":{"type":"api_error","message":"bad"}}),
                json!({"error":{"message":"bad","type":"server_error","param":null,"code":null}}),
                json!({"error":{"code":null,"message":"bad","param":null,"type":"server_error"}}),
            ),
            (
                Kind::Internal,
                json!({"type":"error","error":{"type":"api_error","message":"bad"}}),
                json!({"error":{"message":"bad","type":"server_error","param":null,"code":null}}),
                json!({"error":{"code":null,"message":"bad","param":null,"type":"server_error"}}),
            ),
        ];
        for (kind, anthropic, chat, responses) in cases {
            let err = error(kind);
            assert_eq!(
                serde_json::from_slice::<Value>(&encode(Protocol::AnthropicMessages, &err))
                    .expect("json"),
                anthropic,
                "{kind:?} anthropic"
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&encode(Protocol::OpenAIChat, &err)).expect("json"),
                chat,
                "{kind:?} chat"
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&encode(Protocol::OpenAIResponses, &err))
                    .expect("json"),
                responses,
                "{kind:?} responses"
            );
        }
    }

    #[test]
    fn status_comes_from_the_error() {
        assert_eq!(
            encode_status(Protocol::OpenAIChat, &error(Kind::RateLimit)).1,
            429
        );
        let mut explicit = error(Kind::InvalidRequest);
        explicit.status = 413;
        assert_eq!(encode_status(Protocol::OpenAIChat, &explicit).1, 413);
    }

    #[test]
    fn code_and_secrets_are_carried_safely() {
        let mut err = Error::new(Kind::RateLimit, "key sk-live-1 rejected");
        err.code = "insufficient_quota".into();
        err.secrets = vec!["sk-live-1".into()];
        let chat: Value =
            serde_json::from_slice(&encode(Protocol::OpenAIChat, &err)).expect("json");
        assert_eq!(chat["error"]["code"], "insufficient_quota");
        assert_eq!(chat["error"]["message"], "key [redacted] rejected");
        assert!(!String::from_utf8(encode(Protocol::OpenAIChat, &err))
            .expect("utf8")
            .contains("sk-live-1"));
    }

    #[test]
    fn sse_error_events_match_each_protocol() {
        let err = error(Kind::InvalidRequest);

        let chat = String::from_utf8(encode_sse_error(Protocol::OpenAIChat, &err, "resp-1"))
            .expect("utf8");
        assert!(chat.starts_with("data: {"));
        assert!(chat.ends_with("\n\n"));
        assert!(!chat.contains("event:"));

        let anthropic = String::from_utf8(encode_sse_error(
            Protocol::AnthropicMessages,
            &err,
            "resp-1",
        ))
        .expect("utf8");
        assert!(anthropic.starts_with("event: error\ndata: {"));

        let responses =
            String::from_utf8(encode_sse_error(Protocol::OpenAIResponses, &err, "resp-1"))
                .expect("utf8");
        assert!(responses.starts_with("event: error\ndata: {"));
        assert!(responses.contains("event: response.failed\ndata: {"));
        let failed_line = responses
            .lines()
            .skip_while(|line| !line.starts_with("event: response.failed"))
            .nth(1)
            .expect("failed data line");
        let failed: Value =
            serde_json::from_str(failed_line.trim_start_matches("data: ")).expect("json");
        assert_eq!(failed["type"], "response.failed");
        assert_eq!(failed["response"]["id"], "resp-1");
        assert_eq!(failed["response"]["status"], "failed");
        assert_eq!(failed["response"]["error"]["code"], "server_error");
    }
}
