//! Supervised local Python bridge ingestion (`TikTokLive >= 7.0.0`).
//!
//! Spawns `python` / `python3` running `tiktok_bridge.py` with:
//! - Secrets (`TTL_BRIDGE_USERNAME`, optional `TTL_BRIDGE_SESSION_ID`, optional
//!   `TTL_BRIDGE_API_KEY`) passed **exclusively via environment variables** (never CLI args).
//! - `kill_on_drop(true)` and `CREATE_NO_WINDOW` on Windows (no flashing CMD window).
//! - Bounded `stdout` NDJSON line reader (rejecting oversized lines > 64 KiB) and
//!   bounded `stderr` capture into `tracing::warn!`.
//! - Translation of bridge JSON events (`status`, `comment`, `gift`, `follow`, `subscribe`,
//!   `like`, `join`, `viewers`, `room_ranks`, `streamer_info`) into native `ttl-protocol`
//!   [`CoreEvent`] / [`EventEnvelope`] (`EventSource::Live`).

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use ttl_protocol::{
    AutoModDisposition, ChatEvent, ConnectionState, CoreEvent, EventEnvelope, EventSource,
    FollowEvent, GiftEvent, HealthSeverity, HealthSubsystem, JoinEvent, LikeBatchEvent,
    OutboundAction, SystemHealthEvent, ViewerCountEvent, ViewerId, ViewerSnapshot,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::error::ActionError;
use crate::signer::normalize_room_handle;

/// Outbound chat/moderation command routed to an active supervised `PythonBridge` subprocess.
#[derive(Debug)]
pub struct BridgeOutboundRequest {
    /// Outbound action to serialize as NDJSON on `tiktok_bridge.py` stdin.
    pub action: OutboundAction,
    /// One-shot completion channel resolved when `tiktok_bridge.py` emits `action_result`.
    pub reply_tx: oneshot::Sender<Result<(), ActionError>>,
}

/// Maximum permitted NDJSON line length from the Python bridge child process (64 KiB).
pub const MAX_BRIDGE_LINE_BYTES: usize = 64 * 1024;

/// Maximum permitted stderr line length captured into `tracing::warn!` (4 KiB).
const MAX_STDERR_LINE_BYTES: usize = 4 * 1024;

/// Environment variable carrying the target TikTok `@handle` (without leading `@`).
pub const ENV_BRIDGE_USERNAME: &str = "TTL_BRIDGE_USERNAME";
/// Environment variable carrying optional `sessionid` or `sessionid|tt-target-idc`.
pub const ENV_BRIDGE_SESSION_ID: &str = "TTL_BRIDGE_SESSION_ID";
/// Environment variable carrying optional EulerStream API key.
pub const ENV_BRIDGE_API_KEY: &str = "TTL_BRIDGE_API_KEY";

/// Diagnostic code emitted when Python 3 or `TikTokLive>=7.0.0` is unavailable.
pub const PYTHON_BRIDGE_MISSING_DEPS_CODE: &str = "PYTHON_BRIDGE_MISSING_DEPS";

/// Windows process creation flag preventing a console window from flashing.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Configuration for the supervised local Python bridge process.
///
/// Secrets (`session_id`, `api_key`) are stored in [`Zeroizing<String>`] and always
/// redacted in `Debug` output.
#[derive(Clone)]
pub struct PythonBridgeConfig {
    /// Path to `tiktok_bridge.py`.
    pub script_path: PathBuf,
    /// Optional explicit Python executable override (defaults to auto-detecting `python` / `python3`).
    pub python_executable: Option<String>,
    /// Optional TikTok session cookie (`sessionid` or `sessionid|tt-target-idc`).
    pub session_id: Option<Zeroizing<String>>,
    /// Optional EulerStream API key (`WebDefaults.tiktok_sign_api_key`).
    pub api_key: Option<Zeroizing<String>>,
}

impl fmt::Debug for PythonBridgeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PythonBridgeConfig")
            .field("script_path", &self.script_path)
            .field("python_executable", &self.python_executable)
            .field(
                "session_id",
                if self
                    .session_id
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    &"[REDACTED]"
                } else {
                    &"<none>"
                },
            )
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
        /// Optional machine-readable status code (e.g. `PYTHON_BRIDGE_MISSING_DEPS`).
        code: Option<String>,
    },
    /// Outbound action execution result reported by `tiktok_bridge.py`.
    ActionResult {
        /// Optional correlation ID matching the outbound stdin command.
        request_id: Option<String>,
        /// Whether the action succeeded on TikTok.
        ok: bool,
        /// Optional HTTP status code reported by the bridge.
        status: Option<u16>,
        /// Optional sanitized error string when `ok == false`.
        error: Option<String>,
    },
    /// Empty or intentionally ignored line (e.g. blank keepalive or empty comment).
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
    ActionResult {
        #[serde(default)]
        request_id: Option<String>,
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        status: Option<u16>,
        #[serde(default)]
        error: Option<String>,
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
///
/// Rejects lines exceeding [`MAX_BRIDGE_LINE_BYTES`] and malformed JSON payloads.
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
        } => Ok(ParsedBridgeLine::Status {
            connected,
            text,
            room_id: room_id.filter(|r| !r.trim().is_empty()),
            code: code.filter(|c| !c.trim().is_empty()),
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
        RawBridgeMessage::ActionResult {
            request_id,
            ok,
            status,
            error,
        } => Ok(ParsedBridgeLine::ActionResult {
            request_id: request_id.filter(|r| !r.trim().is_empty()),
            ok,
            status,
            error: error.filter(|e| !e.trim().is_empty()),
        }),
    }
}

/// Translates a single NDJSON line from `tiktok_bridge.py` directly into a canonical
/// [`EventEnvelope`] with [`EventSource::Live`].
///
/// Status lines are converted into [`CoreEvent::SystemHealth`] envelopes so callers
/// working purely at the envelope level receive full observability.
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
        ParsedBridgeLine::ActionResult { .. } | ParsedBridgeLine::Ignored => return Ok(None),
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

/// Reads a single newline-delimited UTF-8 line without ever allocating more than `max_bytes`.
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
    // SECURITY: Pass ONLY the script path as a CLI argument. Username, session_id,
    // and API key are passed exclusively via environment variables.
    cmd.arg(&config.script_path);
    cmd.env(ENV_BRIDGE_USERNAME, clean_handle);
    cmd.env("PYTHONUNBUFFERED", "1");
    cmd.env("PYTHONIOENCODING", "utf-8");

    if let Some(sid) = config
        .session_id
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        cmd.env(ENV_BRIDGE_SESSION_ID, sid);
    } else {
        cmd.env_remove(ENV_BRIDGE_SESSION_ID);
    }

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

    cmd.stdin(Stdio::piped());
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
    let state = ConnectionState::FatalError {
        room_handle: display_handle.to_owned(),
        code: PYTHON_BRIDGE_MISSING_DEPS_CODE.to_owned(),
        message: message.clone(),
    };
    let _ = state_tx.send(state);
    let _ = event_tx
        .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
            subsystem: HealthSubsystem::TikTokIngest,
            severity: HealthSeverity::Critical,
            code: PYTHON_BRIDGE_MISSING_DEPS_CODE.to_owned(),
            message,
        })))
        .await;
}

/// Serializes an [`OutboundAction`] into a bounded NDJSON command for `tiktok_bridge.py` stdin.
fn serialize_bridge_action_command(
    request_id: &str,
    action: &OutboundAction,
) -> Result<String, ActionError> {
    let payload = match action {
        OutboundAction::SendChat { text, .. } => serde_json::json!({
            "request_id": request_id,
            "action": "send_chat",
            "text": text,
        }),
        OutboundAction::MuteUser {
            target_user_id,
            duration_sec,
        } => serde_json::json!({
            "request_id": request_id,
            "action": "mute",
            "user_id": target_user_id.as_str(),
            "duration_secs": duration_sec,
        }),
        OutboundAction::UnmuteUser { target_user_id } => serde_json::json!({
            "request_id": request_id,
            "action": "unmute",
            "user_id": target_user_id.as_str(),
        }),
        OutboundAction::BanUser { target_user_id } => serde_json::json!({
            "request_id": request_id,
            "action": "ban",
            "user_id": target_user_id.as_str(),
        }),
        OutboundAction::PinComment { message_id } => serde_json::json!({
            "request_id": request_id,
            "action": "pin",
            "message_id": message_id,
        }),
    };
    let mut line = serde_json::to_string(&payload)
        .map_err(|err| ActionError::Transport(format!("failed serializing bridge action: {err}")))?;
    if line.len() > MAX_BRIDGE_LINE_BYTES {
        return Err(ActionError::Transport(
            "outbound bridge action exceeded maximum NDJSON line size".to_owned(),
        ));
    }
    line.push('\n');
    Ok(line)
}

fn classify_bridge_action_error(status: Option<u16>, error: Option<String>) -> ActionError {
    let detail = error.unwrap_or_else(|| "PythonBridge action failed".to_owned());
    let lower = detail.to_ascii_lowercase();
    if status == Some(429) || lower.contains("429") || lower.contains("too many requests") {
        return ActionError::RateLimited429;
    }
    if status == Some(401) || status == Some(403) || lower.contains("unauthorized") {
        return ActionError::SessionInvalidated(status.unwrap_or(401));
    }
    if lower.contains("captcha")
        || lower.contains("verify_check")
        || lower.contains("waf")
        || lower.contains("slardar")
    {
        return ActionError::CaptchaChallenge;
    }
    if let Some(code) = status
        && (500..=599).contains(&code)
    {
        return ActionError::ServerError {
            status: code,
            detail,
        };
    }
    ActionError::Transport(detail)
}

/// Runs the supervised `PythonBridge` ingestion loop until `cancel` is triggered
/// or a fatal dependency/script error occurs.
pub async fn run_python_bridge_loop(
    room_handle: String,
    config: PythonBridgeConfig,
    event_tx: mpsc::Sender<CoreEvent>,
    state_tx: watch::Sender<ConnectionState>,
    cancel: CancellationToken,
) {
    run_python_bridge_loop_with_actions(room_handle, config, event_tx, state_tx, None, cancel)
        .await;
}

/// Runs the supervised `PythonBridge` ingestion loop with an optional bounded
/// outbound action channel written to `tiktok_bridge.py` stdin.
pub async fn run_python_bridge_loop_with_actions(
    room_handle: String,
    config: PythonBridgeConfig,
    event_tx: mpsc::Sender<CoreEvent>,
    state_tx: watch::Sender<ConnectionState>,
    mut action_rx: Option<mpsc::Receiver<BridgeOutboundRequest>>,
    cancel: CancellationToken,
) {
    let clean_handle = match normalize_room_handle(&room_handle) {
        Ok(h) => h,
        Err(err) => {
            let state = ConnectionState::FatalError {
                room_handle: room_handle.clone(),
                code: err.code().to_owned(),
                message: err.to_string(),
            };
            let _ = state_tx.send(state);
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
            room_handle: display_handle.clone(),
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
            message: format!("Starting PythonBridge (TikTokLive v7) for {display_handle}."),
        })))
        .await;

    let candidates = candidate_python_executables(config.python_executable.as_deref());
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
        "Spawned supervised PythonBridge child process"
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

    let mut child_stdin = child.stdin.take();
    let mut stdout_reader = BufReader::new(stdout);
    let mut last_viewer_count: u64 = 0;
    let mut pending_actions: HashMap<String, oneshot::Sender<Result<(), ActionError>>> =
        HashMap::new();
    let mut pending_order: VecDeque<String> = VecDeque::new();

    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                for (_, tx) in pending_actions.drain() {
                    let _ = tx.send(Err(ActionError::Transport("PythonBridge cancelled".to_owned())));
                }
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
            Some(req) = async {
                match action_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let req_id = Uuid::now_v7().to_string();
                match serialize_bridge_action_command(&req_id, &req.action) {
                    Ok(line) => {
                        if let Some(stdin) = child_stdin.as_mut() {
                            if let Err(err) = stdin.write_all(line.as_bytes()).await {
                                let _ = req.reply_tx.send(Err(ActionError::Transport(format!(
                                    "failed writing action to PythonBridge stdin: {err}"
                                ))));
                            } else if let Err(err) = stdin.flush().await {
                                let _ = req.reply_tx.send(Err(ActionError::Transport(format!(
                                    "failed flushing PythonBridge stdin: {err}"
                                ))));
                            } else {
                                pending_order.push_back(req_id.clone());
                                pending_actions.insert(req_id, req.reply_tx);
                            }
                        } else {
                            let _ = req.reply_tx.send(Err(ActionError::Transport(
                                "PythonBridge stdin pipe is unavailable".to_owned(),
                            )));
                        }
                    }
                    Err(err) => {
                        let _ = req.reply_tx.send(Err(err));
                    }
                }
            }
            next_line = read_bounded_line(&mut stdout_reader, MAX_BRIDGE_LINE_BYTES) => {
                match next_line {
                    Ok(BoundedReadOutcome::Line(line)) => {
                        match parse_bridge_ndjson_line(&line, &mut last_viewer_count) {
                            Ok(ParsedBridgeLine::Event(ev)) => {
                                if event_tx.send(ev).await.is_err() {
                                    for (_, tx) in pending_actions.drain() {
                                        let _ = tx.send(Err(ActionError::Transport(
                                            "PythonBridge event receiver closed".to_owned(),
                                        )));
                                    }
                                    let _ = child.start_kill();
                                    let _ = child.wait().await;
                                    if let Some(t) = stderr_task {
                                        t.abort();
                                    }
                                    let _ = state_tx.send(ConnectionState::Disconnected);
                                    return;
                                }
                            }
                            Ok(ParsedBridgeLine::ActionResult {
                                request_id,
                                ok,
                                status,
                                error,
                            }) => {
                                let outcome = if ok {
                                    Ok(())
                                } else {
                                    Err(classify_bridge_action_error(status, error))
                                };
                                let resolved_tx = if let Some(ref id) = request_id {
                                    pending_order.retain(|k| k != id);
                                    pending_actions.remove(id)
                                } else {
                                    pending_order
                                        .pop_front()
                                        .and_then(|id| pending_actions.remove(&id))
                                };
                                if let Some(tx) = resolved_tx {
                                    let _ = tx.send(outcome);
                                }
                            }
                            Ok(ParsedBridgeLine::Status {
                                connected,
                                text,
                                room_id,
                                code,
                            }) => {
                                if code.as_deref() == Some(PYTHON_BRIDGE_MISSING_DEPS_CODE) {
                                    missing_deps_flag.store(true, Ordering::Relaxed);
                                    emit_missing_deps(&display_handle, &text, &state_tx, &event_tx).await;
                                    let _ = child.start_kill();
                                    let _ = child.wait().await;
                                    if let Some(t) = stderr_task {
                                        t.abort();
                                    }
                                    return;
                                }
                                if connected {
                                    let _ = state_tx.send(ConnectionState::Connected {
                                        room_handle: display_handle.clone(),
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
                                } else {
                                    let _ = state_tx.send(ConnectionState::Connecting {
                                        room_handle: display_handle.clone(),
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
                    Ok(BoundedReadOutcome::Eof) => break,
                    Err(err) => {
                        warn!(error = %err, "Error reading PythonBridge stdout");
                        break;
                    }
                }
            }
        }
    }

    for (_, tx) in pending_actions.drain() {
        let _ = tx.send(Err(ActionError::Transport(
            "PythonBridge exited before completing outbound action".to_owned(),
        )));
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
    } else {
        let msg = format!(
            "PythonBridge exited unexpectedly (exit_code={:?}).",
            exit_code
        );
        warn!(room = %display_handle, ?exit_code, "PythonBridge process exited");
        let _ = state_tx.send(ConnectionState::FatalError {
            room_handle: display_handle,
            code: "PYTHON_BRIDGE_EXITED".to_owned(),
            message: msg.clone(),
        });
        let _ = event_tx
            .send(CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                subsystem: HealthSubsystem::TikTokIngest,
                severity: HealthSeverity::Critical,
                code: "PYTHON_BRIDGE_EXITED".to_owned(),
                message: msg,
            })))
            .await;
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn config_debug_redacts_session_id_and_api_key() {
        let cfg = PythonBridgeConfig {
            script_path: PathBuf::from("scripts/tiktok_bridge.py"),
            python_executable: None,
            session_id: Some(Zeroizing::new("super_secret_sid|useast2a".to_owned())),
            api_key: Some(Zeroizing::new("euler_secret_key_999".to_owned())),
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("super_secret_sid"));
        assert!(!dbg.contains("useast2a"));
        assert!(!dbg.contains("euler_secret_key_999"));
        assert!(dbg.contains("[REDACTED]"));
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
        assert_eq!(gift_env.source, EventSource::Live);
        assert!(matches!(
            gift_env.payload,
            CoreEvent::Gift(ref g)
                if g.gift_name == "Rose"
                    && g.diamond_cost == 1
                    && g.repeat_count == 5
                    && g.repeat_end
                    && g.viewer.user_id.as_str() == "5002"
        ));

        let follow_env = translate_bridge_line_to_envelope(
            r#"{"type":"follow","user_id":"carol","nickname":"Carol"}"#,
            3,
            session_id,
            300,
            &mut last_viewers,
        )
        .unwrap()
        .unwrap();
        assert_eq!(follow_env.source, EventSource::Live);
        assert!(matches!(
            follow_env.payload,
            CoreEvent::Follow(ref f) if f.viewer.username == "carol"
        ));

        let like_env = translate_bridge_line_to_envelope(
            r#"{"type":"like","count":15,"total":420,"user_id":"dave","nickname":"Dave"}"#,
            4,
            session_id,
            400,
            &mut last_viewers,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            like_env.payload,
            CoreEvent::LikeBatch(ref l) if l.like_count == 15 && l.total_room_likes == 420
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

        let status_env = translate_bridge_line_to_envelope(
            r#"{"type":"status","connected":true,"text":"Connected to @creator","room_id":"744123"}"#,
            6,
            session_id,
            600,
            &mut last_viewers,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            status_env.payload,
            CoreEvent::SystemHealth(ref h)
                if h.code == "TIKTOK_CONNECTED" && h.severity == HealthSeverity::Info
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

        let invalid_err =
            parse_bridge_ndjson_line("{not valid json", &mut last_viewers).unwrap_err();
        assert!(matches!(invalid_err, BridgeParseError::InvalidJson(_)));

        let blank = parse_bridge_ndjson_line("   ", &mut last_viewers).unwrap();
        assert_eq!(blank, ParsedBridgeLine::Ignored);
    }

    #[tokio::test]
    async fn bounded_reader_drops_oversized_line_and_recovers_on_next_line() {
        let mut raw = Vec::new();
        raw.extend(std::iter::repeat_n(b'a', 128));
        raw.push(b'\n');
        raw.extend_from_slice(br#"{"type":"viewers","count":7}"#);
        raw.push(b'\n');

        let mut reader = BufReader::new(Cursor::new(raw));
        let first = read_bounded_line(&mut reader, 64).await.unwrap();
        assert_eq!(first, BoundedReadOutcome::Oversized);

        let second = read_bounded_line(&mut reader, 64).await.unwrap();
        assert_eq!(
            second,
            BoundedReadOutcome::Line(r#"{"type":"viewers","count":7}"#.to_owned())
        );

        let third = read_bounded_line(&mut reader, 64).await.unwrap();
        assert_eq!(third, BoundedReadOutcome::Eof);
    }

    #[test]
    fn bridge_command_passes_secrets_exclusively_via_env_never_cli_args() {
        let cfg = PythonBridgeConfig {
            script_path: PathBuf::from("data/scripts/tiktok_bridge.py"),
            python_executable: Some("python3".to_owned()),
            session_id: Some(Zeroizing::new("secret_sid_value|useast2a".to_owned())),
            api_key: Some(Zeroizing::new("secret_euler_key_value".to_owned())),
        };
        let cmd = build_bridge_command("python3", &cfg, "creator_handle");
        let std_cmd = cmd.as_std();
        let args: Vec<String> = std_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, vec!["data/scripts/tiktok_bridge.py".to_owned()]);
        assert!(!args.iter().any(|a| a.contains("secret_sid_value")));
        assert!(!args.iter().any(|a| a.contains("secret_euler_key_value")));
        assert!(!args.iter().any(|a| a.contains("creator_handle")));
    }
}
