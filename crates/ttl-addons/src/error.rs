//! Typed error definitions for `ttl-addons`.

use std::path::PathBuf;

use thiserror::Error;

/// Error returned by the out-of-process Addon Platform.
#[derive(Debug, Error)]
pub enum AddonError {
    /// Filesystem I/O error.
    #[error("addon I/O error at '{path}': {source}")]
    Io {
        /// File or directory path involved.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Failed parsing `manifest.json` or `settings.json`.
    #[error("failed parsing JSON at '{path}': {source}")]
    Json {
        /// File path involved.
        path: PathBuf,
        /// Underlying serde error.
        #[source]
        source: serde_json::Error,
    },
    /// Manifest failed schema or security validation.
    #[error("invalid addon manifest '{addon_id}': {reason}")]
    InvalidManifest {
        /// Addon identifier or directory name.
        addon_id: String,
        /// Validation failure explanation.
        reason: String,
    },
    /// Failed binding the local loopback IPC WebSocket listener.
    #[error("failed binding addon IPC server on loopback: {0}")]
    IpcBindFailed(#[source] std::io::Error),
    /// Target addon was not found in the discovered registry.
    #[error("addon '{0}' not found")]
    AddonNotFound(String),
}

/// Convenience result alias for `ttl-addons`.
pub type AddonResult<T> = Result<T, AddonError>;
