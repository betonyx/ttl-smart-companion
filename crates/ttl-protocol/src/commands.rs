//! Inbound commands routed into `ttl-core` over the bounded command channel.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::crm::ViewerQuery;
use crate::events::{ModerationActionKind, ViewerId};
use crate::moderation::{AutoModConfig, CustomCommandConfig};

/// Category of synthetic event to emit for offline verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyntheticEventKind {
    /// Sample viewer chat message.
    Chat,
    /// Sample settled gift combo.
    Gift,
    /// Sample new follower.
    Follow,
    /// Sample concurrent viewer count update.
    ViewerCount,
    /// Sample native live poll update.
    Poll,
    /// Sample native live goal progress update.
    Goal,
    /// Sample PK / Battle score update.
    Battle,
    /// Sample subsystem health notification.
    SystemHealth,
    /// Short realistic burst of mixed events.
    Burst,
}

/// Commands accepted by the `ttl-core` microkernel command router.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", content = "args", rename_all = "snake_case")]
pub enum CoreCommand {
    /// Connect read-only TikTok Live ingestion to `room_handle` (e.g. `@creator`).
    ConnectTikTok {
        /// Creator room handle (with or without leading `@`).
        room_handle: String,
    },
    /// Disconnect the active TikTok Live ingestion session.
    DisconnectTikTok,
    /// Update the configured HTTP `SignatureProvider` endpoint URL at runtime.
    UpdateSignerUrl {
        /// New signer endpoint URL.
        signer_url: String,
    },
    /// Update persistent creator notes for a viewer in the CRM.
    UpdateViewerNotes {
        /// Immutable target viewer ID.
        user_id: ViewerId,
        /// Replacement custom notes text.
        notes: String,
    },
    /// Add a manual tag to a viewer in the CRM.
    AddViewerTag {
        /// Immutable target viewer ID.
        user_id: ViewerId,
        /// Manual tag label.
        tag: String,
    },
    /// Remove a tag from a viewer in the CRM.
    RemoveViewerTag {
        /// Immutable target viewer ID.
        user_id: ViewerId,
        /// Tag label to remove.
        tag: String,
    },
    /// Refresh the cached Viewer CRM query snapshot inside `ttl-core`.
    QueryViewers {
        /// Filter and sort parameters.
        query: ViewerQuery,
    },
    /// Emit one or more synthetic events onto the Event Bus.
    EmitSynthetic {
        /// Kind of synthetic event to emit.
        kind: SyntheticEventKind,
    },
    /// Begin streaming recorded events to `./data/sessions/<date>_<session_id>.jsonl`.
    StartRecording {
        /// Handle of the room being recorded (e.g. `@creator`).
        room_handle: String,
    },
    /// Stop and flush the active `.jsonl` session recording.
    StopRecording,
    /// Start replaying a recorded `.jsonl` session file at `1.0x..=5.0x` speed.
    StartReplay {
        /// Path to the `.jsonl` session file.
        file_path: String,
        /// Replay speed multiplier (clamped to `1.0..=5.0`).
        speed_multiplier: f32,
    },
    /// Cancel any in-progress offline session replay.
    StopReplay,
    /// Undo a previously recorded moderation action (marks audit entry undone and dispatches unmute if applicable).
    UndoModerationAction {
        /// UUIDv7 audit record identifier to undo.
        audit_id: Uuid,
    },
    /// Manually reset a tripped outbound Circuit Breaker back to `Closed`.
    ResetCircuitBreaker,
    /// Update the live AutoMod configuration (mode, blacklists, filters).
    UpdateAutoModConfig {
        /// Replacement AutoMod configuration.
        config: Box<AutoModConfig>,
    },
    /// Update the live user-defined custom commands list.
    UpdateCustomCommands {
        /// Replacement custom commands.
        commands: Vec<CustomCommandConfig>,
    },
    /// Toggle a viewer's local moderator whitelist status strictly by immutable `user_id`.
    SetLocalModWhitelist {
        /// Immutable target viewer ID.
        user_id: ViewerId,
        /// `true` to whitelist as local mod; `false` to remove.
        whitelisted: bool,
    },
    /// Send an outbound chat message from the creator UI (blocked in Read-Only mode or when Circuit Breaker is Open).
    SendChatMessage {
        /// Chat text to post.
        text: String,
    },
    /// Execute a manual moderation action from the creator UI (CRM / Audit panel).
    ManualModerationAction {
        /// Immutable target viewer ID.
        target_user_id: ViewerId,
        /// Action to execute (`Mute`, `Unmute`, `Ban`, `Clear`).
        action: ModerationActionKind,
        /// Optional duration in seconds for timed mutes.
        duration_sec: Option<u32>,
        /// Human-readable reason logged to the audit trail.
        reason: String,
    },
    /// Disable authenticated outbound actions and revert to Read-Only ingestion.
    DisableAuthenticatedSession,
    /// Request cooperative shutdown of the core microkernel.
    Shutdown,
}
