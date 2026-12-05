//! OpenAI Chat Completions SSE streaming parser: chunk deltas → events.

use std::io::BufRead;

use serde_json::Value;

use gnvipi_protocol::ir::Usage;
use gnvipi_stream::EventReader;

use super::inbound::{parse_usage, AdapterError};

/// One tool-call fragment inside a stream delta.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolCallDelta {
    pub index: i32,
    pub id: Option<String>,
    pub name: Option<String>,
    pub arguments: Option<String>,
}

/// One parsed stream chunk. `done` is the terminal `[DONE]` marker; `usage`
/// is present when the upstream reports usage (stream_options.include_usage).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatStreamEvent {
    pub id: String,
    pub model: String,
    pub content: Option<String>,
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCallDelta>,
    pub finish_reason: Option<String>,
    pub usage: Option<Usage>,
    pub done: bool,
}

/// Parses a Chat Completions SSE stream into [`ChatStreamEvent`]s.
pub struct ChatStreamParser<R: BufRead> {
    reader: EventReader<R>,
    finished: bool,
}

impl<R: BufRead> ChatStreamParser<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader: EventReader::new(reader),
            finished: false,
        }
    }

    /// Returns the next event, or `None` once the stream ends (with or without
    /// an explicit `[DONE]`).
    pub fn next_event(&mut self) -> Result<Option<ChatStreamEvent>, AdapterError> {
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
                    return Err(AdapterError::Invalid(format!("stream read failed: {err}")));
                }
            };
            let data = event.data.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                self.finished = true;
                return Ok(Some(ChatStreamEvent {
                    done: true,
                    ..ChatStreamEvent::default()
                }));
            }
            let chunk: Value = match serde_json::from_str(data) {
                Ok(chunk) => chunk,
                Err(err) => {
                    self.finished = true;
                    return Err(AdapterError::Invalid(format!(
                        "stream chunk is not JSON: {err}"
                    )));
                }
            };
            if let Some(error) = chunk.get("error") {
                self.finished = true;
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("upstream stream error");
                return Err(AdapterError::Invalid(message.to_owned()));
            }

            let mut parsed = ChatStreamEvent {
                id: chunk
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                model: chunk
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                usage: chunk.get("usage").map(|_| parse_usage(chunk.get("usage"))),
                ..ChatStreamEvent::default()
            };
            if let Some(choice) = chunk
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|choices| choices.first())
            {
                if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                    if !reason.is_empty() {
                        parsed.finish_reason = Some(reason.to_owned());
                    }
                }
                if let Some(delta) = choice.get("delta") {
                    if let Some(content) = delta.get("content").and_then(Value::as_str) {
                        if !content.is_empty() {
                            parsed.content = Some(content.to_owned());
                        }
                    }
                    if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str)
                    {
                        if !reasoning.is_empty() {
                            parsed.reasoning = Some(reasoning.to_owned());
                        }
                    }
                    if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                        for call in calls {
                            let function = call.get("function");
                            parsed.tool_calls.push(ToolCallDelta {
                                index: call.get("index").and_then(Value::as_i64).unwrap_or(0)
                                    as i32,
                                id: call.get("id").and_then(Value::as_str).map(str::to_owned),
                                name: function
                                    .and_then(|f| f.get("name"))
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                                arguments: function
                                    .and_then(|f| f.get("arguments"))
                                    .and_then(Value::as_str)
                                    .map(str::to_owned),
                            });
                        }
                    }
                }
            }
            return Ok(Some(parsed));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn parse(raw: &str) -> Vec<ChatStreamEvent> {
        let mut parser = ChatStreamParser::new(Cursor::new(raw.as_bytes().to_vec()));
        let mut events = Vec::new();
        while let Some(event) = parser.next_event().expect("parse") {
            events.push(event);
        }
        events
    }

    #[test]
    fn parses_text_reasoning_and_terminator() {
        let events = parse(concat!(
            "data: {\"id\":\"c1\",\"model\":\"m\",\"choices\":[{\"delta\":{\"content\":\"hel\",\"reasoning_content\":\"why\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        ));
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].id, "c1");
        assert_eq!(events[0].model, "m");
        assert_eq!(events[0].content.as_deref(), Some("hel"));
        assert_eq!(events[0].reasoning.as_deref(), Some("why"));
        assert_eq!(events[1].content.as_deref(), Some("lo"));
        assert_eq!(events[1].finish_reason.as_deref(), Some("stop"));
        assert!(events[2].done);
    }

    #[test]
    fn assembles_tool_call_fragments_in_order() {
        let events = parse(concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{\\\"q\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]}}]}\n\n",
            "data: [DONE]\n\n"
        ));
        assert_eq!(events[0].tool_calls[0].id.as_deref(), Some("call_1"));
        assert_eq!(events[0].tool_calls[0].name.as_deref(), Some("lookup"));
        assert_eq!(
            events[0].tool_calls[0].arguments.as_deref(),
            Some("{\"q\":")
        );
        assert_eq!(events[1].tool_calls[0].arguments.as_deref(), Some("1}"));
    }

    #[test]
    fn carries_usage_when_the_upstream_sends_it() {
        let events = parse(
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n",
        );
        let usage = events[0].usage.as_ref().expect("usage");
        assert_eq!(usage.input_tokens, 3);
        assert_eq!(usage.output_tokens, 2);
    }

    #[test]
    fn errors_on_malformed_or_error_chunks() {
        let mut parser = ChatStreamParser::new(Cursor::new(b"data: {not json}\n\n".to_vec()));
        assert!(matches!(parser.next_event(), Err(AdapterError::Invalid(_))));

        let mut parser = ChatStreamParser::new(Cursor::new(
            b"data: {\"error\":{\"message\":\"boom\"}}\n\n".to_vec(),
        ));
        match parser.next_event() {
            Err(AdapterError::Invalid(message)) => assert_eq!(message, "boom"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn stops_cleanly_without_a_done_marker() {
        let events = parse("data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n");
        assert_eq!(events.len(), 1);
        assert!(!events[0].done);
    }
}

/// Maps a parsed Chat chunk onto the protocol-neutral stream event.
pub fn stream_event(event: &ChatStreamEvent) -> Option<gnvipi_protocol::stream::StreamEvent> {
    use gnvipi_protocol::ir::Block;
    use gnvipi_protocol::stream::StreamEvent;

    if let Some(content) = &event.content {
        return Some(StreamEvent::TextDelta {
            index: 0,
            text: content.clone(),
        });
    }
    if let Some(reasoning) = &event.reasoning {
        return Some(StreamEvent::ThinkingDelta {
            index: 0,
            text: reasoning.clone(),
        });
    }
    if let Some(call) = event.tool_calls.first() {
        if let (Some(id), Some(name)) = (&call.id, &call.name) {
            return Some(StreamEvent::BlockStart {
                index: call.index,
                block: Box::new(Block::tool_use(id.clone(), name.clone(), None)),
            });
        }
        if let Some(arguments) = &call.arguments {
            return Some(StreamEvent::JsonDelta {
                index: call.index,
                partial: arguments.clone(),
            });
        }
    }
    if let Some(reason) = &event.finish_reason {
        return Some(StreamEvent::Finish {
            stop_reason: reason.clone(),
            usage: event.usage.clone(),
        });
    }
    if event.done {
        return Some(StreamEvent::Finish {
            stop_reason: String::new(),
            usage: event.usage.clone(),
        });
    }
    if !event.id.is_empty() || !event.model.is_empty() {
        return Some(StreamEvent::Start {
            id: event.id.clone(),
            model: event.model.clone(),
            usage: event.usage.clone(),
        });
    }
    None
}

#[cfg(test)]
mod stream_event_tests {
    use super::*;
    use gnvipi_protocol::stream::StreamEvent;
    use std::io::Cursor;

    #[test]
    fn maps_content_delta() {
        let mut parser = ChatStreamParser::new(Cursor::new(
            b"data: {\"id\":\"c1\",\"model\":\"m\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n".to_vec(),
        ));
        let event = parser.next_event().unwrap().unwrap();
        assert_eq!(
            stream_event(&event),
            Some(StreamEvent::TextDelta {
                index: 0,
                text: "hi".into()
            })
        );
    }

    #[test]
    fn maps_finish_reason() {
        let mut parser = ChatStreamParser::new(Cursor::new(
            b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n".to_vec(),
        ));
        let event = parser.next_event().unwrap().unwrap();
        assert!(matches!(
            stream_event(&event),
            Some(StreamEvent::Finish { stop_reason, .. }) if stop_reason == "tool_calls"
        ));
    }
}
