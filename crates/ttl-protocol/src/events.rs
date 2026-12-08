//! Canonical Event Bus envelope and all 12 `CoreEvent` variants.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Immutable platform viewer identifier (`user_id`).
///
/// Moderation authorization and target resolution must always key on this
/// identifier rather than mutable display names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ViewerId(pub String);

impl ViewerId {
    /// Creates a new `ViewerId` from any string-like value.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the underlying immutable identifier string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ViewerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ViewerId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<String> for ViewerId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for ViewerId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

/// Snapshot of a viewer's canonical CRM attributes attached to events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerSnapshot {
    /// Immutable TikTok numeric `user_id`.
    pub user_id: ViewerId,
    /// Secondary immutable TikTok `sec_uid` when available.
    pub sec_uid: Option<String>,
    /// Latest observed `@handle`.
    pub username: String,
    /// Latest observed display nickname.
    pub display_name: String,
    /// Whether TikTok reports the viewer as a room moderator.
    pub is_tiktok_mod: bool,
    /// Whether the creator whitelisted the viewer locally.
    pub is_local_mod_whitelisted: bool,
    /// Lifetime coins gifted across recorded sessions.
    pub total_coins_gifted: u64,
    /// Lifetime messages observed across recorded sessions.
    pub message_count: u64,
    /// Canonical CRM tags (`Regular`, `VIP`, `Troll`, or custom).
    pub tags: Vec<String>,
}

/// Origin of an [`EventEnvelope`] on the Event Bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    /// Live event ingested from TikTok Live.
    Live,
    /// Event replayed offline from a recorded `.jsonl` session file.
    Replay,
    /// Synthetically generated event for offline testing.
    Synthetic,
}

impl EventSource {
    /// Returns the canonical lowercase string label used in storage schemas.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Replay => "replay",
            Self::Synthetic => "synthetic",
        }
    }
}

impl fmt::Display for EventSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Operating mode of the portable storage subsystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageMode {
    /// Normal read-write operation on a clean mount.
    ReadWrite,
    /// Degraded read-only fallback (for example, dirty NTFS mount).
    ReadOnlyDegraded,
}

impl fmt::Display for StorageMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadWrite => f.write_str("read_write"),
            Self::ReadOnlyDegraded => f.write_str("read_only_degraded"),
        }
    }
}

/// Canonical wrapper broadcast over the Core Event Bus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    /// Globally unique time-ordered UUIDv7 identifier.
    pub event_id: Uuid,
    /// Strictly monotonic per-session sequence number (starts at 1).
    pub seq: u64,
    /// UUIDv4 identifying the live, replayed, or synthetic session.
    pub session_id: Uuid,
    /// UTC timestamp in RFC 3339 format.
    pub timestamp_utc: DateTime<Utc>,
    /// Milliseconds elapsed since session start; drives deterministic replay.
    pub offset_ms: u64,
    /// Origin of the event (`live`, `replay`, or `synthetic`).
    pub source: EventSource,
    /// Typed domain payload.
    pub payload: CoreEvent,
}

impl EventEnvelope {
    /// Constructs a new envelope stamped with a fresh UUIDv7 and current UTC time.
    #[must_use]
    pub fn new(
        seq: u64,
        session_id: Uuid,
        offset_ms: u64,
        source: EventSource,
        payload: CoreEvent,
    ) -> Self {
        Self {
            event_id: Uuid::now_v7(),
            seq,
            session_id,
            timestamp_utc: Utc::now(),
            offset_ms,
            source,
            payload,
        }
    }
}

/// AutoMod evaluation disposition attached to chat events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutoModDisposition {
    /// Message passed all filters.
    #[default]
    Passed,
    /// Message flagged for moderator attention.
    Flagged,
    /// Message blocked under Enforce mode.
    Blocked,
    /// Message would have been blocked under DryRun mode.
    DryRun,
}

/// Canonical 12-variant Core Event payload enum.
///
/// All payloads are boxed so the enum footprint stays compact and uniform
/// across `Arc<EventEnvelope>` broadcasts, satisfying `clippy::large_enum_variant`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum CoreEvent {
    /// Enriched chat message from a viewer.
    Chat(Box<ChatEvent>),
    /// Gift or gift-streak update.
    Gift(Box<GiftEvent>),
    /// Viewer followed the creator during the live session.
    Follow(Box<FollowEvent>),
    /// Batched room likes from a viewer.
    LikeBatch(Box<LikeBatchEvent>),
    /// Periodic concurrent viewer count and top viewers telemetry.
    ViewerCount(Box<ViewerCountEvent>),
    /// Viewer entered the live room.
    Join(Box<JoinEvent>),
    /// Viewer shared the live room.
    Share(Box<ShareEvent>),
    /// Native TikTok Live poll update.
    PollUpdate(Box<PollUpdateEvent>),
    /// Native TikTok Live goal progress update.
    GoalUpdate(Box<GoalUpdateEvent>),
    /// PK / Battle state and score update.
    BattleUpdate(Box<BattleUpdateEvent>),
    /// Moderation action executed, flagged, dry-run, or undone.
    ModerationAction(Box<ModerationActionEvent>),
    /// Core subsystem health or degradation signal.
    SystemHealth(Box<SystemHealthEvent>),
}

impl CoreEvent {
    /// Returns the canonical variant name matching SRS event subscriptions.
    #[must_use]
    pub const fn variant_name(&self) -> &'static str {
        match self {
            Self::Chat(_) => "Chat",
            Self::Gift(_) => "Gift",
            Self::Follow(_) => "Follow",
            Self::LikeBatch(_) => "LikeBatch",
            Self::ViewerCount(_) => "ViewerCount",
            Self::Join(_) => "Join",
            Self::Share(_) => "Share",
            Self::PollUpdate(_) => "PollUpdate",
            Self::GoalUpdate(_) => "GoalUpdate",
            Self::BattleUpdate(_) => "BattleUpdate",
            Self::ModerationAction(_) => "ModerationAction",
            Self::SystemHealth(_) => "SystemHealth",
        }
    }
}

/// Payload for [`CoreEvent::Chat`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatEvent {
    /// Platform message identifier.
    pub message_id: String,
    /// Author viewer snapshot.
    pub viewer: ViewerSnapshot,
    /// Raw chat message text.
    pub text: String,
    /// Immutable target user ID if replying to another message.
    pub reply_to_user_id: Option<ViewerId>,
    /// Referenced message ID if replying.
    pub reply_to_message_id: Option<String>,
    /// Immutable user IDs explicitly mentioned in the message.
    pub mentioned_user_ids: Vec<ViewerId>,
    /// Live badges reported for the viewer.
    pub badges: Vec<String>,
    /// CRM tags mirrored from viewer profile.
    pub crm_tags: Vec<String>,
    /// AutoMod evaluation result.
    pub automod_disposition: AutoModDisposition,
}

/// Payload for [`CoreEvent::Gift`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GiftEvent {
    /// Platform gift identifier.
    pub gift_id: String,
    /// Human-readable gift name.
    pub gift_name: String,
    /// Sender viewer snapshot.
    pub viewer: ViewerSnapshot,
    /// Unit diamond cost of the gift.
    pub diamond_cost: u64,
    /// Current combo repeat count.
    pub repeat_count: u32,
    /// `true` once the combo streak has settled (prevents double-counting).
    pub repeat_end: bool,
    /// Identifier grouping updates belonging to one combo streak.
    pub combo_group_id: String,
}

/// Payload for [`CoreEvent::Follow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowEvent {
    /// Viewer who followed the creator.
    pub viewer: ViewerSnapshot,
}

/// Payload for [`CoreEvent::LikeBatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LikeBatchEvent {
    /// Viewer who sent the like batch.
    pub viewer: ViewerSnapshot,
    /// Number of likes in this batch.
    pub like_count: u32,
    /// Cumulative room likes reported by platform.
    pub total_room_likes: u64,
}

/// Payload for [`CoreEvent::ViewerCount`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerCountEvent {
    /// Current concurrent viewer count.
    pub concurrent_viewers: u64,
    /// Ranked snapshot of top viewers when available.
    pub top_viewers: Vec<ViewerSnapshot>,
}

/// Payload for [`CoreEvent::Join`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinEvent {
    /// Viewer who joined the room.
    pub viewer: ViewerSnapshot,
}

/// Payload for [`CoreEvent::Share`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareEvent {
    /// Viewer who shared the room.
    pub viewer: ViewerSnapshot,
}

/// Lifecycle state of a native live poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PollStatus {
    /// Poll is currently accepting votes.
    Active,
    /// Poll has concluded.
    Ended,
}

/// Individual option in a [`PollUpdateEvent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollOption {
    /// Option identifier.
    pub id: String,
    /// Display label.
    pub label: String,
    /// Current vote tally.
    pub votes: u64,
}

/// Payload for [`CoreEvent::PollUpdate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollUpdateEvent {
    /// Poll identifier.
    pub poll_id: String,
    /// Poll question text.
    pub question: String,
    /// Current poll status.
    pub status: PollStatus,
    /// Available options and vote tallies.
    pub options: Vec<PollOption>,
}

/// Category of a native live goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalType {
    /// Gift-based goal.
    Gift,
    /// Like-count goal.
    Like,
    /// Subscriber goal.
    Sub,
}

/// Payload for [`CoreEvent::GoalUpdate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalUpdateEvent {
    /// Goal identifier.
    pub goal_id: String,
    /// Type of live goal.
    pub goal_type: GoalType,
    /// Human-readable description.
    pub description: String,
    /// Current progress value.
    pub current_value: u64,
    /// Target completion value.
    pub target_value: u64,
    /// Whether the goal has been reached.
    pub completed: bool,
}

/// Lifecycle status of a PK/Battle match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BattleStatus {
    /// Battle has just started.
    Started,
    /// Intermediate score tick.
    ScoreTick,
    /// Battle has ended.
    Ended,
}

/// Payload for [`CoreEvent::BattleUpdate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BattleUpdateEvent {
    /// Battle identifier.
    pub battle_id: String,
    /// Lifecycle status.
    pub status: BattleStatus,
    /// Remaining seconds in the battle.
    pub remaining_sec: u32,
    /// Host score.
    pub host_score: u64,
    /// Opponent display name.
    pub opponent_name: String,
    /// Opponent score.
    pub opponent_score: u64,
}

/// Actor category that initiated a moderation action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModerationActorType {
    /// Native TikTok room moderator.
    TiktokMod,
    /// Locally whitelisted moderator.
    LocalWhitelist,
    /// Automated local AutoMod rule.
    Automod,
    /// Creator acting from the local UI.
    StreamerUi,
}

/// Kind of moderation action performed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModerationActionKind {
    /// Timed or indefinite mute.
    Mute,
    /// Removal of a prior mute.
    Unmute,
    /// Room ban.
    Ban,
    /// Removal of a prior ban.
    Unban,
    /// Pin a comment in the live room.
    Pin,
    /// Message clear.
    Clear,
    /// Flagged for review.
    Flag,
    /// Simulated dry-run action.
    DryRun,
}

/// Execution outcome of a moderation action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModerationStatus {
    /// Action applied successfully.
    Applied,
    /// Action was subsequently undone.
    Undone,
    /// Action failed to apply.
    Failed,
    /// Action executed only as a dry-run.
    DryRun,
}

/// Payload for [`CoreEvent::ModerationAction`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModerationActionEvent {
    /// Unique UUIDv7 audit record ID.
    pub audit_id: Uuid,
    /// Actor identifier (`system:automod`, `streamer:local`, or mod `user_id`).
    pub actor_user_id: String,
    /// Actor category.
    pub actor_type: ModerationActorType,
    /// Immutable target viewer ID.
    pub target_user_id: ViewerId,
    /// Action kind.
    pub action: ModerationActionKind,
    /// Optional duration in seconds for timed actions.
    pub duration_sec: Option<u32>,
    /// Human-readable rationale.
    pub reason: String,
    /// Execution status.
    pub status: ModerationStatus,
    /// Optional error message returned by Browser Bridge / transport on failure.
    #[serde(default)]
    pub error_detail: Option<String>,
}

/// Core subsystem emitting a [`SystemHealthEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthSubsystem {
    /// TikTok ingestion pipeline.
    TikTokIngest,
    /// Portable `./data/` and SQLite storage.
    Storage,
    /// Outbound rate limiter.
    RateLimiter,
    /// Outbound circuit breaker.
    CircuitBreaker,
    /// Core broadcast Event Bus.
    EventBus,
    /// OBS Studio WebSocket v5 controller.
    Obs,
    /// Cross-platform audio routing and offline Piper TTS.
    Audio,
    /// Stage 6 automation rule engine.
    RuleEngine,
    /// Context-aware profile engine.
    ProfileEngine,
    /// External Overlay Host loopback HTTP/WS server.
    OverlayHost,
    /// Out-of-process Addon Supervisor and IPC server.
    AddonSupervisor,
}

/// Severity level of a [`SystemHealthEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthSeverity {
    /// Informational status update.
    Info,
    /// Non-fatal warning.
    Warn,
    /// Subsystem operating in degraded mode.
    Degraded,
    /// Critical fault requiring user attention.
    Critical,
}

/// Payload for [`CoreEvent::SystemHealth`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemHealthEvent {
    /// Originating subsystem.
    pub subsystem: HealthSubsystem,
    /// Severity level.
    pub severity: HealthSeverity,
    /// Machine-readable diagnostic code (e.g. `DIRTY_MOUNT_READ_ONLY`).
    pub code: String,
    /// Human-readable explanation.
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_event_size_stays_compact() {
        assert!(
            std::mem::size_of::<CoreEvent>() <= 32,
            "CoreEvent should stay compact by boxing payloads"
        );
    }

    #[test]
    fn event_envelope_roundtrips_json() {
        let envelope = EventEnvelope::new(
            1,
            Uuid::new_v4(),
            250,
            EventSource::Synthetic,
            CoreEvent::SystemHealth(Box::new(SystemHealthEvent {
                subsystem: HealthSubsystem::Storage,
                severity: HealthSeverity::Info,
                code: "BOOT_OK".to_owned(),
                message: "Storage initialized".to_owned(),
            })),
        );

        let json = serde_json::to_string(&envelope).unwrap();
        let decoded: EventEnvelope = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, envelope);
    }
}
