//! How often and how long to wait before retrying a request that failed
//! before its first byte.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Retry settings for requests that fail before the response starts
/// (rate limits, overload, server errors, network errors).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Tries in all, the first included.
    pub attempts: u32,
    /// The first backoff; each retry doubles it.
    pub base: Duration,
    /// The longest backoff.
    pub cap: Duration,
    /// The longest wait a `retry-after` header can ask for.
    pub retry_after_cap: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: 4,
            base: Duration::from_millis(500),
            cap: Duration::from_secs(8),
            retry_after_cap: Duration::from_secs(60),
        }
    }
}

impl RetryPolicy {
    /// The wait before retry number `retry` (0 for the first retry): the
    /// server's `retry-after` when given (capped), else exponential backoff
    /// with ±25% jitter.
    pub(crate) fn delay(&self, retry: u32, retry_after: Option<Duration>) -> Duration {
        if let Some(after) = retry_after {
            return after.min(self.retry_after_cap);
        }
        let backoff = self
            .base
            .saturating_mul(1u32 << retry.min(20))
            .min(self.cap);
        jitter(backoff, clock_nanos())
    }
}

fn clock_nanos() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0)
}

/// `d` scaled into 75%..125% by `seed`.
fn jitter(d: Duration, seed: u32) -> Duration {
    let permille = 750 + (seed % 501);
    d.saturating_mul(permille) / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_caps_and_honours_retry_after() {
        let p = RetryPolicy::default();
        for retry in 0..10 {
            let d = p.delay(retry, None);
            let nominal = Duration::from_millis(500)
                .saturating_mul(1 << retry)
                .min(p.cap);
            assert!(
                d >= nominal * 3 / 4 && d <= nominal * 5 / 4,
                "{retry}: {d:?}"
            );
        }
        assert_eq!(
            p.delay(0, Some(Duration::from_secs(7))),
            Duration::from_secs(7)
        );
        assert_eq!(
            p.delay(0, Some(Duration::from_secs(600))),
            Duration::from_secs(60)
        );
        let zero = RetryPolicy {
            base: Duration::ZERO,
            ..p
        };
        assert_eq!(zero.delay(3, None), Duration::ZERO);
        assert_eq!(
            jitter(Duration::from_secs(1), 0),
            Duration::from_millis(750)
        );
        assert_eq!(
            jitter(Duration::from_secs(1), 500),
            Duration::from_millis(1250)
        );
    }
}
