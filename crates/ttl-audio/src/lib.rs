//! Headless cross-platform audio routing (`cpal` / `rodio`) and offline Piper
//! ONNX TTS engine for TTL Smart Companion.
//!
//! Depends strictly on `ttl-protocol` (zero database or UI dependencies).

pub mod engine;
pub mod error;
pub mod piper;
pub mod queue;
pub mod router;
pub mod sanitizer;

pub use engine::{AudioTtsEngine, AudioTtsHandle, HealthCallback};
pub use error::{AudioError, AudioResult};
pub use piper::{
    PiperAudioConfig, PiperOnnxSynthesizer, PiperVoiceConfig, SilentSynthesizer, SynthesizedAudio,
    TtsSynthesizer, scan_piper_voices,
};
pub use queue::{TTS_QUEUE_CAPACITY, TtsPriorityQueue};
pub use router::{
    AliasResolution, AudioBackend, CpalRodioBackend, MockAudioBackend, MockPlaybackRecord,
    resolve_audio_alias,
};
pub use sanitizer::{MAX_TTS_CHARS, MAX_TTS_DURATION_SECS, sanitize_tts_text};
