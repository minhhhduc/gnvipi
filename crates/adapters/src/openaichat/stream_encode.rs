//! Renders IR stream events as Chat Completions SSE frames.

use serde_json::{json, Value};

use gnvipi_protocol::ir::{BlockType, Usage};
use gnvipi_protocol::stream::StreamEvent;
use gnvipi_stream::{format_event, Event};

/// Stateful Chat writer: every chunk repeats the response id/model.
pub struct ChatStreamWriter {
    id: String,
    model: String,
}

impl ChatStreamWriter {
    pub fn new(id: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            model: model.into(),
        }
    }

    pub fn encode(&mut self, event: &StreamEvent) -> Vec<u8> {
        match event {
            StreamEvent::Start { .. } | StreamEvent::BlockStop { .. } => Vec::new(),
            StreamEvent::TextDelta { index, text } => self.chunk(
                json!({"index": index, "delta": {"content": text}}),
                None,
                None,
            ),
            StreamEvent::ThinkingDelta { index, text } => self.chunk(
                json!({"index": index, "delta": {"reasoning_content": text}}),
                None,
                None,
            ),
            StreamEvent::SignatureDelta { .. } => Vec::new(),
            StreamEvent::BlockStart { index, block } => {
                if block.block_type != BlockType::ToolUse {
                    return Vec::new();
                }
                let Some(call) = &block.tool_use else {
                    return Vec::new();
                };
                self.chunk(
                    json!({"index": index, "delta": {"tool_calls": [{
                        "index": index,
                        "id": call.id,
                        "type": "function",
                        "function": {"name": call.name, "arguments": ""}
                    }]}}),
                    None,
                    None,
                )
            }
            StreamEvent::JsonDelta { index, partial } => self.chunk(
                json!({"index": index, "delta": {"tool_calls": [{
                    "index": index,
                    "function": {"arguments": partial}
                }]}}),
                None,
                None,
            ),
            StreamEvent::Finish { stop_reason, usage } => {
                let mut bytes = self.chunk(
                    json!({"index": 0, "delta": {}, "finish_reason": finish_reason(stop_reason)}),
                    usage.as_ref(),
                    usage.as_ref().map(chat_usage),
                );
                bytes.extend_from_slice(b"data: [DONE]\n\n");
                bytes
            }
            StreamEvent::Error { message } => {
                let mut bytes =
                    self.event(json!({"error": {"message": message, "type": "upstream_error"}}));
                bytes.extend_from_slice(b"data: [DONE]\n\n");
                bytes
            }
        }
    }

    fn chunk(&self, choice: Value, usage: Option<&Usage>, usage_json: Option<Value>) -> Vec<u8> {
        let mut chunk = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "model": self.model,
            "choices": [choice],
        });
        if let (Some(usage), Some(usage_json)) = (usage, usage_json) {
            chunk["usage"] = usage_json;
            let _ = usage;
        }
        self.event(chunk)
    }

    fn event(&self, data: Value) -> Vec<u8> {
        format_event(&Event {
            event_type: String::new(),
            data: data.to_string(),
            ..Event::default()
        })
        .into_bytes()
    }
}

fn finish_reason(stop_reason: &str) -> &'static str {
    match stop_reason {
        "max_tokens" | "length" => "length",
        "tool_use" | "tool_calls" => "tool_calls",
        "content_filter" | "refusal" => "content_filter",
        _ => "stop",
    }
}

fn chat_usage(usage: &Usage) -> Value {
    json!({
        "prompt_tokens": usage.input_tokens,
        "completion_tokens": usage.output_tokens,
        "prompt_tokens_details": {"cached_tokens": usage.cache_read_tokens},
        "completion_tokens_details": {"reasoning_tokens": usage.reasoning_tokens},
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openaichat::{stream_event, ChatStreamParser};
    use std::io::Cursor;

    fn round_trip(bytes: Vec<u8>) -> Vec<StreamEvent> {
        let mut parser = ChatStreamParser::new(Cursor::new(bytes));
        let mut out = Vec::new();
        while let Some(event) = parser.next_event().expect("parse") {
            if let Some(mapped) = stream_event(&event) {
                out.push(mapped);
            }
        }
        out
    }

    #[test]
    fn writes_text_deltas_and_finish() {
        let mut writer = ChatStreamWriter::new("c1", "m");
        let mut bytes = writer.encode(&StreamEvent::TextDelta {
            index: 0,
            text: "hi".into(),
        });
        bytes.extend(writer.encode(&StreamEvent::Finish {
            stop_reason: "end_turn".into(),
            usage: Some(Usage {
                input_tokens: 2,
                output_tokens: 1,
                ..Usage::default()
            }),
        }));
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.contains("\"content\":\"hi\""));
        assert!(text.contains("\"finish_reason\":\"stop\""));
        assert!(text.contains("data: [DONE]"));
        let events = round_trip(bytes);
        assert_eq!(
            events[0],
            StreamEvent::TextDelta {
                index: 0,
                text: "hi".into()
            }
        );
        assert!(matches!(events.last(), Some(StreamEvent::Finish { .. })));
    }

    #[test]
    fn writes_tool_call_blocks_and_arguments() {
        let mut writer = ChatStreamWriter::new("c1", "m");
        let mut bytes = writer.encode(&StreamEvent::BlockStart {
            index: 0,
            block: Box::new(gnvipi_protocol::ir::Block::tool_use(
                "call_1", "lookup", None,
            )),
        });
        bytes.extend(writer.encode(&StreamEvent::JsonDelta {
            index: 0,
            partial: "{\"q\":1}".into(),
        }));
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("\"name\":\"lookup\""));
        assert!(text.contains("{\\\"q\\\":1}"));
    }
}
