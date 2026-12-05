//! Dispatch layer: model resolution, fallback chains, retry classification,
//! concurrency limiting and virtual models (`automode`, `cycle`, chaining).
//!
//! Everything here is synchronous, clock-free and allocation-light so the
//! same code runs inside the wasm worker and in native tests. Callers own the
//! clock (`std::time::Instant` is unavailable on `wasm32-unknown-unknown`)
//! and pass elapsed durations in.

mod fallback;
mod limiter;
mod registry;
mod relay;
mod relay_stream;
mod retry;
mod virtual_models;

pub use fallback::{chain, may_failover, triggers_fallback, CommitState, Failure};
pub use limiter::{Acquire, Limiter, Permit};
pub use registry::{ModelMapping, Provider, Resolver, Route, RouteError, RESERVED_ALIASES};
pub use relay::{set_model, translate_request, translate_response, RelayError};
pub use relay_stream::{FrameTranslator, StreamError, StreamTranslator};
pub use retry::{classify, delay, should_retry, RetryPolicy, Verdict};
pub use virtual_models::{
    cycle_status, pin_prior_response, AutomodeError, Cycle, VirtualModels, AUTOMODE, CYCLE,
};
