//! Authenticated outbound TikTok [`ActionDispatcher`] gated by the
//! [`OutboundRateLimiter`] and [`CircuitBreaker`] (SRS Section 4.4, `R.01`).

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::Client;
use tokio::sync::{Mutex, mpsc, watch};
use ttl_protocol::{CircuitBreakerState, CoreEvent, OutboundAction};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::circuit_breaker::{BreakerPermit, CircuitBreaker, TripSignal};
use crate::error::ActionError;
use crate::rate_limiter::{ActionClass, OutboundRateLimiter};

/// Sensitive session cookies attached exclusively to an authenticated `HttpActionTransport`.
/// Automatically zeroized on drop and redacted in `Debug` output.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct AuthSessionCookies {
    /// TikTok `sessionid` cookie.
    pub session_id: String,
    /// TikTok `tt-target-idc` routing cookie.
    pub tt_target_idc: String,
}

impl AuthSessionCookies {
    /// Creates a new cookie container.
    #[must_use]
    pub fn new(session_id: impl Into<String>, tt_target_idc: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            tt_target_idc: tt_target_idc.into(),
        }
    }

    fn cookie_header_value(&self) -> Zeroizing<String> {
        let header = if self.tt_target_idc.is_empty() {
            format!("sessionid={}", self.session_id)
        } else {
            format!(
                "sessionid={}; tt-target-idc={}",
                self.session_id, self.tt_target_idc
            )
        };
        Zeroizing::new(header)
    }
}

impl fmt::Debug for AuthSessionCookies {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthSessionCookies")
            .field("session_id", &"[REDACTED]")
            .field("tt_target_idc", &"[REDACTED]")
            .finish()
    }
}

/// Pluggable async transport executing outbound TikTok Webcast API calls.
#[async_trait]
pub trait ActionTransport: Send + Sync {
    /// Sends one authenticated outbound action to TikTok Live.
    async fn execute(
        &self,
        room_id: Option<&str>,
        action: &OutboundAction,
    ) -> Result<(), ActionError>;
}

/// Production HTTP transport using `reqwest` (`rustls-tls`) with authenticated cookies.
#[derive(Debug)]
pub struct HttpActionTransport {
    client: Client,
    base_url: String,
    cookies: AuthSessionCookies,
}

impl HttpActionTransport {
    /// Default TikTok Webcast API base URL.
    pub const DEFAULT_BASE_URL: &'static str = "https://webcast.tiktok.com/webcast";

    /// Creates a new authenticated HTTP transport targeting TikTok Webcast endpoints.
    #[must_use]
    pub fn new(cookies: AuthSessionCookies) -> Self {
        Self::with_base_url(Self::DEFAULT_BASE_URL, cookies)
    }

    /// Creates an HTTP transport targeting a custom base URL (useful for local proxies/tests).
    #[must_use]
    pub fn with_base_url(base_url: impl Into<String>, cookies: AuthSessionCookies) -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            cookies,
        }
    }
}

#[async_trait]
impl ActionTransport for HttpActionTransport {
    async fn execute(
        &self,
        room_id: Option<&str>,
        action: &OutboundAction,
    ) -> Result<(), ActionError> {
        let room_id = room_id.unwrap_or_default();
        let (endpoint, body) = match action {
            OutboundAction::SendChat { text, .. } => (
                format!("{}/room/chat/", self.base_url),
                serde_json::json!({ "room_id": room_id, "content": text }),
            ),
            OutboundAction::PinComment { message_id } => (
                format!("{}/room/pin/", self.base_url),
                serde_json::json!({ "room_id": room_id, "msg_id": message_id }),
            ),
            OutboundAction::MuteUser {
                target_user_id,
                duration_sec,
            } => (
                format!("{}/room/silence/", self.base_url),
                serde_json::json!({
                    "room_id": room_id,
                    "user_id": target_user_id.as_str(),
                    "duration": duration_sec,
                }),
            ),
            OutboundAction::UnmuteUser { target_user_id } => (
                format!("{}/room/unsilence/", self.base_url),
                serde_json::json!({
                    "room_id": room_id,
                    "user_id": target_user_id.as_str(),
                }),
            ),
            OutboundAction::BanUser { target_user_id } => (
                format!("{}/room/kick/", self.base_url),
                serde_json::json!({
                    "room_id": room_id,
                    "user_id": target_user_id.as_str(),
                }),
            ),
        };

        let cookie_header = self.cookies.cookie_header_value();
        let response = self
            .client
            .post(&endpoint)
            .header("Cookie", cookie_header.as_str())
            .json(&body)
            .send()
            .await
            .map_err(|err| {
                if err.is_timeout() {
                    ActionError::Timeout
                } else {
                    ActionError::Transport(err.to_string())
                }
            })?;

        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();

        if status == 429 {
            return Err(ActionError::RateLimited429);
        }
        if status == 401 || status == 403 {
            return Err(ActionError::SessionInvalidated(status));
        }
        if (500..=599).contains(&status) {
            return Err(ActionError::ServerError {
                status,
                detail: text.chars().take(120).collect(),
            });
        }
        if text.to_ascii_lowercase().contains("captcha")
            || text.to_ascii_lowercase().contains("verify_check")
        {
            return Err(ActionError::CaptchaChallenge);
        }
        if !(200..=299).contains(&status) {
            return Err(ActionError::Transport(format!("HTTP {status}")));
        }

        Ok(())
    }
}

/// Deterministic mock [`ActionTransport`] for offline tests of rate limiting,
/// circuit breaker tripping (429 / captcha / 5xx), and `HalfOpen` recovery.
#[derive(Debug)]
pub struct MockActionTransport {
    scripted: StdMutex<VecDeque<Result<(), ActionError>>>,
    fallback: StdMutex<Result<(), ActionError>>,
    executed: StdMutex<Vec<OutboundAction>>,
}

impl Default for MockActionTransport {
    fn default() -> Self {
        Self::always_ok()
    }
}

impl MockActionTransport {
    /// Creates a mock transport that succeeds on every action.
    #[must_use]
    pub fn always_ok() -> Self {
        Self {
            scripted: StdMutex::new(VecDeque::new()),
            fallback: StdMutex::new(Ok(())),
            executed: StdMutex::new(Vec::new()),
        }
    }

    /// Creates a mock transport with a scripted sequence of responses followed by `fallback`.
    #[must_use]
    pub fn scripted(
        responses: Vec<Result<(), ActionError>>,
        fallback: Result<(), ActionError>,
    ) -> Self {
        Self {
            scripted: StdMutex::new(responses.into()),
            fallback: StdMutex::new(fallback),
            executed: StdMutex::new(Vec::new()),
        }
    }

    /// Returns a snapshot of all actions that reached the transport.
    #[must_use]
    pub fn executed_actions(&self) -> Vec<OutboundAction> {
        self.executed
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl ActionTransport for MockActionTransport {
    async fn execute(
        &self,
        _room_id: Option<&str>,
        action: &OutboundAction,
    ) -> Result<(), ActionError> {
        if let Ok(mut log) = self.executed.lock() {
            log.push(action.clone());
        }
        let next = self.scripted.lock().ok().and_then(|mut q| q.pop_front());
        match next {
            Some(res) => res,
            None => self
                .fallback
                .lock()
                .map(|g| g.clone())
                .unwrap_or(Ok(())),
        }
    }
}

/// Gated outbound action dispatcher combining [`CircuitBreaker`], [`OutboundRateLimiter`],
/// and [`ActionTransport`]. Attached exclusively to `IngestSession<Authenticated>`.
pub struct ActionDispatcher {
    transport: Arc<dyn ActionTransport>,
    rate_limiter: Mutex<OutboundRateLimiter>,
    circuit_breaker: Mutex<CircuitBreaker>,
    breaker_state_tx: watch::Sender<CircuitBreakerState>,
    health_tx: Option<mpsc::Sender<CoreEvent>>,
}

impl fmt::Debug for ActionDispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActionDispatcher")
            .field("circuit_breaker_state", &self.circuit_breaker_state())
            .finish()
    }
}

impl ActionDispatcher {
    /// Constructs a new [`ActionDispatcher`] with SRS 4.4 default rate limits and circuit breaker.
    #[must_use]
    pub fn new(
        transport: Arc<dyn ActionTransport>,
        health_tx: Option<mpsc::Sender<CoreEvent>>,
    ) -> Self {
        Self::with_components(
            transport,
            OutboundRateLimiter::new(),
            CircuitBreaker::new(),
            health_tx,
        )
    }

    /// Constructs a dispatcher with explicit rate limiter and circuit breaker instances (for tests).
    #[must_use]
    pub fn with_components(
        transport: Arc<dyn ActionTransport>,
        rate_limiter: OutboundRateLimiter,
        circuit_breaker: CircuitBreaker,
        health_tx: Option<mpsc::Sender<CoreEvent>>,
    ) -> Self {
        let initial = circuit_breaker.snapshot();
        let (breaker_state_tx, _) = watch::channel(initial);
        Self {
            transport,
            rate_limiter: Mutex::new(rate_limiter),
            circuit_breaker: Mutex::new(circuit_breaker),
            breaker_state_tx,
            health_tx,
        }
    }

    /// Returns a live watch receiver for [`CircuitBreakerState`] updates.
    #[must_use]
    pub fn subscribe_breaker_state(&self) -> watch::Receiver<CircuitBreakerState> {
        self.breaker_state_tx.subscribe()
    }

    /// Returns the current [`CircuitBreakerState`] without blocking.
    #[must_use]
    pub fn circuit_breaker_state(&self) -> CircuitBreakerState {
        self.breaker_state_tx.borrow().clone()
    }

    /// Manually resets the circuit breaker back to `Closed` and emits a `SystemHealth` event.
    pub async fn manual_reset_circuit_breaker(&self) {
        let (alert, state) = {
            let mut cb = self.circuit_breaker.lock().await;
            let alert = cb.manual_reset();
            (alert, cb.snapshot())
        };
        let _ = self.breaker_state_tx.send_replace(state);
        self.emit_health(alert).await;
    }

    /// Dispatches an outbound TikTok action through the Circuit Breaker and Rate Limiter.
    pub async fn dispatch(
        &self,
        room_id: Option<&str>,
        action: OutboundAction,
    ) -> Result<(), ActionError> {
        self.dispatch_at(room_id, action, Instant::now()).await
    }

    /// Dispatches an outbound action evaluated at a deterministic `Instant` (ideal for tests).
    pub async fn dispatch_at(
        &self,
        room_id: Option<&str>,
        action: OutboundAction,
        now: Instant,
    ) -> Result<(), ActionError> {
        // Guard 1: Circuit Breaker
        let permit = {
            let mut cb = self.circuit_breaker.lock().await;
            let permit = cb.check_permit_at(now);
            let _ = self.breaker_state_tx.send_replace(cb.snapshot());
            permit
        };
        if let BreakerPermit::Blocked {
            reason,
            manual_reset_required,
        } = permit
        {
            return Err(ActionError::CircuitBreakerOpen {
                reason,
                manual_reset_required,
            });
        }

        // Guard 2: Token Bucket Rate Limiter (per-class + Global Outbound Cap)
        let class = ActionClass::of(&action);
        loop {
            let wait_opt = {
                let mut rl = self.rate_limiter.lock().await;
                rl.try_acquire_at(class, Instant::now().max(now)).err()
            };
            match wait_opt {
                None => break,
                Some(wait) => {
                    tokio::time::sleep(wait).await;
                }
            }
        }

        // Execute outbound transport call (never hold locks across .await).
        let result = self.transport.execute(room_id, &action).await;

        // Update Circuit Breaker from transport outcome.
        let (health_opt, state) = {
            let mut cb = self.circuit_breaker.lock().await;
            let alert = match &result {
                Ok(()) => cb.record_success(),
                Err(ActionError::RateLimited429) => {
                    cb.record_failure_at(TripSignal::RateLimited429, now)
                }
                Err(ActionError::CaptchaChallenge) => {
                    cb.record_failure_at(TripSignal::CaptchaChallenge, now)
                }
                Err(ActionError::SessionInvalidated(code)) => {
                    cb.record_failure_at(TripSignal::SessionInvalidated(*code), now)
                }
                Err(ActionError::ServerError { status, detail }) => cb.record_failure_at(
                    TripSignal::ServerErrorOrTimeout(format!("HTTP {status}: {detail}")),
                    now,
                ),
                Err(ActionError::Timeout) => cb.record_failure_at(
                    TripSignal::ServerErrorOrTimeout("timeout".to_owned()),
                    now,
                ),
                Err(_) => None,
            };
            (alert, cb.snapshot())
        };

        let _ = self.breaker_state_tx.send_replace(state);
        if let Some(alert) = health_opt {
            self.emit_health(alert).await;
        }

        result
    }

    async fn emit_health(&self, event: ttl_protocol::SystemHealthEvent) {
        if let Some(tx) = &self.health_tx {
            let _ = tx.send(CoreEvent::SystemHealth(Box::new(event))).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use ttl_protocol::{HealthSeverity, HealthSubsystem, ViewerId};

    use super::*;

    #[tokio::test]
    async fn dispatcher_trips_on_429_blocks_subsequent_and_recovers_on_half_open_probe() {
        let transport = Arc::new(MockActionTransport::scripted(
            vec![Err(ActionError::RateLimited429)],
            Ok(()),
        ));
        let (health_tx, mut health_rx) = mpsc::channel(16);
        let t0 = Instant::now();
        let cb = CircuitBreaker::with_cooldowns(Duration::from_secs(120), Duration::from_secs(900));
        let dispatcher = ActionDispatcher::with_components(
            transport.clone(),
            OutboundRateLimiter::new_at(t0),
            cb,
            Some(health_tx),
        );

        let mute = OutboundAction::MuteUser {
            target_user_id: ViewerId::new("42"),
            duration_sec: 300,
        };

        // 1. First call returns 429 -> trips Circuit Breaker & emits OUTBOUND_PAUSED.
        let err = dispatcher
            .dispatch_at(Some("room1"), mute.clone(), t0)
            .await
            .unwrap_err();
        assert_eq!(err, ActionError::RateLimited429);
        assert!(dispatcher.circuit_breaker_state().is_open());

        let health = health_rx.try_recv().unwrap();
        match health {
            CoreEvent::SystemHealth(h) => {
                assert_eq!(h.subsystem, HealthSubsystem::CircuitBreaker);
                assert_eq!(h.severity, HealthSeverity::Critical);
                assert_eq!(h.code, "OUTBOUND_PAUSED");
            }
            _ => panic!("expected SystemHealth"),
        }

        // 2. While Open, calls are blocked without touching transport.
        let blocked = dispatcher
            .dispatch_at(Some("room1"), mute.clone(), t0 + Duration::from_secs(10))
            .await
            .unwrap_err();
        assert!(matches!(blocked, ActionError::CircuitBreakerOpen { .. }));
        assert_eq!(transport.executed_actions().len(), 1);

        // 3. After 120s cooldown, HalfOpen probe executes and recovers to Closed.
        dispatcher
            .dispatch_at(Some("room1"), mute, t0 + Duration::from_secs(121))
            .await
            .unwrap();
        assert_eq!(dispatcher.circuit_breaker_state(), CircuitBreakerState::Closed);
        assert_eq!(transport.executed_actions().len(), 2);
    }

    #[tokio::test]
    async fn dispatcher_captcha_requires_manual_reset() {
        let transport = Arc::new(MockActionTransport::scripted(
            vec![Err(ActionError::CaptchaChallenge)],
            Ok(()),
        ));
        let t0 = Instant::now();
        let dispatcher = ActionDispatcher::with_components(
            transport,
            OutboundRateLimiter::new_at(t0),
            CircuitBreaker::new(),
            None,
        );

        let chat = OutboundAction::SendChat {
            text: "hello".to_owned(),
            is_mod_priority: false,
        };
        let err = dispatcher
            .dispatch_at(Some("room1"), chat.clone(), t0)
            .await
            .unwrap_err();
        assert_eq!(err, ActionError::CaptchaChallenge);

        // Even after 1 hour, still blocked until manual reset.
        let blocked = dispatcher
            .dispatch_at(Some("room1"), chat.clone(), t0 + Duration::from_secs(3600))
            .await
            .unwrap_err();
        assert!(matches!(
            blocked,
            ActionError::CircuitBreakerOpen {
                manual_reset_required: true,
                ..
            }
        ));

        dispatcher.manual_reset_circuit_breaker().await;
        assert_eq!(dispatcher.circuit_breaker_state(), CircuitBreakerState::Closed);
        dispatcher
            .dispatch_at(Some("room1"), chat, t0 + Duration::from_secs(3601))
            .await
            .unwrap();
    }
}
