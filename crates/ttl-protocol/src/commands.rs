//! Inbound commands routed into `ttl-core` over the bounded command channel.

use serde::{Deserialize, Serialize};

use crate::crm::ViewerQuery;
use crate::events::ViewerId;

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
    /// Request cooperative shutdown of the core microkernel.
    Shutdown,
}
