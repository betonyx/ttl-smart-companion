//! SRS Section 5.3 OBS connection lifecycle state machine and jittered
//! exponential backoff (`1s..30s`).

use std::time::Duration;

use rand::Rng;
use ttl_protocol::ObsConnectionState;

/// Minimum reconnect backoff delay (`1s`).
pub const MIN_BACKOFF_MS: u64 = 1_000;
/// Maximum reconnect backoff delay (`30s`).
pub const MAX_BACKOFF_MS: u64 = 30_000;
/// Fractional jitter range (`±20%`).
pub const JITTER_FRACTION: f64 = 0.20;

/// Jittered exponential backoff calculator bounded strictly to `1s..=30s`.
#[derive(Debug, Clone)]
pub struct ObsBackoff {
    attempt: u32,
}

impl Default for ObsBackoff {
    fn default() -> Self {
        Self::new()
    }
}

impl ObsBackoff {
    /// Creates a fresh backoff calculator at attempt 0.
    #[must_use]
    pub const fn new() -> Self {
        Self { attempt: 0 }
    }

    /// Returns the number of consecutive reconnect attempts so far.
    #[must_use]
    pub const fn attempt(&self) -> u32 {
        self.attempt
    }

    /// Resets the backoff counter after a successful connection or user disconnect.
    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    /// Computes the next jittered delay in milliseconds using thread-local RNG,
    /// advancing the attempt counter.
    pub fn next_delay(&mut self) -> (u32, Duration) {
        let mut rng = rand::rng();
        let jitter_unit: f64 = rng.random_range(-1.0_f64..=1.0_f64);
        self.next_delay_with_jitter(jitter_unit)
    }

    /// Deterministic backoff step accepting a normalized jitter factor in `-1.0..=1.0`.
    /// Result is strictly clamped to `[MIN_BACKOFF_MS, MAX_BACKOFF_MS]` (`1s..=30s`).
    pub fn next_delay_with_jitter(&mut self, jitter_unit: f64) -> (u32, Duration) {
        let exp = self.attempt.min(5);
        let base_ms = MIN_BACKOFF_MS.saturating_mul(1u64 << exp).min(MAX_BACKOFF_MS);
        let factor = 1.0 + (jitter_unit.clamp(-1.0, 1.0) * JITTER_FRACTION);
        let jittered = ((base_ms as f64) * factor).round() as u64;
        let clamped_ms = jittered.clamp(MIN_BACKOFF_MS, MAX_BACKOFF_MS);
        self.attempt = self.attempt.saturating_add(1);
        (self.attempt, Duration::from_millis(clamped_ms))
    }
}

/// Explicit state machine implementing SRS Section 5.3:
/// `Disconnected -> Connecting -> Authenticating -> Connected -> Reconnecting -> AuthFailed`.
#[derive(Debug, Clone)]
pub struct ObsStateMachine {
    state: ObsConnectionState,
    backoff: ObsBackoff,
}

impl Default for ObsStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl ObsStateMachine {
    /// Initializes the state machine in [`ObsConnectionState::Disconnected`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: ObsConnectionState::Disconnected,
            backoff: ObsBackoff::new(),
        }
    }

    /// Returns the current connection state.
    #[must_use]
    pub fn state(&self) -> &ObsConnectionState {
        &self.state
    }

    /// `Disconnected | Reconnecting -> Connecting` (Enable / Configure / BackoffElapsed).
    pub fn begin_connecting(&mut self) -> &ObsConnectionState {
        self.state = ObsConnectionState::Connecting;
        &self.state
    }

    /// `Connecting -> Authenticating` (`HelloReceived`).
    pub fn on_hello_received(&mut self) -> &ObsConnectionState {
        self.state = ObsConnectionState::Authenticating;
        &self.state
    }

    /// `Authenticating -> Connected` (`IdentifiedOk`), resetting reconnect backoff.
    pub fn on_identified(&mut self) -> &ObsConnectionState {
        self.backoff.reset();
        self.state = ObsConnectionState::Connected;
        &self.state
    }

    /// `Authenticating -> AuthFailed` (`InvalidPassword`). Stops automatic retries.
    pub fn on_auth_failed(&mut self, reason: impl Into<String>) -> &ObsConnectionState {
        self.backoff.reset();
        self.state = ObsConnectionState::AuthFailed {
            reason: reason.into(),
        };
        &self.state
    }

    /// `Connecting | Connected -> Reconnecting` (`TcpError | Timeout | SocketClosed | PingTimeout`).
    /// Returns the scheduled retry delay.
    pub fn on_transport_lost(&mut self) -> Duration {
        let (attempt, delay) = self.backoff.next_delay();
        self.state = ObsConnectionState::Reconnecting {
            attempt,
            next_retry_ms: delay.as_millis() as u64,
        };
        delay
    }

    /// Deterministic variant of [`Self::on_transport_lost`] for unit tests.
    pub fn on_transport_lost_with_jitter(&mut self, jitter_unit: f64) -> Duration {
        let (attempt, delay) = self.backoff.next_delay_with_jitter(jitter_unit);
        self.state = ObsConnectionState::Reconnecting {
            attempt,
            next_retry_ms: delay.as_millis() as u64,
        };
        delay
    }

    /// `Connected | Reconnecting | Connecting | AuthFailed -> Disconnected`
    /// (`UserDisconnect` / `UpdateCredentials`).
    pub fn on_user_disconnect(&mut self) -> &ObsConnectionState {
        self.backoff.reset();
        self.state = ObsConnectionState::Disconnected;
        &self.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_machine_follows_srs_5_3_lifecycle() {
        let mut sm = ObsStateMachine::new();
        assert_eq!(sm.state(), &ObsConnectionState::Disconnected);

        sm.begin_connecting();
        assert_eq!(sm.state(), &ObsConnectionState::Connecting);

        sm.on_hello_received();
        assert_eq!(sm.state(), &ObsConnectionState::Authenticating);

        sm.on_identified();
        assert_eq!(sm.state(), &ObsConnectionState::Connected);

        let d1 = sm.on_transport_lost_with_jitter(0.0);
        assert_eq!(d1, Duration::from_millis(1_000));
        assert!(matches!(
            sm.state(),
            ObsConnectionState::Reconnecting {
                attempt: 1,
                next_retry_ms: 1_000
            }
        ));

        sm.begin_connecting();
        sm.on_hello_received();
        sm.on_auth_failed("Authentication failed");
        assert!(matches!(sm.state(), ObsConnectionState::AuthFailed { .. }));

        sm.on_user_disconnect();
        assert_eq!(sm.state(), &ObsConnectionState::Disconnected);
    }

    #[test]
    fn backoff_respects_1s_to_30s_bounds_and_resets_on_connect() {
        let mut backoff = ObsBackoff::new();
        let mut delays = Vec::new();
        for _ in 0..10 {
            let (_attempt, d) = backoff.next_delay_with_jitter(1.0);
            assert!(d.as_millis() >= u128::from(MIN_BACKOFF_MS));
            assert!(d.as_millis() <= u128::from(MAX_BACKOFF_MS));
            delays.push(d.as_millis() as u64);
        }
        assert_eq!(delays[0], 1_200);
        assert_eq!(delays[1], 2_400);
        assert_eq!(delays[2], 4_800);
        assert_eq!(delays[3], 9_600);
        assert_eq!(delays[4], 19_200);
        assert_eq!(delays[5], 30_000);
        assert_eq!(delays[9], 30_000);

        // Negative jitter never drops below 1s.
        backoff.reset();
        let (attempt, d_min) = backoff.next_delay_with_jitter(-1.0);
        assert_eq!(attempt, 1);
        assert_eq!(d_min, Duration::from_millis(MIN_BACKOFF_MS));
    }
}
