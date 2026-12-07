//! Typed error definitions for `ttl-core`.

use std::path::PathBuf;

use thiserror::Error;
use ttl_storage::StorageError;

/// Result alias for `ttl-core` operations.
pub type CoreResult<T> = Result<T, CoreError>;

/// Errors returned by the microkernel, recorder, or replayer.
#[derive(Debug, Error)]
pub enum CoreError {
    /// Storage layer failure.
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),

    /// Filesystem I/O failure on a session file.
    #[error("session I/O error at '{path}': {source}")]
    Io {
        /// File path associated with the error.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },

    /// JSON serialization or deserialization error in `.jsonl` session files.
    #[error("session JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Recorded `.jsonl` session file is missing a valid Line 1 header.
    #[error("invalid replay file '{path}': {reason}")]
    InvalidReplayFile {
        /// Path to the malformed session file.
        path: PathBuf,
        /// Explanation of the format violation.
        reason: String,
    },

    /// Command channel is full or closed.
    #[error("core command channel unavailable")]
    CommandChannelClosed,
}
