//! Inbound commands routed into `ttl-core` over the bounded command channel.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::audio::{AudioAliasBinding, TtsPriority};
use crate::automation::{AutomationRule, ContextProfileConfig};
use crate::crm::ViewerQuery;
use crate::events::{ModerationActionKind, ViewerId};
use crate::moderation::{AutoModConfig, CustomCommandConfig, TikTokSignerMode};
use crate::obs::ObsCommand;

/// Category of synthetic event to emit for offline verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyntheticEventKind {
    /// Sample viewer chat message.
    Chat,
    /// Sample settled gift combo.
    Gift,
    /// Sample new follower.
    Follow,
    /// Sample concurrent viewer count update.
    ViewerCount,
    /// Sample native live poll update.
    Poll,
    /// Sample native live goal progress update.
    Goal,
    /// Sample PK / Battle score update.
    Battle,
    /// Sample subsystem health notification.
    SystemHealth,
    /// Short realistic burst of mixed events.
    Burst,
}

/// Commands accepted by the `ttl-core` microkernel command router.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", content = "args", rename_all = "snake_case")]
pub enum CoreCommand {
    /// Connect read-only TikTok Live ingestion to `room_handle` (e.g. `@creator`).
    ConnectTikTok {
        /// Creator room handle (with or without leading `@`).
        room_handle: String,
    },
    /// Disconnect the active TikTok Live ingestion session.
    DisconnectTikTok,
    /// Update the configured HTTP `SignatureProvider` endpoint URL at runtime.
    UpdateSignerUrl {
        /// New signer endpoint URL.
        signer_url: String,
    },
    /// Update the configured TikTok connection mode (`DirectLocal`, `EulerStream`, `CustomSigner`)
    /// and signer endpoint URL at runtime.
    UpdateSignerSettings {
        /// Active TikTok signature/connection provider mode.
        mode: TikTokSignerMode,
        /// Signer endpoint URL (used by `EulerStream` and `CustomSigner` modes).
        signer_url: String,
    },
    /// Update persistent creator notes for a viewer in the CRM.
    UpdateViewerNotes {
        /// Immutable target viewer ID.
        user_id: ViewerId,
        /// Replacement custom notes text.
        notes: String,
    },
    /// Add a manual tag to a viewer in the CRM.
    AddViewerTag {
        /// Immutable target viewer ID.
        user_id: ViewerId,
        /// Manual tag label.
        tag: String,
    },
    /// Remove a tag from a viewer in the CRM.
    RemoveViewerTag {
        /// Immutable target viewer ID.
        user_id: ViewerId,
        /// Tag label to remove.
        tag: String,
    },
    /// Refresh the cached Viewer CRM query snapshot inside `ttl-core`.
    QueryViewers {
        /// Filter and sort parameters.
        query: ViewerQuery,
    },
    /// Emit one or more synthetic events onto the Event Bus.
    EmitSynthetic {
        /// Kind of synthetic event to emit.
        kind: SyntheticEventKind,
    },
    /// Begin streaming recorded events to `./data/sessions/<date>_<session_id>.jsonl`.
    StartRecording {
        /// Handle of the room being recorded (e.g. `@creator`).
        room_handle: String,
    },
    /// Stop and flush the active `.jsonl` session recording.
    StopRecording,
    /// Start replaying a recorded `.jsonl` session file at `1.0x..=5.0x` speed.
    StartReplay {
        /// Path to the `.jsonl` session file.
        file_path: String,
        /// Replay speed multiplier (clamped to `1.0..=5.0`).
        speed_multiplier: f32,
    },
    /// Cancel any in-progress offline session replay.
    StopReplay,
    /// Undo a previously recorded moderation action (marks audit entry undone and dispatches unmute if applicable).
    UndoModerationAction {
        /// UUIDv7 audit record identifier to undo.
        audit_id: Uuid,
    },
    /// Manually reset a tripped outbound Circuit Breaker back to `Closed`.
    ResetCircuitBreaker,
    /// Update the live AutoMod configuration (mode, blacklists, filters).
    UpdateAutoModConfig {
        /// Replacement AutoMod configuration.
        config: Box<AutoModConfig>,
    },
    /// Update the live user-defined custom commands list.
    UpdateCustomCommands {
        /// Replacement custom commands.
        commands: Vec<CustomCommandConfig>,
    },
    /// Toggle a viewer's local moderator whitelist status strictly by immutable `user_id`.
    SetLocalModWhitelist {
        /// Immutable target viewer ID.
        user_id: ViewerId,
        /// `true` to whitelist as local mod; `false` to remove.
        whitelisted: bool,
    },
    /// Send an outbound chat message from the creator UI (blocked in Read-Only mode or when Circuit Breaker is Open).
    SendChatMessage {
        /// Chat text to post.
        text: String,
    },
    /// Execute a manual moderation action from the creator UI (CRM / Audit panel).
    ManualModerationAction {
        /// Immutable target viewer ID.
        target_user_id: ViewerId,
        /// Action to execute (`Mute`, `Unmute`, `Ban`, `Clear`).
        action: ModerationActionKind,
        /// Optional duration in seconds for timed mutes.
        duration_sec: Option<u32>,
        /// Human-readable reason logged to the audit trail.
        reason: String,
    },
    /// Disable authenticated outbound actions and revert to Read-Only ingestion.
    DisableAuthenticatedSession,
    /// Rotate the local Browser Bridge authentication token and disconnect any stale extension client.
    RegenerateBridgeToken,
    /// Connect or reconnect to OBS Studio WebSocket v5 at `host:port` (password loaded securely via `ttl-storage`).
    ConnectObs {
        /// OBS WebSocket host (typically `127.0.0.1`).
        host: String,
        /// OBS WebSocket port (default `4455`).
        port: u16,
    },
    /// Disconnect from OBS Studio WebSocket v5.
    DisconnectObs,
    /// Dispatch a live control command to `ttl-obs` (scene switch, source visibility, mixer mute/volume, refresh).
    ObsControl {
        /// OBS control command payload.
        command: ObsCommand,
    },
    /// Update a logical audio alias binding in `os_bindings.<os>.toml` and the live router.
    UpdateAudioAlias {
        /// Logical alias name (`vr_headset`, `obs_alerts`, `desktop_monitor`).
        alias: String,
        /// New OS hardware device binding and missing-device policy.
        binding: AudioAliasBinding,
    },
    /// Re-enumerate OS audio output devices and local Piper voices.
    RefreshAudioDevices,
    /// Enqueue a manual or rule-triggered offline Piper TTS utterance.
    TtsSpeak {
        /// Logical audio alias.
        alias: String,
        /// Piper voice ID (empty uses default voice).
        voice: String,
        /// Utterance text (sanitized and capped at 240 chars).
        text: String,
        /// Queue priority (`Normal` or `High`).
        priority: TtsPriority,
    },
    /// Immediately skip the currently playing TTS utterance.
    TtsSkipCurrent,
    /// Immediately flush all pending TTS utterances (and stop current playback).
    TtsFlushQueue,
    /// Toggle global TTS mute state.
    TtsToggleMute,
    /// Set the default Piper TTS voice ID.
    TtsSetDefaultVoice {
        /// Piper voice ID.
        voice: String,
    },
    /// Play a local sound effect file relative to `./data/` on a logical audio alias.
    PlaySfx {
        /// Logical audio alias.
        alias: String,
        /// Relative path under `./data/`.
        file: String,
        /// Linear volume (`0.0..=1.0`).
        volume: f32,
    },
    /// Replace and persist the portable automation rules list in `./data/rules.toml`.
    SaveRules {
        /// Full replacement rule list.
        rules: Vec<AutomationRule>,
    },
    /// Enable or disable a single automation rule by ID.
    ToggleRule {
        /// Rule identifier.
        rule_id: String,
        /// Desired enabled state.
        enabled: bool,
    },
    /// Manually trigger a single automation rule with a synthetic test context.
    TestRule {
        /// Rule identifier to test.
        rule_id: String,
    },
    /// Manually switch the active Context-Aware Profile.
    SetActiveProfile {
        /// Target profile ID.
        profile_id: String,
    },
    /// Toggle the Manual Profile Lock (pauses automatic OS app / OBS scene switching).
    SetProfileManualLock {
        /// `true` to lock the current profile; `false` to resume automatic switching.
        locked: bool,
    },
    /// Update the configured Context-Aware Profile definitions.
    UpdateContextProfiles {
        /// Replacement profile list.
        profiles: Vec<ContextProfileConfig>,
    },
    /// Enable and start an out-of-process addon by ID.
    EnableAddon {
        /// Addon identifier from `manifest.json`.
        addon_id: String,
    },
    /// Disable and stop a running out-of-process addon by ID.
    DisableAddon {
        /// Addon identifier from `manifest.json`.
        addon_id: String,
    },
    /// Manually restart an addon (also resets `Faulted` crash state).
    RestartAddon {
        /// Addon identifier from `manifest.json`.
        addon_id: String,
    },
    /// Rescan `./data/addons/` for newly installed or updated addon manifests.
    RefreshAddons,
    /// Persist non-secret declarative settings for an addon and push `settings_updated` over IPC.
    UpdateAddonSettings {
        /// Addon identifier.
        addon_id: String,
        /// Updated JSON settings object.
        settings: serde_json::Value,
    },
    /// Request cooperative shutdown of the core microkernel.
    Shutdown,
}
