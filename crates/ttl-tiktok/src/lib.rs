//! Pure Rust read-only TikTok Live ingestion (`ttl-tiktok`).
//!
//! Depends strictly on `ttl-protocol` with zero database or UI dependencies.
//! Implements:
//! - Async WebSocket transport (`tokio-tungstenite`) + Protobuf decoder (`prost`)
//! - Pluggable [`SignatureProvider`] trait with HTTP and offline mock implementations
//! - Type-state [`IngestSession<ReadOnly>`] and SRS 4.4 connection lifecycle state machine
//! - Jittered exponential backoff (`1s` -> `2x` -> `60s` cap, `±20%` jitter)

pub mod backoff;
pub mod error;
pub mod proto;
pub mod session;
pub mod signer;

pub use backoff::{
    DEFAULT_HEALTHY_RESET, DEFAULT_INITIAL_BACKOFF, DEFAULT_MAX_BACKOFF, ExponentialBackoff,
    JITTER_FRACTION,
};
pub use error::{IngestError, SignerError};
pub use proto::{
    DecodedFrame, GiftInfo, PushFrame, PushHeader, RoomUserRank, UserAttributes, UserBadge,
    WebcastBattleMessage, WebcastChatMessage, WebcastCommon, WebcastGiftMessage,
    WebcastGoalUpdateMessage, WebcastLikeMessage, WebcastMemberMessage, WebcastMessage,
    WebcastPollMessage, WebcastPollOption, WebcastResponse, WebcastRoomUserSeqMessage,
    WebcastSocialMessage, WebcastUser, build_heartbeat_frame, decode_push_frame,
};
pub use session::{IngestConfig, IngestSession, ReadOnly};
pub use signer::{
    HttpSignatureProvider, MockSignatureProvider, SignatureProvider, SignedSessionParams,
    normalize_room_handle,
};
