//! Provider-level concurrency limiting with a queue-wait deadline.
//!
//! Callers own the clock: [`Limiter::try_acquire`] takes how long the request
//! has already waited, so a queued request can be retried until its deadline.
//! `max == 0` means unbounded; `queue_timeout == 0` rejects immediately with
//! the equivalent of `503 Overloaded`.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// Result of one acquisition attempt.
#[derive(Debug)]
pub enum Acquire<'a> {
    Permit(Permit<'a>),
    /// Concurrency is full but the queue deadline has not passed yet.
    Queued,
    /// Queue deadline elapsed (or queueing is disabled).
    Overloaded,
}

/// Held concurrency slot; releases on drop.
#[derive(Debug)]
pub struct Permit<'a> {
    limiter: &'a Limiter,
    counted: bool,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if self.counted {
            self.limiter.inflight.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[derive(Debug)]
pub struct Limiter {
    max: u32,
    queue_timeout: Duration,
    inflight: AtomicU32,
}

impl Limiter {
    pub fn new(max: u32, queue_timeout: Duration) -> Self {
        Self {
            max,
            queue_timeout,
            inflight: AtomicU32::new(0),
        }
    }

    pub fn max(&self) -> u32 {
        self.max
    }

    pub fn queue_timeout(&self) -> Duration {
        self.queue_timeout
    }

    pub fn inflight(&self) -> u32 {
        self.inflight.load(Ordering::Acquire)
    }

    pub fn try_acquire(&self, waited: Duration) -> Acquire<'_> {
        if self.max == 0 {
            return Acquire::Permit(Permit {
                limiter: self,
                counted: false,
            });
        }
        loop {
            let current = self.inflight.load(Ordering::Acquire);
            if current < self.max {
                if self
                    .inflight
                    .compare_exchange_weak(
                        current,
                        current + 1,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    return Acquire::Permit(Permit {
                        limiter: self,
                        counted: true,
                    });
                }
                continue;
            }
            return if self.queue_timeout.is_zero() || waited >= self.queue_timeout {
                Acquire::Overloaded
            } else {
                Acquire::Queued
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn limiter(max: u32, timeout_ms: u64) -> Limiter {
        Limiter::new(max, Duration::from_millis(timeout_ms))
    }

    #[test]
    fn bounds_inflight_and_releases_on_drop() {
        let limiter = limiter(2, 5_000);
        let first = match limiter.try_acquire(Duration::ZERO) {
            Acquire::Permit(permit) => permit,
            other => panic!("expected permit: {other:?}"),
        };
        let _second = match limiter.try_acquire(Duration::ZERO) {
            Acquire::Permit(permit) => permit,
            other => panic!("expected permit: {other:?}"),
        };
        assert_eq!(limiter.inflight(), 2);
        assert!(matches!(
            limiter.try_acquire(Duration::ZERO),
            Acquire::Queued
        ));
        drop(first);
        assert_eq!(limiter.inflight(), 1);
        let _third = match limiter.try_acquire(Duration::ZERO) {
            Acquire::Permit(permit) => permit,
            other => panic!("expected permit: {other:?}"),
        };
        assert_eq!(limiter.inflight(), 2);
    }

    #[test]
    fn zero_timeout_rejects_immediately_when_full() {
        let limiter = limiter(1, 0);
        let _held = match limiter.try_acquire(Duration::ZERO) {
            Acquire::Permit(permit) => permit,
            other => panic!("expected permit: {other:?}"),
        };
        assert!(matches!(
            limiter.try_acquire(Duration::ZERO),
            Acquire::Overloaded
        ));
    }

    #[test]
    fn queue_deadline_is_enforced_by_the_caller() {
        let limiter = limiter(1, 50);
        let _held = match limiter.try_acquire(Duration::ZERO) {
            Acquire::Permit(permit) => permit,
            other => panic!("expected permit: {other:?}"),
        };
        assert!(matches!(
            limiter.try_acquire(Duration::from_millis(49)),
            Acquire::Queued
        ));
        assert!(matches!(
            limiter.try_acquire(Duration::from_millis(50)),
            Acquire::Overloaded
        ));
    }

    #[test]
    fn zero_max_is_unbounded_and_uncounted() {
        let limiter = limiter(0, 0);
        let permits: Vec<Permit> = (0..100)
            .map(|_| match limiter.try_acquire(Duration::ZERO) {
                Acquire::Permit(permit) => permit,
                other => panic!("expected permit: {other:?}"),
            })
            .collect();
        assert_eq!(limiter.inflight(), 0);
        drop(permits);
        assert_eq!(limiter.inflight(), 0);
    }
}
