//! Relay wiring: same-protocol passthrough and cross-protocol translation of
//! requests and completed responses, plus model rewriting for resolved routes.

use serde_json::Value;

use gnvipi_adapters::{anthropic, openaichat, responses, AdapterError};
use gnvipi_protocol::ir::{Protocol, Request};

#[derive(Debug)]
pub enum RelayError {
    Decode(AdapterError),
    Encode(AdapterError),
}

impl std::fmt::Display for RelayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Decode(error) => write!(f, "relay decode: {error}"),
            Self::Encode(error) => write!(f, "relay encode: {error}"),
        }
    }
}

impl std::error::Error for RelayError {}

/// Decodes `body` from `source` and encodes it for `target`. Same-protocol
/// translation returns the body untouched (passthrough).
pub fn translate_request(
    source: Protocol,
    target: Protocol,
    body: &Value,
) -> Result<Value, RelayError> {
    if source == target {
        return Ok(body.clone());
    }
    let request = decode_request(source, body).map_err(RelayError::Decode)?;
    Ok(encode_request(target, &request))
}

/// Same as [`translate_request`] for completed response bodies.
pub fn translate_response(
    source: Protocol,
    target: Protocol,
    body: &Value,
) -> Result<Value, RelayError> {
    if source == target {
        return Ok(body.clone());
    }
    let response = parse_response(source, body).map_err(RelayError::Decode)?;
    Ok(encode_response(target, &response))
}

/// Rewrites the `model` field before dispatch (used after virtual-model
/// resolution). All three wire protocols use a top-level `model` string.
pub fn set_model(body: &mut Value, model: &str) -> Result<(), RelayError> {
    let Some(object) = body.as_object_mut() else {
        return Err(RelayError::Decode(AdapterError::Invalid(
            "request body must be an object".into(),
        )));
    };
    object.insert("model".to_owned(), Value::String(model.to_owned()));
    Ok(())
}

fn decode_request(protocol: Protocol, body: &Value) -> Result<Request, AdapterError> {
    match protocol {
        Protocol::OpenAIChat => openaichat::decode_request(body),
        Protocol::AnthropicMessages => anthropic::decode_request(body),
        Protocol::OpenAIResponses => responses::decode_request(body),
    }
}

fn encode_request(protocol: Protocol, request: &Request) -> Value {
    match protocol {
        Protocol::OpenAIChat => openaichat::encode_request(request),
        Protocol::AnthropicMessages => anthropic::encode_request(request),
        Protocol::OpenAIResponses => responses::encode_request(request),
    }
}

fn parse_response(
    protocol: Protocol,
    body: &Value,
) -> Result<gnvipi_protocol::ir::Response, AdapterError> {
    match protocol {
        Protocol::OpenAIChat => openaichat::parse_response(body),
        Protocol::AnthropicMessages => anthropic::parse_response(body),
        Protocol::OpenAIResponses => responses::parse_response(body),
    }
}

fn encode_response(protocol: Protocol, response: &gnvipi_protocol::ir::Response) -> Value {
    match protocol {
        Protocol::OpenAIChat => openaichat::encode_response(response),
        Protocol::AnthropicMessages => anthropic::encode_response(response),
        Protocol::OpenAIResponses => responses::encode_response(response),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chat_body() -> Value {
        json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 32
        })
    }

    #[test]
    fn same_protocol_relay_is_passthrough() {
        let body = chat_body();
        assert_eq!(
            translate_request(Protocol::OpenAIChat, Protocol::OpenAIChat, &body).unwrap(),
            body
        );
    }

    #[test]
    fn cross_protocol_relay_translates_requests() {
        let body = translate_request(
            Protocol::OpenAIChat,
            Protocol::AnthropicMessages,
            &chat_body(),
        )
        .expect("relay");
        assert_eq!(body["model"], "m");
        assert_eq!(body["max_tokens"], 32);
        assert_eq!(body["messages"][0]["content"], "hi");

        let back = translate_request(
            Protocol::AnthropicMessages,
            Protocol::OpenAIResponses,
            &body,
        )
        .expect("relay back");
        assert_eq!(back["input"][0]["content"][0]["text"], "hi");
    }

    #[test]
    fn cross_protocol_relay_translates_responses() {
        let chat = json!({
            "id": "c1", "model": "m",
            "choices": [{"finish_reason": "stop",
                         "message": {"role": "assistant", "content": "hello"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 2}
        });
        let anthropic =
            translate_response(Protocol::OpenAIChat, Protocol::AnthropicMessages, &chat)
                .expect("relay");
        assert_eq!(anthropic["content"][0]["text"], "hello");
        assert_eq!(anthropic["usage"]["input_tokens"], 1);
        assert_eq!(anthropic["usage"]["output_tokens"], 2);
    }

    #[test]
    fn rewrite_model_requires_an_object() {
        let mut body = chat_body();
        set_model(&mut body, "resolved-model").unwrap();
        assert_eq!(body["model"], "resolved-model");
        assert!(matches!(
            set_model(&mut Value::Null, "x"),
            Err(RelayError::Decode(_))
        ));
    }

    #[test]
    fn translation_errors_are_typed() {
        assert!(matches!(
            translate_request(
                Protocol::OpenAIChat,
                Protocol::AnthropicMessages,
                &json!({"messages": []})
            ),
            Err(RelayError::Decode(_))
        ));
    }
}
