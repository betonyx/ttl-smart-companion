//! Canonical Viewer CRM query, tag, and profile types shared across
//! `ttl-storage`, `ttl-core`, and `ttl-app`.

use serde::{Deserialize, Serialize};

use crate::events::ViewerId;

/// Origin of a tag assigned to a viewer in `viewer_tags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagSource {
    /// Automatically evaluated by Core CRM thresholds (`Regular`, `VIP`, etc.).
    Auto,
    /// Explicitly added by the creator or moderator.
    Manual,
}

impl TagSource {
    /// Returns the canonical lowercase SQLite representation (`"auto"` or `"manual"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }
}

/// Tag record attached to a viewer profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerTag {
    /// Human-readable tag name (e.g. `Regular`, `VIP`, `Artist`, `Friend`).
    pub tag: String,
    /// Whether the tag was assigned automatically or manually.
    pub source: TagSource,
    /// RFC 3339 UTC timestamp when the tag was assigned.
    pub assigned_at_utc: String,
}

/// Sort order for Viewer CRM queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ViewerSortBy {
    /// Most recently seen viewers first.
    #[default]
    LastSeen,
    /// Highest lifetime coins gifted first.
    TotalCoins,
}

/// Filter and sort parameters for querying the Viewer CRM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewerQuery {
    /// Optional case-insensitive substring matched against `@username` or `display_name`.
    pub search: Option<String>,
    /// Optional exact tag filter (e.g. `"VIP"` or `"Regular"`).
    pub tag: Option<String>,
    /// Sort ordering for returned rows.
    pub sort_by: ViewerSortBy,
    /// Maximum number of viewers to return.
    pub limit: u32,
}

impl Default for ViewerQuery {
    fn default() -> Self {
        Self {
            search: None,
            tag: None,
            sort_by: ViewerSortBy::LastSeen,
            limit: 200,
        }
    }
}

/// Configurable thresholds for automatic Viewer CRM tags (`Regular`, `VIP`, `Troll`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CrmAutoTagConfig {
    /// Minimum lifetime message count required for the `Regular` auto-tag.
    pub regular_message_threshold: u64,
    /// Minimum distinct sessions attended required for the `Regular` auto-tag.
    pub regular_session_threshold: u64,
    /// Minimum lifetime coins gifted required for the `VIP` auto-tag.
    pub vip_coins_threshold: u64,
    /// Minimum applied moderation strikes required for the automatic `Troll` tag (`0` disables).
    pub troll_strike_threshold: u64,
}

impl Default for CrmAutoTagConfig {
    fn default() -> Self {
        Self {
            regular_message_threshold: 20,
            regular_session_threshold: 3,
            vip_coins_threshold: 500,
            troll_strike_threshold: 3,
        }
    }
}

/// Summary row for a viewer in the CRM list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerSummary {
    /// Immutable TikTok numeric `user_id`.
    pub user_id: ViewerId,
    /// Secondary immutable `sec_uid` when observed.
    pub sec_uid: Option<String>,
    /// Latest observed `@handle`.
    pub username: String,
    /// Latest observed display nickname.
    pub display_name: String,
    /// RFC 3339 UTC timestamp when first observed.
    pub first_seen_at_utc: String,
    /// RFC 3339 UTC timestamp when last observed.
    pub last_seen_at_utc: String,
    /// Lifetime message count across sessions.
    pub message_count: u64,
    /// Lifetime settled live coins gifted.
    pub total_coins_gifted: u64,
    /// Whether TikTok reports this viewer as a room moderator.
    pub is_tiktok_mod: bool,
    /// Whether this viewer is locally whitelisted as a moderator.
    pub is_local_mod_whitelisted: bool,
    /// Assigned auto and manual tags.
    pub tags: Vec<ViewerTag>,
}

/// Per-session activity record for a viewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerSessionHistory {
    /// Session UUID string.
    pub session_id: String,
    /// Room handle for the session.
    pub room_handle: String,
    /// RFC 3339 UTC start time of the session.
    pub started_at_utc: String,
    /// Messages sent by this viewer during the session.
    pub messages: u64,
    /// Likes sent by this viewer during the session.
    pub likes: u64,
    /// Settled coins gifted by this viewer during the session.
    pub coins_gifted: u64,
    /// RFC 3339 UTC timestamp when the viewer was first seen in this session.
    pub joined_at_utc: String,
}

/// Full Viewer CRM profile including editable notes and session history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerProfile {
    /// Core viewer summary and tags.
    pub summary: ViewerSummary,
    /// Creator-authored persistent notes.
    pub custom_notes: String,
    /// Chronological per-session participation history (newest first).
    pub sessions: Vec<ViewerSessionHistory>,
}

/// Connection lifecycle state of the TikTok Live ingestion state machine (SRS 4.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConnectionState {
    /// Idle; no active connection or reconnect loop.
    #[default]
    Disconnected,
    /// Requesting signed WebSocket parameters from the configured `SignatureProvider`.
    Signing {
        /// Target room `@handle`.
        room_handle: String,
    },
    /// Performing the WebSocket handshake with TikTok Live.
    Connecting {
        /// Target room `@handle`.
        room_handle: String,
    },
    /// Actively streaming Protobuf frames from TikTok Live.
    Connected {
        /// Connected room `@handle`.
        room_handle: String,
        /// Platform room identifier if reported by the signer.
        room_id: Option<String>,
    },
    /// Waiting for jittered exponential backoff before retrying.
    Reconnecting {
        /// Target room `@handle`.
        room_handle: String,
        /// 1-based reconnect attempt number.
        attempt: u32,
        /// Scheduled backoff delay in milliseconds.
        next_retry_ms: u64,
        /// Reason for the disconnect or retry.
        reason: String,
    },
    /// Terminal error requiring user action or explicit reset.
    FatalError {
        /// Target room `@handle`.
        room_handle: String,
        /// Machine-readable error code.
        code: String,
        /// Human-readable error explanation.
        message: String,
    },
}

impl ConnectionState {
    /// Returns a compact canonical status label for telemetry and UI badges.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::Signing { .. } => "signing",
            Self::Connecting { .. } => "connecting",
            Self::Connected { .. } => "connected",
            Self::Reconnecting { .. } => "reconnecting",
            Self::FatalError { .. } => "error",
        }
    }

    /// Returns `true` when the ingestion task is actively running or attempting to connect.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Signing { .. }
                | Self::Connecting { .. }
                | Self::Connected { .. }
                | Self::Reconnecting { .. }
        )
    }
}
