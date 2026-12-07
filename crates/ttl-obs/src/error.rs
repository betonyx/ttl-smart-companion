//! Typed error definitions for `ttl-obs`.

use thiserror::Error;

/// Result alias for `ttl-obs` operations.
pub type ObsResult<T> = Result<T, ObsError>;

/// Errors produced by the `obs-websocket` v5 client and protocol codec.
#[derive(Debug, Error)]
pub enum ObsError {
    /// Failed to establish a WebSocket transport connection to OBS.
    #[error("OBS WebSocket connection error: {0}")]
    Transport(String),

    /// OBS rejected the WebSocket authentication handshake.
    #[error("OBS authentication failed: {0}")]
    AuthFailed(String),

    /// Received malformed or unexpected `obs-websocket` v5 framing.
    #[error("OBS protocol error: {0}")]
    Protocol(String),

    /// OBS returned a failed `RequestResponse` status.
    #[error("OBS request '{request_type}' failed (code {code}): {comment}")]
    RequestFailed {
        /// OBS request type name.
        request_type: String,
        /// Numeric OBS request status code.
        code: u64,
        /// Optional diagnostic comment from OBS.
        comment: String,
    },

    /// Requested source name was not found in the cached scene item list.
    #[error("OBS source '{source_name}' not found in scene '{scene_name}'")]
    SourceNotFound {
        /// Scene name searched.
        scene_name: String,
        /// Missing source name.
        source_name: String,
    },
}
