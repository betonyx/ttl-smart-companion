//! Local loopback WebSocket IPC server with per-session 256-bit ephemeral token
//! authentication, capability gating, heartbeat monitoring, and non-blocking
//! Event Bus fan-out (SRS Section 5.5).

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use ttl_protocol::{
    AddonCapability, AddonToCoreMessage, CoreToAddonMessage, EventEnvelope, IPC_PROTOCOL_VERSION,
    IpcErrorPayload,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::error::{AddonError, AddonResult};

/// Environment variable names injected exclusively via child process env (never CLI args).
pub const ENV_TTL_IPC_URL: &str = "TTL_IPC_URL";
/// Ephemeral 256-bit hex session secret environment variable.
pub const ENV_TTL_IPC_TOKEN: &str = "TTL_IPC_TOKEN";
/// Addon identifier environment variable matching `manifest.json` `id`.
pub const ENV_TTL_ADDON_ID: &str = "TTL_ADDON_ID";
/// Isolated addon data directory environment variable (`./data/addons/<addon-id>/`).
pub const ENV_TTL_ADDON_DATA_DIR: &str = "TTL_ADDON_DATA_DIR";

const ADDON_OUTBOUND_CAPACITY: usize = 128;

/// Timing configuration for IPC handshake and heartbeats (SRS 5.5 defaults: 10s / 5s / 15s).
#[derive(Debug, Clone, Copy)]
pub struct IpcTimingConfig {
    /// Maximum wait for initial `hello` handshake after connection (`10s` default).
    pub handshake_timeout: Duration,
    /// Interval between Core -> Addon `heartbeat_ping` frames (`5s` default).
    pub heartbeat_interval: Duration,
    /// Maximum elapsed time without `heartbeat_pong` before disconnecting (`15s` default).
    pub heartbeat_timeout: Duration,
}

impl Default for IpcTimingConfig {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(10),
            heartbeat_interval: Duration::from_secs(5),
            heartbeat_timeout: Duration::from_secs(15),
        }
    }
}

/// Capability-verified action request forwarded from `ttl-addons` to `ttl-core`.
#[derive(Debug)]
pub struct AddonActionCall {
    /// Authenticated addon ID.
    pub addon_id: String,
    /// Capability that was verified against the addon's grant list.
    pub capability: AddonCapability,
    /// Action name (e.g. `send_chat`, `set_scene`, `play_sfx`, `meta_set`, `meta_get`).
    pub action: String,
    /// Arbitrary JSON parameters.
    pub params: serde_json::Value,
    /// Oneshot channel to return `Ok(data)` or `Err(IpcErrorPayload)` back to the addon.
    pub reply: oneshot::Sender<Result<serde_json::Value, IpcErrorPayload>>,
}

/// Grant metadata registered by the Supervisor for each enabled addon.
#[derive(Debug, Clone)]
pub struct AddonIpcGrant {
    /// Capabilities granted to this addon from its validated `manifest.json`.
    pub granted_capabilities: Vec<AddonCapability>,
    /// Default canonical event names subscribed on handshake.
    pub default_subscriptions: Vec<String>,
    /// Current non-secret settings JSON object sent in `hello_ack`.
    pub initial_settings: serde_json::Value,
}

/// Lifecycle notification emitted by the IPC server back to the Supervisor.
#[derive(Debug)]
pub enum IpcLifecycleEvent {
    /// Addon passed token authentication and completed `hello` -> `hello_ack`.
    Authenticated {
        /// Addon identifier.
        addon_id: String,
        /// Bounded outbound channel for pushing `SettingsUpdated` and `RuleDispatch`.
        outbound_tx: mpsc::Sender<CoreToAddonMessage>,
    },
    /// Addon disconnected or timed out on heartbeat.
    Disconnected {
        /// Addon identifier.
        addon_id: String,
        /// Human-readable reason.
        reason: String,
    },
}

/// Generates a 256-bit cryptographically random hex token wrapped in [`Zeroizing`].
#[must_use]
pub fn generate_ephemeral_token() -> Zeroizing<String> {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let mut hex = String::with_capacity(64);
    const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
    for b in bytes {
        hex.push(HEX_DIGITS[(b >> 4) as usize] as char);
        hex.push(HEX_DIGITS[(b & 0x0f) as usize] as char);
    }
    Zeroizing::new(hex)
}

/// Constant-time comparison of two secret token strings to prevent timing side-channels.
#[must_use]
pub fn constant_time_token_eq(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    if a_bytes.len() != b_bytes.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a_bytes.iter().zip(b_bytes.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Shared registry of expected addons permitted to authenticate over IPC.
pub type GrantRegistry = Arc<RwLock<HashMap<String, AddonIpcGrant>>>;

/// Prepared loopback WebSocket IPC server ready to accept addon connections.
pub struct BoundIpcServer {
    listener: TcpListener,
    url: String,
    token: Arc<Zeroizing<String>>,
    session_id: Uuid,
    grants: GrantRegistry,
    event_tx: broadcast::Sender<Arc<EventEnvelope>>,
    action_tx: mpsc::Sender<AddonActionCall>,
    lifecycle_tx: mpsc::Sender<IpcLifecycleEvent>,
    timing: IpcTimingConfig,
    cancel: CancellationToken,
}

impl BoundIpcServer {
    /// Binds a local WebSocket IPC server on `127.0.0.1:0` (ephemeral loopback port).
    #[allow(clippy::too_many_arguments)]
    pub async fn bind(
        session_id: Uuid,
        grants: GrantRegistry,
        event_tx: broadcast::Sender<Arc<EventEnvelope>>,
        action_tx: mpsc::Sender<AddonActionCall>,
        lifecycle_tx: mpsc::Sender<IpcLifecycleEvent>,
        timing: IpcTimingConfig,
        cancel: CancellationToken,
    ) -> AddonResult<Self> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let listener = TcpListener::bind(addr)
            .await
            .map_err(AddonError::IpcBindFailed)?;
        let port = listener
            .local_addr()
            .map_err(AddonError::IpcBindFailed)?
            .port();
        let url = format!("ws://127.0.0.1:{port}/ipc");
        let token = Arc::new(generate_ephemeral_token());

        info!(url = %url, "Addon IPC WebSocket server bound on ephemeral loopback port");

        Ok(Self {
            listener,
            url,
            token,
            session_id,
            grants,
            event_tx,
            action_tx,
            lifecycle_tx,
            timing,
            cancel,
        })
    }

    /// Returns the local WebSocket URL (`ws://127.0.0.1:<port>/ipc`).
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Returns a cloned Arc to the ephemeral per-session token (for child process env injection).
    #[must_use]
    pub fn token(&self) -> Arc<Zeroizing<String>> {
        Arc::clone(&self.token)
    }

    /// Runs the accept loop until `cancel` is triggered.
    pub async fn serve(self) {
        let mut conns = JoinSet::new();
        loop {
            tokio::select! {
                () = self.cancel.cancelled() => break,
                accept_res = self.listener.accept() => {
                    match accept_res {
                        Ok((stream, peer)) => {
                            debug!(%peer, "Accepted local addon IPC connection");
                            let ctx = ConnCtx {
                                token: Arc::clone(&self.token),
                                session_id: self.session_id,
                                grants: Arc::clone(&self.grants),
                                event_tx: self.event_tx.clone(),
                                action_tx: self.action_tx.clone(),
                                lifecycle_tx: self.lifecycle_tx.clone(),
                                timing: self.timing,
                                cancel: self.cancel.child_token(),
                            };
                            conns.spawn(async move {
                                handle_ipc_connection(stream, ctx).await;
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "Addon IPC accept error");
                        }
                    }
                }
                _ = conns.join_next(), if !conns.is_empty() => {}
            }
        }
        while conns.join_next().await.is_some() {}
    }
}

struct ConnCtx {
    token: Arc<Zeroizing<String>>,
    session_id: Uuid,
    grants: GrantRegistry,
    event_tx: broadcast::Sender<Arc<EventEnvelope>>,
    action_tx: mpsc::Sender<AddonActionCall>,
    lifecycle_tx: mpsc::Sender<IpcLifecycleEvent>,
    timing: IpcTimingConfig,
    cancel: CancellationToken,
}

async fn handle_ipc_connection(stream: TcpStream, ctx: ConnCtx) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };

    // 1. Wait for authenticated `hello` within `handshake_timeout` (10s default).
    let hello_msg = match tokio::time::timeout(ctx.timing.handshake_timeout, ws.next()).await {
        Ok(Some(Ok(WsMessage::Text(txt)))) => txt,
        Ok(Some(Ok(_))) | Ok(Some(Err(_))) | Ok(None) => return,
        Err(_) => {
            warn!("Addon IPC connection timed out waiting for hello handshake");
            let _ = ws.close(None).await;
            return;
        }
    };

    let (addon_id, grant) = match serde_json::from_str::<AddonToCoreMessage>(&hello_msg) {
        Ok(AddonToCoreMessage::Hello {
            v,
            addon_id,
            token,
            ..
        }) => {
            if v != IPC_PROTOCOL_VERSION {
                warn!(addon_id = %addon_id, version = v, "Rejected addon hello: unsupported protocol version");
                let _ = ws.close(None).await;
                return;
            }
            if !constant_time_token_eq(&token, &ctx.token) {
                warn!(addon_id = %addon_id, "Rejected addon hello: invalid ephemeral IPC token");
                let _ = ws.close(None).await;
                return;
            }
            let grant_opt = ctx
                .grants
                .read()
                .ok()
                .and_then(|g| g.get(&addon_id).cloned());
            match grant_opt {
                Some(grant) => (addon_id, grant),
                None => {
                    warn!(addon_id = %addon_id, "Rejected addon hello: addon not enabled or unknown");
                    let _ = ws.close(None).await;
                    return;
                }
            }
        }
        _ => {
            warn!("Rejected addon IPC connection: first frame was not a valid hello envelope");
            let _ = ws.close(None).await;
            return;
        }
    };

    // 2. Send `hello_ack`.
    let hello_ack = CoreToAddonMessage::HelloAck {
        v: IPC_PROTOCOL_VERSION,
        session_id: ctx.session_id,
        granted_capabilities: grant.granted_capabilities.clone(),
        settings: grant.initial_settings.clone(),
    };
    if let Ok(ack_json) = serde_json::to_string(&hello_ack) {
        if ws.send(WsMessage::Text(ack_json.into())).await.is_err() {
            return;
        }
    } else {
        return;
    }

    let (outbound_tx, mut outbound_rx) = mpsc::channel::<CoreToAddonMessage>(ADDON_OUTBOUND_CAPACITY);
    let _ = ctx
        .lifecycle_tx
        .send(IpcLifecycleEvent::Authenticated {
            addon_id: addon_id.clone(),
            outbound_tx: outbound_tx.clone(),
        })
        .await;

    let granted_caps: HashSet<AddonCapability> =
        grant.granted_capabilities.iter().copied().collect();
    let can_read_events = granted_caps.contains(&AddonCapability::EventsRead);
    let mut subscriptions: HashSet<String> = grant
        .default_subscriptions
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let mut bus_rx = ctx.event_tx.subscribe();
    let mut heartbeat_tick = tokio::time::interval(ctx.timing.heartbeat_interval);
    heartbeat_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Skip immediate zero-delay tick
    heartbeat_tick.tick().await;
    let mut last_pong = Instant::now();
    let mut disconnect_reason = "Connection closed".to_owned();

    loop {
        tokio::select! {
            () = ctx.cancel.cancelled() => {
                let _ = ws.close(None).await;
                disconnect_reason = "Core shutdown".to_owned();
                break;
            }
            _ = heartbeat_tick.tick() => {
                if last_pong.elapsed() > ctx.timing.heartbeat_timeout {
                    warn!(addon_id = %addon_id, "Addon missed heartbeat_pong timeout; disconnecting");
                    disconnect_reason = "Heartbeat timeout".to_owned();
                    let _ = ws.close(None).await;
                    break;
                }
                let ping = CoreToAddonMessage::HeartbeatPing {
                    v: IPC_PROTOCOL_VERSION,
                    ts_ms: Utc::now().timestamp_millis(),
                };
                if let Ok(json) = serde_json::to_string(&ping)
                    && ws.send(WsMessage::Text(json.into())).await.is_err()
                {
                    disconnect_reason = "Write error on heartbeat_ping".to_owned();
                    break;
                }
            }
            Some(out_msg) = outbound_rx.recv() => {
                if let Ok(json) = serde_json::to_string(&out_msg)
                    && ws.send(WsMessage::Text(json.into())).await.is_err()
                {
                    disconnect_reason = "Write error on outbound message".to_owned();
                    break;
                }
            }
            bus_res = bus_rx.recv(), if can_read_events => {
                match bus_res {
                    Ok(envelope) => {
                        let variant_lower = envelope.payload.variant_name().to_ascii_lowercase();
                        if !subscriptions.is_empty()
                            && !subscriptions.contains("*")
                            && !subscriptions.contains(&variant_lower)
                        {
                            continue;
                        }
                        let push = CoreToAddonMessage::EventPush {
                            v: IPC_PROTOCOL_VERSION,
                            envelope: Box::new((*envelope).clone()),
                        };
                        if let Ok(json) = serde_json::to_string(&push)
                            && ws.send(WsMessage::Text(json.into())).await.is_err()
                        {
                            disconnect_reason = "Write error on event_push".to_owned();
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(addon_id = %addon_id, skipped, "Addon IPC subscriber lagged behind EventBus");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(WsMessage::Text(txt))) => {
                        match serde_json::from_str::<AddonToCoreMessage>(&txt) {
                            Ok(AddonToCoreMessage::SubscribeEvents { events, .. }) => {
                                if can_read_events {
                                    subscriptions = events
                                        .into_iter()
                                        .map(|e| e.to_ascii_lowercase())
                                        .collect();
                                }
                            }
                            Ok(AddonToCoreMessage::HeartbeatPong { .. }) => {
                                last_pong = Instant::now();
                            }
                            Ok(AddonToCoreMessage::ActionRequest {
                                req_id,
                                capability,
                                action,
                                params,
                                ..
                            }) => {
                                if !granted_caps.contains(&capability) {
                                    let denied = CoreToAddonMessage::ActionResponse {
                                        v: IPC_PROTOCOL_VERSION,
                                        req_id,
                                        ok: false,
                                        data: None,
                                        error: Some(IpcErrorPayload {
                                            code: "CAPABILITY_DENIED".to_owned(),
                                            message: format!(
                                                "Addon '{addon_id}' lacks '{capability}' capability"
                                            ),
                                        }),
                                    };
                                    let _ = outbound_tx.try_send(denied);
                                    continue;
                                }

                                let (reply_tx, reply_rx) = oneshot::channel();
                                let call = AddonActionCall {
                                    addon_id: addon_id.clone(),
                                    capability,
                                    action,
                                    params,
                                    reply: reply_tx,
                                };
                                if ctx.action_tx.try_send(call).is_err() {
                                    let busy = CoreToAddonMessage::ActionResponse {
                                        v: IPC_PROTOCOL_VERSION,
                                        req_id,
                                        ok: false,
                                        data: None,
                                        error: Some(IpcErrorPayload {
                                            code: "CORE_BUSY".to_owned(),
                                            message: "Core action queue is full".to_owned(),
                                        }),
                                    };
                                    let _ = outbound_tx.try_send(busy);
                                    continue;
                                }

                                let out_clone = outbound_tx.clone();
                                tokio::spawn(async move {
                                    let resp = match reply_rx.await {
                                        Ok(Ok(data)) => CoreToAddonMessage::ActionResponse {
                                            v: IPC_PROTOCOL_VERSION,
                                            req_id,
                                            ok: true,
                                            data: Some(data),
                                            error: None,
                                        },
                                        Ok(Err(err)) => CoreToAddonMessage::ActionResponse {
                                            v: IPC_PROTOCOL_VERSION,
                                            req_id,
                                            ok: false,
                                            data: None,
                                            error: Some(err),
                                        },
                                        Err(_) => CoreToAddonMessage::ActionResponse {
                                            v: IPC_PROTOCOL_VERSION,
                                            req_id,
                                            ok: false,
                                            data: None,
                                            error: Some(IpcErrorPayload {
                                                code: "CORE_DROPPED".to_owned(),
                                                message: "Core did not complete action request".to_owned(),
                                            }),
                                        },
                                    };
                                    let _ = out_clone.try_send(resp);
                                });
                            }
                            Ok(AddonToCoreMessage::Hello { .. }) => {
                                // Ignore duplicate hello after authentication.
                            }
                            Err(err) => {
                                warn!(addon_id = %addon_id, error = %err, "Ignoring malformed addon IPC frame");
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(p))) => {
                        let _ = ws.send(WsMessage::Pong(p)).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | None => {
                        disconnect_reason = "Addon closed IPC socket".to_owned();
                        break;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(err)) => {
                        disconnect_reason = format!("IPC socket error: {err}");
                        break;
                    }
                }
            }
        }
    }

    let _ = ctx
        .lifecycle_tx
        .send(IpcLifecycleEvent::Disconnected {
            addon_id,
            reason: disconnect_reason,
        })
        .await;
}
