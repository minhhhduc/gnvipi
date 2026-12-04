//! Cross-protocol SSE relay.

use std::io::BufRead;

use gnvipi_protocol::ir::Protocol;
use gnvipi_protocol::stream::StreamEvent;

#[derive(Debug)]
pub enum StreamError {
    Parse(String),
    Upstream(String),
}

impl std::fmt::Display for StreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(message) => write!(f, "stream parse: {message}"),
            Self::Upstream(message) => write!(f, "stream upstream: {message}"),
        }
    }
}

impl std::error::Error for StreamError {}

enum SourceParser<R: BufRead> {
    Chat(gnvipi_adapters::openaichat::ChatStreamParser<R>),
    Anthropic(gnvipi_adapters::anthropic::AnthropicStreamParser<R>),
    Responses(gnvipi_adapters::responses::ResponsesStreamParser<R>),
}

impl<R: BufRead> SourceParser<R> {
    fn new(protocol: Protocol, reader: R) -> Self {
        match protocol {
            Protocol::OpenAIChat => {
                Self::Chat(gnvipi_adapters::openaichat::ChatStreamParser::new(reader))
            }
            Protocol::AnthropicMessages => Self::Anthropic(
                gnvipi_adapters::anthropic::AnthropicStreamParser::new(reader),
            ),
            Protocol::OpenAIResponses => Self::Responses(
                gnvipi_adapters::responses::ResponsesStreamParser::new(reader),
            ),
        }
    }

    fn next(&mut self) -> Result<Option<StreamEvent>, StreamError> {
        loop {
            let (parsed, mapped) = match self {
                Self::Chat(parser) => {
                    let event = parser
                        .next_event()
                        .map_err(|error| StreamError::Parse(error.to_string()))?;
                    let mapped = event
                        .as_ref()
                        .and_then(gnvipi_adapters::openaichat::stream_event);
                    (event.is_some(), mapped)
                }
                Self::Anthropic(parser) => {
                    let event = parser
                        .next_event()
                        .map_err(|error| StreamError::Parse(error.to_string()))?;
                    let mapped = event
                        .as_ref()
                        .and_then(gnvipi_adapters::anthropic::stream_event);
                    (event.is_some(), mapped)
                }
                Self::Responses(parser) => {
                    let event = parser
                        .next_event()
                        .map_err(|error| StreamError::Parse(error.to_string()))?;
                    let mapped = event
                        .as_ref()
                        .and_then(gnvipi_adapters::responses::stream_event);
                    (event.is_some(), mapped)
                }
            };
            if let Some(event) = mapped {
                return Ok(Some(event));
            }
            if !parsed {
                return Ok(None);
            }
        }
    }
}

enum TargetWriter {
    Chat(gnvipi_adapters::openaichat::ChatStreamWriter),
    Anthropic(gnvipi_adapters::anthropic::AnthropicStreamWriter),
    Responses(gnvipi_adapters::responses::ResponsesStreamWriter),
}

impl TargetWriter {
    fn new(protocol: Protocol, id: &str, model: &str) -> Self {
        match protocol {
            Protocol::OpenAIChat => Self::Chat(gnvipi_adapters::openaichat::ChatStreamWriter::new(
                id, model,
            )),
            Protocol::AnthropicMessages => Self::Anthropic(
                gnvipi_adapters::anthropic::AnthropicStreamWriter::new(id, model),
            ),
            Protocol::OpenAIResponses => Self::Responses(
                gnvipi_adapters::responses::ResponsesStreamWriter::new(id, model),
            ),
        }
    }

    fn encode(&mut self, event: &StreamEvent) -> Vec<u8> {
        match self {
            Self::Chat(writer) => writer.encode(event),
            Self::Anthropic(writer) => writer.encode(event),
            Self::Responses(writer) => writer.encode(event),
        }
    }
}

pub struct StreamTranslator<R: BufRead> {
    parser: SourceParser<R>,
    target: Protocol,
    writer: Option<TargetWriter>,
    committed: bool,
}

impl<R: BufRead> StreamTranslator<R> {
    pub fn new(source: Protocol, target: Protocol, reader: R) -> Self {
        Self {
            parser: SourceParser::new(source, reader),
            target,
            writer: None,
            committed: false,
        }
    }

    pub fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, StreamError> {
        loop {
            let Some(event) = self.parser.next()? else {
                return Ok(None);
            };
            if self.writer.is_none() {
                let (mut id, mut model) = match &event {
                    StreamEvent::Start { id, model, .. } => (id.clone(), model.clone()),
                    _ => (String::new(), String::new()),
                };
                if id.is_empty() {
                    id = "translated".to_owned();
                }
                if model.is_empty() {
                    model = "translated".to_owned();
                }
                self.writer = Some(TargetWriter::new(self.target, &id, &model));
            }
            let bytes = self
                .writer
                .as_mut()
                .expect("writer initialised")
                .encode(&event);
            if !bytes.is_empty() {
                self.committed = true;
                return Ok(Some(bytes));
            }
        }
    }

    pub fn committed(&self) -> bool {
        self.committed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn translates_anthropic_text_stream_to_chat_chunks() {
        let input = concat!(
            "event: message_start\ndata: {\"message\":{\"id\":\"m\",\"model\":\"x\",\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
            "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\ndata: {}\n\n"
        );
        let mut translator = StreamTranslator::new(
            Protocol::AnthropicMessages,
            Protocol::OpenAIChat,
            Cursor::new(input),
        );
        let mut out = String::new();
        while let Some(chunk) = translator.next_chunk().unwrap() {
            out.push_str(&String::from_utf8(chunk).unwrap());
        }
        assert!(out.contains("\"content\":\"hi\""), "{out}");
        assert!(out.contains("data: [DONE]"), "{out}");
        assert!(translator.committed());
    }

    #[test]
    fn reports_errors_before_and_after_commit() {
        let error_stream = "event: error\ndata: {\"error\":{\"message\":\"boom\"}}\n\n";
        let mut translator = StreamTranslator::new(
            Protocol::AnthropicMessages,
            Protocol::OpenAIChat,
            Cursor::new(error_stream),
        );
        assert!(translator.next_chunk().is_err());
        assert!(!translator.committed());

        let after_data = concat!(
            "event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
            "event: error\ndata: {\"error\":{\"message\":\"boom\"}}\n\n"
        );
        let mut translator = StreamTranslator::new(
            Protocol::AnthropicMessages,
            Protocol::OpenAIChat,
            Cursor::new(after_data),
        );
        assert!(translator.next_chunk().unwrap().is_some());
        assert!(translator.committed());
        assert!(translator.next_chunk().is_err());
    }
}
