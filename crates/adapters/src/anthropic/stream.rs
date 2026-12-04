//! Anthropic Messages SSE streaming parser.

use std::io::BufRead;

use serde_json::Value;

use gnvipi_protocol::ir::{Block, Usage};
use gnvipi_stream::EventReader;

use crate::error::invalid;
pub use crate::error::AdapterError;

use super::decode::decode_block;
use super::response::parse_usage;

/// One parsed Anthropic stream event. Fields are populated according to the
/// event type; unknown event types are skipped.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnthropicStreamEvent {
    pub event: String,
    pub message_id: Option<String>,
    pub model: Option<String>,
    pub index: Option<i32>,
    pub block: Option<Block>,
    pub text_delta: Option<String>,
    pub json_delta: Option<String>,
    pub thinking_delta: Option<String>,
    pub signature_delta: Option<String>,
    pub stop_reason: Option<String>,
    pub usage: Option<Usage>,
    pub done: bool,
}

/// Parses a Messages SSE stream into [`AnthropicStreamEvent`]s.
pub struct AnthropicStreamParser<R: BufRead> {
    reader: EventReader<R>,
    finished: bool,
}

impl<R: BufRead> AnthropicStreamParser<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader: EventReader::new(reader),
            finished: false,
        }
    }

    pub fn next_event(&mut self) -> Result<Option<AnthropicStreamEvent>, AdapterError> {
        if self.finished {
            return Ok(None);
        }
        loop {
            let event = match self.reader.next_event() {
                Ok(Some(event)) => event,
                Ok(None) => {
                    self.finished = true;
                    return Ok(None);
                }
                Err(err) => {
                    self.finished = true;
                    return Err(invalid(format!("stream read failed: {err}")));
                }
            };
            let name = event.event_type;
            let data = event.data.trim();
            if name == "ping" || data.is_empty() {
                continue;
            }
            if name == "error" {
                self.finished = true;
                let message = serde_json::from_str::<Value>(data)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("error")
                            .and_then(|error| error.get("message"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "upstream stream error".to_owned());
                return Err(invalid(message));
            }
            let value: Value = match serde_json::from_str(data) {
                Ok(value) => value,
                Err(err) => {
                    self.finished = true;
                    return Err(invalid(format!("stream event is not JSON: {err}")));
                }
            };
            let mut parsed = AnthropicStreamEvent {
                event: name.clone(),
                ..AnthropicStreamEvent::default()
            };
            match name.as_str() {
                "message_start" => {
                    if let Some(message) = value.get("message") {
                        parsed.message_id =
                            message.get("id").and_then(Value::as_str).map(str::to_owned);
                        parsed.model = message
                            .get("model")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        parsed.usage = Some(parse_usage(message.get("usage")));
                    }
                }
                "content_block_start" => {
                    parsed.index = value.get("index").and_then(Value::as_i64).map(|i| i as i32);
                    if let Some(block) = value.get("content_block") {
                        parsed.block = Some(decode_block(block, "assistant")?);
                    }
                }
                "content_block_delta" => {
                    parsed.index = value.get("index").and_then(Value::as_i64).map(|i| i as i32);
                    if let Some(delta) = value.get("delta") {
                        match delta.get("type").and_then(Value::as_str) {
                            Some("text_delta") => {
                                parsed.text_delta =
                                    delta.get("text").and_then(Value::as_str).map(str::to_owned);
                            }
                            Some("input_json_delta") => {
                                parsed.json_delta = delta
                                    .get("partial_json")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned);
                            }
                            Some("thinking_delta") => {
                                parsed.thinking_delta = delta
                                    .get("thinking")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned);
                            }
                            Some("signature_delta") => {
                                parsed.signature_delta = delta
                                    .get("signature")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned);
                            }
                            _ => {}
                        }
                    }
                }
                "content_block_stop" => {
                    parsed.index = value.get("index").and_then(Value::as_i64).map(|i| i as i32);
                }
                "message_delta" => {
                    if let Some(delta) = value.get("delta") {
                        parsed.stop_reason = delta
                            .get("stop_reason")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                    }
                    if value.get("usage").is_some() {
                        parsed.usage = Some(parse_usage(value.get("usage")));
                    }
                }
                "message_stop" => {
                    self.finished = true;
                    parsed.done = true;
                }
                _ => {}
            }
            return Ok(Some(parsed));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gnvipi_protocol::ir::BlockType;
    use std::io::Cursor;

    fn parse(raw: &str) -> Vec<AnthropicStreamEvent> {
        let mut parser = AnthropicStreamParser::new(Cursor::new(raw.as_bytes().to_vec()));
        let mut events = Vec::new();
        while let Some(event) = parser.next_event().expect("parse") {
            events.push(event);
        }
        events
    }

    #[test]
    fn parses_message_text_and_stop_sequence() {
        let events = parse(concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude\",\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hel\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            "event: ping\ndata: {\"type\":\"ping\"}\n\n"
        ));
        assert_eq!(events.len(), 7);
        assert_eq!(events[0].message_id.as_deref(), Some("msg_1"));
        assert_eq!(events[0].usage.as_ref().unwrap().input_tokens, 5);
        assert_eq!(
            events[1].block.as_ref().unwrap().block_type,
            BlockType::Text
        );
        assert_eq!(events[2].text_delta.as_deref(), Some("hel"));
        assert_eq!(events[3].text_delta.as_deref(), Some("lo"));
        assert_eq!(events[4].index, Some(0));
        assert_eq!(events[5].stop_reason.as_deref(), Some("end_turn"));
        assert_eq!(events[5].usage.as_ref().unwrap().output_tokens, 2);
        assert!(events[6].done);
    }

    #[test]
    fn parses_tool_use_json_and_thinking_deltas() {
        let events = parse(concat!(
            "event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"call_1\",\"name\":\"lookup\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"q\\\":\"}}\n\n",
            "event: content_block_delta\ndata: {\"index\":1,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"plan\"}}\n\n",
            "event: content_block_delta\ndata: {\"index\":1,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig\"}}\n\n"
        ));
        assert_eq!(
            events[0].block.as_ref().unwrap().block_type,
            BlockType::ToolUse
        );
        assert_eq!(
            events[0]
                .block
                .as_ref()
                .unwrap()
                .tool_use
                .as_ref()
                .unwrap()
                .id,
            "call_1"
        );
        assert_eq!(events[1].json_delta.as_deref(), Some("{\"q\":"));
        assert_eq!(events[2].thinking_delta.as_deref(), Some("plan"));
        assert_eq!(events[3].signature_delta.as_deref(), Some("sig"));
    }

    #[test]
    fn surfaces_stream_errors() {
        let mut parser = AnthropicStreamParser::new(Cursor::new(
            b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"busy\"}}\n\n".to_vec(),
        ));
        match parser.next_event() {
            Err(AdapterError::Invalid(message)) => assert_eq!(message, "busy"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn stops_cleanly_without_message_stop() {
        let events = parse("event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"x\"}}\n\n");
        assert_eq!(events.len(), 1);
        assert!(!events[0].done);
    }

    #[test]
    fn rejects_malformed_event_json() {
        let mut parser = AnthropicStreamParser::new(Cursor::new(
            b"event: message_start\ndata: {bad}\n\n".to_vec(),
        ));
        assert!(matches!(parser.next_event(), Err(AdapterError::Invalid(_))));
    }
}

/// Maps a parsed Messages event onto the protocol-neutral stream event.
pub fn stream_event(event: &AnthropicStreamEvent) -> Option<gnvipi_protocol::stream::StreamEvent> {
    use gnvipi_protocol::stream::StreamEvent;

    let index = event.index.unwrap_or(0);
    match event.event.as_str() {
        "message_start" => Some(StreamEvent::Start {
            id: event.message_id.clone().unwrap_or_default(),
            model: event.model.clone().unwrap_or_default(),
            usage: event.usage.clone(),
        }),
        "content_block_start" => event.block.clone().map(|block| StreamEvent::BlockStart {
            index,
            block: Box::new(block),
        }),
        "content_block_delta" => {
            if let Some(text) = &event.text_delta {
                Some(StreamEvent::TextDelta {
                    index,
                    text: text.clone(),
                })
            } else if let Some(partial) = &event.json_delta {
                Some(StreamEvent::JsonDelta {
                    index,
                    partial: partial.clone(),
                })
            } else if let Some(text) = &event.thinking_delta {
                Some(StreamEvent::ThinkingDelta {
                    index,
                    text: text.clone(),
                })
            } else {
                event
                    .signature_delta
                    .clone()
                    .map(|signature| StreamEvent::SignatureDelta { index, signature })
            }
        }
        "message_delta" => Some(StreamEvent::Finish {
            stop_reason: event.stop_reason.clone().unwrap_or_default(),
            usage: event.usage.clone(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod stream_event_tests {
    use super::*;
    use gnvipi_protocol::stream::StreamEvent;
    use std::io::Cursor;

    fn parse(raw: &str) -> Vec<AnthropicStreamEvent> {
        let mut parser = AnthropicStreamParser::new(Cursor::new(raw.as_bytes().to_vec()));
        let mut events = Vec::new();
        while let Some(event) = parser.next_event().expect("parse") {
            events.push(event);
        }
        events
    }

    #[test]
    fn maps_text_delta() {
        let events = parse("event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n");
        assert_eq!(
            stream_event(&events[0]),
            Some(StreamEvent::TextDelta {
                index: 0,
                text: "hi".into()
            })
        );
    }

    #[test]
    fn maps_message_start_and_stop() {
        let events = parse(concat!(
            "event: message_start\ndata: {\"message\":{\"id\":\"m1\",\"model\":\"claude\",\"usage\":{\"input_tokens\":2,\"output_tokens\":0}}}\n\n",
            "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n"
        ));
        assert!(matches!(
            stream_event(&events[0]),
            Some(StreamEvent::Start { id, model, .. }) if id == "m1" && model == "claude"
        ));
        assert!(matches!(
            stream_event(&events[1]),
            Some(StreamEvent::Finish { stop_reason, .. }) if stop_reason == "end_turn"
        ));
    }
}
