//! OpenAI Responses SSE stream parser.

use std::io::BufRead;

use serde_json::Value;

use gnvipi_protocol::ir::{Block, Usage};
use gnvipi_stream::EventReader;

use crate::error::invalid;
pub use crate::error::AdapterError;

use super::decode::decode_output_item;
use super::response::{parse_usage, stop_reason};

/// One parsed Responses stream event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResponsesStreamEvent {
    pub event: String,
    pub response_id: Option<String>,
    pub model: Option<String>,
    pub index: Option<i32>,
    pub block: Option<Block>,
    pub text_delta: Option<String>,
    pub json_delta: Option<String>,
    pub thinking_delta: Option<String>,
    pub stop_reason: Option<String>,
    pub usage: Option<Usage>,
    pub error: Option<String>,
    pub done: bool,
}

impl ResponsesStreamEvent {
    pub fn failed(&self) -> bool {
        self.error.is_some()
    }
}

/// Parses a Responses SSE stream into [`ResponsesStreamEvent`]s.
pub struct ResponsesStreamParser<R: BufRead> {
    reader: EventReader<R>,
    finished: bool,
}

impl<R: BufRead> ResponsesStreamParser<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader: EventReader::new(reader),
            finished: false,
        }
    }

    pub fn next_event(&mut self) -> Result<Option<ResponsesStreamEvent>, AdapterError> {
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
            if data.is_empty() || name == "ping" {
                continue;
            }
            if data == "[DONE]" {
                self.finished = true;
                return Ok(Some(ResponsesStreamEvent {
                    event: name,
                    done: true,
                    ..ResponsesStreamEvent::default()
                }));
            }
            if name == "error" {
                self.finished = true;
                let message = serde_json::from_str::<Value>(data)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("message")
                            .or_else(|| value.get("error").and_then(|e| e.get("message")))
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
            let mut parsed = ResponsesStreamEvent {
                event: name.clone(),
                ..ResponsesStreamEvent::default()
            };
            let response = value.get("response");
            if let Some(id) = response.and_then(|r| r.get("id")).and_then(Value::as_str) {
                parsed.response_id = Some(id.to_owned());
            }
            if let Some(model) = response
                .and_then(|r| r.get("model"))
                .and_then(Value::as_str)
            {
                parsed.model = Some(model.to_owned());
            }
            match name.as_str() {
                "response.created" | "response.in_progress" => {}
                "response.output_item.added" => {
                    parsed.index = value
                        .get("output_index")
                        .and_then(Value::as_i64)
                        .map(|i| i as i32);
                    if let Some(item) = value.get("item") {
                        parsed.block = decode_output_item(item)?.into_iter().next();
                    }
                }
                "response.content_part.added" => {
                    parsed.index = value
                        .get("output_index")
                        .and_then(Value::as_i64)
                        .map(|i| i as i32);
                }
                "response.output_text.delta" => {
                    parsed.text_delta = value
                        .get("delta")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                "response.output_text.done" => {
                    parsed.text_delta =
                        value.get("text").and_then(Value::as_str).map(str::to_owned);
                }
                "response.function_call_arguments.delta" => {
                    parsed.json_delta = value
                        .get("delta")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                "response.function_call_arguments.done" => {
                    parsed.json_delta = value
                        .get("arguments")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                "response.reasoning_summary_text.delta" => {
                    parsed.thinking_delta = value
                        .get("delta")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                "response.reasoning_summary_text.done" => {
                    parsed.thinking_delta =
                        value.get("text").and_then(Value::as_str).map(str::to_owned);
                }
                "response.output_item.done" => {
                    parsed.index = value
                        .get("output_index")
                        .and_then(Value::as_i64)
                        .map(|i| i as i32);
                    if let Some(item) = value.get("item") {
                        parsed.block = decode_output_item(item)?.into_iter().next();
                    }
                }
                "response.completed" | "response.incomplete" => {
                    parsed.done = true;
                    if let Some(response) = response {
                        parsed.stop_reason = Some(stop_reason(response));
                        parsed.usage = Some(parse_usage(response.get("usage")));
                    }
                }
                "response.failed" => {
                    parsed.done = true;
                    parsed.error = response
                        .and_then(|r| r.get("error"))
                        .and_then(|error| error.get("message"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| Some("response failed".to_owned()));
                }
                _ => continue,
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

    fn parse(raw: &str) -> Vec<ResponsesStreamEvent> {
        let mut parser = ResponsesStreamParser::new(Cursor::new(raw.as_bytes().to_vec()));
        let mut events = Vec::new();
        while let Some(event) = parser.next_event().expect("parse") {
            events.push(event);
        }
        events
    }

    #[test]
    fn parses_text_lifecycle_and_usage() {
        let events = parse(concat!(
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\",\"status\":\"in_progress\"}}\n\n",
            "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello\"}]}}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"hel\"}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"lo\"}\n\n",
            "event: response.output_text.done\ndata: {\"type\":\"response.output_text.done\",\"output_index\":0,\"text\":\"hello\"}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\",\"status\":\"completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}}\n\n"
        ));
        assert_eq!(events.len(), 6);
        assert_eq!(events[0].response_id.as_deref(), Some("resp_1"));
        assert_eq!(
            events[1].block.as_ref().unwrap().block_type,
            BlockType::Text
        );
        assert_eq!(events[1].block.as_ref().unwrap().text, "hello");
        assert_eq!(events[2].text_delta.as_deref(), Some("hel"));
        assert_eq!(events[3].text_delta.as_deref(), Some("lo"));
        assert_eq!(events[4].text_delta.as_deref(), Some("hello"));
        assert_eq!(events[5].stop_reason.as_deref(), Some("completed"));
        assert_eq!(events[5].usage.as_ref().unwrap().input_tokens, 3);
        assert!(events[5].done);
        assert_eq!(events[5].response_id.as_deref(), Some("resp_1"));
    }

    #[test]
    fn parses_function_arguments_and_reasoning() {
        let events = parse(concat!(
            "event: response.output_item.added\ndata: {\"output_index\":1,\"item\":{\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"lookup\",\"arguments\":\"\"}}\n\n",
            "event: response.function_call_arguments.delta\ndata: {\"output_index\":1,\"delta\":\"{\\\"q\\\":\"}\n\n",
            "event: response.function_call_arguments.done\ndata: {\"output_index\":1,\"arguments\":\"{\\\"q\\\":1}\"}\n\n",
            "event: response.reasoning_summary_text.delta\ndata: {\"output_index\":0,\"delta\":\"plan\"}\n\n",
            "event: response.reasoning_summary_text.done\ndata: {\"output_index\":0,\"text\":\"plan done\"}\n\n"
        ));
        let block = events[0].block.as_ref().unwrap();
        assert_eq!(block.block_type, BlockType::ToolUse);
        assert_eq!(block.tool_use.as_ref().unwrap().id, "call_1");
        assert_eq!(events[1].json_delta.as_deref(), Some("{\"q\":"));
        assert_eq!(events[2].json_delta.as_deref(), Some("{\"q\":1}"));
        assert_eq!(events[3].thinking_delta.as_deref(), Some("plan"));
        assert_eq!(events[4].thinking_delta.as_deref(), Some("plan done"));
    }

    #[test]
    fn reports_failed_responses_and_error_events() {
        let events = parse("event: response.failed\ndata: {\"response\":{\"id\":\"resp_2\",\"status\":\"failed\",\"error\":{\"message\":\"boom\"}}}\n\n");
        assert_eq!(events[0].error.as_deref(), Some("boom"));
        assert!(events[0].failed());
        assert!(events[0].done);

        let mut parser = ResponsesStreamParser::new(Cursor::new(
            b"event: error\ndata: {\"type\":\"error\",\"message\":\"upstream down\"}\n\n".to_vec(),
        ));
        match parser.next_event() {
            Err(AdapterError::Invalid(message)) => assert_eq!(message, "upstream down"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn skips_unknown_events_and_stops_cleanly() {
        let events = parse(concat!(
            "event: response.some_future_event\ndata: {\"x\":1}\n\n",
            "event: response.output_text.delta\ndata: {\"delta\":\"x\"}\n\n"
        ));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].text_delta.as_deref(), Some("x"));
        assert!(!events[0].done);
    }

    #[test]
    fn honors_done_marker() {
        let events = parse("event: message\ndata: [DONE]\n\n");
        assert_eq!(events.len(), 1);
        assert!(events[0].done);
    }
}

/// Maps a parsed Responses event onto the protocol-neutral stream event.
pub fn stream_event(event: &ResponsesStreamEvent) -> Option<gnvipi_protocol::stream::StreamEvent> {
    use gnvipi_protocol::stream::StreamEvent;

    let index = event.index.unwrap_or(0);
    match event.event.as_str() {
        "response.created" | "response.in_progress" => Some(StreamEvent::Start {
            id: event.response_id.clone().unwrap_or_default(),
            model: event.model.clone().unwrap_or_default(),
            usage: event.usage.clone(),
        }),
        "response.output_item.added" | "response.output_item.done" => {
            event.block.clone().map(|block| StreamEvent::BlockStart {
                index,
                block: Box::new(block),
            })
        }
        "response.output_text.delta" => event
            .text_delta
            .clone()
            .map(|text| StreamEvent::TextDelta { index, text }),
        "response.function_call_arguments.delta" => event
            .json_delta
            .clone()
            .map(|partial| StreamEvent::JsonDelta { index, partial }),
        "response.reasoning_summary_text.delta" => event
            .thinking_delta
            .clone()
            .map(|text| StreamEvent::ThinkingDelta { index, text }),
        "response.completed" | "response.incomplete" => Some(StreamEvent::Finish {
            stop_reason: event.stop_reason.clone().unwrap_or_default(),
            usage: event.usage.clone(),
        }),
        "response.failed" => Some(StreamEvent::Error {
            message: event
                .error
                .clone()
                .unwrap_or_else(|| "response failed".to_owned()),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod stream_event_tests {
    use super::*;
    use gnvipi_protocol::stream::StreamEvent;
    use std::io::Cursor;

    fn parse(raw: &str) -> Vec<ResponsesStreamEvent> {
        let mut parser = ResponsesStreamParser::new(Cursor::new(raw.as_bytes().to_vec()));
        let mut events = Vec::new();
        while let Some(event) = parser.next_event().expect("parse") {
            events.push(event);
        }
        events
    }

    #[test]
    fn maps_text_delta() {
        let events = parse("event: response.output_text.delta\ndata: {\"delta\":\"hi\"}\n\n");
        assert_eq!(
            stream_event(&events[0]),
            Some(StreamEvent::TextDelta {
                index: 0,
                text: "hi".into()
            })
        );
    }

    #[test]
    fn maps_completed_to_finish() {
        let events = parse("event: response.completed\ndata: {\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}}\n\n");
        assert!(matches!(
            stream_event(&events[0]),
            Some(StreamEvent::Finish { stop_reason, .. }) if stop_reason == "completed"
        ));
    }
}
