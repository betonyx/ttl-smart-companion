//! Lightweight out-of-process Addon SDK for TTL Smart Companion (SRS Section 5.5).
//!
//! Encapsulates environment variable discovery (`TTL_IPC_URL`, `TTL_IPC_TOKEN`,
//! `TTL_ADDON_ID`, `TTL_ADDON_DATA_DIR`), local WebSocket IPC handshake,
//! automatic `heartbeat_ping`/`heartbeat_pong` replies, `settings_updated`,
//! `event_push`, `rule_dispatch`, correlated `action_request`/`action_response`,
//! and dual-boot safe atomic file writes strictly scoped to `TTL_ADDON_DATA_DIR`.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{debug, info, warn};
use ttl_protocol::{
    AddonCapability, AddonToCoreMessage, CoreToAddonMessage, EventEnvelope, IPC_PROTOCOL_VERSION,
    IpcErrorPayload,
};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Environment variable holding Core's ephemeral loopback WebSocket IPC URL.
pub const ENV_TTL_IPC_URL: &str = "TTL_IPC_URL";
/// Environment variable holding Core's 256-bit ephemeral hex session token.
pub const ENV_TTL_IPC_TOKEN: &str = "TTL_IPC_TOKEN";
/// Environment variable holding this addon's manifest ID.
pub const ENV_TTL_ADDON_ID: &str = "TTL_ADDON_ID";
/// Environment variable holding this addon's isolated `./data/addons/<id>/` directory.
pub const ENV_TTL_ADDON_DATA_DIR: &str = "TTL_ADDON_DATA_DIR";

const OUTBOUND_CHANNEL_CAPACITY: usize = 128;
const INCOMING_CHANNEL_CAPACITY: usize = 256;
const DEFAULT_ACTION_TIMEOUT: Duration = Duration::from_secs(10);

/// Typed error enum for `ttl-addon-sdk`.
#[derive(Debug, Error)]
pub enum SdkError {
    /// Required Core-injected environment variable is missing or empty.
    #[error("missing required environment variable '{0}'")]
    MissingEnv(&'static str),
    /// WebSocket transport connection or frame error.
    #[error("IPC WebSocket error: {0}")]
    WebSocket(#[from] Box<tokio_tungstenite::tungstenite::Error>),
    /// Core closed the IPC connection or sent an unexpected handshake frame.
    #[error("IPC handshake failed: {0}")]
    Handshake(String),
    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Outbound IPC channel closed because the connection ended.
    #[error("IPC connection closed")]
    ConnectionClosed,
    /// Action request timed out waiting for `action_response`.
    #[error("action request '{0}' timed out")]
    ActionTimeout(String),
    /// Core rejected an `action_request` with an [`IpcErrorPayload`].
    #[error("Core rejected action ({code}): {message}")]
    ActionRejected {
        /// Machine-readable error code from Core.
        code: String,
        /// Human-readable error detail from Core.
        message: String,
    },
    /// Attempted to write outside the addon's isolated `TTL_ADDON_DATA_DIR`.
    #[error("unsafe relative path '{0}' escapes addon data directory")]
    UnsafePath(String),
    /// Filesystem I/O error.
    #[error("I/O error at '{path}': {source}")]
    Io {
        /// Path involved in the failed operation.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
}

/// Convenience result alias for `ttl-addon-sdk`.
pub type SdkResult<T> = Result<T, SdkError>;

/// Connection parameters injected exclusively via child process environment variables.
#[derive(Clone)]
pub struct AddonEnv {
    /// Local loopback WebSocket URL (`ws://127.0.0.1:<port>/ipc`).
    pub ipc_url: String,
    /// Ephemeral 256-bit session secret wrapped in [`Zeroizing`].
    pub ipc_token: Zeroizing<String>,
    /// Addon ID matching `manifest.json`.
    pub addon_id: String,
    /// Isolated addon data directory (`./data/addons/<addon-id>/`).
    pub data_dir: PathBuf,
}

impl std::fmt::Debug for AddonEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddonEnv")
            .field("ipc_url", &self.ipc_url)
            .field("ipc_token", &"<redacted>")
            .field("addon_id", &self.addon_id)
            .field("data_dir", &self.data_dir)
            .finish()
    }
}

impl AddonEnv {
    /// Reads all four Core-injected environment variables.
    pub fn from_process_env() -> SdkResult<Self> {
        let ipc_url = read_non_empty_env(ENV_TTL_IPC_URL)?;
        let ipc_token = Zeroizing::new(read_non_empty_env(ENV_TTL_IPC_TOKEN)?);
        let addon_id = read_non_empty_env(ENV_TTL_ADDON_ID)?;
        let data_dir = PathBuf::from(read_non_empty_env(ENV_TTL_ADDON_DATA_DIR)?);
        Ok(Self {
            ipc_url,
            ipc_token,
            addon_id,
            data_dir,
        })
    }
}

fn read_non_empty_env(name: &'static str) -> SdkResult<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .ok_or(SdkError::MissingEnv(name))
}

/// High-level incoming notifications delivered from Core to an addon.
#[derive(Debug, Clone)]
pub enum AddonIncoming {
    /// Subscribed `EventEnvelope` pushed from the Core Event Bus.
    Event(Box<EventEnvelope>),
    /// Live declarative settings update pushed from `ttl-app`.
    SettingsUpdated(serde_json::Value),
    /// Stage 6 Automation Rule `addon_dispatch` invocation.
    RuleDispatch {
        /// Rule ID from `./data/rules.toml`.
        rule_id: String,
        /// Target action name.
        action: String,
        /// JSON parameters from the rule.
        params: serde_json::Value,
    },
}

enum OutboundCmd {
    SendMessage(AddonToCoreMessage),
    ActionRequest {
        req_id: String,
        message: AddonToCoreMessage,
        reply: oneshot::Sender<Result<Option<serde_json::Value>, IpcErrorPayload>>,
    },
}

/// Initial session metadata returned by Core in `hello_ack`.
#[derive(Debug, Clone)]
pub struct HandshakeInfo {
    /// Active Core session UUID.
    pub session_id: Uuid,
    /// Capabilities granted to this addon by Core.
    pub granted_capabilities: Vec<AddonCapability>,
    /// Initial declarative settings object.
    pub initial_settings: serde_json::Value,
}

/// Cloneable async handle for sending IPC requests back to Core.
#[derive(Clone)]
pub struct AddonClient {
    addon_id: String,
    data_dir: PathBuf,
    outbound_tx: mpsc::Sender<OutboundCmd>,
    next_req_seq: std::sync::Arc<AtomicU64>,
}

impl std::fmt::Debug for AddonClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddonClient")
            .field("addon_id", &self.addon_id)
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

/// Active IPC connection returned by [`AddonConnection::connect`].
pub struct AddonConnection {
    /// Handshake metadata from Core's `hello_ack`.
    pub handshake: HandshakeInfo,
    /// Cloneable handle for sending actions and subscriptions to Core.
    pub client: AddonClient,
    /// Receiver for incoming Core events, live settings updates, and rule dispatches.
    pub incoming_rx: mpsc::Receiver<AddonIncoming>,
}

impl AddonConnection {
    /// Connects to Core's local WebSocket IPC server, performs the `hello` -> `hello_ack`
    /// handshake, and spawns the background reader/writer/heartbeat loop.
    pub async fn connect(env: &AddonEnv) -> SdkResult<Self> {
        let (mut ws, _resp) = tokio_tungstenite::connect_async(&env.ipc_url)
            .await
            .map_err(|e| SdkError::WebSocket(Box::new(e)))?;

        let hello = AddonToCoreMessage::Hello {
            v: IPC_PROTOCOL_VERSION,
            addon_id: env.addon_id.clone(),
            token: env.ipc_token.as_str().to_owned(),
            protocol: "json".to_owned(),
        };
        let hello_json = serde_json::to_string(&hello)?;
        ws.send(WsMessage::Text(hello_json.into()))
            .await
            .map_err(|e| SdkError::WebSocket(Box::new(e)))?;

        // Wait for `hello_ack`.
        let ack_frame = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .map_err(|_| SdkError::Handshake("timed out waiting for hello_ack".to_owned()))?
            .ok_or_else(|| SdkError::Handshake("socket closed before hello_ack".to_owned()))?
            .map_err(|e| SdkError::WebSocket(Box::new(e)))?;

        let ack_txt = match ack_frame {
            WsMessage::Text(txt) => txt,
            other => {
                return Err(SdkError::Handshake(format!(
                    "expected text hello_ack frame, got {other:?}"
                )));
            }
        };

        let handshake = match serde_json::from_str::<CoreToAddonMessage>(&ack_txt)? {
            CoreToAddonMessage::HelloAck {
                session_id,
                granted_capabilities,
                settings,
                ..
            } => HandshakeInfo {
                session_id,
                granted_capabilities,
                initial_settings: settings,
            },
            other => {
                return Err(SdkError::Handshake(format!(
                    "expected hello_ack, received {other:?}"
                )));
            }
        };

        info!(
            addon_id = %env.addon_id,
            session_id = %handshake.session_id,
            caps = ?handshake.granted_capabilities,
            "Connected and authenticated with TTL Core IPC"
        );

        let (outbound_tx, mut outbound_rx) = mpsc::channel::<OutboundCmd>(OUTBOUND_CHANNEL_CAPACITY);
        let (incoming_tx, incoming_rx) = mpsc::channel::<AddonIncoming>(INCOMING_CHANNEL_CAPACITY);

        let addon_id_log = env.addon_id.clone();
        tokio::spawn(async move {
            let mut pending: HashMap<
                String,
                oneshot::Sender<Result<Option<serde_json::Value>, IpcErrorPayload>>,
            > = HashMap::new();

            loop {
                tokio::select! {
                    cmd = outbound_rx.recv() => {
                        let Some(cmd) = cmd else {
                            let _ = ws.close(None).await;
                            break;
                        };
                        let msg = match cmd {
                            OutboundCmd::SendMessage(m) => m,
                            OutboundCmd::ActionRequest { req_id, message, reply } => {
                                pending.insert(req_id, reply);
                                message
                            }
                        };
                        match serde_json::to_string(&msg) {
                            Ok(json) => {
                                if let Err(err) = ws.send(WsMessage::Text(json.into())).await {
                                    warn!(addon_id = %addon_id_log, error = %err, "IPC write error");
                                    break;
                                }
                            }
                            Err(err) => {
                                warn!(addon_id = %addon_id_log, error = %err, "Failed serializing outbound IPC message");
                            }
                        }
                    }
                    frame = ws.next() => {
                        match frame {
                            Some(Ok(WsMessage::Text(txt))) => {
                                match serde_json::from_str::<CoreToAddonMessage>(&txt) {
                                    Ok(CoreToAddonMessage::HeartbeatPing { ts_ms, .. }) => {
                                        let pong = AddonToCoreMessage::HeartbeatPong {
                                            v: IPC_PROTOCOL_VERSION,
                                            ts_ms,
                                        };
                                        if let Ok(json) = serde_json::to_string(&pong)
                                            && ws.send(WsMessage::Text(json.into())).await.is_err()
                                        {
                                            break;
                                        }
                                    }
                                    Ok(CoreToAddonMessage::EventPush { envelope, .. }) => {
                                        if incoming_tx.try_send(AddonIncoming::Event(envelope)).is_err() {
                                            debug!(addon_id = %addon_id_log, "Incoming event queue full; dropping oldest/overflow");
                                        }
                                    }
                                    Ok(CoreToAddonMessage::SettingsUpdated { settings, .. }) => {
                                        let _ = incoming_tx.send(AddonIncoming::SettingsUpdated(settings)).await;
                                    }
                                    Ok(CoreToAddonMessage::RuleDispatch { rule_id, action, params, .. }) => {
                                        let _ = incoming_tx.send(AddonIncoming::RuleDispatch { rule_id, action, params }).await;
                                    }
                                    Ok(CoreToAddonMessage::ActionResponse { req_id, ok, data, error, .. }) => {
                                        if let Some(tx) = pending.remove(&req_id) {
                                            let res = if ok {
                                                Ok(data)
                                            } else {
                                                Err(error.unwrap_or_else(|| IpcErrorPayload {
                                                    code: "UNKNOWN_ERROR".to_owned(),
                                                    message: "Core returned ok=false without error payload".to_owned(),
                                                }))
                                            };
                                            let _ = tx.send(res);
                                        }
                                    }
                                    Ok(CoreToAddonMessage::HelloAck { .. }) => {}
                                    Err(err) => {
                                        warn!(addon_id = %addon_id_log, error = %err, "Ignoring malformed Core IPC frame");
                                    }
                                }
                            }
                            Some(Ok(WsMessage::Ping(payload))) => {
                                let _ = ws.send(WsMessage::Pong(payload)).await;
                            }
                            Some(Ok(WsMessage::Close(_))) | None => {
                                info!(addon_id = %addon_id_log, "Core IPC socket closed");
                                break;
                            }
                            Some(Ok(_)) => {}
                            Some(Err(err)) => {
                                warn!(addon_id = %addon_id_log, error = %err, "Core IPC socket error");
                                break;
                            }
                        }
                    }
                }
            }
        });

        let client = AddonClient {
            addon_id: env.addon_id.clone(),
            data_dir: env.data_dir.clone(),
            outbound_tx,
            next_req_seq: std::sync::Arc::new(AtomicU64::new(1)),
        };

        Ok(Self {
            handshake,
            client,
            incoming_rx,
        })
    }
}

impl AddonClient {
    /// Returns this addon's ID.
    #[must_use]
    pub fn addon_id(&self) -> &str {
        &self.addon_id
    }

    /// Returns this addon's isolated `./data/addons/<addon-id>/` directory.
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Updates event subscriptions on Core.
    pub async fn subscribe_events(&self, events: Vec<String>) -> SdkResult<()> {
        self.outbound_tx
            .send(OutboundCmd::SendMessage(
                AddonToCoreMessage::SubscribeEvents {
                    v: IPC_PROTOCOL_VERSION,
                    events,
                },
            ))
            .await
            .map_err(|_| SdkError::ConnectionClosed)
    }

    /// Sends a capability-gated `action_request` to Core and awaits its correlated `action_response`.
    pub async fn request_action(
        &self,
        capability: AddonCapability,
        action: impl Into<String>,
        params: serde_json::Value,
    ) -> SdkResult<Option<serde_json::Value>> {
        let seq = self.next_req_seq.fetch_add(1, Ordering::Relaxed);
        let req_id = format!("{}-{seq}", self.addon_id);
        let (reply_tx, reply_rx) = oneshot::channel();
        let message = AddonToCoreMessage::ActionRequest {
            v: IPC_PROTOCOL_VERSION,
            req_id: req_id.clone(),
            capability,
            action: action.into(),
            params,
        };

        self.outbound_tx
            .send(OutboundCmd::ActionRequest {
                req_id: req_id.clone(),
                message,
                reply: reply_tx,
            })
            .await
            .map_err(|_| SdkError::ConnectionClosed)?;

        match tokio::time::timeout(DEFAULT_ACTION_TIMEOUT, reply_rx).await {
            Ok(Ok(Ok(data))) => Ok(data),
            Ok(Ok(Err(err))) => Err(SdkError::ActionRejected {
                code: err.code,
                message: err.message,
            }),
            Ok(Err(_)) => Err(SdkError::ConnectionClosed),
            Err(_) => Err(SdkError::ActionTimeout(req_id)),
        }
    }

    /// Convenience helper: `chat:send` -> `send_chat`.
    pub async fn send_chat(&self, text: &str) -> SdkResult<()> {
        let _ = self
            .request_action(
                AddonCapability::ChatSend,
                "send_chat",
                serde_json::json!({ "text": text }),
            )
            .await?;
        Ok(())
    }

    /// Convenience helper: `audio:play` -> `play_sfx`.
    pub async fn play_sfx(&self, alias: &str, file: &str, volume: f32) -> SdkResult<()> {
        let _ = self
            .request_action(
                AddonCapability::AudioPlay,
                "play_sfx",
                serde_json::json!({
                    "alias": alias,
                    "file": file,
                    "volume": volume,
                }),
            )
            .await?;
        Ok(())
    }

    /// Convenience helper: `audio:play` -> `tts_speak`.
    pub async fn tts_speak(
        &self,
        alias: &str,
        text: &str,
        voice: &str,
        priority: &str,
    ) -> SdkResult<()> {
        let _ = self
            .request_action(
                AddonCapability::AudioPlay,
                "tts_speak",
                serde_json::json!({
                    "alias": alias,
                    "text": text,
                    "voice": voice,
                    "priority": priority,
                }),
            )
            .await?;
        Ok(())
    }

    /// Convenience helper: `obs:control` -> `set_scene`.
    pub async fn obs_set_scene(&self, scene: &str) -> SdkResult<()> {
        let _ = self
            .request_action(
                AddonCapability::ObsControl,
                "set_scene",
                serde_json::json!({ "scene": scene }),
            )
            .await?;
        Ok(())
    }

    /// Convenience helper: `obs:control` -> `set_source_visible`.
    pub async fn obs_set_source_visible(
        &self,
        scene: &str,
        source: &str,
        visible: bool,
    ) -> SdkResult<()> {
        let _ = self
            .request_action(
                AddonCapability::ObsControl,
                "set_source_visible",
                serde_json::json!({
                    "scene": scene,
                    "source": source,
                    "visible": visible,
                }),
            )
            .await?;
        Ok(())
    }

    /// Convenience helper: `obs:control` -> `set_input_mute`.
    pub async fn obs_set_input_mute(&self, input: &str, muted: bool) -> SdkResult<()> {
        let _ = self
            .request_action(
                AddonCapability::ObsControl,
                "set_input_mute",
                serde_json::json!({
                    "input": input,
                    "muted": muted,
                }),
            )
            .await?;
        Ok(())
    }

    /// Convenience helper: `obs:control` -> `set_input_volume`.
    pub async fn obs_set_input_volume(&self, input: &str, volume_mul: f32) -> SdkResult<()> {
        let _ = self
            .request_action(
                AddonCapability::ObsControl,
                "set_input_volume",
                serde_json::json!({
                    "input": input,
                    "volume_mul": volume_mul,
                }),
            )
            .await?;
        Ok(())
    }

    /// Convenience helper: `crm:meta_write` -> `meta_set`.
    pub async fn crm_meta_set(
        &self,
        user_id: &str,
        key: &str,
        value: serde_json::Value,
    ) -> SdkResult<()> {
        let _ = self
            .request_action(
                AddonCapability::CrmMetaWrite,
                "meta_set",
                serde_json::json!({
                    "user_id": user_id,
                    "key": key,
                    "value": value,
                }),
            )
            .await?;
        Ok(())
    }

    /// Convenience helper: `crm:meta_write` -> `meta_get`.
    pub async fn crm_meta_get(
        &self,
        user_id: &str,
        key: &str,
    ) -> SdkResult<Option<serde_json::Value>> {
        let resp = self
            .request_action(
                AddonCapability::CrmMetaWrite,
                "meta_get",
                serde_json::json!({
                    "user_id": user_id,
                    "key": key,
                }),
            )
            .await?;
        Ok(resp
            .and_then(|v| v.get("value").cloned())
            .filter(|v| !v.is_null()))
    }
}

/// Atomically writes JSON to a relative path strictly inside `data_dir`
/// (`tmp` -> `sync_all` -> `rename`), preserving dual-boot NTFS/Linux safety.
pub fn write_scoped_json_atomic<T: Serialize>(
    data_dir: &Path,
    rel_path: &str,
    value: &T,
) -> SdkResult<PathBuf> {
    if !is_safe_relative_path(rel_path) {
        return Err(SdkError::UnsafePath(rel_path.to_owned()));
    }
    let target_path = data_dir.join(rel_path);
    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent).map_err(|source| SdkError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let bytes = serde_json::to_vec_pretty(value)?;
    let mut tmp_os = target_path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = PathBuf::from(tmp_os);

    {
        let mut file = File::create(&tmp_path).map_err(|source| SdkError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.write_all(&bytes).map_err(|source| SdkError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| SdkError::Io {
            path: tmp_path.clone(),
            source,
        })?;
    }

    fs::rename(&tmp_path, &target_path).map_err(|source| {
        let _ = fs::remove_file(&tmp_path);
        SdkError::Io {
            path: target_path.clone(),
            source,
        }
    })?;

    Ok(target_path)
}

fn is_safe_relative_path(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') {
        return false;
    }
    let mut has_normal = false;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    has_normal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_atomic_json_rejects_traversal() {
        let tmp = std::env::temp_dir();
        let err = write_scoped_json_atomic(&tmp, "../escape.json", &serde_json::json!({"a": 1}))
            .expect_err("traversal must fail");
        assert!(matches!(err, SdkError::UnsafePath(_)));
    }

    #[test]
    fn scoped_atomic_json_writes_nested_file() {
        let dir = std::env::temp_dir().join(format!("ttl_sdk_test_{}", Uuid::new_v4()));
        let path = write_scoped_json_atomic(
            &dir,
            "overlays/state.json",
            &serde_json::json!({"ok": true}),
        )
        .expect("atomic write should succeed");
        let raw = fs::read_to_string(&path).expect("read written json");
        assert!(raw.contains("\"ok\": true"));
        let _ = fs::remove_dir_all(&dir);
    }
}
