//! Canonical AutoMod, custom command, moderation audit, circuit breaker, and
//! Live Center Browser Bridge protocol types shared across all headless crates and UI.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::events::{ModerationActionKind, ModerationActorType, ModerationStatus, ViewerId};

/// TikTok Live's 4 official discrete mute duration intervals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TikTokMuteDuration {
    /// 30 seconds (`30`).
    Seconds30,
    /// 1 minute (`60`).
    Minute1,
    /// 5 minutes (`300`, default).
    #[default]
    Minutes5,
    /// Entire LIVE session (`0`).
    EntireLive,
}

impl TikTokMuteDuration {
    /// All 4 supported TikTok mute durations in ascending order.
    pub const ALL: [Self; 4] = [
        Self::Seconds30,
        Self::Minute1,
        Self::Minutes5,
        Self::EntireLive,
    ];

    /// Returns the numeric duration in seconds (`30`, `60`, `300`, or `0` for Entire LIVE).
    #[must_use]
    pub const fn as_seconds(self) -> u32 {
        match self {
            Self::Seconds30 => 30,
            Self::Minute1 => 60,
            Self::Minutes5 => 300,
            Self::EntireLive => 0,
        }
    }

    /// Returns the signed duration sent over the Browser Bridge JSON wire (`0` = Entire LIVE).
    #[must_use]
    pub const fn as_bridge_seconds(self) -> i32 {
        match self {
            Self::Seconds30 => 30,
            Self::Minute1 => 60,
            Self::Minutes5 => 300,
            Self::EntireLive => 0,
        }
    }

    /// Returns the human-readable Spanish label used in public chat confirmations and UI.
    #[must_use]
    pub const fn human_label(self) -> &'static str {
        match self {
            Self::Seconds30 => "30s",
            Self::Minute1 => "1 min",
            Self::Minutes5 => "5 min",
            Self::EntireLive => "todo el LIVE",
        }
    }

    /// Normalizes an arbitrary duration in seconds to the closest official TikTok interval.
    ///
    /// - `0` -> `EntireLive`
    /// - `1..=30` -> `Seconds30` (`30s`)
    /// - `31..=60` -> `Minute1` (`1 min`)
    /// - `61..=300` -> `Minutes5` (`5 min`)
    /// - `> 300` -> `EntireLive` (`todo el LIVE`)
    #[must_use]
    pub const fn from_seconds(secs: u32) -> Self {
        match secs {
            0 => Self::EntireLive,
            1..=30 => Self::Seconds30,
            31..=60 => Self::Minute1,
            61..=300 => Self::Minutes5,
            _ => Self::EntireLive,
        }
    }

    /// Parses a chat command duration token (`30`, `30s`, `1`, `1m`, `5`, `5m`,
    /// `live`, `all`, `perma`, `todo`, or arbitrary `<N>s`/`<N>m`).
    #[must_use]
    pub fn parse_token(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        match lower.as_str() {
            "30" | "30s" | "30sec" | "30seg" => Some(Self::Seconds30),
            "1" | "1m" | "1min" | "60" | "60s" => Some(Self::Minute1),
            "5" | "5m" | "5min" | "300" | "300s" => Some(Self::Minutes5),
            "live" | "all" | "perma" | "perm" | "todo" | "session" | "entire" | "0" | "-1" => {
                Some(Self::EntireLive)
            }
            _ => {
                if let Some(sec_str) = lower.strip_suffix('s')
                    && let Ok(secs) = sec_str.parse::<u32>()
                {
                    return Some(Self::from_seconds(secs));
                }
                if let Some(min_str) = lower.strip_suffix('m')
                    && let Ok(mins) = min_str.parse::<u32>()
                {
                    return Some(Self::from_seconds(mins.saturating_mul(60)));
                }
                if let Ok(num) = lower.parse::<u32>() {
                    // Bare numbers other than 30/60/300 are interpreted as minutes (e.g. `10` -> >300s -> EntireLive).
                    return Some(Self::from_seconds(num.saturating_mul(60)));
                }
                None
            }
        }
    }
}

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
    /// Default mute duration in seconds (`30`, `60`, `300`, or `0` for Entire LIVE)
    /// when AutoMod blocks a message in `Enforce` mode.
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

/// Portable moderator whitelist & Live Center command settings stored in `./data/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModerationConfig {
    /// List of `@username` handles authorized to issue chat moderation commands (`!m`, `!b`, `!unmute`, `!unban`, `!pin`)
    /// and protected from being targeted by moderation actions.
    pub mod_whitelist: Vec<String>,
    /// Whether TikTok badge moderators (`is_tiktok_mod == true`) are also authorized for chat mod commands.
    pub allow_tiktok_mods: bool,
    /// Whether to automatically post public chat confirmations via Live Center after successful mod actions.
    pub announce_actions_in_chat: bool,
}

impl Default for ModerationConfig {
    fn default() -> Self {
        Self {
            mod_whitelist: Vec::new(),
            allow_tiktok_mods: true,
            announce_actions_in_chat: true,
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
    /// Optional duration in seconds for timed actions (`30`, `60`, `300`, or `0` for Entire LIVE).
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

/// Credential storage backend selection for OBS & addon secrets (SRS `R.02`, Section 4.4).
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

/// Active TikTok outbound capability mode exposed to UI status indicators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum AuthSessionMode {
    /// Default read-only ingestion with zero outbound write capabilities.
    #[default]
    ReadOnly,
    /// Outbound chat and moderation routed through the connected local Live Center Browser Bridge extension.
    BrowserBridge,
}

impl AuthSessionMode {
    /// Returns `true` when outbound actions are enabled via the Live Center Browser Bridge.
    #[must_use]
    pub const fn is_authenticated(self) -> bool {
        matches!(self, Self::BrowserBridge)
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
    /// Post and/or pin a comment in the active Live Center session.
    PinComment {
        /// Message text or platform message identifier to pin.
        text: String,
    },
    /// Mute a viewer for one of TikTok's discrete intervals (`30`, `60`, `300`, or `0` for Entire LIVE).
    MuteUser {
        /// Immutable target viewer ID.
        target_user_id: ViewerId,
        /// Optional `@username` handle used by DOM automation.
        #[serde(default)]
        target_username: Option<String>,
        /// Optional viewer display nickname from CRM for DOM matching.
        #[serde(default)]
        target_nickname: Option<String>,
        /// Mute duration in seconds (`30`, `60`, `300`, or `0` for Entire LIVE).
        duration_sec: u32,
    },
    /// Remove an active mute for a viewer.
    UnmuteUser {
        /// Immutable target viewer ID.
        target_user_id: ViewerId,
        /// Optional `@username` handle used by DOM automation.
        #[serde(default)]
        target_username: Option<String>,
        /// Optional viewer display nickname from CRM for DOM matching.
        #[serde(default)]
        target_nickname: Option<String>,
    },
    /// Permanently ban/block a viewer from the live room.
    BanUser {
        /// Immutable target viewer ID.
        target_user_id: ViewerId,
        /// Optional `@username` handle used by DOM automation.
        #[serde(default)]
        target_username: Option<String>,
        /// Optional viewer display nickname from CRM for DOM matching.
        #[serde(default)]
        target_nickname: Option<String>,
    },
    /// Remove a prior ban/block for a viewer.
    UnbanUser {
        /// Immutable target viewer ID.
        target_user_id: ViewerId,
        /// Optional `@username` handle used by DOM automation.
        #[serde(default)]
        target_username: Option<String>,
        /// Optional viewer display nickname from CRM for DOM matching.
        #[serde(default)]
        target_nickname: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_duration_normalization_covers_all_tiktok_intervals() {
        assert_eq!(TikTokMuteDuration::from_seconds(1), TikTokMuteDuration::Seconds30);
        assert_eq!(TikTokMuteDuration::from_seconds(30), TikTokMuteDuration::Seconds30);
        assert_eq!(TikTokMuteDuration::from_seconds(31), TikTokMuteDuration::Minute1);
        assert_eq!(TikTokMuteDuration::from_seconds(60), TikTokMuteDuration::Minute1);
        assert_eq!(TikTokMuteDuration::from_seconds(61), TikTokMuteDuration::Minutes5);
        assert_eq!(TikTokMuteDuration::from_seconds(300), TikTokMuteDuration::Minutes5);
        assert_eq!(TikTokMuteDuration::from_seconds(301), TikTokMuteDuration::EntireLive);
        assert_eq!(TikTokMuteDuration::from_seconds(0), TikTokMuteDuration::EntireLive);

        assert_eq!(TikTokMuteDuration::parse_token("30"), Some(TikTokMuteDuration::Seconds30));
        assert_eq!(TikTokMuteDuration::parse_token("30s"), Some(TikTokMuteDuration::Seconds30));
        assert_eq!(TikTokMuteDuration::parse_token("1"), Some(TikTokMuteDuration::Minute1));
        assert_eq!(TikTokMuteDuration::parse_token("1m"), Some(TikTokMuteDuration::Minute1));
        assert_eq!(TikTokMuteDuration::parse_token("5"), Some(TikTokMuteDuration::Minutes5));
        assert_eq!(TikTokMuteDuration::parse_token("5m"), Some(TikTokMuteDuration::Minutes5));
        assert_eq!(TikTokMuteDuration::parse_token("live"), Some(TikTokMuteDuration::EntireLive));
        assert_eq!(TikTokMuteDuration::parse_token("all"), Some(TikTokMuteDuration::EntireLive));
        assert_eq!(TikTokMuteDuration::parse_token("perma"), Some(TikTokMuteDuration::EntireLive));
        assert_eq!(TikTokMuteDuration::parse_token("todo"), Some(TikTokMuteDuration::EntireLive));
        assert_eq!(TikTokMuteDuration::parse_token("10m"), Some(TikTokMuteDuration::EntireLive));
        assert_eq!(TikTokMuteDuration::parse_token("invalid"), None);
    }
}
