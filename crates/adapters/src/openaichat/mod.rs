//! OpenAI Chat Completions adapter: outbound request encoding plus inbound
//! request decoding, response parsing and SSE stream parsing.

mod encode;
mod inbound;
mod stream;
mod stream_encode;

pub use encode::{encode_request, encode_response};
pub use inbound::{decode_request, parse_response, AdapterError};
pub use stream::{stream_event, ChatStreamEvent, ChatStreamParser, ToolCallDelta};
pub use stream_encode::ChatStreamWriter;
