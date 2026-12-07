//! Jittered exponential backoff policy for TikTok Live reconnection (SRS 4.4).
//!
//! Policy:
//! - Initial delay: `1s`
//! - Multiplier: `2x` per consecutive failure
//! - Cap: `60s`
//! - Jitter: `±20%` uniform random jitter around the capped base delay
//! - Reset: resets back to attempt 0 (`1s`) after `60s` of healthy `Connected` state.

use std::time::{Duration, Instant};

use rand::Rng;

/// Default initial reconnect backoff (`1s`).
pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
/// Default maximum reconnect backoff (`60s`).
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Default healthy `Connected` duration after which backoff resets (`60s`).
pub const DEFAULT_HEALTHY_RESET: Duration = Duration::from_secs(60);
/// Jitter fraction (`±20%`).
pub const JITTER_FRACTION: f64 = 0.20;

/// Stateful jittered exponential backoff controller.
#[derive(Debug, Clone)]
pub struct ExponentialBackoff {
    initial: Duration,
    max: Duration,
    healthy_reset: Duration,
    attempt: u32,
}

impl Default for ExponentialBackoff {
    fn default() -> Self {
        Self::new(
            DEFAULT_INITIAL_BACKOFF,
            DEFAULT_MAX_BACKOFF,
            DEFAULT_HEALTHY_RESET,
        )
    }
}

impl ExponentialBackoff {
    /// Creates a backoff controller with explicit timing bounds.
    #[must_use]
    pub fn new(initial: Duration, max: Duration, healthy_reset: Duration) -> Self {
        Self {
            initial,
            max: max.max(initial),
            healthy_reset,
            attempt: 0,
        }
    }

    /// Returns the current 0-based failure count (next retry will be `attempt + 1`).
    #[must_use]
    pub const fn attempts(&self) -> u32 {
        self.attempt
    }

    /// Resets the backoff counter back to the initial delay.
    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    /// Resets the backoff counter if `connected_since` has lasted at least `healthy_reset`.
    pub fn reset_if_healthy(&mut self, connected_since: Instant) {
        if connected_since.elapsed() >= self.healthy_reset {
            self.reset();
        }
    }

    /// Computes the deterministic unjittered base delay for a 0-based `attempt_index`.
    #[must_use]
    pub fn base_delay_for_attempt(&self, attempt_index: u32) -> Duration {
        let shift = attempt_index.min(16);
        let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial.saturating_mul(factor).min(self.max)
    }

    /// Advances the failure counter and returns `(attempt_number_1_based, jittered_delay)`.
    pub fn next_delay(&mut self) -> (u32, Duration) {
        let base = self.base_delay_for_attempt(self.attempt);
        self.attempt = self.attempt.saturating_add(1);
        let mut rng = rand::rng();
        let jitter_factor = rng.random_range((1.0 - JITTER_FRACTION)..=(1.0 + JITTER_FRACTION));
        let jittered = apply_jitter(base, jitter_factor);
        (self.attempt, jittered)
    }
}

/// Applies a multiplicative jitter factor to `base`, returning at least `1ms`.
#[must_use]
pub fn apply_jitter(base: Duration, factor: f64) -> Duration {
    let secs = (base.as_secs_f64() * factor).max(0.001);
    Duration::from_secs_f64(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponential_backoff_doubles_and_caps_at_60s() {
        let backoff = ExponentialBackoff::default();
        assert_eq!(backoff.base_delay_for_attempt(0), Duration::from_secs(1));
        assert_eq!(backoff.base_delay_for_attempt(1), Duration::from_secs(2));
        assert_eq!(backoff.base_delay_for_attempt(2), Duration::from_secs(4));
        assert_eq!(backoff.base_delay_for_attempt(3), Duration::from_secs(8));
        assert_eq!(backoff.base_delay_for_attempt(4), Duration::from_secs(16));
        assert_eq!(backoff.base_delay_for_attempt(5), Duration::from_secs(32));
        assert_eq!(backoff.base_delay_for_attempt(6), Duration::from_secs(60));
        assert_eq!(backoff.base_delay_for_attempt(12), Duration::from_secs(60));
    }

    #[test]
    fn next_delay_stays_within_plus_minus_20_percent_bounds() {
        let mut backoff = ExponentialBackoff::default();
        for expected_attempt in 1..=8 {
            let expected_base = backoff.base_delay_for_attempt(expected_attempt - 1);
            let min_bound = Duration::from_secs_f64(expected_base.as_secs_f64() * 0.80);
            let max_bound = Duration::from_secs_f64(expected_base.as_secs_f64() * 1.20);

            let (attempt, delay) = backoff.next_delay();
            assert_eq!(attempt, expected_attempt);
            assert!(
                delay >= min_bound && delay <= max_bound,
                "attempt {attempt}: delay {delay:?} outside [{min_bound:?}, {max_bound:?}]"
            );
        }
    }

    #[test]
    fn reset_restores_initial_backoff() {
        let mut backoff = ExponentialBackoff::new(
            Duration::from_millis(10),
            Duration::from_millis(100),
            Duration::from_millis(5),
        );
        let _ = backoff.next_delay();
        let _ = backoff.next_delay();
        assert_eq!(backoff.attempts(), 2);

        backoff.reset();
        assert_eq!(backoff.attempts(), 0);
        let (attempt, delay) = backoff.next_delay();
        assert_eq!(attempt, 1);
        assert!(delay <= Duration::from_millis(12));
    }
}
