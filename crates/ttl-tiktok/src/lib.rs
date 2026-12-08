//! TikTok Live ingestion (`PythonBridge`) and loopback Live Center Browser Bridge (`ttl-tiktok`).
//!
//! Depends strictly on `ttl-protocol` with zero database or UI dependencies.
//! Implements:
//! - Supervised read-only `PythonBridge` (`TikTokLive >= 7.0.0`) primary ingest
//! - Loopback WebSocket `BrowserBridgeServer` for zero-config Live Center outbound actions + DOM read failover
//! - Outbound `ActionDispatcher` with hard write cooldown, token-bucket rate limiter, and circuit breaker

pub mod actions;
pub mod backoff;
pub mod browser_bridge;
pub mod circuit_breaker;
pub mod error;
pub mod proto;
pub mod python_bridge;
pub mod rate_limiter;
pub mod session;

pub use actions::{
    ActionDispatcher, ActionTransport, DEFAULT_OUTBOUND_WRITE_COOLDOWN,
    MIN_OUTBOUND_WRITE_COOLDOWN, MockActionTransport, TIKTOK_ACTION_BLOCKED_CODE,
    TIKTOK_WRITE_RATE_LIMITED_CODE,
};
pub use backoff::{
    DEFAULT_HEALTHY_RESET, DEFAULT_INITIAL_BACKOFF, DEFAULT_MAX_BACKOFF, ExponentialBackoff,
    JITTER_FRACTION,
};
pub use browser_bridge::{
    BrowserBridgeHandle, BrowserBridgeServer, BrowserBridgeTransport, DomChatPayload,
};
pub use circuit_breaker::{
    BreakerPermit, CircuitBreaker, INITIAL_COOLDOWN, MAX_COOLDOWN, TRANSIENT_FAILURE_THRESHOLD,
    TRANSIENT_FAILURE_WINDOW, TripSignal,
};
pub use error::{ActionError, IngestError};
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
    normalize_room_handle, parse_bridge_ndjson_line, run_python_bridge_loop,
    translate_bridge_line_to_envelope,
};
pub use rate_limiter::{ActionClass, EnqueueOutcome, OutboundRateLimiter};
pub use session::{IngestConfig, IngestSession, ReadOnly};
