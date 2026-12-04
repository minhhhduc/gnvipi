//! Renders IR stream events as Anthropic Messages SSE frames.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use gnvipi_protocol::ir::{Block, BlockType, Usage};
use gnvipi_protocol::stream::StreamEvent;
use gnvipi_stream::{format_event, Event};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenKind {
    Text,
    Thinking,
    Tool,
}

/// Stateful Messages writer: emits the message preamble once and closes open
/// content blocks before the terminal events.
pub struct AnthropicStreamWriter {
    id: String,
    model: String,
    started: bool,
    open: BTreeMap<i32, OpenKind>,
}

impl AnthropicStreamWriter {
    pub fn new(id: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            model: model.into(),
            started: false,
            open: BTreeMap::new(),
        }
    }

    pub fn encode(&mut self, event: &StreamEvent) -> Vec<u8> {
        match event {
            StreamEvent::Start { usage, .. } => self.ensure_start(usage.as_ref()),
            StreamEvent::BlockStart { index, block } => {
                let mut bytes = self.ensure_start(None);
                if let Some((kind, payload)) = block_start_json(block) {
                    bytes.extend(self.open_block(*index, kind, payload));
                }
                bytes
            }
            StreamEvent::TextDelta { index, text } => {
                let mut bytes = self.ensure_start(None);
                if self.open.get(index) != Some(&OpenKind::Text) {
                    bytes.extend(self.open_block(
                        *index,
                        OpenKind::Text,
                        json!({"type": "text", "text": ""}),
                    ));
                }
                bytes.extend(self.delta(*index, json!({"type": "text_delta", "text": text})));
                bytes
            }
            StreamEvent::ThinkingDelta { index, text } => {
                let mut bytes = self.ensure_start(None);
                if self.open.get(index) != Some(&OpenKind::Thinking) {
                    bytes.extend(self.open_block(
                        *index,
                        OpenKind::Thinking,
                        json!({"type": "thinking", "thinking": "", "signature": ""}),
                    ));
                }
                bytes.extend(
                    self.delta(*index, json!({"type": "thinking_delta", "thinking": text})),
                );
                bytes
            }
            StreamEvent::SignatureDelta { index, signature } => {
                let mut bytes = self.ensure_start(None);
                if self.open.get(index) != Some(&OpenKind::Thinking) {
                    bytes.extend(self.open_block(
                        *index,
                        OpenKind::Thinking,
                        json!({"type": "thinking", "thinking": "", "signature": ""}),
                    ));
                }
                bytes.extend(self.delta(
                    *index,
                    json!({"type": "signature_delta", "signature": signature}),
                ));
                bytes
            }
            StreamEvent::JsonDelta { index, partial } => {
                let mut bytes = self.ensure_start(None);
                if self.open.get(index) != Some(&OpenKind::Tool) {
                    bytes.extend(self.open_block(
                        *index,
                        OpenKind::Tool,
                        json!({"type": "tool_use", "id": "", "name": "", "input": {}}),
                    ));
                }
                bytes.extend(self.delta(
                    *index,
                    json!({"type": "input_json_delta", "partial_json": partial}),
                ));
                bytes
            }
            StreamEvent::BlockStop { index } => {
                if self.open.remove(index).is_some() {
                    self.event(
                        "content_block_stop",
                        json!({"type": "content_block_stop", "index": index}),
                    )
                } else {
                    Vec::new()
                }
            }
            StreamEvent::Finish {
                stop_reason: reason,
                usage,
            } => {
                let mut bytes = self.ensure_start(usage.as_ref());
                let open: Vec<i32> = self.open.keys().copied().collect();
                for index in open {
                    bytes.extend(self.event(
                        "content_block_stop",
                        json!({"type": "content_block_stop", "index": index}),
                    ));
                }
                self.open.clear();
                let usage = usage.clone().unwrap_or_default();
                bytes.extend(self.event(
                    "message_delta",
                    json!({
                        "type": "message_delta",
                        "delta": {"stop_reason": stop_reason(reason), "stop_sequence": Value::Null},
                        "usage": {
                            "input_tokens": usage.input_tokens,
                            "output_tokens": usage.output_tokens,
                            "cache_read_input_tokens": usage.cache_read_tokens,
                            "cache_creation_input_tokens": usage.cache_write_tokens,
                        },
                    }),
                ));
                bytes.extend(self.event("message_stop", json!({"type": "message_stop"})));
                bytes
            }
            StreamEvent::Error { message } => self.event(
                "error",
                json!({"type": "error", "error": {"type": "upstream_error", "message": message}}),
            ),
        }
    }

    fn ensure_start(&mut self, usage: Option<&Usage>) -> Vec<u8> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        let usage = usage.cloned().unwrap_or_default();
        self.event(
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": self.id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.model,
                    "content": [],
                    "stop_reason": Value::Null,
                    "usage": {"input_tokens": usage.input_tokens, "output_tokens": 0},
                }
            }),
        )
    }

    fn open_block(&mut self, index: i32, kind: OpenKind, block: Value) -> Vec<u8> {
        self.open.insert(index, kind);
        self.event(
            "content_block_start",
            json!({"type": "content_block_start", "index": index, "content_block": block}),
        )
    }

    fn delta(&self, index: i32, delta: Value) -> Vec<u8> {
        self.event(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": delta}),
        )
    }

    fn event(&self, name: &str, data: Value) -> Vec<u8> {
        format_event(&Event {
            event_type: name.to_owned(),
            data: data.to_string(),
            ..Event::default()
        })
        .into_bytes()
    }
}

fn block_start_json(block: &Block) -> Option<(OpenKind, Value)> {
    match block.block_type {
        BlockType::Text => Some((OpenKind::Text, json!({"type": "text", "text": ""}))),
        BlockType::Reasoning => Some((
            OpenKind::Thinking,
            json!({"type": "thinking", "thinking": "", "signature": ""}),
        )),
        BlockType::ToolUse => {
            let call = block.tool_use.as_ref()?;
            Some((
                OpenKind::Tool,
                json!({"type": "tool_use", "id": call.id, "name": call.name, "input": {}}),
            ))
        }
        _ => None,
    }
}

fn stop_reason(reason: &str) -> &'static str {
    match reason {
        "stop" | "end_turn" | "completed" | "" => "end_turn",
        "length" | "max_tokens" => "max_tokens",
        "tool_calls" | "tool_use" => "tool_use",
        "content_filter" => "refusal",
        _ => "end_turn",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anthropic::{stream_event, AnthropicStreamParser};
    use std::io::Cursor;

    fn round_trip(bytes: Vec<u8>) -> Vec<StreamEvent> {
        let mut parser = AnthropicStreamParser::new(Cursor::new(bytes));
        let mut out = Vec::new();
        while let Some(event) = parser.next_event().expect("parse") {
            if let Some(mapped) = stream_event(&event) {
                out.push(mapped);
            }
        }
        out
    }

    #[test]
    fn writes_start_text_deltas_and_stop() {
        let mut writer = AnthropicStreamWriter::new("msg_1", "claude");
        let mut bytes = writer.encode(&StreamEvent::Start {
            id: "msg_1".into(),
            model: "claude".into(),
            usage: Some(Usage {
                input_tokens: 3,
                ..Usage::default()
            }),
        });
        bytes.extend(writer.encode(&StreamEvent::TextDelta {
            index: 0,
            text: "hi".into(),
        }));
        bytes.extend(writer.encode(&StreamEvent::Finish {
            stop_reason: "end_turn".into(),
            usage: Some(Usage {
                input_tokens: 3,
                output_tokens: 1,
                ..Usage::default()
            }),
        }));
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.contains("event: message_start"));
        assert!(text.contains("\"text\":\"hi\""));
        assert!(text.contains("event: message_stop"));
        let events = round_trip(bytes);
        assert!(matches!(
            events.iter().find(|e| matches!(e, StreamEvent::TextDelta { .. })),
            Some(StreamEvent::TextDelta { text, .. }) if text == "hi"
        ));
        assert!(events.iter().any(
            |e| matches!(e, StreamEvent::Finish { stop_reason, .. } if stop_reason == "end_turn")
        ));
    }

    #[test]
    fn closes_tool_blocks_before_finish() {
        let mut writer = AnthropicStreamWriter::new("msg_1", "claude");
        let mut bytes = writer.encode(&StreamEvent::BlockStart {
            index: 0,
            block: Box::new(Block::tool_use("call_1", "lookup", None)),
        });
        bytes.extend(writer.encode(&StreamEvent::JsonDelta {
            index: 0,
            partial: "{\"q\":1}".into(),
        }));
        bytes.extend(writer.encode(&StreamEvent::Finish {
            stop_reason: "tool_calls".into(),
            usage: None,
        }));
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("content_block_stop"));
        assert!(text.contains("\"stop_reason\":\"tool_use\""));
    }
}
