//! Pure domain types for TTL Smart Companion.
//!
//! This crate intentionally has zero I/O, network, database, UI, or async runtime
//! dependencies so every headless backend crate and the UI shell share a single
//! canonical protocol surface.

pub mod addons;
pub mod audio;
pub mod automation;
pub mod bridge;
pub mod commands;
pub mod crm;
pub mod events;
pub mod moderation;
pub mod obs;
pub mod panel;
pub mod replay;

pub use addons::{
    ADDON_MANIFEST_SCHEMA_VERSION, AddonCapability, AddonEntryCommand, AddonLocaleSpec,
    AddonManifest, AddonOverlaySpec, AddonSettingField, AddonSettingType, AddonState,
    AddonStatusSnapshot, AddonToCoreMessage, CoreToAddonMessage, DEFAULT_OVERLAY_PORT,
    IPC_PROTOCOL_VERSION, IpcErrorPayload, OverlayHealthResponse, OverlayRegistryEntry,
    OverlaySessionSource, RegisteredLocaleCatalog,
};

pub use audio::{
    AUDIO_ALIAS_DESKTOP_MONITOR, AUDIO_ALIAS_OBS_ALERTS, AUDIO_ALIAS_VR_HEADSET,
    AudioAliasBinding, AudioDeviceInfo, AudioTtsSnapshot, MissingDevicePolicy, TtsPriority,
    TtsQueueItem, TtsVoiceInfo,
};
pub use automation::{
    AutomationRule, ConditionOp, ContextProfileConfig, ProfileStateSnapshot, RuleAction,
    RuleCondition, RuleCooldown, RuleExecutionRecord, RuleExecutionStatus, RuleTrigger, RulesFile,
    default_context_profiles,
};
pub use bridge::{
    BROWSER_BRIDGE_WS_PATH, BridgeClientMessage, BridgeModActionKind, BridgeServerMessage,
    BrowserBridgeStatus, DEFAULT_BROWSER_BRIDGE_PORT,
};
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
    CustomCommandConfig, ModerationAuditEntry, ModerationConfig, OutboundAction,
    TikTokMuteDuration,
};
pub use obs::{
    DEFAULT_OBS_HOST, DEFAULT_OBS_PORT, ObsAudioInput, ObsCommand, ObsConnectionState,
    ObsSceneItem, ObsStateSnapshot, ObsTelemetry,
};
pub use panel::{PanelId, PanelIdError};
pub use replay::{REPLAY_SCHEMA_VERSION, ReplayRecord, SessionHeaderRecord};
