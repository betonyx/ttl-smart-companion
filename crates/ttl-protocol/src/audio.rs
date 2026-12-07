//! Logical audio alias routing and offline Piper TTS domain types (SRS Section 5.3, `R.03`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Standard logical alias for private VR headset TTS/alerts (defaults to `Mute` when missing).
pub const AUDIO_ALIAS_VR_HEADSET: &str = "vr_headset";
/// Standard logical alias for OBS stream alerts/SFX.
pub const AUDIO_ALIAS_OBS_ALERTS: &str = "obs_alerts";
/// Standard logical alias for local desktop monitor playback.
pub const AUDIO_ALIAS_DESKTOP_MONITOR: &str = "desktop_monitor";

/// Policy applied when an OS-bound audio device is unplugged or unavailable (`R.03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MissingDevicePolicy {
    /// Silence playback rather than leaking private headset audio to speakers/OBS.
    #[default]
    Mute,
    /// Fall back to the operating system's default output device.
    FallbackDefault,
}

/// OS-specific binding for a logical audio alias (e.g. `vr_headset`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioAliasBinding {
    /// OS-specific hardware device identifier/name.
    pub device_id: String,
    /// Behavior when the bound device is unavailable.
    #[serde(default)]
    pub missing_device_policy: MissingDevicePolicy,
}

/// Enumerated OS audio output device metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    /// Stable device identifier / name returned by the OS audio backend.
    pub id: String,
    /// Human-readable display label.
    pub name: String,
    /// Whether this device is currently the OS default output.
    pub is_default: bool,
}

/// Priority class for bounded offline TTS scheduling (capacity `32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TtsPriority {
    /// Chat messages and standard rule-triggered TTS.
    #[default]
    Normal,
    /// Gifts and moderation alerts; preempts queued `Normal` items without interrupting in-flight `High`.
    High,
}

/// Discovered local Piper ONNX voice model under `./data/tts_models/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsVoiceInfo {
    /// Logical voice identifier (file stem, e.g. `es_MX-claude`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Relative or resolved path to the `.onnx` model file.
    pub model_path: String,
    /// Relative or resolved path to the `.onnx.json` metadata file.
    pub config_path: String,
    /// Output PCM sample rate in Hz (typically `22050`).
    pub sample_rate: u32,
}

/// Queued or currently playing TTS utterance snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsQueueItem {
    /// Unique utterance identifier.
    pub id: Uuid,
    /// Target logical audio alias (`vr_headset`, `obs_alerts`, `desktop_monitor`).
    pub alias: String,
    /// Piper voice model identifier.
    pub voice: String,
    /// Sanitized utterance text (capped at 240 chars).
    pub text: String,
    /// Scheduling priority (`Normal` or `High`).
    pub priority: TtsPriority,
}

/// Non-blocking snapshot of Audio routing and TTS queue state for `core.audio_tts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AudioTtsSnapshot {
    /// Currently enumerated OS output devices.
    pub devices: Vec<AudioDeviceInfo>,
    /// Active logical alias -> OS hardware binding map.
    pub aliases: BTreeMap<String, AudioAliasBinding>,
    /// Discovered local Piper voices in `./data/tts_models/`.
    pub voices: Vec<TtsVoiceInfo>,
    /// Default voice ID selected by the creator.
    pub default_voice: String,
    /// Whether TTS output is currently muted.
    pub muted: bool,
    /// Utterance currently synthesizing or playing, if any.
    pub in_flight: Option<TtsQueueItem>,
    /// Pending utterances in execution priority order.
    pub queued: Vec<TtsQueueItem>,
}
