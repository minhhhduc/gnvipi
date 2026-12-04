//! Port of `internal/gateway/gwerr` (error model).
//!
//! Nine kinds cover the gateway's whole error surface; each maps to a fixed
//! HTTP status and back from an upstream status. Messages are scrubbed of
//! configured secrets before they can reach a client.

use std::fmt;
use std::io;
use std::time::Duration;

pub const REDACTED: &str = "[redacted]";

/// Protocol-independent classification of a gateway error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    InvalidRequest,
    Authentication,
    Permission,
    NotFound,
    RateLimit,
    Overloaded,
    Timeout,
    #[default]
    UpstreamError,
    Internal,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::Authentication => "authentication",
            Self::Permission => "permission",
            Self::NotFound => "not_found",
            Self::RateLimit => "rate_limit",
            Self::Overloaded => "overloaded",
            Self::Timeout => "timeout",
            Self::UpstreamError => "upstream_error",
            Self::Internal => "internal",
        }
    }
}

/// Default HTTP status for an error classified as `kind`.
pub fn status_for_kind(kind: Kind) -> u16 {
    match kind {
        Kind::InvalidRequest => 400,
        Kind::Authentication => 401,
        Kind::Permission => 403,
        Kind::NotFound => 404,
        Kind::RateLimit => 429,
        Kind::Overloaded => 503,
        Kind::Timeout => 504,
        Kind::UpstreamError => 502,
        Kind::Internal => 500,
    }
}

/// Maps an upstream HTTP status to a [`Kind`]. 400/409/413/422 are client
/// errors, 408/429 keep their meaning, 502/503/504/529 read as overload and
/// the remaining 5xx (and unknown statuses) read as upstream failures.
pub fn kind_from_http_status(status: u16) -> Kind {
    match status {
        400 | 409 | 413 | 422 => Kind::InvalidRequest,
        401 => Kind::Authentication,
        403 => Kind::Permission,
        404 => Kind::NotFound,
        408 => Kind::Timeout,
        429 => Kind::RateLimit,
        502 | 503 | 504 | 529 => Kind::Overloaded,
        500..=599 => Kind::UpstreamError,
        _ => Kind::UpstreamError,
    }
}

/// Transport errors: timeouts may be retried, everything else is an upstream
/// failure. Callers that detect cancellation classify it as timeout before
/// consulting this helper.
pub fn kind_from_io_error(err: &io::Error) -> Kind {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Kind::Timeout,
        _ => Kind::UpstreamError,
    }
}

/// Replaces every non-empty secret in `s` with `[redacted]`. Upstream error
/// bodies sometimes embed the key that requested them; run this before any
/// such text reaches a client.
pub fn scrub(value: &str, secrets: &[String]) -> String {
    let mut out = value.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret.as_str(), REDACTED);
        }
    }
    out
}

/// One normalized gateway error. `status` of zero derives the status from
/// `kind`; `upstream_status` is the provider's status when the error wraps
/// one.
#[derive(Debug, Clone, Default)]
pub struct Error {
    pub status: u16,
    pub kind: Kind,
    pub message: String,
    pub code: String,
    pub upstream_request_id: String,
    pub upstream_status: u16,
    pub retry_after: Option<Duration>,
    pub secrets: Vec<String>,
}

impl Error {
    pub fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            ..Self::default()
        }
    }

    /// HTTP status to answer with: explicit when set, otherwise derived.
    pub fn status_code(&self) -> u16 {
        if self.status != 0 {
            self.status
        } else {
            status_for_kind(self.kind)
        }
    }

    pub fn scrubbed_message(&self) -> String {
        scrub(&self.message, &self.secrets)
    }

    pub fn scrubbed_value(&self, value: &str) -> String {
        scrub(value, &self.secrets)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "gwerr: {}: {}",
            self.kind.as_str(),
            self.scrubbed_message()
        )
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_upstream_statuses_to_kinds() {
        let cases = [
            (400, Kind::InvalidRequest),
            (401, Kind::Authentication),
            (403, Kind::Permission),
            (404, Kind::NotFound),
            (408, Kind::Timeout),
            (409, Kind::InvalidRequest),
            (413, Kind::InvalidRequest),
            (422, Kind::InvalidRequest),
            (429, Kind::RateLimit),
            (500, Kind::UpstreamError),
            (501, Kind::UpstreamError),
            (502, Kind::Overloaded),
            (503, Kind::Overloaded),
            (504, Kind::Overloaded),
            (529, Kind::Overloaded),
            (418, Kind::UpstreamError),
        ];
        for (status, want) in cases {
            assert_eq!(kind_from_http_status(status), want, "status {status}");
        }
    }

    #[test]
    fn maps_kinds_to_statuses() {
        let cases = [
            (Kind::InvalidRequest, 400),
            (Kind::Authentication, 401),
            (Kind::Permission, 403),
            (Kind::NotFound, 404),
            (Kind::RateLimit, 429),
            (Kind::Overloaded, 503),
            (Kind::Timeout, 504),
            (Kind::UpstreamError, 502),
            (Kind::Internal, 500),
        ];
        for (kind, want) in cases {
            assert_eq!(status_for_kind(kind), want, "{kind:?}");
        }
    }

    #[test]
    fn classifies_transport_errors() {
        assert_eq!(
            kind_from_io_error(&io::Error::from(io::ErrorKind::TimedOut)),
            Kind::Timeout
        );
        assert_eq!(
            kind_from_io_error(&io::Error::from(io::ErrorKind::ConnectionRefused)),
            Kind::UpstreamError
        );
    }

    #[test]
    fn scrubs_secrets_before_the_message_leaves() {
        let mut err = Error::new(Kind::Authentication, "bad key sk-live-123 for sk-live-123");
        err.secrets = vec!["sk-live-123".into(), String::new()];
        assert_eq!(err.scrubbed_message(), "bad key [redacted] for [redacted]");
        assert_eq!(err.scrubbed_value("sk-live-123"), REDACTED);
        assert_eq!(
            err.to_string(),
            "gwerr: authentication: bad key [redacted] for [redacted]"
        );
    }

    #[test]
    fn explicit_status_wins_over_the_kind_default() {
        let mut err = Error::new(Kind::InvalidRequest, "too large");
        assert_eq!(err.status_code(), 400);
        err.status = 413;
        assert_eq!(err.status_code(), 413);
    }
}
