//! Typed error definitions for `ttl-overlay-host`.

use std::net::IpAddr;

use thiserror::Error;

/// Error returned by the External Overlay Host.
#[derive(Debug, Error)]
pub enum OverlayHostError {
    /// Refused to bind to a non-loopback IP address (SRS Section 5.4).
    #[error("non-loopback bind address '{0}' is forbidden; only 127.0.0.1 / ::1 is allowed")]
    NonLoopbackBindDenied(IpAddr),
    /// Failed binding the loopback TCP listener.
    #[error("failed to bind overlay host on {addr}: {source}")]
    BindFailed {
        /// Target socket address string.
        addr: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Invalid addon identifier rejected during overlay registration.
    #[error("invalid addon id '{0}' for overlay registration")]
    InvalidAddonId(String),
    /// Overlay directory does not exist or cannot be canonicalized.
    #[error("invalid overlay root directory '{path}': {source}")]
    InvalidOverlayRoot {
        /// Directory path.
        path: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// Convenience result alias for `ttl-overlay-host`.
pub type OverlayHostResult<T> = Result<T, OverlayHostError>;
