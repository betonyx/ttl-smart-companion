//! Loopback-only (`127.0.0.1`) WebSocket server for the Chromium MV3 Live Center Browser Bridge
//! extension (`addons/browser-bridge-ext/`).
//!
//! Security & concurrency invariants:
//! - Binds strictly to `127.0.0.1:<port>` on path `/bridge`.
//! - Authenticates every upgrade with a 32-byte random hex token compared in constant time.
//! - Accepts trusted browser `Origin` headers (`chrome-extension://`, `https://livecenter.tiktok.com`,
//!   `https://www.tiktok.com`, or absent `Origin` on loopback).
//! - Allows at most **1 active client** at a time (a new valid connection replaces any stale one).
//! - Never logs the auth token or exposes it in `Debug` output.

use std::collections::HashMap;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use ttl_protocol::{
    BROWSER_BRIDGE_WS_PATH, BridgeClientMessage, BridgeModActionKind, BridgeServerMessage,
    BrowserBridgeStatus, CoreEvent, HealthSeverity, HealthSubsystem, OutboundAction,
    SystemHealthEvent, TikTokMuteDuration,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::actions::ActionTransport;
use crate::error::ActionError;

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
const ACTION_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_WS_TEXT_BYTES: usize = 64 * 1024;

/// Chat message observed via Live Center DOM `MutationObserver` for failover ingest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomChatPayload {
    /// Viewer handle (`@username` or normalized handle).
    pub user: String,
    /// Viewer display nickname.
    pub nickname: String,
    /// Observed chat message text.
    pub text: String,
    /// Optional Unix timestamp in milliseconds.
    pub timestamp: Option<i64>,
    /// Whether the DOM row shows a TikTok moderator badge.
    pub is_mod: bool,
}

struct OutboundBridgeCmd {
    message: BridgeServerMessage,
    reply_tx: oneshot::Sender<Result<(), ActionError>>,
}

struct ActiveClientSlot {
    client_id: u64,
    ready: bool,
    cmd_tx: mpsc::Sender<OutboundBridgeCmd>,
    cancel: CancellationToken,
}

struct BridgeShared {
    port: u16,
    token: StdRwLock<Zeroizing<String>>,
    active: StdRwLock<Option<ActiveClientSlot>>,
    next_client_id: AtomicU64,
    status_tx: watch::Sender<BrowserBridgeStatus>,
    health_tx: Option<mpsc::Sender<CoreEvent>>,
    dom_chat_tx: Option<mpsc::Sender<DomChatPayload>>,
}

impl fmt::Debug for BridgeShared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BridgeShared")
            .field("port", &self.port)
            .field("token", &"[REDACTED]")
            .field("status", &*self.status_tx.borrow())
            .finish()
    }
}

/// Cloneable handle to the running loopback Browser Bridge server.
#[derive(Clone, Debug)]
pub struct BrowserBridgeHandle {
    shared: Arc<BridgeShared>,
    bound_addr: SocketAddr,
}

impl BrowserBridgeHandle {
    /// Returns the actual bound loopback socket address (`127.0.0.1:<port>`).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.bound_addr
    }

    /// Returns a live watch receiver for [`BrowserBridgeStatus`] updates.
    #[must_use]
    pub fn subscribe_status(&self) -> watch::Receiver<BrowserBridgeStatus> {
        self.shared.status_tx.subscribe()
    }

    /// Returns the current [`BrowserBridgeStatus`] snapshot without blocking.
    #[must_use]
    pub fn status(&self) -> BrowserBridgeStatus {
        self.shared.status_tx.borrow().clone()
    }

    /// Returns `true` when an authenticated extension client is connected and `ready == true`.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.shared.status_tx.borrow().is_ready()
    }

    /// Rotates the active authentication token and disconnects any currently connected client.
    pub fn rotate_token(&self, new_token: Zeroizing<String>) {
        if let Ok(mut guard) = self.shared.token.write() {
            *guard = new_token;
        }
        let stale_cancel = self
            .shared
            .active
            .write()
            .ok()
            .and_then(|mut slot| slot.take())
            .map(|s| s.cancel);
        if let Some(cancel) = stale_cancel {
            cancel.cancel();
        }
        let _ = self.shared.status_tx.send_replace(BrowserBridgeStatus {
            connected: false,
            ready: false,
            port: self.shared.port,
            page_url: None,
            extension_version: None,
        });
    }

    /// Dispatches an [`OutboundAction`] through the connected Live Center Browser Bridge extension.
    pub async fn execute_action(&self, action: &OutboundAction) -> Result<(), ActionError> {
        let req_id = Uuid::now_v7().to_string();
        let message = match action {
            OutboundAction::SendChat { text, .. } => BridgeServerMessage::SendChat {
                id: req_id,
                text: text.clone(),
            },
            OutboundAction::MuteUser {
                target_user_id,
                target_username,
                target_nickname,
                duration_sec,
            } => {
                let target = resolve_target_handle(target_username.as_deref(), target_user_id.as_str());
                let normalized = TikTokMuteDuration::from_seconds(*duration_sec);
                BridgeServerMessage::ModAction {
                    id: req_id,
                    action: BridgeModActionKind::Mute,
                    target_user: Some(target),
                    target_nickname: clean_optional_nickname(target_nickname.as_deref()),
                    duration_seconds: Some(normalized.as_bridge_seconds()),
                    text: None,
                }
            }
            OutboundAction::BanUser {
                target_user_id,
                target_username,
                target_nickname,
            } => {
                let target = resolve_target_handle(target_username.as_deref(), target_user_id.as_str());
                BridgeServerMessage::ModAction {
                    id: req_id,
                    action: BridgeModActionKind::Ban,
                    target_user: Some(target),
                    target_nickname: clean_optional_nickname(target_nickname.as_deref()),
                    duration_seconds: None,
                    text: None,
                }
            }
            OutboundAction::UnmuteUser {
                target_user_id,
                target_username,
                target_nickname,
            } => {
                let target = resolve_target_handle(target_username.as_deref(), target_user_id.as_str());
                BridgeServerMessage::ModAction {
                    id: req_id,
                    action: BridgeModActionKind::Unmute,
                    target_user: Some(target),
                    target_nickname: clean_optional_nickname(target_nickname.as_deref()),
                    duration_seconds: None,
                    text: None,
                }
            }
            OutboundAction::UnbanUser {
                target_user_id,
                target_username,
                target_nickname,
            } => {
                let target = resolve_target_handle(target_username.as_deref(), target_user_id.as_str());
                BridgeServerMessage::ModAction {
                    id: req_id,
                    action: BridgeModActionKind::Unban,
                    target_user: Some(target),
                    target_nickname: clean_optional_nickname(target_nickname.as_deref()),
                    duration_seconds: None,
                    text: None,
                }
            }
            OutboundAction::PinComment { text } => BridgeServerMessage::ModAction {
                id: req_id,
                action: BridgeModActionKind::Pin,
                target_user: None,
                target_nickname: None,
                duration_seconds: None,
                text: Some(text.clone()),
            },
        };

        let cmd_tx = {
            let guard = self
                .shared
                .active
                .read()
                .map_err(|_| ActionError::Transport("Browser Bridge state lock poisoned".to_owned()))?;
            match guard.as_ref() {
                Some(slot) if slot.ready => slot.cmd_tx.clone(),
                Some(_) => {
                    return Err(ActionError::Transport(
                        "Live Center connected but active LIVE chat composer is not ready"
                            .to_owned(),
                    ));
                }
                None => {
                    return Err(ActionError::Transport(
                        "Live Center Browser Bridge extension is not connected".to_owned(),
                    ));
                }
            }
        };

        let (reply_tx, reply_rx) = oneshot::channel();
        if cmd_tx
            .send(OutboundBridgeCmd { message, reply_tx })
            .await
            .is_err()
        {
            return Err(ActionError::Transport(
                "Browser Bridge connection closed before sending action".to_owned(),
            ));
        }

        match tokio::time::timeout(ACTION_TIMEOUT, reply_rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(ActionError::Transport(
                "Browser Bridge disconnected before returning action_result".to_owned(),
            )),
            Err(_) => Err(ActionError::Timeout),
        }
    }
}

fn resolve_target_handle(target_username: Option<&str>, fallback_id: &str) -> String {
    target_username
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id)
        .trim_start_matches('@')
        .to_owned()
}

fn clean_optional_nickname(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// [`ActionTransport`] implementation backed by the local loopback [`BrowserBridgeHandle`].
#[derive(Clone, Debug)]
pub struct BrowserBridgeTransport {
    handle: BrowserBridgeHandle,
}

impl BrowserBridgeTransport {
    /// Wraps a [`BrowserBridgeHandle`] as an [`ActionTransport`] for [`crate::ActionDispatcher`].
    #[must_use]
    pub fn new(handle: BrowserBridgeHandle) -> Self {
        Self { handle }
    }
}

#[async_trait]
impl ActionTransport for BrowserBridgeTransport {
    async fn execute(
        &self,
        _room_id: Option<&str>,
        action: &OutboundAction,
    ) -> Result<(), ActionError> {
        self.handle.execute_action(action).await
    }
}

/// Loopback-only WebSocket server hosting `/bridge` on `127.0.0.1:<port>`.
pub struct BrowserBridgeServer;

impl BrowserBridgeServer {
    /// Binds strictly to `127.0.0.1:<port>` and spawns the accept loop until `cancel` triggers.
    pub async fn spawn(
        port: u16,
        token: Zeroizing<String>,
        health_tx: Option<mpsc::Sender<CoreEvent>>,
        dom_chat_tx: Option<mpsc::Sender<DomChatPayload>>,
        cancel: CancellationToken,
    ) -> std::io::Result<BrowserBridgeHandle> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = TcpListener::bind(addr).await?;
        let bound_addr = listener.local_addr()?;
        let effective_port = bound_addr.port();

        let (status_tx, _) = watch::channel(BrowserBridgeStatus {
            connected: false,
            ready: false,
            port: effective_port,
            page_url: None,
            extension_version: None,
        });

        let shared = Arc::new(BridgeShared {
            port: effective_port,
            token: StdRwLock::new(token),
            active: StdRwLock::new(None),
            next_client_id: AtomicU64::new(1),
            status_tx,
            health_tx,
            dom_chat_tx,
        });

        let accept_shared = Arc::clone(&shared);
        tokio::spawn(async move {
            info!(
                addr = %bound_addr,
                path = BROWSER_BRIDGE_WS_PATH,
                "Browser Bridge loopback WebSocket server listening"
            );
            loop {
                tokio::select! {
                    () = cancel.cancelled() => {
                        let stale_cancel = accept_shared
                            .active
                            .write()
                            .ok()
                            .and_then(|mut slot| slot.take())
                            .map(|s| s.cancel);
                        if let Some(c) = stale_cancel {
                            c.cancel();
                        }
                        break;
                    }
                    accept_res = listener.accept() => {
                        match accept_res {
                            Ok((stream, peer_addr)) => {
                                if !peer_addr.ip().is_loopback() {
                                    warn!(peer = %peer_addr, "Rejected non-loopback Browser Bridge connection");
                                    continue;
                                }
                                let conn_shared = Arc::clone(&accept_shared);
                                let conn_root_cancel = cancel.clone();
                                tokio::spawn(handle_incoming_connection(
                                    stream,
                                    conn_shared,
                                    conn_root_cancel,
                                ));
                            }
                            Err(err) => {
                                warn!(error = %err, "Browser Bridge accept error");
                            }
                        }
                    }
                }
            }
        });

        Ok(BrowserBridgeHandle { shared, bound_addr })
    }
}

async fn handle_incoming_connection(
    stream: TcpStream,
    shared: Arc<BridgeShared>,
    root_cancel: CancellationToken,
) {
    let expected_token = match shared.token.read() {
        Ok(guard) => guard.clone(),
        Err(_) => return,
    };

    let ws_res = accept_hdr_async(stream, move |req: &Request, resp: Response| {
        validate_upgrade_request(req, expected_token.as_str()).map(|()| resp)
    })
    .await;

    let ws_stream = match ws_res {
        Ok(ws) => ws,
        Err(err) => {
            debug!(error = %err, "Browser Bridge WebSocket handshake rejected");
            return;
        }
    };

    let client_id = shared.next_client_id.fetch_add(1, Ordering::Relaxed);
    let client_cancel = root_cancel.child_token();
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<OutboundBridgeCmd>(32);

    // Replace any existing stale client cleanly so at most 1 client is active.
    let previous_cancel = shared.active.write().ok().and_then(|mut slot| {
        slot.replace(ActiveClientSlot {
            client_id,
            ready: false,
            cmd_tx,
            cancel: client_cancel.clone(),
        })
        .map(|prev| prev.cancel)
    });
    if let Some(prev) = previous_cancel {
        info!(new_client_id = client_id, "Replacing stale Browser Bridge client");
        prev.cancel();
    }

    let _ = shared.status_tx.send_replace(BrowserBridgeStatus {
        connected: true,
        ready: false,
        port: shared.port,
        page_url: None,
        extension_version: None,
    });
    info!(client_id, "Browser Bridge client authenticated and connected");

    let (mut ws_write, mut ws_read) = ws_stream.split();
    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
    heartbeat.tick().await;
    let mut pending: HashMap<String, oneshot::Sender<Result<(), ActionError>>> = HashMap::new();

    loop {
        tokio::select! {
            () = client_cancel.cancelled() => {
                let _ = ws_write.send(WsMessage::Close(None)).await;
                break;
            }
            _ = heartbeat.tick() => {
                let ping = BridgeServerMessage::Ping {
                    id: Uuid::now_v7().to_string(),
                };
                if let Ok(json) = serde_json::to_string(&ping)
                    && ws_write.send(WsMessage::Text(json.into())).await.is_err()
                {
                    break;
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                let req_id = match &cmd.message {
                    BridgeServerMessage::SendChat { id, .. }
                    | BridgeServerMessage::ModAction { id, .. }
                    | BridgeServerMessage::Ping { id } => id.clone(),
                };
                match serde_json::to_string(&cmd.message) {
                    Ok(json) => {
                        if let Err(err) = ws_write.send(WsMessage::Text(json.into())).await {
                            let _ = cmd.reply_tx.send(Err(ActionError::Transport(format!(
                                "Browser Bridge send failed: {err}"
                            ))));
                            break;
                        }
                        pending.insert(req_id, cmd.reply_tx);
                    }
                    Err(err) => {
                        let _ = cmd.reply_tx.send(Err(ActionError::Transport(format!(
                            "Browser Bridge serialize failed: {err}"
                        ))));
                    }
                }
            }
            next_msg = ws_read.next() => {
                match next_msg {
                    Some(Ok(WsMessage::Text(text))) => {
                        if text.len() > MAX_WS_TEXT_BYTES {
                            warn!(client_id, bytes = text.len(), "Dropped oversized Browser Bridge frame");
                            continue;
                        }
                        match serde_json::from_str::<BridgeClientMessage>(&text) {
                            Ok(BridgeClientMessage::Hello { version, page_url, ready }) => {
                                if let Ok(mut slot) = shared.active.write()
                                    && let Some(active) = slot.as_mut()
                                    && active.client_id == client_id
                                {
                                    active.ready = ready;
                                }
                                let _ = shared.status_tx.send_replace(BrowserBridgeStatus {
                                    connected: true,
                                    ready,
                                    port: shared.port,
                                    page_url: Some(page_url.clone()),
                                    extension_version: Some(version.clone()),
                                });
                                if ready {
                                    emit_bridge_health(
                                        &shared.health_tx,
                                        HealthSeverity::Info,
                                        "BROWSER_BRIDGE_CONNECTED",
                                        format!("Live Center Browser Bridge v{version} ready on {page_url}"),
                                    ).await;
                                }
                            }
                            Ok(BridgeClientMessage::Pong { .. }) => {}
                            Ok(BridgeClientMessage::ActionResult { id, ok, error }) => {
                                if let Some(tx) = pending.remove(&id) {
                                    let res = if ok {
                                        Ok(())
                                    } else {
                                        Err(classify_bridge_error(error))
                                    };
                                    let _ = tx.send(res);
                                }
                            }
                            Ok(BridgeClientMessage::DomChatEvent {
                                user,
                                nickname,
                                text,
                                timestamp,
                                is_mod,
                            }) => {
                                if let Some(tx) = &shared.dom_chat_tx {
                                    let _ = tx.try_send(DomChatPayload {
                                        user,
                                        nickname,
                                        text,
                                        timestamp,
                                        is_mod,
                                    });
                                }
                            }
                            Err(err) => {
                                debug!(client_id, error = %err, "Ignored unrecognized Browser Bridge message");
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(data))) => {
                        let _ = ws_write.send(WsMessage::Pong(data)).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(err)) => {
                        debug!(client_id, error = %err, "Browser Bridge WebSocket stream error");
                        break;
                    }
                }
            }
        }
    }

    for (_, tx) in pending.drain() {
        let _ = tx.send(Err(ActionError::Transport(
            "Browser Bridge disconnected before completing action".to_owned(),
        )));
    }

    // Clear active slot only if we are still the active client (avoids clobbering a replacement).
    let was_active = shared
        .active
        .write()
        .ok()
        .is_some_and(|mut slot| {
            if slot.as_ref().is_some_and(|s| s.client_id == client_id) {
                *slot = None;
                true
            } else {
                false
            }
        });

    if was_active {
        let _ = shared.status_tx.send_replace(BrowserBridgeStatus {
            connected: false,
            ready: false,
            port: shared.port,
            page_url: None,
            extension_version: None,
        });
        emit_bridge_health(
            &shared.health_tx,
            HealthSeverity::Warn,
            "BROWSER_BRIDGE_DISCONNECTED",
            "Live Center Browser Bridge disconnected; outbound actions reverted to Read-Only."
                .to_owned(),
        )
        .await;
    }
}

fn validate_upgrade_request(req: &Request, expected_token: &str) -> Result<(), ErrorResponse> {
    let uri = req.uri();
    if uri.path() != BROWSER_BRIDGE_WS_PATH {
        return Err(reject_response(StatusCode::NOT_FOUND, "not found"));
    }

    if let Some(origin) = req.headers().get("origin").and_then(|v| v.to_str().ok())
        && !is_allowed_origin(origin)
    {
        return Err(reject_response(StatusCode::FORBIDDEN, "forbidden origin"));
    }

    let provided_token = extract_query_param(uri.query(), "token").or_else(|| {
        req.headers()
            .get("x-ttl-bridge-token")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    });

    match provided_token {
        Some(ref tok) if constant_time_eq(tok.as_bytes(), expected_token.as_bytes()) => Ok(()),
        _ => Err(reject_response(StatusCode::UNAUTHORIZED, "unauthorized")),
    }
}

fn reject_response(status: StatusCode, body: &str) -> ErrorResponse {
    tokio_tungstenite::tungstenite::http::Response::builder()
        .status(status)
        .body(Some(body.to_owned()))
        .unwrap_or_else(|_| {
            tokio_tungstenite::tungstenite::http::Response::new(Some(body.to_owned()))
        })
}

fn is_allowed_origin(origin: &str) -> bool {
    let lower = origin.trim().to_ascii_lowercase();
    lower.starts_with("chrome-extension://")
        || lower.starts_with("edge-extension://")
        || lower.starts_with("moz-extension://")
        || lower.starts_with("extension://")
        || lower == "https://livecenter.tiktok.com"
        || lower == "https://www.tiktok.com"
        || lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://[::1]")
        || lower.starts_with("http://localhost")
}

fn extract_query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v.trim().to_owned());
        }
    }
    None
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn classify_bridge_error(error: Option<String>) -> ActionError {
    let detail = error.unwrap_or_else(|| "Browser Bridge action failed".to_owned());
    let lower = detail.to_ascii_lowercase();
    if lower.contains("captcha") || lower.contains("verify") {
        return ActionError::CaptchaChallenge;
    }
    if lower.contains("rate_limit") || lower.contains("429") {
        return ActionError::RateLimited429;
    }
    ActionError::Transport(detail)
}

async fn emit_bridge_health(
    health_tx: &Option<mpsc::Sender<CoreEvent>>,
    severity: HealthSeverity,
    code: &str,
    message: String,
) {
    if let Some(tx) = health_tx {
        let _ = tx
            .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                subsystem: HealthSubsystem::TikTokIngest,
                severity,
                code: code.to_owned(),
                message,
            })))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    use ttl_protocol::ViewerId;

    use super::*;
    use crate::actions::{ActionDispatcher, DEFAULT_OUTBOUND_WRITE_COOLDOWN};
    use crate::circuit_breaker::CircuitBreaker;
    use crate::rate_limiter::OutboundRateLimiter;

    fn test_token() -> Zeroizing<String> {
        Zeroizing::new("a".repeat(64))
    }

    #[tokio::test]
    async fn rejects_invalid_token_wrong_path_and_untrusted_origin_but_accepts_livecenter() {
        let cancel = CancellationToken::new();
        let handle = BrowserBridgeServer::spawn(0, test_token(), None, None, cancel.clone())
            .await
            .ok();
        let Some(handle) = handle else {
            panic!("failed spawning bridge server");
        };
        let port = handle.local_addr().port();

        // Wrong token -> 401
        let bad_tok = format!("ws://127.0.0.1:{port}/bridge?token={}", "b".repeat(64));
        assert!(connect_async(bad_tok).await.is_err());

        // Wrong path -> 404
        let bad_path = format!("ws://127.0.0.1:{port}/wrong?token={}", test_token().as_str());
        assert!(connect_async(bad_path).await.is_err());

        // Untrusted Origin -> 403
        let mut req = format!("ws://127.0.0.1:{port}/bridge?token={}", test_token().as_str())
            .into_client_request()
            .ok();
        if let Some(ref mut r) = req {
            r.headers_mut()
                .insert("Origin", HeaderValue::from_static("https://evil.example"));
            assert!(connect_async(r.clone()).await.is_err());
        }

        // Live Center Origin -> Accepted
        let mut lc_req = format!("ws://127.0.0.1:{port}/bridge?token={}", test_token().as_str())
            .into_client_request()
            .ok();
        if let Some(ref mut r) = lc_req {
            r.headers_mut().insert(
                "Origin",
                HeaderValue::from_static("https://livecenter.tiktok.com"),
            );
            assert!(connect_async(r.clone()).await.is_ok());
        }

        cancel.cancel();
    }

    #[tokio::test]
    async fn authenticated_client_roundtrips_actions_and_dom_chat_events() {
        let cancel = CancellationToken::new();
        let (health_tx, _health_rx) = mpsc::channel(16);
        let (dom_tx, mut dom_rx) = mpsc::channel(16);
        let handle = BrowserBridgeServer::spawn(
            0,
            test_token(),
            Some(health_tx.clone()),
            Some(dom_tx),
            cancel.clone(),
        )
        .await
        .ok();
        let Some(handle) = handle else {
            panic!("failed spawning bridge server");
        };
        let port = handle.local_addr().port();

        let mut req = format!("ws://127.0.0.1:{port}/bridge?token={}", test_token().as_str())
            .into_client_request()
            .ok();
        let Some(ref mut r) = req else {
            panic!("failed building ws request");
        };
        r.headers_mut().insert(
            "Origin",
            HeaderValue::from_static("chrome-extension://abcdefghijklmnop"),
        );
        let ws_res = connect_async(r.clone()).await.ok();
        let Some((mut ws, _)) = ws_res else {
            panic!("failed connecting ws");
        };

        // Extension sends hello(ready=true)
        let hello = serde_json::to_string(&BridgeClientMessage::Hello {
            version: "2.0.0".to_owned(),
            page_url: "https://livecenter.tiktok.com/live_monitor?apply_mode=11".to_owned(),
            ready: true,
        })
        .unwrap_or_default();
        let _ = ws.send(WsMessage::Text(hello.into())).await;

        // Extension emits a dom_chat_event
        let dom_ev = serde_json::to_string(&BridgeClientMessage::DomChatEvent {
            user: "viewer_one".to_owned(),
            nickname: "Viewer One".to_owned(),
            text: "hola desde dom".to_owned(),
            timestamp: Some(1_700_000_000_000),
            is_mod: false,
        })
        .unwrap_or_default();
        let _ = ws.send(WsMessage::Text(dom_ev.into())).await;

        let mut status_rx = handle.subscribe_status();
        assert!(
            tokio::time::timeout(Duration::from_secs(2), status_rx.wait_for(|s| s.is_ready()))
                .await
                .is_ok()
        );

        let dom_received = tokio::time::timeout(Duration::from_secs(2), dom_rx.recv())
            .await
            .ok()
            .flatten();
        assert_eq!(
            dom_received,
            Some(DomChatPayload {
                user: "viewer_one".to_owned(),
                nickname: "Viewer One".to_owned(),
                text: "hola desde dom".to_owned(),
                timestamp: Some(1_700_000_000_000),
                is_mod: false,
            })
        );

        // Mock extension task echoing action_result(ok=true)
        let ext_task = tokio::spawn(async move {
            let mut received = Vec::new();
            while let Some(Ok(WsMessage::Text(raw))) = ws.next().await {
                if let Ok(msg) = serde_json::from_str::<BridgeServerMessage>(&raw) {
                    match msg {
                        BridgeServerMessage::SendChat { id, text } => {
                            received.push(format!("chat:{text}"));
                            let reply = serde_json::to_string(&BridgeClientMessage::ActionResult {
                                id,
                                ok: true,
                                error: None,
                            })
                            .unwrap_or_default();
                            let _ = ws.send(WsMessage::Text(reply.into())).await;
                        }
                        BridgeServerMessage::ModAction {
                            id,
                            action,
                            target_user,
                            target_nickname,
                            duration_seconds,
                            text,
                        } => {
                            received.push(format!(
                                "mod:{action:?}:{target_user:?}:{target_nickname:?}:{duration_seconds:?}:{text:?}"
                            ));
                            let reply = serde_json::to_string(&BridgeClientMessage::ActionResult {
                                id,
                                ok: true,
                                error: None,
                            })
                            .unwrap_or_default();
                            let _ = ws.send(WsMessage::Text(reply.into())).await;
                        }
                        BridgeServerMessage::Ping { id } => {
                            let pong = serde_json::to_string(&BridgeClientMessage::Pong { id })
                                .unwrap_or_default();
                            let _ = ws.send(WsMessage::Text(pong.into())).await;
                        }
                    }
                }
            }
            received
        });

        let transport = Arc::new(BrowserBridgeTransport::new(handle.clone()));
        let t0 = Instant::now();
        let dispatcher = ActionDispatcher::with_cooldown_and_components(
            transport,
            DEFAULT_OUTBOUND_WRITE_COOLDOWN,
            OutboundRateLimiter::new_at(t0),
            CircuitBreaker::new(),
            Some(health_tx),
        );

        let chat = OutboundAction::SendChat {
            text: "Hello from Browser Bridge!".to_owned(),
            is_mod_priority: true,
        };
        assert!(dispatcher.dispatch_at(None, chat.clone(), t0).await.is_ok());

        // Immediate second write within 3500ms cooldown must be blocked by WriteCooldownGate.
        let blocked = dispatcher
            .dispatch_at(None, chat, t0 + Duration::from_millis(500))
            .await;
        assert!(matches!(blocked, Err(ActionError::WriteRateLimited { .. })));

        // Mod action after cooldown succeeds with normalized duration (300s).
        let mute_res = dispatcher
            .dispatch_at(
                None,
                OutboundAction::MuteUser {
                    target_user_id: ViewerId::new("9001"),
                    target_username: Some("troll_1".to_owned()),
                    target_nickname: Some("Troll One 🔥".to_owned()),
                    duration_sec: 300,
                },
                t0 + Duration::from_secs(4),
            )
            .await;
        assert!(mute_res.is_ok());

        cancel.cancel();
        let logs = ext_task.await.unwrap_or_default();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0], "chat:Hello from Browser Bridge!");
        assert!(
            logs[1].contains("Mute")
                && logs[1].contains("troll_1")
                && logs[1].contains("Troll One")
                && logs[1].contains("300")
        );
    }
}
