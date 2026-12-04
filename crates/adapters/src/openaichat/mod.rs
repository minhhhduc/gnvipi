//! OpenAI Chat Completions adapter: outbound request encoding plus inbound
//! request decoding, response parsing and SSE stream parsing.

mod encode;
mod inbound;
mod stream;

pub use encode::encode_request;
pub use inbound::{decode_request, parse_response, AdapterError};
pub use stream::{ChatStreamEvent, ChatStreamParser, ToolCallDelta};
