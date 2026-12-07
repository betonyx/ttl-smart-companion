//! Authenticated outbound TikTok [`ActionDispatcher`] gated by the
//! [`OutboundRateLimiter`] and [`CircuitBreaker`] (SRS Section 4.4, `R.01`).

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::Client;
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use ttl_protocol::{
    CircuitBreakerState, CoreEvent, HealthSeverity, HealthSubsystem, OutboundAction,
    SystemHealthEvent,
};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::circuit_breaker::{BreakerPermit, CircuitBreaker, TripSignal};
use crate::error::ActionError;
use crate::python_bridge::BridgeOutboundRequest;
use crate::rate_limiter::{ActionClass, OutboundRateLimiter};
use crate::signer::DEFAULT_BROWSER_USER_AGENT;

/// Default hard minimum interval between any two outbound TikTok write actions (`3500 ms`).
/// Protects secondary moderator bot accounts from shadowbans and captcha loops.
pub const DEFAULT_OUTBOUND_WRITE_COOLDOWN: Duration = Duration::from_millis(3500);

/// Absolute minimum safety floor for configurable outbound write cooldowns (`2000 ms`).
pub const MIN_OUTBOUND_WRITE_COOLDOWN: Duration = Duration::from_millis(2000);

/// Health alert code emitted when an outbound write burst is rejected by the cooldown limiter.
pub const TIKTOK_WRITE_RATE_LIMITED_CODE: &str = "TIKTOK_WRITE_RATE_LIMITED";

/// Health alert code emitted when TikTok blocks an outbound write action (401/403/captcha/WAF).
pub const TIKTOK_ACTION_BLOCKED_CODE: &str = "TIKTOK_ACTION_BLOCKED";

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
            .user_agent(DEFAULT_BROWSER_USER_AGENT)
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
        let room_id = room_id.map(str::trim).filter(|r| !r.is_empty()).ok_or_else(|| {
            ActionError::Transport(
                "no active TikTok room_id; connect to a live room before sending outbound actions"
                    .to_owned(),
            )
        })?;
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
            .header(reqwest::header::REFERER, "https://www.tiktok.com/")
            .json(&body)
            .send()
            .await
            .map_err(|err| {
                if err.is_timeout() {
                    ActionError::Timeout
                } else {
                    ActionError::Transport(err.without_url().to_string())
                }
            })?;

        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let lower = text.to_ascii_lowercase();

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
        if lower.contains("captcha")
            || lower.contains("verify_check")
            || lower.contains("slardarwaf")
            || lower.contains("waf_js")
        {
            return Err(ActionError::CaptchaChallenge);
        }
        if !(200..=299).contains(&status) {
            return Err(ActionError::Transport(format!("HTTP {status}")));
        }

        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text)
            && let Some(status_code) = json.get("status_code").and_then(serde_json::Value::as_i64)
            && status_code != 0
        {
            if status_code == 401 || status_code == 403 || status_code == 20003 {
                return Err(ActionError::SessionInvalidated(401));
            }
            if status_code == 10000 || status_code == 10001 {
                return Err(ActionError::CaptchaChallenge);
            }
            let prompts = json
                .pointer("/data/prompts")
                .or_else(|| json.pointer("/data/message"))
                .or_else(|| json.get("message"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("TikTok rejected outbound action");
            return Err(ActionError::Transport(format!(
                "TikTok status_code={status_code}: {}",
                prompts.chars().take(120).collect::<String>()
            )));
        }

        Ok(())
    }
}

/// Dynamic [`ActionTransport`] that routes outbound actions through an active
/// `PythonBridge` subprocess when connected via `PythonBridge`, and falls back
/// to native [`HttpActionTransport`] for `EulerStream` / `DirectLocal` sessions.
#[derive(Debug)]
pub struct HybridActionTransport {
    http: HttpActionTransport,
    bridge_tx: Arc<StdRwLock<Option<mpsc::Sender<BridgeOutboundRequest>>>>,
}

impl HybridActionTransport {
    /// Creates a new hybrid transport backed by `HttpActionTransport` and a shared
    /// optional `PythonBridge` action channel.
    #[must_use]
    pub fn new(
        cookies: AuthSessionCookies,
        bridge_tx: Arc<StdRwLock<Option<mpsc::Sender<BridgeOutboundRequest>>>>,
    ) -> Self {
        Self {
            http: HttpActionTransport::new(cookies),
            bridge_tx,
        }
    }
}

#[async_trait]
impl ActionTransport for HybridActionTransport {
    async fn execute(
        &self,
        room_id: Option<&str>,
        action: &OutboundAction,
    ) -> Result<(), ActionError> {
        let active_bridge = self
            .bridge_tx
            .read()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(tx) = active_bridge {
            let (reply_tx, reply_rx) = oneshot::channel();
            let req = BridgeOutboundRequest {
                action: action.clone(),
                reply_tx,
            };
            if tx.send(req).await.is_err() {
                return Err(ActionError::Transport(
                    "PythonBridge action channel closed".to_owned(),
                ));
            }
            return match tokio::time::timeout(Duration::from_secs(12), reply_rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => Err(ActionError::Transport(
                    "PythonBridge dropped outbound action response".to_owned(),
                )),
                Err(_) => Err(ActionError::Timeout),
            };
        }

        self.http.execute(room_id, action).await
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

/// Hard safety cooldown gate enforcing a minimum interval (floor `>= 2000 ms`,
/// default `3500 ms`) between any two outbound TikTok write actions.
#[derive(Debug)]
struct WriteCooldownGate {
    cooldown: Duration,
    last_write: Option<Instant>,
}

impl WriteCooldownGate {
    fn new(cooldown: Duration) -> Self {
        Self {
            cooldown: cooldown.max(MIN_OUTBOUND_WRITE_COOLDOWN),
            last_write: None,
        }
    }

    fn try_acquire_at(&mut self, now: Instant) -> Result<(), Duration> {
        if let Some(prev) = self.last_write {
            let elapsed = now.saturating_duration_since(prev);
            if elapsed < self.cooldown {
                return Err(self.cooldown.saturating_sub(elapsed));
            }
        }
        self.last_write = Some(now);
        Ok(())
    }
}

/// Gated outbound action dispatcher combining [`CircuitBreaker`], hard write cooldown
/// (`>= 2000 ms`, default `3500 ms`), [`OutboundRateLimiter`], and [`ActionTransport`].
/// Attached exclusively to `IngestSession<Authenticated>`.
pub struct ActionDispatcher {
    transport: Arc<dyn ActionTransport>,
    write_cooldown: Mutex<WriteCooldownGate>,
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
    /// Constructs a new [`ActionDispatcher`] with default `3500 ms` write cooldown,
    /// SRS 4.4 token-bucket rate limits, and circuit breaker.
    #[must_use]
    pub fn new(
        transport: Arc<dyn ActionTransport>,
        health_tx: Option<mpsc::Sender<CoreEvent>>,
    ) -> Self {
        Self::with_cooldown_and_components(
            transport,
            DEFAULT_OUTBOUND_WRITE_COOLDOWN,
            OutboundRateLimiter::new(),
            CircuitBreaker::new(),
            health_tx,
        )
    }

    /// Constructs a new [`ActionDispatcher`] with a custom write cooldown clamped to
    /// the safety floor [`MIN_OUTBOUND_WRITE_COOLDOWN`] (`2000 ms`).
    #[must_use]
    pub fn with_write_cooldown(
        transport: Arc<dyn ActionTransport>,
        write_cooldown: Duration,
        health_tx: Option<mpsc::Sender<CoreEvent>>,
    ) -> Self {
        Self::with_cooldown_and_components(
            transport,
            write_cooldown,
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
        Self::with_cooldown_and_components(
            transport,
            DEFAULT_OUTBOUND_WRITE_COOLDOWN,
            rate_limiter,
            circuit_breaker,
            health_tx,
        )
    }

    /// Constructs a dispatcher with explicit cooldown (clamped to `>= 2000 ms`), rate limiter,
    /// and circuit breaker instances.
    #[must_use]
    pub fn with_cooldown_and_components(
        transport: Arc<dyn ActionTransport>,
        write_cooldown: Duration,
        rate_limiter: OutboundRateLimiter,
        circuit_breaker: CircuitBreaker,
        health_tx: Option<mpsc::Sender<CoreEvent>>,
    ) -> Self {
        let initial = circuit_breaker.snapshot();
        let (breaker_state_tx, _) = watch::channel(initial);
        Self {
            transport,
            write_cooldown: Mutex::new(WriteCooldownGate::new(write_cooldown)),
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

        // Guard 2: Hard Outbound Write Cooldown (default 3500 ms, floor >= 2000 ms).
        // Rejects excess bursts cleanly with TIKTOK_WRITE_RATE_LIMITED instead of
        // hammering TikTok endpoints.
        let cooldown_res = {
            let mut gate = self.write_cooldown.lock().await;
            gate.try_acquire_at(now)
        };
        if let Err(remaining) = cooldown_res {
            let retry_after_ms = u64::try_from(remaining.as_millis())
                .unwrap_or(u64::MAX)
                .max(1);
            self.emit_health(SystemHealthEvent {
                subsystem: HealthSubsystem::TikTokIngest,
                severity: HealthSeverity::Warn,
                code: TIKTOK_WRITE_RATE_LIMITED_CODE.to_owned(),
                message: format!(
                    "Outbound TikTok write rate-limited to protect bot account; retry in {retry_after_ms} ms."
                ),
            })
            .await;
            return Err(ActionError::WriteRateLimited { retry_after_ms });
        }

        // Guard 3: Token Bucket Rate Limiter (per-class + Global Outbound Cap)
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

        // Surface 401/403/captcha/WAF/429 blocks honestly as TIKTOK_ACTION_BLOCKED.
        if let Err(
            ref err @ (ActionError::SessionInvalidated(_)
            | ActionError::CaptchaChallenge
            | ActionError::RateLimited429),
        ) = result
        {
            self.emit_health(SystemHealthEvent {
                subsystem: HealthSubsystem::TikTokIngest,
                severity: HealthSeverity::Warn,
                code: TIKTOK_ACTION_BLOCKED_CODE.to_owned(),
                message: format!("Outbound TikTok action blocked: {err}"),
            })
            .await;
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

    #[tokio::test]
    async fn outbound_write_cooldown_enforces_default_3500ms_and_clamps_floor_to_2000ms() {
        let transport = Arc::new(MockActionTransport::always_ok());
        let (health_tx, mut health_rx) = mpsc::channel(16);
        let t0 = Instant::now();
        let dispatcher = ActionDispatcher::with_cooldown_and_components(
            transport.clone(),
            DEFAULT_OUTBOUND_WRITE_COOLDOWN,
            OutboundRateLimiter::new_at(t0),
            CircuitBreaker::new(),
            Some(health_tx),
        );

        let chat = OutboundAction::SendChat {
            text: "hello".to_owned(),
            is_mod_priority: true,
        };

        // First write succeeds immediately.
        dispatcher
            .dispatch_at(Some("room1"), chat.clone(), t0)
            .await
            .unwrap();
        assert_eq!(transport.executed_actions().len(), 1);

        // Excess burst at +1000 ms is rejected cleanly with TIKTOK_WRITE_RATE_LIMITED.
        let err = dispatcher
            .dispatch_at(Some("room1"), chat.clone(), t0 + Duration::from_millis(1000))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ActionError::WriteRateLimited { retry_after_ms } if retry_after_ms >= 2400
        ));
        assert_eq!(transport.executed_actions().len(), 1);

        let health = health_rx.try_recv().unwrap();
        match health {
            CoreEvent::SystemHealth(h) => {
                assert_eq!(h.subsystem, HealthSubsystem::TikTokIngest);
                assert_eq!(h.severity, HealthSeverity::Warn);
                assert_eq!(h.code, TIKTOK_WRITE_RATE_LIMITED_CODE);
            }
            _ => panic!("expected SystemHealth"),
        }

        // After 3500 ms, next write succeeds.
        dispatcher
            .dispatch_at(Some("room1"), chat.clone(), t0 + Duration::from_millis(3500))
            .await
            .unwrap();
        assert_eq!(transport.executed_actions().len(), 2);

        // Attempting to configure below floor (e.g. 500 ms) is clamped to 2000 ms.
        let transport_floor = Arc::new(MockActionTransport::always_ok());
        let floor_dispatcher = ActionDispatcher::with_cooldown_and_components(
            transport_floor.clone(),
            Duration::from_millis(500),
            OutboundRateLimiter::new_at(t0),
            CircuitBreaker::new(),
            None,
        );
        floor_dispatcher
            .dispatch_at(Some("room1"), chat.clone(), t0)
            .await
            .unwrap();
        assert!(matches!(
            floor_dispatcher
                .dispatch_at(Some("room1"), chat.clone(), t0 + Duration::from_millis(1999))
                .await,
            Err(ActionError::WriteRateLimited { .. })
        ));
        floor_dispatcher
            .dispatch_at(Some("room1"), chat, t0 + Duration::from_millis(2000))
            .await
            .unwrap();
        assert_eq!(transport_floor.executed_actions().len(), 2);
    }

    #[tokio::test]
    async fn dispatcher_emits_tiktok_action_blocked_on_401_403_and_captcha() {
        let transport = Arc::new(MockActionTransport::scripted(
            vec![Err(ActionError::SessionInvalidated(403))],
            Ok(()),
        ));
        let (health_tx, mut health_rx) = mpsc::channel(16);
        let t0 = Instant::now();
        let dispatcher = ActionDispatcher::with_components(
            transport,
            OutboundRateLimiter::new_at(t0),
            CircuitBreaker::new(),
            Some(health_tx),
        );

        let err = dispatcher
            .dispatch_at(
                Some("room1"),
                OutboundAction::SendChat {
                    text: "test".to_owned(),
                    is_mod_priority: true,
                },
                t0,
            )
            .await
            .unwrap_err();
        assert_eq!(err, ActionError::SessionInvalidated(403));

        let mut codes = Vec::new();
        while let Ok(ev) = health_rx.try_recv() {
            if let CoreEvent::SystemHealth(h) = ev {
                codes.push((h.subsystem, h.severity, h.code));
            }
        }
        assert!(codes.iter().any(|(sub, sev, code)| {
            *sub == HealthSubsystem::TikTokIngest
                && *sev == HealthSeverity::Warn
                && code == TIKTOK_ACTION_BLOCKED_CODE
        }));
    }
}
