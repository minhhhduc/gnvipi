//! Anthropic Messages adapter: inbound decode, outbound encode, response and
//! SSE stream parsing.

mod decode;
mod encode;
mod response;
mod stream;

pub use crate::error::AdapterError;
pub use decode::decode_request;
pub use encode::{encode_request, encode_response};
pub use response::parse_response;
pub use stream::{stream_event, AnthropicStreamEvent, AnthropicStreamParser};
