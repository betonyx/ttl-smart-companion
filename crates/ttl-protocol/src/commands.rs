//! Inbound commands routed into `ttl-core` over the bounded command channel.

use serde::{Deserialize, Serialize};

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
    /// Sample subsystem health notification.
    SystemHealth,
    /// Short realistic burst of mixed events.
    Burst,
}

/// Commands accepted by the `ttl-core` microkernel command router.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", content = "args", rename_all = "snake_case")]
pub enum CoreCommand {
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
