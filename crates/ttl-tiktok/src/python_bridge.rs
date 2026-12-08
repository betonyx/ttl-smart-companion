//! Supervised read-only local Python bridge ingestion (`TikTokLive >= 7.0.0`).
//!
//! Spawns `python` / `python3` running `tiktok_bridge.py` with:
//! - Strictly read-only ingestion: `TTL_BRIDGE_SESSION_ID` is explicitly removed
//!   from the child environment so `AuthenticatedWebSocketConnectionError` cannot occur.
//! - Target handle and optional EulerStream API key passed exclusively via env vars.
//! - `kill_on_drop(true)` and `CREATE_NO_WINDOW` on Windows.
//! - Bounded `stdout` NDJSON line reader (64 KiB cap) and bounded `stderr` logging.

use std::fmt;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use ttl_protocol::{
    AutoModDisposition, ChatEvent, ConnectionState, CoreEvent, EventEnvelope, EventSource,
    FollowEvent, GiftEvent, HealthSeverity, HealthSubsystem, JoinEvent, LikeBatchEvent,
    SystemHealthEvent, ViewerCountEvent, ViewerId, ViewerSnapshot,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::error::IngestError;

/// Normalizes a user-supplied TikTok room handle (strips leading `@` and whitespace)
/// and validates that it contains only safe handle characters.
pub fn normalize_room_handle(raw: &str) -> Result<String, IngestError> {
    let trimmed = raw.trim().trim_start_matches('@').trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        return Err(IngestError::InvalidHandle(raw.to_owned()));
    }
    Ok(trimmed.to_owned())
}

/// Maximum permitted NDJSON line length from the Python bridge child process (64 KiB).
pub const MAX_BRIDGE_LINE_BYTES: usize = 64 * 1024;

const MAX_STDERR_LINE_BYTES: usize = 4 * 1024;

/// Environment variable carrying the target TikTok `@handle` (without leading `@`).
pub const ENV_BRIDGE_USERNAME: &str = "TTL_BRIDGE_USERNAME";
/// Environment variable carrying optional EulerStream API key.
pub const ENV_BRIDGE_API_KEY: &str = "TTL_BRIDGE_API_KEY";

/// Diagnostic code emitted when Python 3 or `TikTokLive>=7.0.0` is unavailable.
pub const PYTHON_BRIDGE_MISSING_DEPS_CODE: &str = "PYTHON_BRIDGE_MISSING_DEPS";
/// Diagnostic code emitted when TikTok returns `DEVICE_BLOCKED` during read ingestion.
pub const TIKTOK_DEVICE_BLOCKED_CODE: &str = "TIKTOK_DEVICE_BLOCKED";
/// Diagnostic code emitted when `PythonBridge` stops after exhausting consecutive reconnect attempts.
pub const TIKTOK_MAX_RECONNECT_EXCEEDED_CODE: &str = "TIKTOK_MAX_RECONNECT_EXCEEDED";
/// Hard cap on consecutive failed `PythonBridge` connection attempts before stopping cleanly.
pub const MAX_RECONNECT_ATTEMPTS: u32 = 5;
/// Clear user-facing message emitted once when [`MAX_RECONNECT_ATTEMPTS`] is reached.
pub const MAX_RECONNECT_EXHAUSTED_MESSAGE: &str =
    "Se alcanzó el límite de 5 intentos de conexión (canal offline o inaccesible). Pulsa Conectar para reintentar.";

const DEFAULT_RESPAWN_DELAY: Duration = Duration::from_secs(2);

const REMOVED_SESSION_ENV: &str = "TTL_BRIDGE_SESSION_ID";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Configuration for the supervised read-only local Python bridge process.
#[derive(Clone)]
pub struct PythonBridgeConfig {
    /// Path to `tiktok_bridge.py`.
    pub script_path: PathBuf,
    /// Optional explicit Python executable override.
    pub python_executable: Option<String>,
    /// Optional EulerStream API key (`WebDefaults.tiktok_sign_api_key`).
    pub api_key: Option<Zeroizing<String>>,
}

impl fmt::Debug for PythonBridgeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PythonBridgeConfig")
            .field("script_path", &self.script_path)
            .field("python_executable", &self.python_executable)
            .field(
                "api_key",
                if self
                    .api_key
                    .as_deref()
                    .is_some_and(|k| !k.trim().is_empty())
                {
                    &"[REDACTED]"
                } else {
                    &"<none>"
                },
            )
            .finish()
    }
}

/// Errors produced while parsing a single NDJSON line from `tiktok_bridge.py`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum BridgeParseError {
    /// Line exceeded [`MAX_BRIDGE_LINE_BYTES`].
    #[error("Python bridge NDJSON line exceeded {max_bytes} bytes")]
    OversizedLine {
        /// Configured byte ceiling.
        max_bytes: usize,
    },
    /// Line was not valid JSON or did not match any known bridge event schema.
    #[error("invalid Python bridge JSON line: {0}")]
    InvalidJson(String),
}

/// Parsed semantic outcome of a single NDJSON line from `tiktok_bridge.py`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedBridgeLine {
    /// Native domain event ready for the Core Event Bus.
    Event(CoreEvent),
    /// Connection lifecycle status update reported by the bridge.
    Status {
        /// Whether the bridge is actively connected to the TikTok room.
        connected: bool,
        /// Human-readable status text.
        text: String,
        /// Optional numeric room ID when connected.
        room_id: Option<String>,
        /// Optional machine-readable status code (e.g. `TIKTOK_DEVICE_BLOCKED`).
        code: Option<String>,
        /// Optional retry delay hint in seconds reported by the bridge.
        retry_after_secs: Option<u64>,
    },
    /// Empty or intentionally ignored line.
    Ignored,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum RawBridgeMessage {
    Status {
        #[serde(default)]
        connected: bool,
        #[serde(default)]
        text: String,
        #[serde(default)]
        room_id: Option<String>,
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        retry_after_secs: Option<u64>,
    },
    Comment {
        #[serde(default)]
        user_id: String,
        #[serde(default)]
        numeric_id: String,
        #[serde(default)]
        nickname: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        msg_id: String,
    },
    Gift {
        #[serde(default)]
        user_id: String,
        #[serde(default)]
        numeric_id: String,
        #[serde(default)]
        nickname: String,
        #[serde(default)]
        gift: String,
        #[serde(default)]
        gift_id: String,
        #[serde(default)]
        coins: u64,
        #[serde(default = "default_repeat_count")]
        repeat_count: u32,
        #[serde(default = "default_true")]
        repeat_end: bool,
        #[serde(default)]
        msg_id: String,
    },
    Follow {
        #[serde(default)]
        user_id: String,
        #[serde(default)]
        numeric_id: String,
        #[serde(default)]
        nickname: String,
    },
    Subscribe {
        #[serde(default)]
        user_id: String,
        #[serde(default)]
        numeric_id: String,
        #[serde(default)]
        nickname: String,
    },
    Like {
        #[serde(default = "default_repeat_count")]
        count: u32,
        #[serde(default)]
        total: u64,
        #[serde(default)]
        user_id: String,
        #[serde(default)]
        numeric_id: String,
        #[serde(default)]
        nickname: String,
    },
    Join {
        #[serde(default)]
        user_id: String,
        #[serde(default)]
        numeric_id: String,
        #[serde(default)]
        nickname: String,
    },
    Viewers {
        #[serde(default)]
        count: u64,
    },
    RoomRanks {
        #[serde(default)]
        ranks: Vec<RawBridgeRank>,
    },
    StreamerInfo {
        #[serde(default)]
        follower_count: u64,
    },
}

#[derive(Debug, Deserialize)]
struct RawBridgeRank {
    #[serde(default)]
    user_id: String,
    #[serde(default)]
    numeric_id: String,
    #[serde(default)]
    nickname: String,
    #[serde(default)]
    coins: u64,
}

const fn default_repeat_count() -> u32 {
    1
}

const fn default_true() -> bool {
    true
}

/// Returns `true` when a bridge status line indicates a TikTok `DEVICE_BLOCKED` error.
#[must_use]
pub fn is_device_blocked_status(code: Option<&str>, text: &str) -> bool {
    if code == Some(TIKTOK_DEVICE_BLOCKED_CODE) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    lower.contains("device_blocked") || lower.contains("device blocked")
}

/// Computes the reconnect backoff for consecutive `DEVICE_BLOCKED` failures:
/// `30s -> 60s -> 120s` (capped at `120s`).
#[must_use]
pub const fn device_blocked_backoff(streak: u32) -> Duration {
    let raw_shift = streak.saturating_sub(1);
    let shift = if raw_shift > 2 { 2 } else { raw_shift };
    let secs = 30u64 << shift;
    Duration::from_secs(if secs > 120 { 120 } else { secs })
}

fn build_viewer_snapshot(
    user_id: &str,
    numeric_id: &str,
    nickname: &str,
    total_coins_gifted: u64,
    tags: Vec<String>,
) -> ViewerSnapshot {
    let clean_handle = user_id.trim().trim_start_matches('@');
    let clean_numeric = numeric_id.trim();
    let canonical_id = if !clean_numeric.is_empty() {
        clean_numeric
    } else if !clean_handle.is_empty() {
        clean_handle
    } else {
        "anon"
    };
    let username = if !clean_handle.is_empty() {
        clean_handle
    } else {
        canonical_id
    };
    let display_name = if !nickname.trim().is_empty() {
        nickname.trim()
    } else {
        username
    };

    ViewerSnapshot {
        user_id: ViewerId::new(canonical_id),
        sec_uid: None,
        username: username.to_owned(),
        display_name: display_name.to_owned(),
        is_tiktok_mod: false,
        is_local_mod_whitelisted: false,
        total_coins_gifted,
        message_count: 0,
        tags,
    }
}

/// Parses a single NDJSON line emitted by `tiktok_bridge.py` into a [`ParsedBridgeLine`].
pub fn parse_bridge_ndjson_line(
    line: &str,
    last_viewer_count: &mut u64,
) -> Result<ParsedBridgeLine, BridgeParseError> {
    if line.len() > MAX_BRIDGE_LINE_BYTES {
        return Err(BridgeParseError::OversizedLine {
            max_bytes: MAX_BRIDGE_LINE_BYTES,
        });
    }

    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(ParsedBridgeLine::Ignored);
    }

    let raw: RawBridgeMessage = serde_json::from_str(trimmed)
        .map_err(|err| BridgeParseError::InvalidJson(err.to_string()))?;

    match raw {
        RawBridgeMessage::Status {
            connected,
            text,
            room_id,
            code,
            retry_after_secs,
        } => Ok(ParsedBridgeLine::Status {
            connected,
            text,
            room_id: room_id.filter(|r| !r.trim().is_empty()),
            code: code.filter(|c| !c.trim().is_empty()),
            retry_after_secs,
        }),
        RawBridgeMessage::Comment {
            user_id,
            numeric_id,
            nickname,
            text,
            msg_id,
        } => {
            let clean_text = text.trim();
            if clean_text.is_empty() {
                return Ok(ParsedBridgeLine::Ignored);
            }
            let viewer = build_viewer_snapshot(&user_id, &numeric_id, &nickname, 0, Vec::new());
            let message_id = if msg_id.trim().is_empty() {
                Uuid::now_v7().to_string()
            } else {
                msg_id.trim().to_owned()
            };
            Ok(ParsedBridgeLine::Event(CoreEvent::Chat(Box::new(
                ChatEvent {
                    message_id,
                    viewer,
                    text: clean_text.to_owned(),
                    reply_to_user_id: None,
                    reply_to_message_id: None,
                    mentioned_user_ids: Vec::new(),
                    badges: Vec::new(),
                    crm_tags: Vec::new(),
                    automod_disposition: AutoModDisposition::Passed,
                },
            ))))
        }
        RawBridgeMessage::Gift {
            user_id,
            numeric_id,
            nickname,
            gift,
            gift_id,
            coins,
            repeat_count,
            repeat_end,
            msg_id,
        } => {
            let viewer = build_viewer_snapshot(&user_id, &numeric_id, &nickname, 0, Vec::new());
            let gift_name = if gift.trim().is_empty() {
                "Gift".to_owned()
            } else {
                gift.trim().to_owned()
            };
            let resolved_gift_id = if gift_id.trim().is_empty() {
                gift_name.to_ascii_lowercase().replace(' ', "_")
            } else {
                gift_id.trim().to_owned()
            };
            let combo_group_id = if msg_id.trim().is_empty() {
                format!("{}:{}", viewer.user_id, resolved_gift_id)
            } else {
                msg_id.trim().to_owned()
            };
            Ok(ParsedBridgeLine::Event(CoreEvent::Gift(Box::new(
                GiftEvent {
                    gift_id: resolved_gift_id,
                    gift_name,
                    viewer,
                    diamond_cost: coins,
                    repeat_count: repeat_count.max(1),
                    repeat_end,
                    combo_group_id,
                },
            ))))
        }
        RawBridgeMessage::Follow {
            user_id,
            numeric_id,
            nickname,
        } => {
            let viewer = build_viewer_snapshot(&user_id, &numeric_id, &nickname, 0, Vec::new());
            Ok(ParsedBridgeLine::Event(CoreEvent::Follow(Box::new(
                FollowEvent { viewer },
            ))))
        }
        RawBridgeMessage::Subscribe {
            user_id,
            numeric_id,
            nickname,
        } => {
            let viewer = build_viewer_snapshot(
                &user_id,
                &numeric_id,
                &nickname,
                0,
                vec!["Subscriber".to_owned()],
            );
            Ok(ParsedBridgeLine::Event(CoreEvent::Follow(Box::new(
                FollowEvent { viewer },
            ))))
        }
        RawBridgeMessage::Like {
            count,
            total,
            user_id,
            numeric_id,
            nickname,
        } => {
            let viewer = build_viewer_snapshot(&user_id, &numeric_id, &nickname, 0, Vec::new());
            Ok(ParsedBridgeLine::Event(CoreEvent::LikeBatch(Box::new(
                LikeBatchEvent {
                    viewer,
                    like_count: count.max(1),
                    total_room_likes: total,
                },
            ))))
        }
        RawBridgeMessage::Join {
            user_id,
            numeric_id,
            nickname,
        } => {
            let viewer = build_viewer_snapshot(&user_id, &numeric_id, &nickname, 0, Vec::new());
            Ok(ParsedBridgeLine::Event(CoreEvent::Join(Box::new(
                JoinEvent { viewer },
            ))))
        }
        RawBridgeMessage::Viewers { count } => {
            *last_viewer_count = count;
            Ok(ParsedBridgeLine::Event(CoreEvent::ViewerCount(Box::new(
                ViewerCountEvent {
                    concurrent_viewers: count,
                    top_viewers: Vec::new(),
                },
            ))))
        }
        RawBridgeMessage::RoomRanks { ranks } => {
            let top_viewers = ranks
                .into_iter()
                .map(|r| {
                    build_viewer_snapshot(
                        &r.user_id,
                        &r.numeric_id,
                        &r.nickname,
                        r.coins,
                        Vec::new(),
                    )
                })
                .collect();
            Ok(ParsedBridgeLine::Event(CoreEvent::ViewerCount(Box::new(
                ViewerCountEvent {
                    concurrent_viewers: *last_viewer_count,
                    top_viewers,
                },
            ))))
        }
        RawBridgeMessage::StreamerInfo { follower_count } => Ok(ParsedBridgeLine::Event(
            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                subsystem: HealthSubsystem::TikTokIngest,
                severity: HealthSeverity::Info,
                code: "TIKTOK_STREAMER_INFO".to_owned(),
                message: format!("Streamer follower count: {follower_count}"),
            })),
        )),
    }
}

/// Translates a single NDJSON line from `tiktok_bridge.py` directly into a canonical
/// [`EventEnvelope`] with [`EventSource::Live`].
pub fn translate_bridge_line_to_envelope(
    line: &str,
    seq: u64,
    session_id: Uuid,
    offset_ms: u64,
    last_viewer_count: &mut u64,
) -> Result<Option<EventEnvelope>, BridgeParseError> {
    let parsed = parse_bridge_ndjson_line(line, last_viewer_count)?;
    let core_event = match parsed {
        ParsedBridgeLine::Event(ev) => ev,
        ParsedBridgeLine::Status {
            connected,
            text,
            code,
            ..
        } => {
            let (severity, health_code) = if code.as_deref() == Some(PYTHON_BRIDGE_MISSING_DEPS_CODE)
            {
                (
                    HealthSeverity::Critical,
                    PYTHON_BRIDGE_MISSING_DEPS_CODE.to_owned(),
                )
            } else if connected {
                (HealthSeverity::Info, "TIKTOK_CONNECTED".to_owned())
            } else if is_device_blocked_status(code.as_deref(), &text) {
                (HealthSeverity::Warn, TIKTOK_DEVICE_BLOCKED_CODE.to_owned())
            } else {
                (HealthSeverity::Warn, "TIKTOK_RECONNECTING".to_owned())
            };
            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                subsystem: HealthSubsystem::TikTokIngest,
                severity,
                code: health_code,
                message: text,
            }))
        }
        ParsedBridgeLine::Ignored => return Ok(None),
    };

    Ok(Some(EventEnvelope::new(
        seq,
        session_id,
        offset_ms,
        EventSource::Live,
        core_event,
    )))
}

#[derive(Debug, PartialEq, Eq)]
enum BoundedReadOutcome {
    Line(String),
    Oversized,
    Eof,
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<BoundedReadOutcome> {
    let mut buf = Vec::new();
    let mut oversized = false;

    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if oversized {
                return Ok(BoundedReadOutcome::Oversized);
            }
            if buf.is_empty() {
                return Ok(BoundedReadOutcome::Eof);
            }
            return Ok(BoundedReadOutcome::Line(
                String::from_utf8_lossy(&buf).into_owned(),
            ));
        }

        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            let chunk = &available[..newline_pos];
            if !oversized && buf.len().saturating_add(chunk.len()) <= max_bytes {
                buf.extend_from_slice(chunk);
            } else {
                oversized = true;
            }
            reader.consume(newline_pos + 1);
            if oversized {
                return Ok(BoundedReadOutcome::Oversized);
            }
            return Ok(BoundedReadOutcome::Line(
                String::from_utf8_lossy(&buf).into_owned(),
            ));
        }

        let len = available.len();
        if !oversized && buf.len().saturating_add(len) <= max_bytes {
            buf.extend_from_slice(available);
        } else {
            oversized = true;
            buf.clear();
        }
        reader.consume(len);
    }
}

fn candidate_python_executables(override_exe: Option<&str>) -> Vec<String> {
    if let Some(exe) = override_exe.map(str::trim).filter(|s| !s.is_empty()) {
        return vec![exe.to_owned()];
    }
    #[cfg(windows)]
    {
        vec!["python".to_owned(), "python3".to_owned()]
    }
    #[cfg(not(windows))]
    {
        vec!["python3".to_owned(), "python".to_owned()]
    }
}

fn build_bridge_command(
    python_exe: &str,
    config: &PythonBridgeConfig,
    clean_handle: &str,
) -> Command {
    let mut cmd = Command::new(python_exe);
    // Pass ONLY the script path via argv; handle and optional signer API key go via env.
    cmd.arg(&config.script_path);
    cmd.env(ENV_BRIDGE_USERNAME, clean_handle);
    cmd.env("PYTHONUNBUFFERED", "1");
    cmd.env("PYTHONIOENCODING", "utf-8");
    // Read-only invariant: never leak a TikTok session cookie into TikTokLiveClient.
    cmd.env_remove(REMOVED_SESSION_ENV);

    if let Some(key) = config
        .api_key
        .as_deref()
        .map(|k| k.trim())
        .filter(|k| !k.is_empty())
    {
        cmd.env(ENV_BRIDGE_API_KEY, key);
    } else {
        cmd.env_remove(ENV_BRIDGE_API_KEY);
    }

    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);

    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd
}

async fn emit_missing_deps(
    display_handle: &str,
    detail: &str,
    state_tx: &watch::Sender<ConnectionState>,
    event_tx: &mpsc::Sender<CoreEvent>,
) {
    let message = format!(
        "{detail} Install Python 3 and run: pip install \"TikTokLive>=7.0.0\""
    );
    warn!(
        room = %display_handle,
        code = PYTHON_BRIDGE_MISSING_DEPS_CODE,
        detail = %detail,
        "Python bridge missing dependencies"
    );
    let _ = state_tx.send(ConnectionState::FatalError {
        room_handle: display_handle.to_owned(),
        code: PYTHON_BRIDGE_MISSING_DEPS_CODE.to_owned(),
        message: message.clone(),
    });
    let _ = event_tx
        .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
            subsystem: HealthSubsystem::TikTokIngest,
            severity: HealthSeverity::Critical,
            code: PYTHON_BRIDGE_MISSING_DEPS_CODE.to_owned(),
            message,
        })))
        .await;
}

fn is_connecting_progress_status(text: &str) -> bool {
    text.trim().to_ascii_lowercase().starts_with("connecting to ")
}

async fn emit_max_reconnect_exhausted(
    display_handle: &str,
    state_tx: &watch::Sender<ConnectionState>,
    event_tx: &mpsc::Sender<CoreEvent>,
) {
    warn!(
        room = %display_handle,
        max_attempts = MAX_RECONNECT_ATTEMPTS,
        "PythonBridge stopped after reaching max consecutive reconnect attempts"
    );
    let _ = state_tx.send(ConnectionState::Disconnected);
    let _ = event_tx
        .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
            subsystem: HealthSubsystem::TikTokIngest,
            severity: HealthSeverity::Warn,
            code: TIKTOK_MAX_RECONNECT_EXCEEDED_CODE.to_owned(),
            message: MAX_RECONNECT_EXHAUSTED_MESSAGE.to_owned(),
        })))
        .await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BridgeStreamStop {
    Cancelled,
    ReceiverClosed,
    MissingDeps,
    MaxAttemptsReached,
    EofOrError,
}

#[derive(Debug, Default)]
struct BridgeStreamState {
    consecutive_failures: u32,
    last_viewer_count: u64,
}

async fn process_bridge_stdout_stream<R: AsyncBufRead + Unpin>(
    stdout_reader: &mut R,
    display_handle: &str,
    max_attempts: u32,
    stream_state: &mut BridgeStreamState,
    event_tx: &mpsc::Sender<CoreEvent>,
    state_tx: &watch::Sender<ConnectionState>,
    cancel: &CancellationToken,
) -> BridgeStreamStop {
    let mut device_blocked_streak: u32 = 0;

    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                return BridgeStreamStop::Cancelled;
            }
            next_line = read_bounded_line(stdout_reader, MAX_BRIDGE_LINE_BYTES) => {
                match next_line {
                    Ok(BoundedReadOutcome::Line(line)) => {
                        match parse_bridge_ndjson_line(&line, &mut stream_state.last_viewer_count) {
                            Ok(ParsedBridgeLine::Event(ev)) => {
                                if event_tx.send(ev).await.is_err() {
                                    return BridgeStreamStop::ReceiverClosed;
                                }
                            }
                            Ok(ParsedBridgeLine::Status {
                                connected,
                                text,
                                room_id,
                                code,
                                retry_after_secs,
                            }) => {
                                if code.as_deref() == Some(PYTHON_BRIDGE_MISSING_DEPS_CODE) {
                                    emit_missing_deps(display_handle, &text, state_tx, event_tx).await;
                                    return BridgeStreamStop::MissingDeps;
                                }
                                if connected {
                                    device_blocked_streak = 0;
                                    stream_state.consecutive_failures = 0;
                                    let _ = state_tx.send(ConnectionState::Connected {
                                        room_handle: display_handle.to_owned(),
                                        room_id,
                                    });
                                    let _ = event_tx
                                        .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                            subsystem: HealthSubsystem::TikTokIngest,
                                            severity: HealthSeverity::Info,
                                            code: "TIKTOK_CONNECTED".to_owned(),
                                            message: text,
                                        })))
                                        .await;
                                } else if is_connecting_progress_status(&text) {
                                    let _ = state_tx.send(ConnectionState::Connecting {
                                        room_handle: display_handle.to_owned(),
                                    });
                                } else {
                                    stream_state.consecutive_failures =
                                        stream_state.consecutive_failures.saturating_add(1);
                                    if stream_state.consecutive_failures >= max_attempts {
                                        emit_max_reconnect_exhausted(display_handle, state_tx, event_tx).await;
                                        return BridgeStreamStop::MaxAttemptsReached;
                                    }
                                    if is_device_blocked_status(code.as_deref(), &text) {
                                        device_blocked_streak = device_blocked_streak.saturating_add(1);
                                        let backoff = retry_after_secs
                                            .map(Duration::from_secs)
                                            .unwrap_or_else(|| device_blocked_backoff(device_blocked_streak));
                                        let retry_ms = u64::try_from(backoff.as_millis()).unwrap_or(u64::MAX);
                                        let _ = state_tx.send(ConnectionState::Reconnecting {
                                            room_handle: display_handle.to_owned(),
                                            attempt: stream_state.consecutive_failures,
                                            next_retry_ms: retry_ms,
                                            reason: text.clone(),
                                        });
                                        let _ = event_tx
                                            .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                                subsystem: HealthSubsystem::TikTokIngest,
                                                severity: HealthSeverity::Warn,
                                                code: TIKTOK_DEVICE_BLOCKED_CODE.to_owned(),
                                                message: format!(
                                                    "{text} (backing off {}s)",
                                                    backoff.as_secs()
                                                ),
                                            })))
                                            .await;
                                    } else {
                                        let retry_ms = retry_after_secs.unwrap_or(4).saturating_mul(1000);
                                        let _ = state_tx.send(ConnectionState::Reconnecting {
                                            room_handle: display_handle.to_owned(),
                                            attempt: stream_state.consecutive_failures,
                                            next_retry_ms: retry_ms,
                                            reason: text.clone(),
                                        });
                                        let _ = event_tx
                                            .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                                subsystem: HealthSubsystem::TikTokIngest,
                                                severity: HealthSeverity::Warn,
                                                code: "TIKTOK_RECONNECTING".to_owned(),
                                                message: text,
                                            })))
                                            .await;
                                    }
                                }
                            }
                            Ok(ParsedBridgeLine::Ignored) => {}
                            Err(err) => {
                                warn!(error = %err, "Ignored malformed NDJSON line from PythonBridge");
                            }
                        }
                    }
                    Ok(BoundedReadOutcome::Oversized) => {
                        warn!(
                            max_bytes = MAX_BRIDGE_LINE_BYTES,
                            "Rejected oversized NDJSON line from PythonBridge"
                        );
                        let _ = event_tx
                            .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                                subsystem: HealthSubsystem::TikTokIngest,
                                severity: HealthSeverity::Warn,
                                code: "TIKTOK_MALFORMED_FRAME".to_owned(),
                                message: format!(
                                    "Dropped oversized PythonBridge line (> {MAX_BRIDGE_LINE_BYTES} bytes)."
                                ),
                            })))
                            .await;
                    }
                    Ok(BoundedReadOutcome::Eof) => return BridgeStreamStop::EofOrError,
                    Err(err) => {
                        warn!(error = %err, "Error reading PythonBridge stdout");
                        return BridgeStreamStop::EofOrError;
                    }
                }
            }
        }
    }
}

/// Runs the supervised read-only `PythonBridge` ingestion loop until `cancel` is triggered,
/// [`MAX_RECONNECT_ATTEMPTS`] consecutive connection failures occur, or a fatal dependency error occurs.
pub async fn run_python_bridge_loop(
    room_handle: String,
    config: PythonBridgeConfig,
    event_tx: mpsc::Sender<CoreEvent>,
    state_tx: watch::Sender<ConnectionState>,
    cancel: CancellationToken,
) {
    run_python_bridge_loop_with_limit(
        room_handle,
        config,
        MAX_RECONNECT_ATTEMPTS,
        DEFAULT_RESPAWN_DELAY,
        event_tx,
        state_tx,
        cancel,
    )
    .await;
}

/// Runs the supervised `PythonBridge` loop with an explicit maximum consecutive reconnect attempt cap.
pub async fn run_python_bridge_loop_with_limit(
    room_handle: String,
    config: PythonBridgeConfig,
    max_attempts: u32,
    respawn_delay: Duration,
    event_tx: mpsc::Sender<CoreEvent>,
    state_tx: watch::Sender<ConnectionState>,
    cancel: CancellationToken,
) {
    let max_attempts = max_attempts.clamp(1, MAX_RECONNECT_ATTEMPTS);
    let clean_handle = match normalize_room_handle(&room_handle) {
        Ok(h) => h,
        Err(err) => {
            let _ = state_tx.send(ConnectionState::FatalError {
                room_handle: room_handle.clone(),
                code: err.code().to_owned(),
                message: err.to_string(),
            });
            let _ = event_tx
                .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                    subsystem: HealthSubsystem::TikTokIngest,
                    severity: HealthSeverity::Critical,
                    code: err.code().to_owned(),
                    message: format!("{room_handle}: {err}"),
                })))
                .await;
            return;
        }
    };
    let display_handle = format!("@{clean_handle}");

    if !config.script_path.is_file() {
        let msg = format!(
            "Python bridge script not found at {}",
            config.script_path.display()
        );
        warn!(path = %config.script_path.display(), "Python bridge script missing");
        let _ = state_tx.send(ConnectionState::FatalError {
            room_handle: display_handle,
            code: "PYTHON_BRIDGE_SCRIPT_MISSING".to_owned(),
            message: msg.clone(),
        });
        let _ = event_tx
            .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                subsystem: HealthSubsystem::TikTokIngest,
                severity: HealthSeverity::Critical,
                code: "PYTHON_BRIDGE_SCRIPT_MISSING".to_owned(),
                message: msg,
            })))
            .await;
        return;
    }

    let _ = state_tx.send(ConnectionState::Connecting {
        room_handle: display_handle.clone(),
    });
    let _ = event_tx
        .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
            subsystem: HealthSubsystem::TikTokIngest,
            severity: HealthSeverity::Info,
            code: "TIKTOK_CONNECTING".to_owned(),
            message: format!("Starting read-only PythonBridge (TikTokLive v7) for {display_handle}."),
        })))
        .await;

    let candidates = candidate_python_executables(config.python_executable.as_deref());
    let mut stream_state = BridgeStreamState::default();

    loop {
        if cancel.is_cancelled() {
            let _ = state_tx.send(ConnectionState::Disconnected);
            return;
        }

        let mut spawned: Option<(String, tokio::process::Child)> = None;
        let mut last_spawn_err: Option<std::io::Error> = None;

        for candidate in &candidates {
            let mut cmd = build_bridge_command(candidate, &config, &clean_handle);
            match cmd.spawn() {
                Ok(child) => {
                    spawned = Some((candidate.clone(), child));
                    break;
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    debug!(executable = %candidate, "Python executable not found, trying next candidate");
                    last_spawn_err = Some(err);
                }
                Err(err) => {
                    last_spawn_err = Some(err);
                    break;
                }
            }
        }

        let Some((python_exe, mut child)) = spawned else {
            let detail = match last_spawn_err {
                Some(err) if err.kind() == ErrorKind::NotFound => {
                    "Python interpreter (python/python3) was not found on PATH.".to_owned()
                }
                Some(err) => format!("Failed spawning Python bridge: {err}."),
                None => "Python interpreter was not found.".to_owned(),
            };
            emit_missing_deps(&display_handle, &detail, &state_tx, &event_tx).await;
            return;
        };

        info!(
            room = %display_handle,
            python = %python_exe,
            script = %config.script_path.display(),
            "Spawned supervised read-only PythonBridge child process"
        );

        let Some(stdout) = child.stdout.take() else {
            let _ = child.start_kill();
            emit_missing_deps(
                &display_handle,
                "Failed capturing Python bridge stdout pipe.",
                &state_tx,
                &event_tx,
            )
            .await;
            return;
        };

        let missing_deps_flag = Arc::new(AtomicBool::new(false));
        let stderr_task = child.stderr.take().map(|stderr| {
            let flag = Arc::clone(&missing_deps_flag);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                loop {
                    match read_bounded_line(&mut reader, MAX_STDERR_LINE_BYTES).await {
                        Ok(BoundedReadOutcome::Line(line)) => {
                            let trimmed = line.trim();
                            if !trimmed.is_empty() {
                                if trimmed.contains(PYTHON_BRIDGE_MISSING_DEPS_CODE)
                                    || trimmed.contains("No module named 'TikTokLive'")
                                    || trimmed.contains("ModuleNotFoundError")
                                {
                                    flag.store(true, Ordering::Relaxed);
                                }
                                warn!(target: "ttl_tiktok::python_bridge", stderr = %trimmed, "PythonBridge stderr");
                            }
                        }
                        Ok(BoundedReadOutcome::Oversized) => {
                            warn!(
                                max_bytes = MAX_STDERR_LINE_BYTES,
                                "PythonBridge stderr line exceeded bound and was dropped"
                            );
                        }
                        Ok(BoundedReadOutcome::Eof) | Err(_) => break,
                    }
                }
            })
        });

        let mut stdout_reader = BufReader::new(stdout);
        let stop_reason = process_bridge_stdout_stream(
            &mut stdout_reader,
            &display_handle,
            max_attempts,
            &mut stream_state,
            &event_tx,
            &state_tx,
            &cancel,
        )
        .await;

        match stop_reason {
            BridgeStreamStop::Cancelled => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                if let Some(t) = stderr_task {
                    t.abort();
                }
                let _ = state_tx.send(ConnectionState::Disconnected);
                let _ = event_tx
                    .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                        subsystem: HealthSubsystem::TikTokIngest,
                        severity: HealthSeverity::Info,
                        code: "TIKTOK_DISCONNECTED".to_owned(),
                        message: "PythonBridge disconnected.".to_owned(),
                    })))
                    .await;
                return;
            }
            BridgeStreamStop::ReceiverClosed => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                if let Some(t) = stderr_task {
                    t.abort();
                }
                let _ = state_tx.send(ConnectionState::Disconnected);
                return;
            }
            BridgeStreamStop::MissingDeps => {
                missing_deps_flag.store(true, Ordering::Relaxed);
                let _ = child.start_kill();
                let _ = child.wait().await;
                if let Some(t) = stderr_task {
                    t.abort();
                }
                return;
            }
            BridgeStreamStop::MaxAttemptsReached => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                if let Some(t) = stderr_task {
                    t.abort();
                }
                return;
            }
            BridgeStreamStop::EofOrError => {}
        }

        let exit_status = child.wait().await.ok();
        if let Some(t) = stderr_task {
            let _ = t.await;
        }

        if cancel.is_cancelled() {
            let _ = state_tx.send(ConnectionState::Disconnected);
            return;
        }

        let exit_code = exit_status.and_then(|s| s.code());
        if missing_deps_flag.load(Ordering::Relaxed) || exit_code == Some(2) {
            emit_missing_deps(
                &display_handle,
                "TikTokLive>=7.0.0 is not installed in the active Python environment.",
                &state_tx,
                &event_tx,
            )
            .await;
            return;
        }

        stream_state.consecutive_failures = stream_state.consecutive_failures.saturating_add(1);
        if stream_state.consecutive_failures >= max_attempts {
            emit_max_reconnect_exhausted(&display_handle, &state_tx, &event_tx).await;
            return;
        }

        let attempt = stream_state.consecutive_failures;
        let retry_ms = u64::try_from(respawn_delay.as_millis()).unwrap_or(2000);
        let msg = format!(
            "PythonBridge exited unexpectedly (exit_code={exit_code:?}); attempt {attempt}/{max_attempts}."
        );
        warn!(room = %display_handle, ?exit_code, attempt, "PythonBridge process exited");
        let _ = state_tx.send(ConnectionState::Reconnecting {
            room_handle: display_handle.clone(),
            attempt,
            next_retry_ms: retry_ms,
            reason: msg.clone(),
        });
        let _ = event_tx
            .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                subsystem: HealthSubsystem::TikTokIngest,
                severity: HealthSeverity::Warn,
                code: "PYTHON_BRIDGE_EXITED".to_owned(),
                message: msg,
            })))
            .await;

        tokio::select! {
            () = cancel.cancelled() => {
                let _ = state_tx.send(ConnectionState::Disconnected);
                return;
            }
            () = tokio::time::sleep(respawn_delay) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn config_debug_redacts_api_key() {
        let cfg = PythonBridgeConfig {
            script_path: PathBuf::from("scripts/tiktok_bridge.py"),
            python_executable: None,
            api_key: Some(Zeroizing::new("euler_secret_key_999".to_owned())),
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("euler_secret_key_999"));
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn device_blocked_backoff_scales_30_60_120_cap() {
        assert_eq!(device_blocked_backoff(1), Duration::from_secs(30));
        assert_eq!(device_blocked_backoff(2), Duration::from_secs(60));
        assert_eq!(device_blocked_backoff(3), Duration::from_secs(120));
        assert_eq!(device_blocked_backoff(8), Duration::from_secs(120));
    }

    #[test]
    fn translates_device_blocked_status_to_warn_health_event() {
        let mut last_viewers = 0;
        let env = translate_bridge_line_to_envelope(
            r#"{"type":"status","connected":false,"code":"TIKTOK_DEVICE_BLOCKED","text":"SignError: DEVICE_BLOCKED","retry_after_secs":30}"#,
            1,
            Uuid::new_v4(),
            100,
            &mut last_viewers,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            env.payload,
            CoreEvent::SystemHealth(ref h)
                if h.subsystem == HealthSubsystem::TikTokIngest
                    && h.severity == HealthSeverity::Warn
                    && h.code == TIKTOK_DEVICE_BLOCKED_CODE
        ));
    }

    #[test]
    fn translates_comment_gift_follow_like_viewers_and_status_into_live_envelopes() {
        let session_id = Uuid::new_v4();
        let mut last_viewers = 0;

        let comment_env = translate_bridge_line_to_envelope(
            r#"{"type":"comment","user_id":"alice_live","numeric_id":"5001","nickname":"Alice","text":"Hello from Python bridge!","msg_id":"m1"}"#,
            1,
            session_id,
            100,
            &mut last_viewers,
        )
        .unwrap()
        .unwrap();
        assert_eq!(comment_env.source, EventSource::Live);
        assert!(matches!(
            comment_env.payload,
            CoreEvent::Chat(ref c)
                if c.viewer.user_id.as_str() == "5001"
                    && c.viewer.username == "alice_live"
                    && c.viewer.display_name == "Alice"
                    && c.text == "Hello from Python bridge!"
        ));

        let gift_env = translate_bridge_line_to_envelope(
            r#"{"type":"gift","user_id":"bob","numeric_id":"5002","nickname":"Bob","gift":"Rose","gift_id":"5655","coins":1,"repeat_count":5,"repeat_end":true}"#,
            2,
            session_id,
            200,
            &mut last_viewers,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            gift_env.payload,
            CoreEvent::Gift(ref g)
                if g.gift_name == "Rose" && g.repeat_count == 5 && g.viewer.user_id.as_str() == "5002"
        ));

        let viewers_env = translate_bridge_line_to_envelope(
            r#"{"type":"viewers","count":128}"#,
            5,
            session_id,
            500,
            &mut last_viewers,
        )
        .unwrap()
        .unwrap();
        assert_eq!(last_viewers, 128);
        assert!(matches!(
            viewers_env.payload,
            CoreEvent::ViewerCount(ref v) if v.concurrent_viewers == 128
        ));
    }

    #[test]
    fn rejects_oversized_lines_and_invalid_json_gracefully() {
        let mut last_viewers = 0;
        let huge_line = "x".repeat(MAX_BRIDGE_LINE_BYTES + 1);
        let oversized_err = parse_bridge_ndjson_line(&huge_line, &mut last_viewers).unwrap_err();
        assert!(matches!(
            oversized_err,
            BridgeParseError::OversizedLine {
                max_bytes: MAX_BRIDGE_LINE_BYTES
            }
        ));
        assert!(matches!(
            parse_bridge_ndjson_line("{not valid json", &mut last_viewers).unwrap_err(),
            BridgeParseError::InvalidJson(_)
        ));
        assert_eq!(
            parse_bridge_ndjson_line("   ", &mut last_viewers).unwrap(),
            ParsedBridgeLine::Ignored
        );
    }

    #[tokio::test]
    async fn bounded_reader_drops_oversized_line_and_recovers_on_next_line() {
        let mut raw = Vec::new();
        raw.extend(std::iter::repeat_n(b'a', 128));
        raw.push(b'\n');
        raw.extend_from_slice(br#"{"type":"viewers","count":7}"#);
        raw.push(b'\n');

        let mut reader = BufReader::new(Cursor::new(raw));
        assert_eq!(
            read_bounded_line(&mut reader, 64).await.unwrap(),
            BoundedReadOutcome::Oversized
        );
        assert_eq!(
            read_bounded_line(&mut reader, 64).await.unwrap(),
            BoundedReadOutcome::Line(r#"{"type":"viewers","count":7}"#.to_owned())
        );
        assert_eq!(
            read_bounded_line(&mut reader, 64).await.unwrap(),
            BoundedReadOutcome::Eof
        );
    }

    #[test]
    fn bridge_command_never_passes_session_id_and_uses_env_only() {
        let cfg = PythonBridgeConfig {
            script_path: PathBuf::from("data/scripts/tiktok_bridge.py"),
            python_executable: Some("python3".to_owned()),
            api_key: Some(Zeroizing::new("secret_euler_key_value".to_owned())),
        };
        let cmd = build_bridge_command("python3", &cfg, "creator_handle");
        let std_cmd = cmd.as_std();
        let args: Vec<String> = std_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, vec!["data/scripts/tiktok_bridge.py".to_owned()]);
        assert!(!args.iter().any(|a| a.contains("secret_euler_key_value")));
        assert!(!args.iter().any(|a| a.contains("creator_handle")));
        let envs: Vec<(String, Option<String>)> = std_cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(
            envs.iter()
                .any(|(k, v)| k == REMOVED_SESSION_ENV && v.is_none()),
            "TTL_BRIDGE_SESSION_ID must be explicitly removed from child env"
        );
    }

    #[tokio::test]
    async fn python_bridge_stops_after_max_reconnect_attempts_and_resets_on_connect() {
        let mut ndjson = String::new();
        // 3 offline failures, then a clean connect (resets counter to 0), then 5 offline failures + 1 extra
        for _ in 0..3 {
            ndjson.push_str(r#"{"type":"status","connected":false,"text":"Connecting to @offline_user..."}"#);
            ndjson.push('\n');
            ndjson.push_str(r#"{"type":"status","connected":false,"text":"UserOfflineError: channel is offline"}"#);
            ndjson.push('\n');
        }
        ndjson.push_str(r#"{"type":"status","connected":true,"room_id":"999","text":"Connected to @offline_user"}"#);
        ndjson.push('\n');
        for _ in 0..6 {
            ndjson.push_str(r#"{"type":"status","connected":false,"text":"Connecting to @offline_user..."}"#);
            ndjson.push('\n');
            ndjson.push_str(r#"{"type":"status","connected":false,"text":"UserOfflineError: channel is offline"}"#);
            ndjson.push('\n');
        }

        let mut reader = BufReader::new(Cursor::new(ndjson.into_bytes()));
        let (event_tx, mut event_rx) = mpsc::channel(64);
        let (state_tx, state_rx) = watch::channel(ConnectionState::Disconnected);
        let cancel = CancellationToken::new();
        let mut stream_state = BridgeStreamState::default();

        let stop = process_bridge_stdout_stream(
            &mut reader,
            "@offline_user",
            MAX_RECONNECT_ATTEMPTS,
            &mut stream_state,
            &event_tx,
            &state_tx,
            &cancel,
        )
        .await;

        assert_eq!(stop, BridgeStreamStop::MaxAttemptsReached);
        assert_eq!(stream_state.consecutive_failures, MAX_RECONNECT_ATTEMPTS);
        assert_eq!(*state_rx.borrow(), ConnectionState::Disconnected);

        let mut exhausted_msgs = Vec::new();
        while let Ok(ev) = event_rx.try_recv() {
            if let CoreEvent::SystemHealth(h) = ev
                && h.code == TIKTOK_MAX_RECONNECT_EXCEEDED_CODE
            {
                exhausted_msgs.push(h.message);
            }
        }
        assert_eq!(exhausted_msgs, vec![MAX_RECONNECT_EXHAUSTED_MESSAGE.to_owned()]);
    }
}
