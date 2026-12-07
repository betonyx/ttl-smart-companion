//! Canonical AutoMod, custom command, moderation audit, circuit breaker, and
//! authenticated session protocol types shared across all headless crates and UI.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::events::{ModerationActionKind, ModerationActorType, ModerationStatus, ViewerId};

/// Enforcement mode for the local AutoMod anti-spam engine (SRS Section 4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutoModMode {
    /// Logs `dry_run` audit entries and flags messages in UI without sending outbound TikTok actions.
    #[default]
    DryRun,
    /// Logs audit entries and dispatches outbound mute actions through the Rate Limiter / Circuit Breaker.
    Enforce,
}

impl AutoModMode {
    /// Returns the canonical lowercase string label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DryRun => "dry_run",
            Self::Enforce => "enforce",
        }
    }
}

/// Portable AutoMod anti-spam filter configuration stored in `./data/config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoModConfig {
    /// Whether AutoMod is operating in `DryRun` or `Enforce` mode.
    pub mode: AutoModMode,
    /// Per-user flood detection window in seconds (`0` disables flood check).
    pub flood_window_sec: u32,
    /// Maximum messages allowed per user within `flood_window_sec` before triggering.
    pub flood_max_messages: u32,
    /// Case-insensitive word/substring blacklist.
    pub word_blacklist: Vec<String>,
    /// Linear-time regular expression blacklist (`regex` crate).
    pub regex_blacklist: Vec<String>,
    /// Whether to block URLs / domain links from non-moderators.
    pub block_links: bool,
    /// Maximum fraction (`0.0..=1.0`) of uppercase letters before triggering (`0.0` or `>= 1.0` disables).
    pub max_caps_ratio: f32,
    /// Minimum alphabetic character count before evaluating `max_caps_ratio`.
    pub max_caps_min_len: usize,
    /// Maximum emoji / symbol count per message (`0` disables emoji spam check).
    pub max_emoji_count: usize,
    /// Default mute duration in seconds when AutoMod blocks a message in `Enforce` mode.
    pub default_mute_duration_sec: u32,
}

impl Default for AutoModConfig {
    fn default() -> Self {
        Self {
            mode: AutoModMode::DryRun,
            flood_window_sec: 10,
            flood_max_messages: 5,
            word_blacklist: Vec::new(),
            regex_blacklist: Vec::new(),
            block_links: false,
            max_caps_ratio: 0.80,
            max_caps_min_len: 12,
            max_emoji_count: 10,
            default_mute_duration_sec: 300,
        }
    }
}

/// User-defined text command stored in `./data/config.toml` (SRS Stage 5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomCommandConfig {
    /// Command trigger including leading `!` (e.g. `"!discord"`).
    pub trigger: String,
    /// Static reply text sent to chat when triggered.
    pub response: String,
    /// Minimum seconds between any two executions of this command.
    pub global_cooldown_sec: u32,
    /// Minimum seconds before the same viewer may trigger this command again.
    pub user_cooldown_sec: u32,
    /// Whether this command is currently enabled.
    pub enabled: bool,
}

impl Default for CustomCommandConfig {
    fn default() -> Self {
        Self {
            trigger: String::new(),
            response: String::new(),
            global_cooldown_sec: 15,
            user_cooldown_sec: 30,
            enabled: true,
        }
    }
}

/// Persisted row from SQLite `moderation_audit_log` (SRS Section 4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModerationAuditEntry {
    /// Unique UUIDv7 audit record identifier.
    pub audit_id: Uuid,
    /// Optional session UUID during which the action occurred.
    pub session_id: Option<Uuid>,
    /// UTC timestamp when the action was recorded.
    pub timestamp_utc: DateTime<Utc>,
    /// Actor identifier (`system:automod`, `streamer:local`, or mod `user_id`).
    pub actor_user_id: String,
    /// Actor category.
    pub actor_type: ModerationActorType,
    /// Immutable target viewer identifier.
    pub target_user_id: ViewerId,
    /// Kind of moderation action.
    pub action: ModerationActionKind,
    /// Optional duration in seconds for timed actions (e.g. mute).
    pub duration_sec: Option<u32>,
    /// Human-readable reason for the action.
    pub reason: String,
    /// Optional chat message ID that triggered the action.
    pub trigger_message_id: Option<String>,
    /// Execution status (`applied`, `undone`, `failed`, `dry_run`).
    pub status: ModerationStatus,
    /// Optional error detail when `status == Failed`.
    pub error_detail: Option<String>,
}

/// Credential storage backend selection (SRS `R.02`, Section 4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AuthBackend {
    /// Primary default: OS native credential store (`keyring`).
    #[default]
    OsKeyring,
    /// Explicit opt-in for dual-boot portability: Argon2id + XChaCha20-Poly1305 vault.
    EncryptedVault,
}

impl AuthBackend {
    /// Returns the canonical lowercase string label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OsKeyring => "os_keyring",
            Self::EncryptedVault => "encrypted_vault",
        }
    }
}

/// TikTok Live connection / signature provider mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TikTokSignerMode {
    /// Zero-dependency direct local mode: resolves `room_id` + cookies from TikTok web
    /// and connects directly to TikTok Webcast without any third-party signer.
    #[default]
    DirectLocal,
    /// EulerStream API (`https://api.eulerstream.com/webcast/fetch`)
    /// with optional `x-api-key` authentication.
    EulerStream,
    /// User-defined custom or self-hosted signer endpoint URL with optional `x-api-key`.
    CustomSigner,
    /// Optional local Python bridge (`TikTokLive>=7.0.0`) supervised child process.
    PythonBridge,
}

impl TikTokSignerMode {
    /// Returns the canonical lowercase string label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirectLocal => "direct_local",
            Self::EulerStream => "euler_stream",
            Self::CustomSigner => "custom_signer",
            Self::PythonBridge => "python_bridge",
        }
    }
}

/// Active TikTok session capability mode exposed to UI status indicators (SRS `R.01`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AuthSessionMode {
    /// Default unauthenticated ingestion with zero outbound write capabilities.
    #[default]
    ReadOnly,
    /// Explicit opt-in authenticated session with gated outbound actions.
    Authenticated {
        /// Credential backend supplying session cookies.
        backend: AuthBackend,
    },
    /// Outbound chat and moderation routed through the connected local Browser Bridge MV3 extension.
    BrowserBridge,
}

impl AuthSessionMode {
    /// Returns `true` when outbound actions are enabled (Browser Bridge or authenticated session).
    #[must_use]
    pub const fn is_authenticated(self) -> bool {
        matches!(self, Self::Authenticated { .. } | Self::BrowserBridge)
    }

    /// Returns `true` when the local Browser Bridge extension is the active outbound transport.
    #[must_use]
    pub const fn is_browser_bridge(self) -> bool {
        matches!(self, Self::BrowserBridge)
    }
}

/// Observable state of the outbound TikTok Circuit Breaker (SRS Section 4.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CircuitBreakerState {
    /// Normal operation: rate-limited outbound requests proceed.
    #[default]
    Closed,
    /// Tripped: all outbound TikTok writes are paused; read-only ingestion continues.
    Open {
        /// Human-readable reason for tripping (e.g. HTTP 429, captcha, session invalidated).
        reason: String,
        /// `true` when automatic cooldown recovery is disabled and manual user reset is required.
        manual_reset_required: bool,
        /// Active cooldown duration in seconds (0 when manual reset is required).
        cooldown_sec: u64,
    },
    /// Cooldown elapsed: allowing a single probe action to verify recovery.
    HalfOpen,
}

impl CircuitBreakerState {
    /// Returns `true` when outbound writes are currently paused (`Open`).
    #[must_use]
    pub const fn is_open(&self) -> bool {
        matches!(self, Self::Open { .. })
    }

    /// Returns a compact lowercase status label.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Open { .. } => "open",
            Self::HalfOpen => "half_open",
        }
    }
}

/// Outbound TikTok action classes subject to rate limiting and circuit breaking (SRS 4.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum OutboundAction {
    /// Send a chat message or custom command reply to the active live room.
    SendChat {
        /// Message text to post.
        text: String,
        /// `true` for moderator/streamer priority replies (protected from non-mod overflow drop).
        is_mod_priority: bool,
    },
    /// Pin a comment in the active live room.
    PinComment {
        /// Platform message identifier to pin.
        message_id: String,
    },
    /// Temporarily mute a viewer by immutable `user_id`.
    MuteUser {
        /// Immutable target viewer ID.
        target_user_id: ViewerId,
        /// Mute duration in seconds.
        duration_sec: u32,
    },
    /// Remove an active mute for a viewer by immutable `user_id`.
    UnmuteUser {
        /// Immutable target viewer ID.
        target_user_id: ViewerId,
    },
    /// Permanently ban a viewer from the live room by immutable `user_id`.
    BanUser {
        /// Immutable target viewer ID.
        target_user_id: ViewerId,
    },
}
