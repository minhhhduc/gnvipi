//! Renders IR stream events as OpenAI Responses SSE frames.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use gnvipi_protocol::ir::{Block, BlockType};
use gnvipi_protocol::stream::StreamEvent;
use gnvipi_stream::{format_event, Event};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    Message,
    FunctionCall,
    Reasoning,
}

/// Stateful Responses writer: emits `response.created` once and tracks which
/// output items are open so `output_item.done` closes them in order.
pub struct ResponsesStreamWriter {
    id: String,
    model: String,
    started: bool,
    open: BTreeMap<i32, ItemKind>,
}

impl ResponsesStreamWriter {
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
            StreamEvent::Start { .. } => self.ensure_created(),
            StreamEvent::BlockStart { index, block } => {
                let mut bytes = self.ensure_created();
                if let Some((kind, item)) = item_for(block) {
                    bytes.extend(self.open_item(*index, kind, item));
                }
                bytes
            }
            StreamEvent::TextDelta { index, text } => {
                let mut bytes = self.ensure_created();
                if self.open.get(index) != Some(&ItemKind::Message) {
                    bytes.extend(self.open_item(
                        *index,
                        ItemKind::Message,
                        json!({"type": "message", "role": "assistant", "content": []}),
                    ));
                }
                bytes.extend(self.event(
                    "response.output_text.delta",
                    json!({
                        "type": "response.output_text.delta",
                        "output_index": index,
                        "content_index": 0,
                        "delta": text,
                    }),
                ));
                bytes
            }
            StreamEvent::JsonDelta { index, partial } => {
                let mut bytes = self.ensure_created();
                if self.open.get(index) != Some(&ItemKind::FunctionCall) {
                    bytes.extend(self.open_item(
                        *index,
                        ItemKind::FunctionCall,
                        json!({"type": "function_call", "call_id": "", "name": "", "arguments": ""}),
                    ));
                }
                bytes.extend(self.event(
                    "response.function_call_arguments.delta",
                    json!({
                        "type": "response.function_call_arguments.delta",
                        "output_index": index,
                        "delta": partial,
                    }),
                ));
                bytes
            }
            StreamEvent::ThinkingDelta { index, text } => {
                let mut bytes = self.ensure_created();
                if self.open.get(index) != Some(&ItemKind::Reasoning) {
                    bytes.extend(self.open_item(
                        *index,
                        ItemKind::Reasoning,
                        json!({"type": "reasoning", "summary": []}),
                    ));
                }
                bytes.extend(self.event(
                    "response.reasoning_summary_text.delta",
                    json!({
                        "type": "response.reasoning_summary_text.delta",
                        "output_index": index,
                        "summary_index": 0,
                        "delta": text,
                    }),
                ));
                bytes
            }
            StreamEvent::SignatureDelta { .. } => Vec::new(),
            StreamEvent::BlockStop { index } => match self.open.remove(index) {
                Some(kind) => {
                    let item = match kind {
                        ItemKind::Message => {
                            json!({"type": "message", "role": "assistant", "content": []})
                        }
                        ItemKind::FunctionCall => {
                            json!({"type": "function_call", "call_id": "", "name": "", "arguments": ""})
                        }
                        ItemKind::Reasoning => json!({"type": "reasoning", "summary": []}),
                    };
                    self.event(
                        "response.output_item.done",
                        json!({"type": "response.output_item.done", "output_index": index, "item": item}),
                    )
                }
                None => Vec::new(),
            },
            StreamEvent::Finish {
                stop_reason: reason,
                usage,
            } => {
                let mut bytes = self.ensure_created();
                let open: Vec<i32> = self.open.keys().copied().collect();
                for index in open {
                    bytes.extend(self.encode(&StreamEvent::BlockStop { index }));
                }
                let (status, incomplete) = status_for(reason);
                let usage = usage.clone().unwrap_or_default();
                let name = if status == "incomplete" {
                    "response.incomplete"
                } else {
                    "response.completed"
                };
                let mut response = json!({
                    "id": self.id,
                    "object": "response",
                    "status": status,
                    "model": self.model,
                    "output": [],
                    "usage": {
                        "input_tokens": usage.input_tokens,
                        "output_tokens": usage.output_tokens,
                        "input_tokens_details": {"cached_tokens": usage.cache_read_tokens},
                        "output_tokens_details": {"reasoning_tokens": usage.reasoning_tokens},
                    },
                });
                if let Some(reason) = incomplete {
                    response["incomplete_details"] = json!({"reason": reason});
                }
                bytes.extend(self.event(name, json!({"type": name, "response": response})));
                bytes
            }
            StreamEvent::Error { message } => self.event(
                "response.failed",
                json!({
                    "type": "response.failed",
                    "response": {
                        "id": self.id,
                        "status": "failed",
                        "error": {"message": message}
                    }
                }),
            ),
        }
    }

    fn ensure_created(&mut self) -> Vec<u8> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        self.event(
            "response.created",
            json!({
                "type": "response.created",
                "response": {
                    "id": self.id,
                    "object": "response",
                    "status": "in_progress",
                    "model": self.model,
                    "output": [],
                }
            }),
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

    fn open_item(&mut self, index: i32, kind: ItemKind, item: Value) -> Vec<u8> {
        self.open.insert(index, kind);
        self.event(
            "response.output_item.added",
            json!({"type": "response.output_item.added", "output_index": index, "item": item}),
        )
    }
}

fn item_for(block: &Block) -> Option<(ItemKind, Value)> {
    match block.block_type {
        BlockType::Text => Some((
            ItemKind::Message,
            json!({"type": "message", "role": "assistant", "content": []}),
        )),
        BlockType::ToolUse => {
            let call = block.tool_use.as_ref()?;
            Some((
                ItemKind::FunctionCall,
                json!({"type": "function_call", "call_id": call.id, "name": call.name, "arguments": ""}),
            ))
        }
        BlockType::Reasoning => Some((
            ItemKind::Reasoning,
            json!({"type": "reasoning", "summary": []}),
        )),
        _ => None,
    }
}

fn status_for(stop_reason: &str) -> (&'static str, Option<&'static str>) {
    match stop_reason {
        "max_tokens" | "length" => ("incomplete", Some("max_output_tokens")),
        _ => ("completed", None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::responses::{stream_event, ResponsesStreamParser};
    use gnvipi_protocol::ir::Usage;
    use std::io::Cursor;

    fn round_trip(bytes: Vec<u8>) -> Vec<StreamEvent> {
        let mut parser = ResponsesStreamParser::new(Cursor::new(bytes));
        let mut out = Vec::new();
        while let Some(event) = parser.next_event().expect("parse") {
            if let Some(mapped) = stream_event(&event) {
                out.push(mapped);
            }
        }
        out
    }

    #[test]
    fn writes_created_text_and_completion() {
        let mut writer = ResponsesStreamWriter::new("resp_1", "gpt-5");
        let mut bytes = writer.encode(&StreamEvent::Start {
            id: "resp_1".into(),
            model: "gpt-5".into(),
            usage: None,
        });
        bytes.extend(writer.encode(&StreamEvent::TextDelta {
            index: 0,
            text: "hi".into(),
        }));
        bytes.extend(writer.encode(&StreamEvent::Finish {
            stop_reason: "end_turn".into(),
            usage: Some(Usage {
                input_tokens: 2,
                output_tokens: 1,
                ..Usage::default()
            }),
        }));
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.contains("event: response.created"));
        assert!(text.contains("response.output_text.delta"));
        assert!(text.contains("event: response.completed"));
        let events = round_trip(bytes);
        assert!(matches!(
            events.iter().find(|e| matches!(e, StreamEvent::TextDelta { .. })),
            Some(StreamEvent::TextDelta { text, .. }) if text == "hi"
        ));
        assert!(events.iter().any(
            |e| matches!(e, StreamEvent::Finish { stop_reason, .. } if stop_reason == "completed")
        ));
    }

    #[test]
    fn marks_length_as_incomplete() {
        let mut writer = ResponsesStreamWriter::new("resp_1", "gpt-5");
        let bytes = writer.encode(&StreamEvent::Finish {
            stop_reason: "max_tokens".into(),
            usage: None,
        });
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("\"status\":\"incomplete\""));
        assert!(text.contains("max_output_tokens"));
    }
}
