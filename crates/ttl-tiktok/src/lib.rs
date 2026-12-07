//! Pure Rust read-only TikTok Live ingestion (`ttl-tiktok`).
//!
//! Depends strictly on `ttl-protocol` with zero database or UI dependencies.
//! Implements:
//! - Async WebSocket transport (`tokio-tungstenite`) + Protobuf decoder (`prost`)
//! - Pluggable [`SignatureProvider`] trait with HTTP and offline mock implementations
//! - Type-state [`IngestSession<ReadOnly>`] and SRS 4.4 connection lifecycle state machine
//! - Jittered exponential backoff (`1s` -> `2x` -> `60s` cap, `±20%` jitter)

pub mod actions;
pub mod backoff;
pub mod browser_bridge;
pub mod circuit_breaker;
pub mod error;
pub mod proto;
pub mod python_bridge;
pub mod rate_limiter;
pub mod session;
pub mod signer;

pub use actions::{
    ActionDispatcher, ActionTransport, AuthSessionCookies, DEFAULT_OUTBOUND_WRITE_COOLDOWN,
    HttpActionTransport, MIN_OUTBOUND_WRITE_COOLDOWN, MockActionTransport,
    TIKTOK_ACTION_BLOCKED_CODE, TIKTOK_WRITE_RATE_LIMITED_CODE,
};
pub use backoff::{
    DEFAULT_HEALTHY_RESET, DEFAULT_INITIAL_BACKOFF, DEFAULT_MAX_BACKOFF, ExponentialBackoff,
    JITTER_FRACTION,
};
pub use browser_bridge::{BrowserBridgeHandle, BrowserBridgeServer, BrowserBridgeTransport};
pub use circuit_breaker::{
    BreakerPermit, CircuitBreaker, INITIAL_COOLDOWN, MAX_COOLDOWN, TRANSIENT_FAILURE_THRESHOLD,
    TRANSIENT_FAILURE_WINDOW, TripSignal,
};
pub use error::{ActionError, IngestError, SignerError};
pub use proto::{
    DecodedFrame, GiftInfo, PushFrame, PushHeader, RoomUserRank, UserAttributes, UserBadge,
    WebcastBattleMessage, WebcastChatMessage, WebcastCommon, WebcastGiftMessage,
    WebcastGoalUpdateMessage, WebcastLikeMessage, WebcastMemberMessage, WebcastMessage,
    WebcastPollMessage, WebcastPollOption, WebcastResponse, WebcastRoomUserSeqMessage,
    WebcastSocialMessage, WebcastUser, build_heartbeat_frame, decode_push_frame,
};
pub use python_bridge::{
    BridgeParseError, ENV_BRIDGE_API_KEY, ENV_BRIDGE_USERNAME, MAX_BRIDGE_LINE_BYTES,
    PYTHON_BRIDGE_MISSING_DEPS_CODE, ParsedBridgeLine, PythonBridgeConfig,
    TIKTOK_DEVICE_BLOCKED_CODE, device_blocked_backoff, is_device_blocked_status,
    parse_bridge_ndjson_line, run_python_bridge_loop, translate_bridge_line_to_envelope,
};
pub use rate_limiter::{ActionClass, EnqueueOutcome, OutboundRateLimiter};
pub use session::{Authenticated, IngestConfig, IngestSession, ReadOnly};
pub use signer::{
    CustomSignerProvider, DEFAULT_EULERSTREAM_API_BASE, DirectLocalProvider, EulerStreamProvider,
    HttpSignatureProvider, MockSignatureProvider, SignatureProvider, SignedSessionParams,
    normalize_eulerstream_base_url, normalize_room_handle, redact_url_for_log,
};
