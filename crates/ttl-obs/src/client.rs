//! Async `obs-websocket` v5 client with 1 Hz telemetry polling, reactive event
//! streaming, and automatic jittered reconnection.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use ttl_protocol::{
    DEFAULT_OBS_HOST, DEFAULT_OBS_PORT, HealthSeverity, HealthSubsystem, ObsAudioInput, ObsCommand,
    ObsConnectionState, ObsSceneItem, ObsStateSnapshot, ObsTelemetry, SystemHealthEvent,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::protocol::{
    BitrateCalculator, ObsInboundMessage, build_identify_message, build_request_message,
    compute_auth_response, parse_inbound_message,
};
use crate::state::ObsStateMachine;

/// Connection configuration injected into [`ObsClient`] by `ttl-core`.
#[derive(Clone)]
pub struct ObsClientConfig {
    /// OBS WebSocket host (typically `127.0.0.1`).
    pub host: String,
    /// OBS WebSocket port (default `4455`).
    pub port: u16,
    /// Optional OBS WebSocket password loaded securely from keyring/vault (never from `config.toml`).
    pub password: Option<Zeroizing<String>>,
    /// Telemetry polling interval (defaults to `1s` per SRS Section 5.3).
    pub telemetry_interval: Duration,
}

impl Default for ObsClientConfig {
    fn default() -> Self {
        Self {
            host: DEFAULT_OBS_HOST.to_owned(),
            port: DEFAULT_OBS_PORT,
            password: None,
            telemetry_interval: Duration::from_secs(1),
        }
    }
}

impl fmt::Debug for ObsClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObsClientConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field(
                "password",
                &self.password.as_ref().map(|_| "[REDACTED]"),
            )
            .field("telemetry_interval", &self.telemetry_interval)
            .finish()
    }
}

/// Outbound notifications emitted by [`ObsClient`] back to `ttl-core`.
#[derive(Debug, Clone)]
pub enum ObsClientEvent {
    /// Active OBS program scene changed reactively (`CurrentProgramSceneChanged`).
    SceneChanged(String),
    /// Normalized 1 Hz stream & engine telemetry sample.
    TelemetryUpdated(ObsTelemetry),
    /// Connection lifecycle state changed.
    StateChanged(ObsConnectionState),
    /// Subsystem health notification for the Core Event Bus.
    Health(SystemHealthEvent),
}

enum PendingContext {
    GetSceneList,
    GetSceneItemList(String),
    GetInputList,
    GetInputMute(String),
    GetInputVolume(String),
    GetStats,
    GetStreamStatus,
    GetRecordStatus,
    Command,
}

enum SessionOutcome {
    Cancelled,
    AuthFailed(String),
    TransportLost(String),
}

/// Headless async `obs-websocket` v5 client runner.
pub struct ObsClient;

impl ObsClient {
    /// Runs the OBS WebSocket v5 client loop until `cancel` is triggered or `AuthFailed`
    /// halts automatic retries.
    pub async fn run(
        config: ObsClientConfig,
        mut cmd_rx: mpsc::Receiver<ObsCommand>,
        snapshot: Arc<RwLock<ObsStateSnapshot>>,
        event_tx: mpsc::Sender<ObsClientEvent>,
        cancel: CancellationToken,
    ) {
        let mut sm = ObsStateMachine::new();
        {
            if let Ok(mut guard) = snapshot.write() {
                guard.host = config.host.clone();
                guard.port = config.port;
            }
        }

        loop {
            if cancel.is_cancelled() {
                sm.on_user_disconnect();
                publish_state(&snapshot, &event_tx, sm.state().clone()).await;
                break;
            }

            sm.begin_connecting();
            publish_state(&snapshot, &event_tx, sm.state().clone()).await;

            match run_single_session(&config, &mut sm, &mut cmd_rx, &snapshot, &event_tx, &cancel)
                .await
            {
                SessionOutcome::Cancelled => {
                    sm.on_user_disconnect();
                    publish_state(&snapshot, &event_tx, sm.state().clone()).await;
                    break;
                }
                SessionOutcome::AuthFailed(reason) => {
                    sm.on_auth_failed(reason.clone());
                    publish_state(&snapshot, &event_tx, sm.state().clone()).await;
                    let _ = event_tx
                        .send(ObsClientEvent::Health(SystemHealthEvent {
                            subsystem: HealthSubsystem::Obs,
                            severity: HealthSeverity::Critical,
                            code: "OBS_AUTH_FAILED".to_owned(),
                            message: format!(
                                "OBS WebSocket authentication failed: {reason}. Update credentials to reconnect."
                            ),
                        }))
                        .await;
                    // Per SRS 5.3: AuthFailed does not auto-retry until credentials are updated.
                    cancel.cancelled().await;
                    sm.on_user_disconnect();
                    publish_state(&snapshot, &event_tx, sm.state().clone()).await;
                    break;
                }
                SessionOutcome::TransportLost(reason) => {
                    let delay = sm.on_transport_lost();
                    publish_state(&snapshot, &event_tx, sm.state().clone()).await;
                    warn!(
                        host = %config.host,
                        port = config.port,
                        retry_ms = delay.as_millis() as u64,
                        reason = %reason,
                        "OBS WebSocket connection lost; scheduling reconnect"
                    );
                    let _ = event_tx
                        .send(ObsClientEvent::Health(SystemHealthEvent {
                            subsystem: HealthSubsystem::Obs,
                            severity: HealthSeverity::Warn,
                            code: "OBS_RECONNECTING".to_owned(),
                            message: format!(
                                "OBS disconnected ({reason}); retrying in {} ms.",
                                delay.as_millis()
                            ),
                        }))
                        .await;

                    tokio::select! {
                        () = cancel.cancelled() => {
                            sm.on_user_disconnect();
                            publish_state(&snapshot, &event_tx, sm.state().clone()).await;
                            break;
                        }
                        () = tokio::time::sleep(delay) => {}
                    }
                }
            }
        }
    }
}

async fn run_single_session(
    config: &ObsClientConfig,
    sm: &mut ObsStateMachine,
    cmd_rx: &mut mpsc::Receiver<ObsCommand>,
    snapshot: &Arc<RwLock<ObsStateSnapshot>>,
    event_tx: &mpsc::Sender<ObsClientEvent>,
    cancel: &CancellationToken,
) -> SessionOutcome {
    let url = format!("ws://{}:{}", config.host, config.port);
    let connect_fut = tokio::time::timeout(Duration::from_secs(5), connect_async(&url));

    let ws_stream = tokio::select! {
        () = cancel.cancelled() => return SessionOutcome::Cancelled,
        res = connect_fut => match res {
            Ok(Ok((stream, _))) => stream,
            Ok(Err(err)) => return SessionOutcome::TransportLost(err.to_string()),
            Err(_) => return SessionOutcome::TransportLost("connect timeout".to_owned()),
        }
    };

    let (ws_write, ws_read) = ws_stream.split();
    run_session_on_stream(config, sm, ws_write, ws_read, cmd_rx, snapshot, event_tx, cancel).await
}

#[expect(
    clippy::too_many_arguments,
    reason = "generic WebSocket session runner shared between live TCP and in-memory duplex tests"
)]
async fn run_session_on_stream<W, R, E>(
    config: &ObsClientConfig,
    sm: &mut ObsStateMachine,
    mut ws_write: W,
    mut ws_read: R,
    cmd_rx: &mut mpsc::Receiver<ObsCommand>,
    snapshot: &Arc<RwLock<ObsStateSnapshot>>,
    event_tx: &mpsc::Sender<ObsClientEvent>,
    cancel: &CancellationToken,
) -> SessionOutcome
where
    W: SinkExt<Message> + Unpin,
    W::Error: fmt::Display,
    R: StreamExt<Item = Result<Message, E>> + Unpin,
    E: fmt::Display,
{

    // Wait for Hello (op 0)
    let hello_msg = tokio::select! {
        () = cancel.cancelled() => return SessionOutcome::Cancelled,
        res = tokio::time::timeout(Duration::from_secs(5), ws_read.next()) => match res {
            Ok(Some(Ok(Message::Text(txt)))) => txt,
            Ok(Some(Ok(Message::Close(frame)))) => {
                return SessionOutcome::TransportLost(format!("closed before Hello: {frame:?}"));
            }
            Ok(Some(Err(err))) => return SessionOutcome::TransportLost(err.to_string()),
            Ok(None) => return SessionOutcome::TransportLost("socket closed before Hello".to_owned()),
            Ok(Some(Ok(_))) => return SessionOutcome::TransportLost("unexpected non-text Hello".to_owned()),
            Err(_) => return SessionOutcome::TransportLost("Hello timeout".to_owned()),
        }
    };

    let auth_challenge = match parse_inbound_message(&hello_msg) {
        Ok(ObsInboundMessage::Hello { auth_challenge, .. }) => auth_challenge,
        Ok(other) => {
            return SessionOutcome::TransportLost(format!("expected Hello, got {other:?}"));
        }
        Err(err) => return SessionOutcome::TransportLost(err.to_string()),
    };

    sm.on_hello_received();
    publish_state(snapshot, event_tx, sm.state().clone()).await;

    let auth_string = auth_challenge.map(|(challenge, salt)| {
        let pwd = config
            .password
            .as_ref()
            .map(|p| p.as_str())
            .unwrap_or_default();
        compute_auth_response(pwd, &salt, &challenge)
    });

    let identify_json = build_identify_message(auth_string.as_deref());
    if let Err(err) = ws_write.send(Message::Text(identify_json.into())).await {
        return SessionOutcome::TransportLost(format!("failed sending Identify: {err}"));
    }

    // Wait for Identified (op 2) or close code 4009 (Authentication Failed)
    let identified_res = tokio::select! {
        () = cancel.cancelled() => return SessionOutcome::Cancelled,
        res = tokio::time::timeout(Duration::from_secs(5), ws_read.next()) => res,
    };

    match identified_res {
        Ok(Some(Ok(Message::Text(txt)))) => match parse_inbound_message(&txt) {
            Ok(ObsInboundMessage::Identified { .. }) => {
                sm.on_identified();
                publish_state(snapshot, event_tx, sm.state().clone()).await;
                info!(host = %config.host, port = config.port, "Connected to OBS Studio WebSocket v5");
                let _ = event_tx
                    .send(ObsClientEvent::Health(SystemHealthEvent {
                        subsystem: HealthSubsystem::Obs,
                        severity: HealthSeverity::Info,
                        code: "OBS_CONNECTED".to_owned(),
                        message: format!("Connected to OBS Studio at {}:{}.", config.host, config.port),
                    }))
                    .await;
            }
            Ok(other) => {
                return SessionOutcome::TransportLost(format!(
                    "expected Identified, got {other:?}"
                ));
            }
            Err(err) => return SessionOutcome::TransportLost(err.to_string()),
        },
        Ok(Some(Ok(Message::Close(Some(frame))))) => {
            let code_u16: u16 = frame.code.into();
            if code_u16 == 4009 {
                return SessionOutcome::AuthFailed(if frame.reason.is_empty() {
                    "Authentication failed (close code 4009)".to_owned()
                } else {
                    frame.reason.to_string()
                });
            }
            return SessionOutcome::TransportLost(format!(
                "closed during Identify (code {code_u16}): {}",
                frame.reason
            ));
        }
        Ok(Some(Ok(Message::Close(None)))) | Ok(None) => {
            return SessionOutcome::AuthFailed("OBS closed connection during authentication".to_owned());
        }
        Ok(Some(Err(err))) => return SessionOutcome::TransportLost(err.to_string()),
        Ok(Some(Ok(_))) => {
            return SessionOutcome::TransportLost("unexpected frame during Identify".to_owned());
        }
        Err(_) => return SessionOutcome::TransportLost("Identify timeout".to_owned()),
    }

    let mut pending: HashMap<String, PendingContext> = HashMap::new();
    let mut bitrate_calc = BitrateCalculator::default();

    // Seed initial scenes and inputs immediately after handshake.
    let _ = send_obs_request(
        &mut ws_write,
        &mut pending,
        "GetSceneList",
        None,
        PendingContext::GetSceneList,
    )
    .await;
    let _ = send_obs_request(
        &mut ws_write,
        &mut pending,
        "GetInputList",
        None,
        PendingContext::GetInputList,
    )
    .await;

    let mut telemetry_tick = tokio::time::interval_at(
        Instant::now() + config.telemetry_interval,
        config.telemetry_interval,
    );
    telemetry_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                let _ = ws_write.close().await;
                return SessionOutcome::Cancelled;
            }
            _ = telemetry_tick.tick() => {
                if send_obs_request(&mut ws_write, &mut pending, "GetStats", None, PendingContext::GetStats).await.is_err() {
                    return SessionOutcome::TransportLost("failed polling GetStats".to_owned());
                }
                if send_obs_request(&mut ws_write, &mut pending, "GetStreamStatus", None, PendingContext::GetStreamStatus).await.is_err() {
                    return SessionOutcome::TransportLost("failed polling GetStreamStatus".to_owned());
                }
                let _ = send_obs_request(&mut ws_write, &mut pending, "GetRecordStatus", None, PendingContext::GetRecordStatus).await;
            }
            Some(cmd) = cmd_rx.recv() => {
                if handle_outbound_command(cmd, &mut ws_write, &mut pending, snapshot).await.is_err() {
                    return SessionOutcome::TransportLost("failed sending OBS command".to_owned());
                }
            }
            msg_opt = ws_read.next() => {
                match msg_opt {
                    Some(Ok(Message::Text(txt))) => {
                        match parse_inbound_message(&txt) {
                            Ok(ObsInboundMessage::Event { event_type, event_data }) => {
                                handle_obs_event(
                                    &event_type,
                                    &event_data,
                                    &mut ws_write,
                                    &mut pending,
                                    snapshot,
                                    event_tx,
                                )
                                .await;
                            }
                            Ok(ObsInboundMessage::RequestResponse {
                                request_type,
                                request_id,
                                ok,
                                code,
                                comment,
                                response_data,
                            }) => {
                                handle_obs_response(
                                    &request_type,
                                    &request_id,
                                    ok,
                                    code,
                                    &comment,
                                    &response_data,
                                    &mut ws_write,
                                    &mut pending,
                                    &mut bitrate_calc,
                                    snapshot,
                                    event_tx,
                                )
                                .await;
                            }
                            Ok(_) => {}
                            Err(err) => {
                                debug!(error = %err, "Ignoring malformed OBS frame");
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if ws_write.send(Message::Pong(payload)).await.is_err() {
                            return SessionOutcome::TransportLost("failed sending Pong".to_owned());
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        return SessionOutcome::TransportLost(format!("socket closed: {frame:?}"));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(err)) => return SessionOutcome::TransportLost(err.to_string()),
                    None => return SessionOutcome::TransportLost("EOF from OBS".to_owned()),
                }
            }
        }
    }
}

async fn send_obs_request<S>(
    ws_write: &mut S,
    pending: &mut HashMap<String, PendingContext>,
    request_type: &str,
    request_data: Option<Value>,
    context: PendingContext,
) -> Result<(), ()>
where
    S: SinkExt<Message> + Unpin,
{
    let req_id = Uuid::new_v4().to_string();
    let frame = build_request_message(request_type, &req_id, request_data);
    pending.insert(req_id, context);
    ws_write
        .send(Message::Text(frame.into()))
        .await
        .map_err(|_| ())
}

async fn handle_outbound_command<S>(
    cmd: ObsCommand,
    ws_write: &mut S,
    pending: &mut HashMap<String, PendingContext>,
    snapshot: &Arc<RwLock<ObsStateSnapshot>>,
) -> Result<(), ()>
where
    S: SinkExt<Message> + Unpin,
{
    match cmd {
        ObsCommand::SetCurrentProgramScene { scene_name } => {
            send_obs_request(
                ws_write,
                pending,
                "SetCurrentProgramScene",
                Some(json!({ "sceneName": scene_name })),
                PendingContext::Command,
            )
            .await
        }
        ObsCommand::SetSceneItemEnabled {
            scene_name,
            source_name,
            enabled,
        } => {
            let item_id = snapshot.read().ok().and_then(|guard| {
                guard.scene_items.get(&scene_name).and_then(|items| {
                    items
                        .iter()
                        .find(|it| it.source_name == source_name)
                        .map(|it| it.scene_item_id)
                })
            });

            let Some(scene_item_id) = item_id else {
                warn!(
                    scene = %scene_name,
                    source = %source_name,
                    "SetSceneItemEnabled skipped: source not found in cached scene items"
                );
                return Ok(());
            };

            send_obs_request(
                ws_write,
                pending,
                "SetSceneItemEnabled",
                Some(json!({
                    "sceneName": scene_name,
                    "sceneItemId": scene_item_id,
                    "sceneItemEnabled": enabled,
                })),
                PendingContext::Command,
            )
            .await
        }
        ObsCommand::SetInputMute { input_name, muted } => {
            send_obs_request(
                ws_write,
                pending,
                "SetInputMute",
                Some(json!({
                    "inputName": input_name,
                    "inputMuted": muted,
                })),
                PendingContext::Command,
            )
            .await
        }
        ObsCommand::SetInputVolume {
            input_name,
            volume_mul,
        } => {
            let clamped = volume_mul.clamp(0.0, 1.0);
            send_obs_request(
                ws_write,
                pending,
                "SetInputVolume",
                Some(json!({
                    "inputName": input_name,
                    "inputVolumeMul": clamped,
                })),
                PendingContext::Command,
            )
            .await
        }
        ObsCommand::RefreshState => {
            send_obs_request(
                ws_write,
                pending,
                "GetSceneList",
                None,
                PendingContext::GetSceneList,
            )
            .await?;
            send_obs_request(
                ws_write,
                pending,
                "GetInputList",
                None,
                PendingContext::GetInputList,
            )
            .await
        }
    }
}

async fn handle_obs_event<S>(
    event_type: &str,
    event_data: &Value,
    ws_write: &mut S,
    pending: &mut HashMap<String, PendingContext>,
    snapshot: &Arc<RwLock<ObsStateSnapshot>>,
    event_tx: &mpsc::Sender<ObsClientEvent>,
) where
    S: SinkExt<Message> + Unpin,
{
    match event_type {
        "CurrentProgramSceneChanged" => {
            if let Some(scene_name) = event_data.get("sceneName").and_then(Value::as_str) {
                if let Ok(mut guard) = snapshot.write() {
                    guard.current_scene = Some(scene_name.to_owned());
                }
                let _ = event_tx
                    .send(ObsClientEvent::SceneChanged(scene_name.to_owned()))
                    .await;
                let _ = send_obs_request(
                    ws_write,
                    pending,
                    "GetSceneItemList",
                    Some(json!({ "sceneName": scene_name })),
                    PendingContext::GetSceneItemList(scene_name.to_owned()),
                )
                .await;
            }
        }
        "SceneListChanged" => {
            let _ = send_obs_request(
                ws_write,
                pending,
                "GetSceneList",
                None,
                PendingContext::GetSceneList,
            )
            .await;
        }
        "SceneItemEnableStateChanged" => {
            if let (Some(scene_name), Some(item_id), Some(enabled)) = (
                event_data.get("sceneName").and_then(Value::as_str),
                event_data.get("sceneItemId").and_then(Value::as_i64),
                event_data.get("sceneItemEnabled").and_then(Value::as_bool),
            ) && let Ok(mut guard) = snapshot.write()
                && let Some(items) = guard.scene_items.get_mut(scene_name)
                && let Some(item) = items.iter_mut().find(|it| it.scene_item_id == item_id)
            {
                item.enabled = enabled;
            }
        }
        "InputMuteStateChanged" => {
            if let (Some(input_name), Some(muted)) = (
                event_data.get("inputName").and_then(Value::as_str),
                event_data.get("inputMuted").and_then(Value::as_bool),
            ) && let Ok(mut guard) = snapshot.write()
                && let Some(input) = guard
                    .audio_inputs
                    .iter_mut()
                    .find(|inp| inp.input_name == input_name)
            {
                input.muted = muted;
            }
        }
        "InputVolumeChanged" => {
            if let Some(input_name) = event_data.get("inputName").and_then(Value::as_str) {
                let mul = event_data
                    .get("inputVolumeMul")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32);
                let db = event_data
                    .get("inputVolumeDb")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32);
                if let Ok(mut guard) = snapshot.write()
                    && let Some(input) = guard
                        .audio_inputs
                        .iter_mut()
                        .find(|inp| inp.input_name == input_name)
                {
                    if let Some(m) = mul {
                        input.volume_mul = m.clamp(0.0, 1.0);
                    }
                    if let Some(d) = db {
                        input.volume_db = d;
                    }
                }
            }
        }
        _ => {}
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal response handler avoids extra wrapper allocation"
)]
async fn handle_obs_response<S>(
    request_type: &str,
    request_id: &str,
    ok: bool,
    code: u64,
    comment: &str,
    response_data: &Value,
    ws_write: &mut S,
    pending: &mut HashMap<String, PendingContext>,
    bitrate_calc: &mut BitrateCalculator,
    snapshot: &Arc<RwLock<ObsStateSnapshot>>,
    event_tx: &mpsc::Sender<ObsClientEvent>,
) where
    S: SinkExt<Message> + Unpin,
{
    let Some(context) = pending.remove(request_id) else {
        return;
    };
    if !ok {
        debug!(request_type, code, comment, "OBS request returned non-ok status");
        return;
    }

    match context {
        PendingContext::GetSceneList => {
            let current_scene = response_data
                .get("currentProgramSceneName")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let mut scenes: Vec<String> = response_data
                .get("scenes")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.get("sceneName").and_then(Value::as_str).map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            // OBS returns scenes bottom-to-top; reverse for natural top-to-bottom order.
            scenes.reverse();

            if let Ok(mut guard) = snapshot.write() {
                guard.current_scene = current_scene.clone();
                guard.scenes = scenes.clone();
            }
            if let Some(ref active) = current_scene {
                let _ = event_tx
                    .send(ObsClientEvent::SceneChanged(active.clone()))
                    .await;
            }
            for scene in scenes {
                let _ = send_obs_request(
                    ws_write,
                    pending,
                    "GetSceneItemList",
                    Some(json!({ "sceneName": scene })),
                    PendingContext::GetSceneItemList(scene),
                )
                .await;
            }
        }
        PendingContext::GetSceneItemList(scene_name) => {
            let items: Vec<ObsSceneItem> = response_data
                .get("sceneItems")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| {
                            Some(ObsSceneItem {
                                scene_item_id: v.get("sceneItemId")?.as_i64()?,
                                source_name: v.get("sourceName")?.as_str()?.to_owned(),
                                enabled: v
                                    .get("sceneItemEnabled")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            if let Ok(mut guard) = snapshot.write() {
                guard.scene_items.insert(scene_name, items);
            }
        }
        PendingContext::GetInputList => {
            let input_names: Vec<String> = response_data
                .get("inputs")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.get("inputName").and_then(Value::as_str).map(ToOwned::to_owned))
                        .collect()
                })
                .unwrap_or_default();

            if let Ok(mut guard) = snapshot.write() {
                guard.audio_inputs = input_names
                    .iter()
                    .map(|name| ObsAudioInput {
                        input_name: name.clone(),
                        muted: false,
                        volume_mul: 1.0,
                        volume_db: 0.0,
                    })
                    .collect();
            }

            for name in input_names {
                let _ = send_obs_request(
                    ws_write,
                    pending,
                    "GetInputMute",
                    Some(json!({ "inputName": name })),
                    PendingContext::GetInputMute(name.clone()),
                )
                .await;
                let _ = send_obs_request(
                    ws_write,
                    pending,
                    "GetInputVolume",
                    Some(json!({ "inputName": name })),
                    PendingContext::GetInputVolume(name),
                )
                .await;
            }
        }
        PendingContext::GetInputMute(input_name) => {
            if let Some(muted) = response_data.get("inputMuted").and_then(Value::as_bool)
                && let Ok(mut guard) = snapshot.write()
                && let Some(inp) = guard
                    .audio_inputs
                    .iter_mut()
                    .find(|i| i.input_name == input_name)
            {
                inp.muted = muted;
            }
        }
        PendingContext::GetInputVolume(input_name) => {
            let mul = response_data
                .get("inputVolumeMul")
                .and_then(Value::as_f64)
                .map(|v| v as f32);
            let db = response_data
                .get("inputVolumeDb")
                .and_then(Value::as_f64)
                .map(|v| v as f32);
            if let Ok(mut guard) = snapshot.write()
                && let Some(inp) = guard
                    .audio_inputs
                    .iter_mut()
                    .find(|i| i.input_name == input_name)
            {
                if let Some(m) = mul {
                    inp.volume_mul = m.clamp(0.0, 1.0);
                }
                if let Some(d) = db {
                    inp.volume_db = d;
                }
            }
        }
        PendingContext::GetStats => {
            let fps = response_data
                .get("activeFps")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let cpu = response_data
                .get("cpuUsage")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let render_missed = response_data
                .get("renderSkippedFrames")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let render_total = response_data
                .get("renderTotalFrames")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output_skipped = response_data
                .get("outputSkippedFrames")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let output_total = response_data
                .get("outputTotalFrames")
                .and_then(Value::as_u64)
                .unwrap_or(0);

            let updated = if let Ok(mut guard) = snapshot.write() {
                guard.telemetry.fps = fps;
                guard.telemetry.cpu_usage_pct = cpu;
                guard.telemetry.render_missed_frames = render_missed;
                guard.telemetry.render_total_frames = render_total;
                guard.telemetry.output_skipped_frames = output_skipped;
                guard.telemetry.output_total_frames = output_total;
                Some(guard.telemetry.clone())
            } else {
                None
            };
            if let Some(telemetry) = updated {
                let _ = event_tx.send(ObsClientEvent::TelemetryUpdated(telemetry)).await;
            }
        }
        PendingContext::GetStreamStatus => {
            let active = response_data
                .get("outputActive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let reconnecting = response_data
                .get("outputReconnecting")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let timecode = response_data
                .get("outputTimecode")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let bytes = response_data
                .get("outputBytes")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let duration_ms = response_data
                .get("outputDuration")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let skipped = response_data
                .get("outputSkippedFrames")
                .and_then(Value::as_u64);
            let total = response_data
                .get("outputTotalFrames")
                .and_then(Value::as_u64);

            let kbps = if active {
                bitrate_calc.update(bytes, duration_ms)
            } else {
                bitrate_calc.reset();
                0.0
            };

            let updated = if let Ok(mut guard) = snapshot.write() {
                guard.telemetry.streaming = active;
                guard.telemetry.reconnecting = reconnecting;
                guard.telemetry.stream_timecode = timecode;
                guard.telemetry.output_bitrate_kbps = kbps;
                if let Some(s) = skipped {
                    guard.telemetry.output_skipped_frames = s;
                }
                if let Some(t) = total {
                    guard.telemetry.output_total_frames = t;
                }
                Some(guard.telemetry.clone())
            } else {
                None
            };
            if let Some(telemetry) = updated {
                let _ = event_tx.send(ObsClientEvent::TelemetryUpdated(telemetry)).await;
            }
        }
        PendingContext::GetRecordStatus => {
            let active = response_data
                .get("outputActive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Ok(mut guard) = snapshot.write() {
                guard.telemetry.recording = active;
            }
        }
        PendingContext::Command => {}
    }
}

async fn publish_state(
    snapshot: &Arc<RwLock<ObsStateSnapshot>>,
    event_tx: &mpsc::Sender<ObsClientEvent>,
    state: ObsConnectionState,
) {
    if let Ok(mut guard) = snapshot.write() {
        guard.connection_state = state.clone();
    }
    let _ = event_tx.send(ObsClientEvent::StateChanged(state)).await;
}

#[cfg(test)]
mod tests {
    use tokio_tungstenite::{accept_async, client_async};
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    use super::*;

    #[tokio::test]
    async fn client_authenticates_polls_telemetry_and_handles_scene_switch() {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let expected_auth = compute_auth_response("test_pwd", "salt123", "chal456");

        let server = tokio::spawn(async move {
            let mut ws = accept_async(server_io).await.unwrap();

            // Send Hello with auth challenge
            let hello = json!({
                "op": 0,
                "d": {
                    "obsWebSocketVersion": "5.4.0",
                    "rpcVersion": 1,
                    "authentication": {
                        "challenge": "chal456",
                        "salt": "salt123"
                    }
                }
            });
            ws.send(Message::Text(hello.to_string().into())).await.unwrap();

            // Receive Identify
            let msg = ws.next().await.unwrap().unwrap();
            let parsed: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            assert_eq!(parsed["op"], 1);
            assert_eq!(parsed["d"]["authentication"], expected_auth);

            // Send Identified
            ws.send(Message::Text(
                json!({ "op": 2, "d": { "negotiatedRpcVersion": 1 } })
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();

            // Handle requests & emit CurrentProgramSceneChanged when SetCurrentProgramScene arrives
            while let Some(Ok(Message::Text(txt))) = ws.next().await {
                let req: Value = serde_json::from_str(&txt).unwrap();
                let req_type = req["d"]["requestType"].as_str().unwrap_or_default();
                let req_id = req["d"]["requestId"].as_str().unwrap_or_default();

                let resp_data = match req_type {
                    "GetSceneList" => json!({
                        "currentProgramSceneName": "Main",
                        "scenes": [{"sceneName": "VR_Main"}, {"sceneName": "Main"}]
                    }),
                    "GetStats" => json!({
                        "activeFps": 59.94,
                        "cpuUsage": 12.5,
                        "renderSkippedFrames": 1,
                        "renderTotalFrames": 1000,
                        "outputSkippedFrames": 0,
                        "outputTotalFrames": 1000
                    }),
                    "GetStreamStatus" => json!({
                        "outputActive": true,
                        "outputReconnecting": false,
                        "outputTimecode": "00:10:00.000",
                        "outputBytes": 1_000_000,
                        "outputDuration": 2_000
                    }),
                    "SetCurrentProgramScene" => {
                        let scene = req["d"]["requestData"]["sceneName"].as_str().unwrap().to_owned();
                        ws.send(Message::Text(
                            json!({
                                "op": 5,
                                "d": {
                                    "eventType": "CurrentProgramSceneChanged",
                                    "eventData": { "sceneName": scene }
                                }
                            })
                            .to_string()
                            .into(),
                        ))
                        .await
                        .unwrap();
                        json!({})
                    }
                    _ => json!({}),
                };

                ws.send(Message::Text(
                    json!({
                        "op": 7,
                        "d": {
                            "requestType": req_type,
                            "requestId": req_id,
                            "requestStatus": { "result": true, "code": 100 },
                            "responseData": resp_data
                        }
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
            }
        });

        let snapshot = Arc::new(RwLock::new(ObsStateSnapshot::default()));
        let (cmd_tx, mut cmd_rx) = mpsc::channel(16);
        let (event_tx, mut event_rx) = mpsc::channel(32);
        let cancel = CancellationToken::new();

        let cfg = ObsClientConfig {
            host: "127.0.0.1".to_owned(),
            port: 4455,
            password: Some(Zeroizing::new("test_pwd".to_owned())),
            telemetry_interval: Duration::from_millis(50),
        };

        let cancel_clone = cancel.clone();
        let snap_clone = Arc::clone(&snapshot);
        let client_task = tokio::spawn(async move {
            let (ws_stream, _) = client_async("ws://127.0.0.1:4455", client_io).await.unwrap();
            let (ws_write, ws_read) = ws_stream.split();
            let mut sm = ObsStateMachine::new();
            sm.begin_connecting();
            run_session_on_stream(
                &cfg,
                &mut sm,
                ws_write,
                ws_read,
                &mut cmd_rx,
                &snap_clone,
                &event_tx,
                &cancel_clone,
            )
            .await
        });

        let mut saw_connected = false;
        let mut saw_telemetry = false;
        let mut saw_vr_scene = false;

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !(saw_connected && saw_telemetry && saw_vr_scene) {
            if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(200), event_rx.recv()).await {
                match ev {
                    ObsClientEvent::StateChanged(ObsConnectionState::Connected) => {
                        saw_connected = true;
                        cmd_tx
                            .send(ObsCommand::SetCurrentProgramScene {
                                scene_name: "VR_Main".to_owned(),
                            })
                            .await
                            .unwrap();
                    }
                    ObsClientEvent::TelemetryUpdated(t) if t.fps > 50.0 => {
                        saw_telemetry = true;
                    }
                    ObsClientEvent::SceneChanged(scene) if scene == "VR_Main" => {
                        saw_vr_scene = true;
                    }
                    _ => {}
                }
            }
        }

        assert!(saw_connected);
        assert!(saw_telemetry);
        assert!(saw_vr_scene);

        cancel.cancel();
        let _ = client_task.await;
        server.abort();
    }

    #[tokio::test]
    async fn client_enters_auth_failed_on_close_code_4009() {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);

        let server = tokio::spawn(async move {
            let mut ws = accept_async(server_io).await.unwrap();
            ws.send(Message::Text(
                json!({
                    "op": 0,
                    "d": {
                        "rpcVersion": 1,
                        "authentication": { "challenge": "c", "salt": "s" }
                    }
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
            let _ = ws.next().await;
            let _ = ws
                .send(Message::Close(Some(CloseFrame {
                    code: CloseCode::Library(4009),
                    reason: "Authentication failed.".into(),
                })))
                .await;
        });

        let snapshot = Arc::new(RwLock::new(ObsStateSnapshot::default()));
        let (_cmd_tx, mut cmd_rx) = mpsc::channel(4);
        let (event_tx, _event_rx) = mpsc::channel(16);
        let cancel = CancellationToken::new();

        let cfg = ObsClientConfig {
            host: "127.0.0.1".to_owned(),
            port: 4455,
            password: Some(Zeroizing::new("wrong".to_owned())),
            telemetry_interval: Duration::from_secs(1),
        };

        let (ws_stream, _) = client_async("ws://127.0.0.1:4455", client_io).await.unwrap();
        let (ws_write, ws_read) = ws_stream.split();
        let mut sm = ObsStateMachine::new();
        sm.begin_connecting();

        let outcome = run_session_on_stream(
            &cfg,
            &mut sm,
            ws_write,
            ws_read,
            &mut cmd_rx,
            &snapshot,
            &event_tx,
            &cancel,
        )
        .await;

        assert!(matches!(outcome, SessionOutcome::AuthFailed(_)));
        server.abort();
    }
}
