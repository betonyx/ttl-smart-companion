//! Automatic Circuit Breaker for outbound TikTok actions (SRS Section 4.4, `R.01`).
//!
//! States: `Closed` -> `Open` -> `HalfOpen`.
//! - Trips immediately on HTTP `429`, captcha/verification challenge, `401`/`403`
//!   session invalidation, or `3` consecutive `5xx`/timeout failures within `60s`.
//! - When `Open`, pauses all outbound writes and emits
//!   `SystemHealth(CircuitBreaker, Critical, "OUTBOUND_PAUSED")`.
//! - Enforces `120s` cooldown (doubling up to `15 min` on failed `HalfOpen` probe)
//!   and requires **manual user reset** for captcha / session-invalidation trips.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ttl_protocol::{
    CircuitBreakerState, HealthSeverity, HealthSubsystem, SystemHealthEvent,
};

/// Default initial cooldown duration for `429` / transient trips (`120s`).
pub const INITIAL_COOLDOWN: Duration = Duration::from_secs(120);
/// Maximum cooldown duration after repeated failed `HalfOpen` probes (`15 min`).
pub const MAX_COOLDOWN: Duration = Duration::from_secs(15 * 60);
/// Rolling window for counting `3` consecutive `5xx` / timeout failures (`60s`).
pub const TRANSIENT_FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// Consecutive `5xx` / timeout failures required to trip the breaker.
pub const TRANSIENT_FAILURE_THRESHOLD: usize = 3;

/// Failure signal observed from an outbound TikTok action attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TripSignal {
    /// HTTP 429 Too Many Requests.
    RateLimited429,
    /// Captcha or verification challenge (requires manual user reset).
    CaptchaChallenge,
    /// HTTP 401/403 session invalidation (requires manual user reset).
    SessionInvalidated(u16),
    /// HTTP 5xx server error or network timeout (3 consecutive within 60s trips).
    ServerErrorOrTimeout(String),
}

/// Decision returned by [`CircuitBreaker::check_permit_at`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BreakerPermit {
    /// Request may proceed normally (`Closed`).
    Allowed,
    /// Single probe request allowed (`HalfOpen`).
    Probe,
    /// Request blocked because breaker is `Open` (or a `HalfOpen` probe is already in flight).
    Blocked {
        /// Human-readable reason.
        reason: String,
        /// Whether manual user reset is required.
        manual_reset_required: bool,
    },
}

#[derive(Debug, Clone)]
enum InternalState {
    Closed,
    Open {
        reason: String,
        manual_reset_required: bool,
        opened_at: Instant,
        cooldown: Duration,
    },
    HalfOpen {
        previous_cooldown: Duration,
        probe_in_flight: bool,
    },
}

/// Automatic outbound TikTok circuit breaker.
#[derive(Debug)]
pub struct CircuitBreaker {
    state: InternalState,
    recent_transient_failures: VecDeque<Instant>,
    initial_cooldown: Duration,
    max_cooldown: Duration,
}

impl Default for CircuitBreaker {
    fn default() -> Self {
        Self::new()
    }
}

impl CircuitBreaker {
    /// Creates a new `Closed` circuit breaker with SRS Section 4.4 defaults
    /// (`120s` initial cooldown, `15 min` max cooldown).
    #[must_use]
    pub fn new() -> Self {
        Self::with_cooldowns(INITIAL_COOLDOWN, MAX_COOLDOWN)
    }

    /// Creates a circuit breaker with custom cooldown bounds (useful for tests).
    #[must_use]
    pub fn with_cooldowns(initial_cooldown: Duration, max_cooldown: Duration) -> Self {
        Self {
            state: InternalState::Closed,
            recent_transient_failures: VecDeque::with_capacity(TRANSIENT_FAILURE_THRESHOLD + 1),
            initial_cooldown,
            max_cooldown,
        }
    }

    /// Returns a snapshot of the current [`CircuitBreakerState`].
    #[must_use]
    pub fn snapshot(&self) -> CircuitBreakerState {
        match &self.state {
            InternalState::Closed => CircuitBreakerState::Closed,
            InternalState::Open {
                reason,
                manual_reset_required,
                cooldown,
                ..
            } => CircuitBreakerState::Open {
                reason: reason.clone(),
                manual_reset_required: *manual_reset_required,
                cooldown_sec: if *manual_reset_required {
                    0
                } else {
                    cooldown.as_secs()
                },
            },
            InternalState::HalfOpen { .. } => CircuitBreakerState::HalfOpen,
        }
    }

    /// Checks whether an outbound request may proceed at `now`, transitioning
    /// `Open -> HalfOpen` once an automatic cooldown has elapsed.
    pub fn check_permit_at(&mut self, now: Instant) -> BreakerPermit {
        match &mut self.state {
            InternalState::Closed => BreakerPermit::Allowed,
            InternalState::Open {
                reason,
                manual_reset_required,
                opened_at,
                cooldown,
            } => {
                if !*manual_reset_required && now.saturating_duration_since(*opened_at) >= *cooldown
                {
                    let prev_cd = *cooldown;
                    self.state = InternalState::HalfOpen {
                        previous_cooldown: prev_cd,
                        probe_in_flight: true,
                    };
                    BreakerPermit::Probe
                } else {
                    BreakerPermit::Blocked {
                        reason: reason.clone(),
                        manual_reset_required: *manual_reset_required,
                    }
                }
            }
            InternalState::HalfOpen {
                probe_in_flight, ..
            } => {
                if !*probe_in_flight {
                    *probe_in_flight = true;
                    BreakerPermit::Probe
                } else {
                    BreakerPermit::Blocked {
                        reason: "Circuit breaker HalfOpen probe already in flight".to_owned(),
                        manual_reset_required: false,
                    }
                }
            }
        }
    }

    /// Records a successful outbound call, closing the breaker if it was `HalfOpen`
    /// and clearing consecutive transient failure counts.
    pub fn record_success(&mut self) -> Option<SystemHealthEvent> {
        self.recent_transient_failures.clear();
        let was_half_open = matches!(self.state, InternalState::HalfOpen { .. });
        self.state = InternalState::Closed;
        if was_half_open {
            Some(SystemHealthEvent {
                subsystem: HealthSubsystem::CircuitBreaker,
                severity: HealthSeverity::Info,
                code: "OUTBOUND_RECOVERED".to_owned(),
                message: "Circuit breaker probe succeeded; outbound actions resumed.".to_owned(),
            })
        } else {
            None
        }
    }

    /// Records an outbound failure signal at `now`, returning a `SystemHealth` alert
    /// (`OUTBOUND_PAUSED`) whenever the breaker trips or re-trips to `Open`.
    pub fn record_failure_at(
        &mut self,
        signal: TripSignal,
        now: Instant,
    ) -> Option<SystemHealthEvent> {
        let is_half_open = matches!(self.state, InternalState::HalfOpen { .. });
        let next_cooldown = match &self.state {
            InternalState::HalfOpen {
                previous_cooldown, ..
            } => previous_cooldown
                .saturating_mul(2)
                .min(self.max_cooldown),
            _ => self.initial_cooldown,
        };

        match signal {
            TripSignal::RateLimited429 => {
                self.recent_transient_failures.clear();
                self.trip_open(
                    "TikTok returned HTTP 429 Too Many Requests".to_owned(),
                    false,
                    now,
                    next_cooldown,
                )
            }
            TripSignal::CaptchaChallenge => {
                self.recent_transient_failures.clear();
                self.trip_open(
                    "TikTok captcha/verification challenge detected (manual reset required)"
                        .to_owned(),
                    true,
                    now,
                    next_cooldown,
                )
            }
            TripSignal::SessionInvalidated(status) => {
                self.recent_transient_failures.clear();
                self.trip_open(
                    format!(
                        "TikTok session invalidated (HTTP {status}; re-authenticate and manually reset)"
                    ),
                    true,
                    now,
                    next_cooldown,
                )
            }
            TripSignal::ServerErrorOrTimeout(detail) => {
                if is_half_open {
                    self.recent_transient_failures.clear();
                    return self.trip_open(
                        format!("HalfOpen probe failed: {detail}"),
                        false,
                        now,
                        next_cooldown,
                    );
                }

                // Prune failures older than 60s.
                while let Some(&front) = self.recent_transient_failures.front() {
                    if now.saturating_duration_since(front) > TRANSIENT_FAILURE_WINDOW {
                        self.recent_transient_failures.pop_front();
                    } else {
                        break;
                    }
                }
                self.recent_transient_failures.push_back(now);

                if self.recent_transient_failures.len() >= TRANSIENT_FAILURE_THRESHOLD {
                    self.recent_transient_failures.clear();
                    self.trip_open(
                        format!(
                            "3 consecutive 5xx/timeout failures within 60s (last: {detail})"
                        ),
                        false,
                        now,
                        next_cooldown,
                    )
                } else {
                    None
                }
            }
        }
    }

    /// Manually resets the circuit breaker back to `Closed` (required after captcha
    /// or session-invalidation trips).
    pub fn manual_reset(&mut self) -> SystemHealthEvent {
        self.recent_transient_failures.clear();
        self.state = InternalState::Closed;
        SystemHealthEvent {
            subsystem: HealthSubsystem::CircuitBreaker,
            severity: HealthSeverity::Info,
            code: "OUTBOUND_MANUAL_RESET".to_owned(),
            message: "Circuit breaker manually reset to Closed; outbound actions re-enabled."
                .to_owned(),
        }
    }

    fn trip_open(
        &mut self,
        reason: String,
        manual_reset_required: bool,
        now: Instant,
        cooldown: Duration,
    ) -> Option<SystemHealthEvent> {
        self.state = InternalState::Open {
            reason: reason.clone(),
            manual_reset_required,
            opened_at: now,
            cooldown,
        };
        Some(SystemHealthEvent {
            subsystem: HealthSubsystem::CircuitBreaker,
            severity: HealthSeverity::Critical,
            code: "OUTBOUND_PAUSED".to_owned(),
            message: if manual_reset_required {
                format!("Outbound TikTok actions paused (manual reset required): {reason}")
            } else {
                format!(
                    "Outbound TikTok actions paused for {}s: {reason}",
                    cooldown.as_secs()
                )
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trips_on_429_recovers_via_half_open_and_doubles_cooldown_on_probe_failure() {
        let t0 = Instant::now();
        let mut cb = CircuitBreaker::new();
        assert_eq!(cb.snapshot(), CircuitBreakerState::Closed);

        // Single 429 trips immediately with 120s cooldown.
        let alert = cb
            .record_failure_at(TripSignal::RateLimited429, t0)
            .expect("429 must emit OUTBOUND_PAUSED");
        assert_eq!(alert.code, "OUTBOUND_PAUSED");
        assert_eq!(alert.severity, HealthSeverity::Critical);
        assert!(matches!(
            cb.snapshot(),
            CircuitBreakerState::Open {
                manual_reset_required: false,
                cooldown_sec: 120,
                ..
            }
        ));

        // Blocked before 120s elapses.
        assert!(matches!(
            cb.check_permit_at(t0 + Duration::from_secs(60)),
            BreakerPermit::Blocked { .. }
        ));

        // After 120s, allows 1 HalfOpen probe.
        let t1 = t0 + Duration::from_secs(120);
        assert_eq!(cb.check_permit_at(t1), BreakerPermit::Probe);
        assert_eq!(cb.snapshot(), CircuitBreakerState::HalfOpen);
        // Concurrent second request while probe is in flight is blocked.
        assert!(matches!(
            cb.check_permit_at(t1),
            BreakerPermit::Blocked { .. }
        ));

        // Probe failure doubles cooldown to 240s.
        let re_trip = cb
            .record_failure_at(TripSignal::RateLimited429, t1)
            .expect("failed probe must re-trip");
        assert_eq!(re_trip.code, "OUTBOUND_PAUSED");
        assert!(matches!(
            cb.snapshot(),
            CircuitBreakerState::Open {
                cooldown_sec: 240,
                ..
            }
        ));

        // After 240s, probe succeeds -> returns to Closed.
        let t2 = t1 + Duration::from_secs(240);
        assert_eq!(cb.check_permit_at(t2), BreakerPermit::Probe);
        let recovered = cb.record_success().expect("probe recovery emits Info");
        assert_eq!(recovered.code, "OUTBOUND_RECOVERED");
        assert_eq!(cb.snapshot(), CircuitBreakerState::Closed);
    }

    #[test]
    fn captcha_and_401_require_manual_reset() {
        let t0 = Instant::now();
        let mut cb = CircuitBreaker::new();

        let alert = cb
            .record_failure_at(TripSignal::CaptchaChallenge, t0)
            .expect("captcha must trip breaker");
        assert_eq!(alert.code, "OUTBOUND_PAUSED");
        assert!(matches!(
            cb.snapshot(),
            CircuitBreakerState::Open {
                manual_reset_required: true,
                ..
            }
        ));

        // Even after 1 hour, automatic probe must NOT happen.
        assert!(matches!(
            cb.check_permit_at(t0 + Duration::from_secs(3600)),
            BreakerPermit::Blocked {
                manual_reset_required: true,
                ..
            }
        ));

        // Manual reset restores Closed.
        let reset = cb.manual_reset();
        assert_eq!(reset.code, "OUTBOUND_MANUAL_RESET");
        assert_eq!(cb.snapshot(), CircuitBreakerState::Closed);
        assert_eq!(cb.check_permit_at(t0 + Duration::from_secs(3601)), BreakerPermit::Allowed);
    }

    #[test]
    fn three_consecutive_5xx_within_60s_trips_breaker() {
        let t0 = Instant::now();
        let mut cb = CircuitBreaker::new();

        assert!(
            cb.record_failure_at(TripSignal::ServerErrorOrTimeout("502".to_owned()), t0)
                .is_none()
        );
        assert!(
            cb.record_failure_at(
                TripSignal::ServerErrorOrTimeout("503".to_owned()),
                t0 + Duration::from_secs(10),
            )
            .is_none()
        );
        let trip = cb
            .record_failure_at(
                TripSignal::ServerErrorOrTimeout("timeout".to_owned()),
                t0 + Duration::from_secs(20),
            )
            .expect("3rd consecutive 5xx within 60s must trip");
        assert_eq!(trip.code, "OUTBOUND_PAUSED");
        assert!(cb.snapshot().is_open());
    }
}
