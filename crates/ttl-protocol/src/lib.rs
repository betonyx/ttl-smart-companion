//! Pure domain types for TTL Smart Companion.
//!
//! This crate intentionally has zero I/O, network, database, UI, or async runtime
//! dependencies so every headless backend crate and the UI shell share a single
//! canonical protocol surface.

pub mod commands;
pub mod events;
pub mod panel;
pub mod replay;

pub use commands::{CoreCommand, SyntheticEventKind};
pub use events::{
    AutoModDisposition, BattleStatus, BattleUpdateEvent, ChatEvent, CoreEvent, EventEnvelope,
    EventSource, FollowEvent, GiftEvent, GoalType, GoalUpdateEvent, HealthSeverity,
    HealthSubsystem, JoinEvent, LikeBatchEvent, ModerationActionEvent, ModerationActionKind,
    ModerationActorType, ModerationStatus, PollOption, PollStatus, PollUpdateEvent, ShareEvent,
    StorageMode, SystemHealthEvent, ViewerCountEvent, ViewerId, ViewerSnapshot,
};
pub use panel::{PanelId, PanelIdError};
pub use replay::{REPLAY_SCHEMA_VERSION, ReplayRecord, SessionHeaderRecord};
