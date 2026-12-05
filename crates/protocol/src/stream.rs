//! Protocol-neutral streaming events.
//!
//! Adapters parse their wire SSE into these variants; other adapters render
//! them back into their own wire format, so any inbound protocol can consume
//! any upstream protocol.

use crate::ir::{Block, Usage};

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    Start {
        id: String,
        model: String,
        usage: Option<Usage>,
    },
    BlockStart {
        index: i32,
        block: Box<Block>,
    },
    TextDelta {
        index: i32,
        text: String,
    },
    JsonDelta {
        index: i32,
        partial: String,
    },
    ThinkingDelta {
        index: i32,
        text: String,
    },
    SignatureDelta {
        index: i32,
        signature: String,
    },
    BlockStop {
        index: i32,
    },
    Finish {
        stop_reason: String,
        usage: Option<Usage>,
    },
    Error {
        message: String,
    },
}
