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
    /// Direct local TikTok connection was blocked by WAF, captcha, or HTTP 403/429.
    #[error(
        "TikTok blocked direct local connection (HTTP {status}): {reason}. \
         Sign in with a local sessionid in Settings, switch to EulerStream API, or use a custom signer."
    )]
    DirectBlocked {
        /// HTTP status code returned by TikTok (or 200 when WAF HTML/empty payload was returned).
        status: u16,
        /// Human-readable reason describing the block or challenge.
        reason: String,
    },
    /// Signer returned an unexpected non-2xx HTTP status (never masked as `RoomOffline`).
    #[error("signer HTTP {status} from {endpoint}: {snippet}")]
    HttpError {
        /// HTTP status code returned by the signer or room-resolution endpoint.
        status: u16,
        /// Redacted endpoint URL (API keys/tokens stripped).
        endpoint: String,
        /// Truncated diagnostic snippet from the response body.
        snippet: String,
    },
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
            Self::DirectBlocked { .. } => "TIKTOK_DIRECT_BLOCKED",
            Self::HttpError { .. } => "TIKTOK_SIGNER_HTTP_ERROR",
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

/// Errors returned by outbound TikTok actions (`ActionDispatcher` / `ActionTransport`).
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ActionError {
    /// Outbound action attempted while session is in Read-Only mode (`R.01`).
    #[error("outbound action rejected: session is in read-only mode")]
    ReadOnlyMode,
    /// Outbound circuit breaker is currently `Open` (`OUTBOUND_PAUSED`).
    #[error("outbound actions paused by circuit breaker: {reason}")]
    CircuitBreakerOpen {
        /// Reason the circuit breaker tripped.
        reason: String,
        /// `true` when manual user reset is required before resuming.
        manual_reset_required: bool,
    },
    /// TikTok returned HTTP 429 Too Many Requests.
    #[error("TikTok rate limit exceeded (HTTP 429)")]
    RateLimited429,
    /// TikTok returned a captcha or verification challenge.
    #[error("TikTok captcha or verification challenge encountered")]
    CaptchaChallenge,
    /// TikTok rejected session credentials (HTTP 401/403).
    #[error("TikTok session invalidated (HTTP {0})")]
    SessionInvalidated(u16),
    /// TikTok returned an HTTP 5xx server error.
    #[error("TikTok server error (HTTP {status}): {detail}")]
    ServerError {
        /// HTTP status code.
        status: u16,
        /// Short diagnostic detail.
        detail: String,
    },
    /// Outbound HTTP request timed out.
    #[error("TikTok outbound request timed out")]
    Timeout,
    /// Hard outbound write cooldown rejected an excess burst (`TIKTOK_WRITE_RATE_LIMITED`).
    #[error("outbound write rate-limited; retry after {retry_after_ms} ms")]
    WriteRateLimited {
        /// Milliseconds remaining until the next write slot opens.
        retry_after_ms: u64,
    },
    /// Local rate-limiter queue dropped or rejected the action.
    #[error("outbound action dropped by rate limiter: {0}")]
    Dropped(String),
    /// Generic transport or request construction failure.
    #[error("outbound transport error: {0}")]
    Transport(String),
}
