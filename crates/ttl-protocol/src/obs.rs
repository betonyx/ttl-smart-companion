//! OBS Studio WebSocket v5 domain types, telemetry snapshots, and commands.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Default OBS WebSocket v5 host address.
pub const DEFAULT_OBS_HOST: &str = "127.0.0.1";
/// Default OBS WebSocket v5 port.
pub const DEFAULT_OBS_PORT: u16 = 4455;

/// Lifecycle state machine for the `obs-websocket` v5 client (SRS Section 5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ObsConnectionState {
    /// Client is idle and not attempting to connect.
    #[default]
    Disconnected,
    /// Opening WebSocket transport and awaiting `Hello`.
    Connecting,
    /// Performing SHA-256 challenge-response `Identify` handshake.
    Authenticating,
    /// Authenticated and streaming events + 1 Hz telemetry.
    Connected,
    /// Waiting for jittered exponential backoff (`1s..30s`) before reconnecting.
    Reconnecting {
        /// 1-based reconnect attempt counter.
        attempt: u32,
        /// Scheduled backoff delay in milliseconds.
        next_retry_ms: u64,
    },
    /// Rejected by OBS due to invalid WebSocket password; awaits credential update.
    AuthFailed {
        /// Diagnostic reason reported by OBS or handshake layer.
        reason: String,
    },
}

/// Normalized 1 Hz OBS stream & engine health telemetry (`GetStats` + `GetStreamStatus`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ObsTelemetry {
    /// Active compositor frames per second.
    pub fps: f64,
    /// Computed live output bitrate in kilobits per second (kbps).
    pub output_bitrate_kbps: f64,
    /// OBS process CPU usage percentage (`0.0..=100.0`).
    pub cpu_usage_pct: f64,
    /// Frames missed due to rendering lag.
    pub render_missed_frames: u64,
    /// Total frames rendered since OBS start.
    pub render_total_frames: u64,
    /// Frames skipped/dropped due to encoding or network lag.
    pub output_skipped_frames: u64,
    /// Total frames output since stream start.
    pub output_total_frames: u64,
    /// Whether OBS is currently live streaming.
    pub streaming: bool,
    /// Whether OBS is currently recording locally.
    pub recording: bool,
    /// Whether OBS output is currently attempting to reconnect.
    pub reconnecting: bool,
    /// Formatted stream timecode (`HH:MM:SS.mmm`) when streaming.
    pub stream_timecode: String,
}

/// Visibility metadata for a single source item inside an OBS scene.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsSceneItem {
    /// Numeric `sceneItemId` assigned by OBS within the scene.
    pub scene_item_id: i64,
    /// Human-readable source name.
    pub source_name: String,
    /// Current visibility state (`true` = visible).
    pub enabled: bool,
}

/// Audio mixer input state reported by OBS.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObsAudioInput {
    /// OBS audio input name (e.g. `Mic/Aux`, `Desktop Audio`).
    pub input_name: String,
    /// Whether the input is currently muted.
    pub muted: bool,
    /// Linear volume multiplier (`0.0..=1.0`, clamped).
    pub volume_mul: f32,
    /// Logarithmic volume in dB as reported by OBS.
    pub volume_db: f32,
}

/// Complete non-blocking snapshot of OBS state for UI rendering and automation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObsStateSnapshot {
    /// Current connection lifecycle state.
    pub connection_state: ObsConnectionState,
    /// Configured OBS WebSocket host.
    pub host: String,
    /// Configured OBS WebSocket port.
    pub port: u16,
    /// Currently active OBS program scene name, if known.
    pub current_scene: Option<String>,
    /// Ordered list of available OBS scenes.
    pub scenes: Vec<String>,
    /// Scene items keyed by scene name.
    pub scene_items: BTreeMap<String, Vec<ObsSceneItem>>,
    /// Audio mixer inputs.
    pub audio_inputs: Vec<ObsAudioInput>,
    /// Latest 1 Hz stream & engine health metrics.
    pub telemetry: ObsTelemetry,
}

impl Default for ObsStateSnapshot {
    fn default() -> Self {
        Self {
            connection_state: ObsConnectionState::Disconnected,
            host: DEFAULT_OBS_HOST.to_owned(),
            port: DEFAULT_OBS_PORT,
            current_scene: None,
            scenes: Vec::new(),
            scene_items: BTreeMap::new(),
            audio_inputs: Vec::new(),
            telemetry: ObsTelemetry::default(),
        }
    }
}

/// Control commands dispatched to `ttl-obs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ObsCommand {
    /// Switch active OBS program scene (`SetCurrentProgramScene`).
    SetCurrentProgramScene {
        /// Target OBS scene name.
        scene_name: String,
    },
    /// Toggle visibility of a source inside a scene (`SetSceneItemEnabled`).
    SetSceneItemEnabled {
        /// Scene containing the source.
        scene_name: String,
        /// Source name within the scene.
        source_name: String,
        /// Target visibility state.
        enabled: bool,
    },
    /// Mute or unmute an OBS audio mixer input (`SetInputMute`).
    SetInputMute {
        /// OBS input name.
        input_name: String,
        /// `true` to mute, `false` to unmute.
        muted: bool,
    },
    /// Adjust linear volume multiplier for an OBS audio mixer input (`SetInputVolume`).
    SetInputVolume {
        /// OBS input name.
        input_name: String,
        /// Linear multiplier clamped to `0.0..=1.0`.
        volume_mul: f32,
    },
    /// Request an immediate refresh of scenes, scene items, and mixer inputs.
    RefreshState,
}
