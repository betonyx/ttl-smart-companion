//! Typed error hierarchy for `ttl-tiktok` (ingest, Protobuf decoding, and Browser Bridge actions).

use thiserror::Error;

/// Errors encountered during TikTok Live ingestion or frame decoding.
#[derive(Debug, Error)]
pub enum IngestError {
    /// Target room handle is syntactically invalid or empty.
    #[error("invalid TikTok room handle '{0}'")]
    InvalidHandle(String),
    /// WebSocket transport or stream I/O failure.
    #[error("WebSocket transport error: {0}")]
    WebSocket(String),
    /// Failed to decompress a gzip-encoded PushFrame payload.
    #[error("gzip decompression failed: {0}")]
    Decompress(#[from] std::io::Error),
    /// Failed to decode a Protobuf message.
    #[error("protobuf decode error: {0}")]
    Protobuf(#[from] prost::DecodeError),
}

impl IngestError {
    /// Returns a machine-readable diagnostic code for `SystemHealthEvent`.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidHandle(_) => "TIKTOK_INVALID_HANDLE",
            Self::WebSocket(_) => "TIKTOK_WS_ERROR",
            Self::Decompress(_) => "TIKTOK_DECOMPRESS_ERROR",
            Self::Protobuf(_) => "TIKTOK_PROTOBUF_ERROR",
        }
    }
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
    /// Outbound request timed out waiting for confirmation from the Browser Bridge.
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
    /// Generic transport or Live Center DOM failure.
    #[error("outbound transport error: {0}")]
    Transport(String),
}
