//! Pure domain types for TTL Smart Companion.
//!
//! This crate intentionally has zero I/O, network, database, UI, or async runtime
//! dependencies so every headless backend crate and the UI shell share a single
//! canonical protocol surface.

pub mod commands;
pub mod crm;
pub mod events;
pub mod moderation;
pub mod panel;
pub mod replay;

pub use commands::{CoreCommand, SyntheticEventKind};
pub use crm::{
    ConnectionState, CrmAutoTagConfig, TagSource, ViewerProfile, ViewerQuery, ViewerSessionHistory,
    ViewerSortBy, ViewerSummary, ViewerTag,
};
pub use events::{
    AutoModDisposition, BattleStatus, BattleUpdateEvent, ChatEvent, CoreEvent, EventEnvelope,
    EventSource, FollowEvent, GiftEvent, GoalType, GoalUpdateEvent, HealthSeverity,
    HealthSubsystem, JoinEvent, LikeBatchEvent, ModerationActionEvent, ModerationActionKind,
    ModerationActorType, ModerationStatus, PollOption, PollStatus, PollUpdateEvent, ShareEvent,
    StorageMode, SystemHealthEvent, ViewerCountEvent, ViewerId, ViewerSnapshot,
};
pub use moderation::{
    AuthBackend, AuthSessionMode, AutoModConfig, AutoModMode, CircuitBreakerState,
    CustomCommandConfig, ModerationAuditEntry, OutboundAction,
};
pub use panel::{PanelId, PanelIdError};
pub use replay::{REPLAY_SCHEMA_VERSION, ReplayRecord, SessionHeaderRecord};
