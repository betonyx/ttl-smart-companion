//! Typed error hierarchy for `ttl-tiktok` (signer, transport, and Protobuf decoding).

use thiserror::Error;

/// Errors returned by a [`crate::SignatureProvider`] implementation.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SignerError {
    /// Target room handle is syntactically invalid or empty.
    #[error("invalid TikTok room handle '{0}'")]
    InvalidHandle(String),
    /// Target creator is currently offline or room was not found.
    #[error("room '{0}' is offline or could not be found")]
    RoomOffline(String),
    /// Signer rejected credentials or API key (HTTP 401/403).
    #[error("signer authentication failed: {0}")]
    AuthFailed(String),
    /// Signer endpoint URL is missing or malformed.
    #[error("invalid signer endpoint URL: {0}")]
    InvalidEndpoint(String),
    /// Transient timeout, network error, or HTTP 5xx response (retryable).
    #[error("transient signer failure: {0}")]
    Transient(String),
    /// Signer returned a payload that could not be parsed into WebSocket parameters.
    #[error("malformed signer response: {0}")]
    MalformedResponse(String),
}

impl SignerError {
    /// Returns `true` if this error is transient and should trigger jittered reconnect backoff.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Transient(_))
    }

    /// Returns a machine-readable diagnostic code for `SystemHealthEvent`.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidHandle(_) => "TIKTOK_INVALID_HANDLE",
            Self::RoomOffline(_) => "TIKTOK_ROOM_OFFLINE",
            Self::AuthFailed(_) => "TIKTOK_SIGNER_AUTH_FAILED",
            Self::InvalidEndpoint(_) => "TIKTOK_SIGNER_INVALID_ENDPOINT",
            Self::Transient(_) => "TIKTOK_SIGNER_TRANSIENT",
            Self::MalformedResponse(_) => "TIKTOK_SIGNER_MALFORMED",
        }
    }
}

/// Errors encountered during WebSocket transport or Protobuf frame decoding.
#[derive(Debug, Error)]
pub enum IngestError {
    /// Signer failed while obtaining signed WebSocket parameters.
    #[error(transparent)]
    Signer(#[from] SignerError),
    /// WebSocket handshake or stream I/O failure.
    #[error("WebSocket transport error: {0}")]
    WebSocket(String),
    /// Failed to decompress a gzip-encoded PushFrame payload.
    #[error("gzip decompression failed: {0}")]
    Decompress(#[from] std::io::Error),
    /// Failed to decode a Protobuf message.
    #[error("protobuf decode error: {0}")]
    Protobuf(#[from] prost::DecodeError),
}
