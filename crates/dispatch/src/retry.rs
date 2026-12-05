//! Safe pre-stream retry policy: classification and bounded backoff.

use std::time::Duration;

use crate::fallback::Failure;

/// Retry decision for one failed attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Retry,
    Fatal,
}

/// Connection failures, request timeouts, rate limits and server errors are
/// worth retrying; other client errors are not.
pub fn classify(failure: &Failure) -> Verdict {
    match failure.status {
        None if failure.network => Verdict::Retry,
        None => Verdict::Fatal,
        Some(status) if status == 408 || status == 429 || (500..=599).contains(&status) => {
            Verdict::Retry
        }
        Some(_) => Verdict::Fatal,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetryPolicy {
    /// Total attempts including the first one.
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
    /// Jitter fraction (0.0 = none, 0.2 = ±20%).
    pub jitter: f64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(2),
            jitter: 0.2,
        }
    }
}

/// `attempt` is the number of attempts already made (1 after the first try).
pub fn should_retry(policy: &RetryPolicy, attempt: u32, failure: &Failure) -> bool {
    attempt < policy.max_attempts && classify(failure) == Verdict::Retry
}

/// Exponential backoff with deterministic jitter.
///
/// `jitter_unit` is in `[0, 1]` and supplied by the caller so tests do not
/// need randomness. A `Retry-After` value wins over computed backoff but is
/// still capped by `max_delay`.
pub fn delay(
    policy: &RetryPolicy,
    attempt: u32,
    retry_after: Option<Duration>,
    jitter_unit: f64,
) -> Duration {
    if let Some(retry_after) = retry_after {
        return retry_after.min(policy.max_delay);
    }
    let factor = 1u32
        .checked_shl(attempt.saturating_sub(1))
        .unwrap_or(u32::MAX);
    let base = policy
        .base_delay
        .saturating_mul(factor)
        .min(policy.max_delay);
    if policy.jitter <= 0.0 {
        return base;
    }
    let unit = jitter_unit.clamp(0.0, 1.0);
    let scale = 1.0 - policy.jitter + 2.0 * policy.jitter * unit;
    Duration::from_secs_f64((base.as_secs_f64() * scale).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_retryable_and_fatal_failures() {
        assert_eq!(classify(&Failure::network()), Verdict::Retry);
        for status in [408, 429, 500, 502, 599] {
            assert_eq!(
                classify(&Failure::status(status)),
                Verdict::Retry,
                "{status}"
            );
        }
        for status in [400, 401, 404, 422, 499] {
            assert_eq!(
                classify(&Failure::status(status)),
                Verdict::Fatal,
                "{status}"
            );
        }
    }

    #[test]
    fn stops_at_max_attempts() {
        let policy = RetryPolicy::default();
        let failure = Failure::status(503);
        assert!(should_retry(&policy, 1, &failure));
        assert!(should_retry(&policy, 2, &failure));
        assert!(!should_retry(&policy, 3, &failure));
        assert!(!should_retry(&policy, 1, &Failure::status(400)));
    }

    #[test]
    fn backoff_doubles_caps_and_jitters_deterministically() {
        let policy = RetryPolicy {
            max_attempts: 5,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_millis(500),
            jitter: 0.2,
        };
        assert_eq!(delay(&policy, 1, None, 0.5), Duration::from_millis(100));
        assert_eq!(delay(&policy, 2, None, 0.5), Duration::from_millis(200));
        // Capped at max_delay even before jitter.
        assert_eq!(delay(&policy, 4, None, 0.5), Duration::from_millis(500));
        // Jitter bounds: 0.8x .. 1.2x.
        assert_eq!(delay(&policy, 1, None, 0.0), Duration::from_millis(80));
        assert_eq!(delay(&policy, 1, None, 1.0), Duration::from_millis(120));
        // Retry-After wins, clamped by max_delay.
        assert_eq!(
            delay(&policy, 1, Some(Duration::from_millis(300)), 0.5),
            Duration::from_millis(300)
        );
        assert_eq!(
            delay(&policy, 1, Some(Duration::from_secs(30)), 0.5),
            Duration::from_millis(500)
        );
    }

    #[test]
    fn zero_jitter_is_exact() {
        let policy = RetryPolicy {
            jitter: 0.0,
            ..RetryPolicy::default()
        };
        assert_eq!(
            delay(&policy, 3, None, 0.9),
            policy.base_delay.saturating_mul(4)
        );
    }
}
