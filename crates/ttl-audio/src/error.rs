//! Typed error definitions for `ttl-audio`.

use std::path::PathBuf;

use thiserror::Error;

/// Result alias for `ttl-audio` operations.
pub type AudioResult<T> = Result<T, AudioError>;

/// Errors produced by audio device routing, SFX decoding, and offline Piper TTS.
#[derive(Debug, Error)]
pub enum AudioError {
    /// OS audio host or output stream failed.
    #[error("audio device error: {0}")]
    Device(String),

    /// Requested SFX or Piper voice model file could not be read.
    #[error("audio I/O error at '{path}': {source}")]
    Io {
        /// File path involved.
        path: PathBuf,
        /// Underlying OS I/O error.
        source: std::io::Error,
    },

    /// Failed to decode an audio file (OGG/WAV/MP3/FLAC).
    #[error("audio decode error: {0}")]
    Decode(String),

    /// Offline Piper TTS model metadata or synthesis failed.
    #[error("TTS synthesis error: {0}")]
    Synthesis(String),
}
