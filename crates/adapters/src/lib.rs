//! Protocol adapters: translate between wire protocols and the IR.

pub mod anthropic;
mod error;
pub use error::AdapterError;
pub mod openaichat;
pub mod responses;
