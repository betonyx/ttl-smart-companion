//! Type-state [`IngestSession<ReadOnly>`] / [`IngestSession<Authenticated>`]
//! and SRS Section 4.4 connection lifecycle state machine.
//!
//! `IngestSession<ReadOnly>` (default) holds zero session cookies and zero
//! outbound write capabilities at the type level (`R.01`).
//! `IngestSession<Authenticated>` is constructed only via explicit opt-in and
//! attaches a gated [`ActionDispatcher`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use ttl_protocol::{
    ConnectionState, CoreEvent, HealthSeverity, HealthSubsystem, OutboundAction, SystemHealthEvent,
};

use crate::actions::ActionDispatcher;
use crate::backoff::{
    DEFAULT_HEALTHY_RESET, DEFAULT_INITIAL_BACKOFF, DEFAULT_MAX_BACKOFF, ExponentialBackoff,
};
use crate::error::ActionError;
use crate::proto::{build_heartbeat_frame, decode_push_frame};
use crate::python_bridge::{
    BridgeOutboundRequest, PythonBridgeConfig, run_python_bridge_loop,
    run_python_bridge_loop_with_actions,
};
use crate::signer::{SignatureProvider, SignedSessionParams, normalize_room_handle};

/// Type-state marker enforcing read-only TikTok Live ingestion (zero outbound writes).
#[derive(Debug, Clone, Copy, Default)]
pub struct ReadOnly;

/// Type-state marker for an explicitly opted-in authenticated session with a
/// gated [`ActionDispatcher`].
#[derive(Debug, Clone)]
pub struct Authenticated {
    dispatcher: Arc<ActionDispatcher>,
}

/// Runtime configuration for [`IngestSession<ReadOnly>`].
#[derive(Debug, Clone)]
pub struct IngestConfig {
    /// Maximum consecutive reconnect attempts before transitioning to `FatalError`.
    pub max_retries: u32,
    /// Initial reconnect backoff delay (default `1s`).
    pub initial_backoff: Duration,
    /// Maximum reconnect backoff cap (default `60s`).
    pub max_backoff: Duration,
    /// Healthy `Connected` duration after which backoff resets to initial (default `60s`).
    pub healthy_reset: Duration,
    /// WebSocket heartbeat frame interval (default `10s`).
    pub heartbeat_interval: Duration,
    /// WebSocket handshake timeout (default `15s`).
    pub handshake_timeout: Duration,
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            max_retries: 10,
            initial_backoff: DEFAULT_INITIAL_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            healthy_reset: DEFAULT_HEALTHY_RESET,
            heartbeat_interval: Duration::from_secs(10),
            handshake_timeout: Duration::from_secs(15),
        }
    }
}

/// Type-state TikTok Live ingestion session.
///
/// - `IngestSession<ReadOnly>` (default) strictly ingests WebSocket Protobuf frames and
///   emits normalized [`CoreEvent`] values; it has zero outbound chat/moderation APIs.
/// - `IngestSession<Authenticated>` attaches a gated [`ActionDispatcher`] while keeping
///   ingestion uninterrupted even if the outbound circuit breaker opens.
pub struct IngestSession<Mode = ReadOnly> {
    config: IngestConfig,
    mode: Mode,
}

impl Default for IngestSession<ReadOnly> {
    fn default() -> Self {
        Self::new_read_only(IngestConfig::default())
    }
}

impl IngestSession<ReadOnly> {
    /// Constructs a new read-only ingestion session (zero outbound write capabilities).
    #[must_use]
    pub fn new_read_only(config: IngestConfig) -> Self {
        Self {
            config,
            mode: ReadOnly,
        }
    }

    /// Explicitly upgrades this session into `IngestSession<Authenticated>` by attaching
    /// a rate-limited, circuit-broken [`ActionDispatcher`].
    #[must_use]
    pub fn into_authenticated(
        self,
        dispatcher: Arc<ActionDispatcher>,
    ) -> IngestSession<Authenticated> {
        IngestSession {
            config: self.config,
            mode: Authenticated { dispatcher },
        }
    }

    /// Runs the SRS Section 4.4 connection lifecycle state machine until
    /// `cancel` is triggered or a terminal `FatalError` is reached.
    pub async fn run(
        self,
        room_handle: String,
        signer: Arc<dyn SignatureProvider>,
        event_tx: mpsc::Sender<CoreEvent>,
        state_tx: watch::Sender<ConnectionState>,
        cancel: CancellationToken,
    ) {
        run_ingest_loop(self.config, room_handle, signer, event_tx, state_tx, cancel).await;
    }

    /// Runs live ingestion using the supervised optional local Python bridge
    /// (`TikTokLive >= 7.0.0`) until `cancel` is triggered or a fatal error occurs.
    pub async fn run_python_bridge(
        self,
        room_handle: String,
        bridge_config: PythonBridgeConfig,
        event_tx: mpsc::Sender<CoreEvent>,
        state_tx: watch::Sender<ConnectionState>,
        cancel: CancellationToken,
    ) {
        run_python_bridge_loop(room_handle, bridge_config, event_tx, state_tx, cancel).await;
    }
}

impl IngestSession<Authenticated> {
    /// Constructs an authenticated ingestion session (explicit opt-in only).
    #[must_use]
    pub fn new_authenticated(config: IngestConfig, dispatcher: Arc<ActionDispatcher>) -> Self {
        Self {
            config,
            mode: Authenticated { dispatcher },
        }
    }

    /// Returns a reference to the gated outbound [`ActionDispatcher`].
    #[must_use]
    pub fn dispatcher(&self) -> &Arc<ActionDispatcher> {
        &self.mode.dispatcher
    }

    /// Dispatches an outbound TikTok action through the attached [`ActionDispatcher`].
    pub async fn dispatch_action(
        &self,
        room_id: Option<&str>,
        action: OutboundAction,
    ) -> Result<(), ActionError> {
        self.mode.dispatcher.dispatch(room_id, action).await
    }

    /// Downgrades back to `IngestSession<ReadOnly>`, dropping the outbound dispatcher handle.
    #[must_use]
    pub fn into_read_only(self) -> IngestSession<ReadOnly> {
        IngestSession {
            config: self.config,
            mode: ReadOnly,
        }
    }

    /// Runs the SRS Section 4.4 connection lifecycle state machine. Read-only ingestion
    /// continues uninterrupted even if the outbound circuit breaker transitions to `Open`.
    pub async fn run(
        self,
        room_handle: String,
        signer: Arc<dyn SignatureProvider>,
        event_tx: mpsc::Sender<CoreEvent>,
        state_tx: watch::Sender<ConnectionState>,
        cancel: CancellationToken,
    ) {
        run_ingest_loop(self.config, room_handle, signer, event_tx, state_tx, cancel).await;
    }

    /// Runs live ingestion using the supervised optional local Python bridge
    /// (`TikTokLive >= 7.0.0`) while preserving authenticated outbound dispatch.
    pub async fn run_python_bridge(
        self,
        room_handle: String,
        bridge_config: PythonBridgeConfig,
        event_tx: mpsc::Sender<CoreEvent>,
        state_tx: watch::Sender<ConnectionState>,
        cancel: CancellationToken,
    ) {
        run_python_bridge_loop(room_handle, bridge_config, event_tx, state_tx, cancel).await;
    }

    /// Runs live ingestion using the supervised optional local Python bridge
    /// (`TikTokLive >= 7.0.0`) with an outbound stdin/stdout action channel.
    pub async fn run_python_bridge_with_actions(
        self,
        room_handle: String,
        bridge_config: PythonBridgeConfig,
        event_tx: mpsc::Sender<CoreEvent>,
        state_tx: watch::Sender<ConnectionState>,
        action_rx: mpsc::Receiver<BridgeOutboundRequest>,
        cancel: CancellationToken,
    ) {
        run_python_bridge_loop_with_actions(
            room_handle,
            bridge_config,
            event_tx,
            state_tx,
            Some(action_rx),
            cancel,
        )
        .await;
    }
}

async fn run_ingest_loop(
    config: IngestConfig,
    room_handle: String,
    signer: Arc<dyn SignatureProvider>,
    event_tx: mpsc::Sender<CoreEvent>,
    state_tx: watch::Sender<ConnectionState>,
    cancel: CancellationToken,
) {
        let provider_name = signer.provider_name();
        let clean_handle = match normalize_room_handle(&room_handle) {
            Ok(h) => h,
            Err(err) => {
                let state = ConnectionState::FatalError {
                    room_handle: room_handle.clone(),
                    code: err.code().to_owned(),
                    message: err.to_string(),
                };
                publish_state(&state_tx, &event_tx, state, provider_name).await;
                return;
            }
        };
        let display_handle = format!("@{clean_handle}");

        let mut backoff = ExponentialBackoff::new(
            config.initial_backoff,
            config.max_backoff,
            config.healthy_reset,
        );
        let mut cursor: Option<String> = None;

        loop {
            if cancel.is_cancelled() {
                publish_state(&state_tx, &event_tx, ConnectionState::Disconnected, provider_name).await;
                return;
            }

            // 1. Signing
            publish_state(
                &state_tx,
                &event_tx,
                ConnectionState::Signing {
                    room_handle: display_handle.clone(),
                },
                provider_name,
            )
            .await;

            let signed = tokio::select! {
                () = cancel.cancelled() => {
                    publish_state(&state_tx, &event_tx, ConnectionState::Disconnected, provider_name).await;
                    return;
                }
                res = signer.sign_room_url(&clean_handle, cursor.as_deref()) => res,
            };

            let params = match signed {
                Ok(params) => params,
                Err(err) if err.is_retryable() => {
                    warn!(
                        room = %clean_handle,
                        provider = provider_name,
                        code = err.code(),
                        error = %err,
                        "Retryable TikTok signer failure"
                    );
                    if !schedule_reconnect(
                        &config,
                        &mut backoff,
                        &display_handle,
                        err.to_string(),
                        &state_tx,
                        &event_tx,
                        &cancel,
                        provider_name,
                    )
                    .await
                    {
                        return;
                    }
                    continue;
                }
                Err(err) => {
                    warn!(
                        room = %clean_handle,
                        provider = provider_name,
                        code = err.code(),
                        error = %err,
                        "Fatal TikTok signer failure"
                    );
                    let state = ConnectionState::FatalError {
                        room_handle: display_handle.clone(),
                        code: err.code().to_owned(),
                        message: err.to_string(),
                    };
                    publish_state(&state_tx, &event_tx, state, provider_name).await;
                    return;
                }
            };

            if let Some(new_cursor) = &params.cursor {
                cursor = Some(new_cursor.clone());
            }

            // 2. Connecting
            publish_state(
                &state_tx,
                &event_tx,
                ConnectionState::Connecting {
                    room_handle: display_handle.clone(),
                },
                provider_name,
            )
            .await;

            let ws_request = match build_ws_request(&params) {
                Ok(req) => req,
                Err(err) => {
                    let state = ConnectionState::FatalError {
                        room_handle: display_handle.clone(),
                        code: "TIKTOK_INVALID_WS_URL".to_owned(),
                        message: err,
                    };
                    publish_state(&state_tx, &event_tx, state, provider_name).await;
                    return;
                }
            };

            let connect_res = tokio::select! {
                () = cancel.cancelled() => {
                    publish_state(&state_tx, &event_tx, ConnectionState::Disconnected, provider_name).await;
                    return;
                }
                res = tokio::time::timeout(config.handshake_timeout, connect_async(ws_request)) => res,
            };

            let ws_stream = match connect_res {
                Ok(Ok((stream, _response))) => stream,
                Ok(Err(err)) => {
                    if !schedule_reconnect(
                        &config,
                        &mut backoff,
                        &display_handle,
                        format!("WebSocket handshake failed: {err}"),
                        &state_tx,
                        &event_tx,
                        &cancel,
                        provider_name,
                    )
                    .await
                    {
                        return;
                    }
                    continue;
                }
                Err(_) => {
                    if !schedule_reconnect(
                        &config,
                        &mut backoff,
                        &display_handle,
                        "WebSocket handshake timed out".to_owned(),
                        &state_tx,
                        &event_tx,
                        &cancel,
                        provider_name,
                    )
                    .await
                    {
                        return;
                    }
                    continue;
                }
            };

            // 3. Connected
            let connected_since = Instant::now();
            publish_state(
                &state_tx,
                &event_tx,
                ConnectionState::Connected {
                    room_handle: display_handle.clone(),
                    room_id: params.room_id.clone(),
                },
                provider_name,
            )
            .await;

            let (mut ws_write, mut ws_read) = ws_stream.split();
            let mut heartbeat = tokio::time::interval(config.heartbeat_interval);
            heartbeat.tick().await; // consume immediate first tick

            let disconnect_reason = loop {
                tokio::select! {
                    () = cancel.cancelled() => {
                        let _ = ws_write.send(WsMessage::Close(None)).await;
                        publish_state(&state_tx, &event_tx, ConnectionState::Disconnected, provider_name).await;
                        return;
                    }
                    _ = heartbeat.tick() => {
                        backoff.reset_if_healthy(connected_since);
                        let hb = build_heartbeat_frame();
                        if let Err(err) = ws_write.send(WsMessage::Binary(hb.into())).await {
                            break format!("heartbeat send failed: {err}");
                        }
                    }
                    next_msg = ws_read.next() => {
                        backoff.reset_if_healthy(connected_since);
                        match next_msg {
                            Some(Ok(WsMessage::Binary(payload))) => {
                                match decode_push_frame(&payload) {
                                    Ok(decoded) => {
                                        if let Some(new_cur) = decoded.cursor {
                                            cursor = Some(new_cur);
                                        }
                                        if let Some(ack_bytes) = decoded.ack_frame_bytes
                                            && let Err(err) = ws_write.send(WsMessage::Binary(ack_bytes.into())).await
                                        {
                                            warn!(error = %err, "Failed sending TikTok PushFrame ack");
                                        }
                                        if decoded.malformed_messages > 0 {
                                            let _ = event_tx.send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                                subsystem: HealthSubsystem::TikTokIngest,
                                                severity: HealthSeverity::Warn,
                                                code: "TIKTOK_MALFORMED_FRAME".to_owned(),
                                                message: format!(
                                                    "Skipped {} malformed Webcast message(s) in frame.",
                                                    decoded.malformed_messages
                                                ),
                                            }))).await;
                                        }
                                        for event in decoded.events {
                                            if event_tx.send(event).await.is_err() {
                                                publish_state(&state_tx, &event_tx, ConnectionState::Disconnected, provider_name).await;
                                                return;
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        warn!(error = %err, "Malformed TikTok PushFrame");
                                        let _ = event_tx.send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                            subsystem: HealthSubsystem::TikTokIngest,
                                            severity: HealthSeverity::Warn,
                                            code: "TIKTOK_MALFORMED_FRAME".to_owned(),
                                            message: format!("Malformed PushFrame: {err}"),
                                        }))).await;
                                    }
                                }
                            }
                            Some(Ok(WsMessage::Ping(data))) => {
                                let _ = ws_write.send(WsMessage::Pong(data)).await;
                            }
                            Some(Ok(WsMessage::Close(frame))) => {
                                let reason = frame
                                    .map(|f| f.reason.to_string())
                                    .filter(|r| !r.is_empty())
                                    .unwrap_or_else(|| "remote WebSocket closed".to_owned());
                                break reason;
                            }
                            Some(Ok(_)) => {}
                            Some(Err(err)) => {
                                break format!("WebSocket stream error: {err}");
                            }
                            None => {
                                break "WebSocket stream ended".to_owned();
                            }
                        }
                    }
                }
            };

            backoff.reset_if_healthy(connected_since);
            if !schedule_reconnect(
                &config,
                &mut backoff,
                &display_handle,
                disconnect_reason,
                &state_tx,
                &event_tx,
                &cancel,
                provider_name,
            )
            .await
            {
                return;
            }
        }
}

fn build_ws_request(
    params: &SignedSessionParams,
) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, String> {
    let mut req = params
        .ws_url
        .as_str()
        .into_client_request()
        .map_err(|err| err.to_string())?;
    for (k, v) in &params.headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            req.headers_mut().insert(name, val);
        }
    }
    Ok(req)
}

#[allow(clippy::too_many_arguments)]
async fn schedule_reconnect(
    config: &IngestConfig,
    backoff: &mut ExponentialBackoff,
    room_handle: &str,
    reason: String,
    state_tx: &watch::Sender<ConnectionState>,
    event_tx: &mpsc::Sender<CoreEvent>,
    cancel: &CancellationToken,
    provider_name: &str,
) -> bool {
    if backoff.attempts() >= config.max_retries {
        let state = ConnectionState::FatalError {
            room_handle: room_handle.to_owned(),
            code: "TIKTOK_MAX_RETRIES_EXCEEDED".to_owned(),
            message: format!(
                "Exceeded maximum reconnect attempts ({}): {reason}",
                config.max_retries
            ),
        };
        publish_state(state_tx, event_tx, state, provider_name).await;
        return false;
    }

    let (attempt, delay) = backoff.next_delay();
    let delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
    publish_state(
        state_tx,
        event_tx,
        ConnectionState::Reconnecting {
            room_handle: room_handle.to_owned(),
            attempt,
            next_retry_ms: delay_ms,
            reason,
        },
        provider_name,
    )
    .await;

    tokio::select! {
        () = cancel.cancelled() => {
            publish_state(state_tx, event_tx, ConnectionState::Disconnected, provider_name).await;
            false
        }
        () = tokio::time::sleep(delay) => true,
    }
}

async fn publish_state(
    state_tx: &watch::Sender<ConnectionState>,
    event_tx: &mpsc::Sender<CoreEvent>,
    state: ConnectionState,
    provider_name: &str,
) {
    let health = state_to_health_event(&state, provider_name);
    info!(
        state = state.label(),
        provider = provider_name,
        code = %health.code,
        "TikTok ingest state transition"
    );
    let _ = state_tx.send(state);
    let _ = event_tx.send(CoreEvent::SystemHealth(Box::new(health))).await;
}

fn state_to_health_event(state: &ConnectionState, provider_name: &str) -> SystemHealthEvent {
    match state {
        ConnectionState::Disconnected => SystemHealthEvent {
            subsystem: HealthSubsystem::TikTokIngest,
            severity: HealthSeverity::Info,
            code: "TIKTOK_DISCONNECTED".to_owned(),
            message: "TikTok Live ingestion disconnected.".to_owned(),
        },
        ConnectionState::Signing { room_handle } => SystemHealthEvent {
            subsystem: HealthSubsystem::TikTokIngest,
            severity: HealthSeverity::Info,
            code: "TIKTOK_SIGNING".to_owned(),
            message: format!("Signing WebSocket URL for {room_handle} via {provider_name}."),
        },
        ConnectionState::Connecting { room_handle } => SystemHealthEvent {
            subsystem: HealthSubsystem::TikTokIngest,
            severity: HealthSeverity::Info,
            code: "TIKTOK_CONNECTING".to_owned(),
            message: format!("Connecting WebSocket to {room_handle}."),
        },
        ConnectionState::Connected {
            room_handle,
            room_id,
        } => SystemHealthEvent {
            subsystem: HealthSubsystem::TikTokIngest,
            severity: HealthSeverity::Info,
            code: "TIKTOK_CONNECTED".to_owned(),
            message: match room_id {
                Some(id) => format!("Connected to {room_handle} (room_id={id})."),
                None => format!("Connected to {room_handle}."),
            },
        },
        ConnectionState::Reconnecting {
            room_handle,
            attempt,
            next_retry_ms,
            reason,
        } => SystemHealthEvent {
            subsystem: HealthSubsystem::TikTokIngest,
            severity: HealthSeverity::Warn,
            code: "TIKTOK_RECONNECTING".to_owned(),
            message: format!(
                "Reconnecting to {room_handle} (attempt {attempt}, retry in {next_retry_ms}ms): {reason}"
            ),
        },
        ConnectionState::FatalError {
            room_handle,
            code,
            message,
        } => {
            let severity = if code == "TIKTOK_DIRECT_BLOCKED" {
                HealthSeverity::Warn
            } else {
                HealthSeverity::Critical
            };
            SystemHealthEvent {
                subsystem: HealthSubsystem::TikTokIngest,
                severity,
                code: code.clone(),
                message: format!("{room_handle}: {message}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use prost::Message;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    use super::*;
    use crate::error::SignerError;
    use crate::proto::{
        PushFrame, WebcastChatMessage, WebcastMessage, WebcastResponse, WebcastUser,
    };
    use crate::signer::MockSignatureProvider;

    #[tokio::test]
    async fn state_machine_reconnects_after_transient_error_and_streams_ws_events() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://{addr}");

        // Spawn a local mock TikTok WebSocket server that sends one Chat PushFrame.
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();

            let chat = WebcastChatMessage {
                common: None,
                user: Some(WebcastUser {
                    id: 5001,
                    nickname: "Alice".to_owned(),
                    display_id: "alice_live".to_owned(),
                    sec_uid: "sec_5001".to_owned(),
                    user_attr: None,
                    badges: Vec::new(),
                }),
                content: "Live WS frame!".to_owned(),
                at_user: None,
                reply_to_msg_id: 0,
                mentioned_user_ids: Vec::new(),
            };
            let resp = WebcastResponse {
                messages: vec![WebcastMessage {
                    method: "WebcastChatMessage".to_owned(),
                    payload: chat.encode_to_vec(),
                    msg_id: 101,
                }],
                cursor: "c1".to_owned(),
                fetch_interval: 1000,
                now: 1,
                internal_ext: "ack_me".to_owned(),
                need_ack: true,
                ..Default::default()
            };
            let frame = PushFrame {
                seq_id: 1,
                log_id: 9,
                service: 1,
                method: 1,
                headers: Vec::new(),
                payload_encoding: "pb".to_owned(),
                payload_type: "msg".to_owned(),
                payload: resp.encode_to_vec(),
            };

            ws.send(WsMessage::Binary(frame.encode_to_vec().into()))
                .await
                .unwrap();

            // Expect ack frame from client.
            let ack = ws.next().await.unwrap().unwrap();
            assert!(matches!(ack, WsMessage::Binary(_)));
        });

        let signer = Arc::new(MockSignatureProvider::scripted(
            vec![Err(SignerError::Transient("HTTP 503".to_owned()))],
            Ok(SignedSessionParams {
                ws_url,
                headers: Vec::new(),
                room_id: Some("room_42".to_owned()),
                cursor: None,
            }),
        ));

        let config = IngestConfig {
            max_retries: 3,
            initial_backoff: Duration::from_millis(15),
            max_backoff: Duration::from_millis(60),
            healthy_reset: Duration::from_secs(60),
            heartbeat_interval: Duration::from_secs(30),
            handshake_timeout: Duration::from_secs(5),
        };

        let (event_tx, mut event_rx) = mpsc::channel(32);
        let (state_tx, mut state_rx) = watch::channel(ConnectionState::Disconnected);
        let cancel = CancellationToken::new();

        let task = tokio::spawn(
            IngestSession::new_read_only(config).run(
                "@creator".to_owned(),
                signer,
                event_tx,
                state_tx,
                cancel.clone(),
            ),
        );

        let mut observed_states = Vec::new();
        let mut received_chat = false;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !received_chat {
            tokio::select! {
                changed = state_rx.changed() => {
                    if changed.is_ok() {
                        observed_states.push(state_rx.borrow().label());
                    } else {
                        break;
                    }
                }
                ev_opt = event_rx.recv() => {
                    match ev_opt {
                        Some(CoreEvent::Chat(c)) => {
                            assert_eq!(c.text, "Live WS frame!");
                            assert_eq!(c.viewer.username, "alice_live");
                            received_chat = true;
                        }
                        Some(_) => {}
                        None => break,
                    }
                }
            }
        }

        assert!(
            received_chat,
            "expected live Chat event from local WS server; final state={:?}, observed={observed_states:?}",
            *state_rx.borrow()
        );
        assert!(
            observed_states.contains(&"reconnecting") || observed_states.contains(&"connected"),
            "expected state transitions, got {observed_states:?}"
        );

        cancel.cancel();
        task.await.unwrap();
        server.await.unwrap();
        assert_eq!(*state_rx.borrow(), ConnectionState::Disconnected);
    }

    #[tokio::test]
    async fn fatal_signer_error_transitions_directly_to_fatal_error() {
        let signer = Arc::new(MockSignatureProvider::scripted(
            vec![Err(SignerError::RoomOffline("creator".to_owned()))],
            Err(SignerError::RoomOffline("creator".to_owned())),
        ));
        let (event_tx, mut event_rx) = mpsc::channel(16);
        let (state_tx, state_rx) = watch::channel(ConnectionState::Disconnected);
        let cancel = CancellationToken::new();

        IngestSession::default()
            .run("@creator".to_owned(), signer, event_tx, state_tx, cancel)
            .await;

        assert!(matches!(
            &*state_rx.borrow(),
            ConnectionState::FatalError { code, .. } if code == "TIKTOK_ROOM_OFFLINE"
        ));

        let mut saw_critical = false;
        while let Ok(ev) = event_rx.try_recv() {
            if let CoreEvent::SystemHealth(h) = ev
                && h.code == "TIKTOK_ROOM_OFFLINE"
            {
                saw_critical = true;
            }
        }
        assert!(saw_critical);
    }

    #[tokio::test]
    async fn signer_http_error_is_not_masked_as_room_offline_and_strips_at_handle() {
        let signer = Arc::new(MockSignatureProvider::scripted(
            vec![Err(SignerError::HttpError {
                status: 404,
                endpoint: "https://signer.example/webcast/fetch?unique_id=g4p_".to_owned(),
                snippet: "Cannot GET /webcast/fetch".to_owned(),
            })],
            Err(SignerError::HttpError {
                status: 404,
                endpoint: "https://signer.example/webcast/fetch?unique_id=g4p_".to_owned(),
                snippet: "Cannot GET /webcast/fetch".to_owned(),
            }),
        ));
        let signer_ref = Arc::clone(&signer);
        let (event_tx, mut event_rx) = mpsc::channel(16);
        let (state_tx, state_rx) = watch::channel(ConnectionState::Disconnected);
        let cancel = CancellationToken::new();

        IngestSession::default()
            .run("  @g4p_ ".to_owned(), signer, event_tx, state_tx, cancel)
            .await;

        let calls = signer_ref.recorded_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "g4p_");

        assert!(matches!(
            &*state_rx.borrow(),
            ConnectionState::FatalError { code, message, .. }
            if code == "TIKTOK_SIGNER_HTTP_ERROR" && message.contains("404")
        ));

        let mut saw_http_error = false;
        while let Ok(ev) = event_rx.try_recv() {
            if let CoreEvent::SystemHealth(h) = ev {
                assert_ne!(h.code, "TIKTOK_ROOM_OFFLINE");
                if h.code == "TIKTOK_SIGNER_HTTP_ERROR" && h.message.contains("Cannot GET") {
                    saw_http_error = true;
                }
            }
        }
        assert!(saw_http_error);
    }

    #[tokio::test]
    async fn direct_blocked_emits_warn_health_event_and_is_not_room_offline() {
        let blocked = SignerError::DirectBlocked {
            status: 403,
            reason: "WAF captcha challenge".to_owned(),
        };
        let signer = Arc::new(MockSignatureProvider::scripted(
            vec![Err(blocked.clone())],
            Err(blocked),
        ));
        let (event_tx, mut event_rx) = mpsc::channel(16);
        let (state_tx, state_rx) = watch::channel(ConnectionState::Disconnected);
        let cancel = CancellationToken::new();

        IngestSession::default()
            .run("@g4p_".to_owned(), signer, event_tx, state_tx, cancel)
            .await;

        assert!(matches!(
            &*state_rx.borrow(),
            ConnectionState::FatalError { code, .. } if code == "TIKTOK_DIRECT_BLOCKED"
        ));

        let mut saw_warn_blocked = false;
        while let Ok(ev) = event_rx.try_recv() {
            if let CoreEvent::SystemHealth(h) = ev {
                assert_ne!(h.code, "TIKTOK_ROOM_OFFLINE");
                if h.subsystem == HealthSubsystem::TikTokIngest
                    && h.severity == HealthSeverity::Warn
                    && h.code == "TIKTOK_DIRECT_BLOCKED"
                {
                    saw_warn_blocked = true;
                }
            }
        }
        assert!(saw_warn_blocked);
    }
}
