//! Out-of-process Addon Platform, Manifest schema, IPC wire protocol, and
//! External Overlay Host domain types (SRS Sections 5.4 and 5.5).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::events::EventEnvelope;

/// Current version of the `manifest.json` schema.
pub const ADDON_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Current version of the JSON IPC wire protocol (`"v": 1`).
pub const IPC_PROTOCOL_VERSION: u32 = 1;

/// Default loopback port for the External Overlay Host (`127.0.0.1:17845`).
pub const DEFAULT_OVERLAY_PORT: u16 = 17845;

/// Least-privilege capability flags granted to out-of-process addons (SRS 5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AddonCapability {
    /// Subscribe to normalized `CoreEvent` streams.
    #[serde(rename = "events:read")]
    EventsRead,
    /// Request outbound TikTok chat messages through Core's Rate Limiter & Circuit Breaker.
    #[serde(rename = "chat:send")]
    ChatSend,
    /// Request OBS scene, source, or mixer actions through `ttl-obs`.
    #[serde(rename = "obs:control")]
    ObsControl,
    /// Request SFX playback or Piper TTS synthesis via logical audio aliases.
    #[serde(rename = "audio:play")]
    AudioPlay,
    /// Register static overlay bundles under `/overlays/<addon-id>/` in `ttl-overlay-host`.
    #[serde(rename = "overlay:register")]
    OverlayRegister,
    /// Register runtime UI translation catalogs (`*.json`) in `ttl-app`.
    #[serde(rename = "locale:register")]
    LocaleRegister,
    /// Read viewer CRM snapshots and write namespaced keys in `viewer_addon_metadata`.
    #[serde(rename = "crm:meta_write")]
    CrmMetaWrite,
}

impl AddonCapability {
    /// Canonical colon-delimited string representation matching `manifest.json`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EventsRead => "events:read",
            Self::ChatSend => "chat:send",
            Self::ObsControl => "obs:control",
            Self::AudioPlay => "audio:play",
            Self::OverlayRegister => "overlay:register",
            Self::LocaleRegister => "locale:register",
            Self::CrmMetaWrite => "crm:meta_write",
        }
    }
}

impl fmt::Display for AddonCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AddonCapability {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "events:read" => Ok(Self::EventsRead),
            "chat:send" => Ok(Self::ChatSend),
            "obs:control" => Ok(Self::ObsControl),
            "audio:play" => Ok(Self::AudioPlay),
            "overlay:register" => Ok(Self::OverlayRegister),
            "locale:register" => Ok(Self::LocaleRegister),
            "crm:meta_write" => Ok(Self::CrmMetaWrite),
            other => Err(format!("unknown addon capability '{other}'")),
        }
    }
}

/// Per-OS executable command vector in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AddonEntryCommand {
    /// Command and arguments on Windows (e.g. `["vrchat-osc.exe"]`).
    pub windows: Vec<String>,
    /// Command and arguments on Linux (e.g. `["./vrchat-osc"]`).
    pub linux: Vec<String>,
}

impl AddonEntryCommand {
    /// Returns the command vector for the currently compiled target OS.
    #[must_use]
    pub fn for_current_os(&self) -> &[String] {
        #[cfg(target_os = "windows")]
        {
            &self.windows
        }
        #[cfg(not(target_os = "windows"))]
        {
            &self.linux
        }
    }
}

/// Declarative UI control type supported by `addon.<id>.settings` (SRS 5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddonSettingType {
    /// Single-line text input.
    String,
    /// Integer numeric input.
    Int,
    /// Floating-point numeric input.
    Float,
    /// Bounded numeric slider.
    Slider,
    /// Boolean checkbox/toggle.
    Toggle,
    /// Fixed option dropdown (`options` list).
    Select,
    /// Masked secret stored via OS `keyring` / encrypted vault (never plaintext).
    Secret,
    /// Dropdown populated dynamically from Core's logical audio aliases.
    AudioAlias,
}

/// Single declarative setting field declared in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddonSettingField {
    /// Unique setting key within the addon.
    pub key: String,
    /// Declarative UI control type.
    #[serde(rename = "type")]
    pub field_type: AddonSettingType,
    /// Human-readable control label.
    pub label: String,
    /// Optional tooltip / helper description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional default value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
    /// Optional minimum value for `int`, `float`, or `slider`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    /// Optional maximum value for `int`, `float`, or `slider`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// Optional step size for `slider`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    /// Allowed choices for `select`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

/// Overlay asset bundle declared in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonOverlaySpec {
    /// Overlay identifier (e.g. `main`, `leaderboard`).
    pub id: String,
    /// Relative entry path inside `./data/addons/<addon-id>/overlays/` (e.g. `index.html`).
    pub path: String,
    /// Optional human-readable display name.
    #[serde(default)]
    pub label: String,
}

/// Locale translation catalog declared in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonLocaleSpec {
    /// BCP-47 locale tag (e.g. `ja-JP`, `zh-CN`).
    pub locale: String,
    /// Relative path inside `./data/addons/<addon-id>/locales/` (e.g. `ja-JP.json`).
    pub path: String,
}

/// Parsed and validated `./data/addons/<addon-id>/manifest.json` (SRS 5.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddonManifest {
    /// Schema version (must equal [`ADDON_MANIFEST_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Stable addon identifier matching its folder name (e.g. `vrchat-osc`).
    pub id: String,
    /// Human-readable addon name.
    pub name: String,
    /// Semantic version string.
    pub version: String,
    /// SPDX license identifier (e.g. `MIT`).
    #[serde(default)]
    pub license: String,
    /// Concise description displayed in `core.addon_manager`.
    #[serde(default)]
    pub description: String,
    /// Per-OS command vector used to spawn the addon process.
    #[serde(default)]
    pub entry_command: AddonEntryCommand,
    /// Requested least-privilege capability flags.
    #[serde(default)]
    pub capabilities: Vec<AddonCapability>,
    /// Default canonical `CoreEvent` variant names to subscribe on startup.
    #[serde(default)]
    pub default_subscriptions: Vec<String>,
    /// Declared static overlay bundles (requires `overlay:register`).
    #[serde(default)]
    pub overlays: Vec<AddonOverlaySpec>,
    /// Declared UI translation catalogs (requires `locale:register`).
    #[serde(default)]
    pub locales: Vec<AddonLocaleSpec>,
    /// Declarative settings rendered natively in `addon.<id>.settings`.
    #[serde(default)]
    pub settings_schema: Vec<AddonSettingField>,
}

/// Lifecycle state of a supervised out-of-process addon (SRS 5.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AddonState {
    /// Disabled or cleanly shut down.
    #[default]
    Stopped,
    /// Spawning child OS process.
    Starting,
    /// Waiting for authenticated `hello` handshake within `10s`.
    Handshaking,
    /// Connected, authenticated, and passing heartbeats.
    Running,
    /// Crashed or timed out; waiting for exponential backoff (`1s..16s`).
    Restarting,
    /// Exceeded `5` crashes in `5 min` or failed to spawn; requires manual restart.
    Faulted,
}

impl AddonState {
    /// Canonical human-readable status label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Handshaking => "handshaking",
            Self::Running => "running",
            Self::Restarting => "restarting",
            Self::Faulted => "faulted",
        }
    }
}

/// Non-blocking snapshot of a discovered addon for `core.addon_manager` and
/// declarative `addon.<id>.settings` rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddonStatusSnapshot {
    /// Addon identifier from `manifest.json`.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Semantic version.
    pub version: String,
    /// Description text.
    pub description: String,
    /// Whether the addon is currently enabled by user/profile.
    pub enabled: bool,
    /// Current Supervisor state machine state.
    pub state: AddonState,
    /// Capabilities granted to this addon.
    pub granted_capabilities: Vec<AddonCapability>,
    /// Number of crashes recorded in the rolling 5-minute fault window.
    pub crash_count_in_window: u32,
    /// Most recent error or fault reason, if any.
    pub last_error: Option<String>,
    /// Full local OBS Browser Source URLs registered by this addon.
    pub overlay_urls: Vec<String>,
    /// Locale tags registered by this addon.
    pub registered_locales: Vec<String>,
    /// Declarative settings schema from `manifest.json`.
    pub settings_schema: Vec<AddonSettingField>,
    /// Current non-secret setting values (secret fields are omitted and stored in keyring/vault).
    pub current_settings: BTreeMap<String, serde_json::Value>,
}

/// Active session source reported by `ttl-overlay-host` `GET /health` (SRS 5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OverlaySessionSource {
    /// Active live TikTok stream.
    Live,
    /// Offline `.jsonl` Session Replay (`1x–5x`).
    Replay,
    /// No active live stream or replay.
    #[default]
    Idle,
}

/// Entry in the External Overlay Host's active overlay registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayRegistryEntry {
    /// Owning addon identifier.
    pub addon_id: String,
    /// Overlay identifier / label.
    pub name: String,
    /// URL path under `/overlays/<addon-id>/...`.
    pub url_path: String,
    /// Full loopback URL for pasting into OBS Browser Source.
    pub full_url: String,
}

/// JSON payload returned by `GET /health` on `ttl-overlay-host` (SRS 5.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayHealthResponse {
    /// Always `"ok"` when healthy.
    pub status: String,
    /// Bound loopback port.
    pub port: u16,
    /// Active session source (`live`, `replay`, or `idle`).
    pub session_source: OverlaySessionSource,
    /// Built-in Core overlay URL (`http://127.0.0.1:<port>/overlays/core/index.html`).
    pub core_overlay_url: String,
    /// Registered addon overlays.
    pub overlays: Vec<OverlayRegistryEntry>,
}

/// Structured error payload inside [`CoreToAddonMessage::ActionResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcErrorPayload {
    /// Machine-readable error code (e.g. `CAPABILITY_DENIED`, `INVALID_PARAMS`, `RATE_LIMITED`).
    pub code: String,
    /// Human-readable diagnostic message.
    pub message: String,
}

/// Wire envelope sent from an out-of-process addon to `ttl-addons` over local WS IPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AddonToCoreMessage {
    /// Initial authentication handshake (must arrive within `10s` of spawn).
    Hello {
        /// Wire protocol version (`1`).
        v: u32,
        /// Addon identifier matching `TTL_ADDON_ID`.
        addon_id: String,
        /// Ephemeral per-session 256-bit secret matching `TTL_IPC_TOKEN`.
        token: String,
        /// Requested wire encoding (`"json"`).
        #[serde(default = "default_protocol_json")]
        protocol: String,
    },
    /// Subscribe to a filtered set of canonical `CoreEvent` variant names.
    SubscribeEvents {
        /// Wire protocol version (`1`).
        v: u32,
        /// Canonical event names (`"Chat"`, `"Gift"`, `"Follow"`, etc.).
        events: Vec<String>,
    },
    /// Capability-gated action request into Core subsystems.
    ActionRequest {
        /// Wire protocol version (`1`).
        v: u32,
        /// Client-generated correlation ID echoed in `action_response`.
        req_id: String,
        /// Capability required to execute this action.
        capability: AddonCapability,
        /// Subsystem action name (e.g. `play_sfx`, `send_chat`, `set_scene`, `meta_set`).
        action: String,
        /// Action-specific JSON parameters.
        #[serde(default)]
        params: serde_json::Value,
    },
    /// Response to Core's `heartbeat_ping`.
    HeartbeatPong {
        /// Wire protocol version (`1`).
        v: u32,
        /// Echoed millisecond timestamp.
        ts_ms: i64,
    },
}

fn default_protocol_json() -> String {
    "json".to_owned()
}

/// Wire envelope sent from `ttl-addons` to an out-of-process addon over local WS IPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CoreToAddonMessage {
    /// Successful handshake acknowledgement.
    HelloAck {
        /// Wire protocol version (`1`).
        v: u32,
        /// Active Core session UUID.
        session_id: Uuid,
        /// Capabilities granted to this addon.
        granted_capabilities: Vec<AddonCapability>,
        /// Initial addon settings object.
        settings: serde_json::Value,
    },
    /// Filtered `EventEnvelope` pushed from the Core Event Bus.
    EventPush {
        /// Wire protocol version (`1`).
        v: u32,
        /// Canonical event envelope (boxed to keep enum size compact).
        envelope: Box<EventEnvelope>,
    },
    /// Response to an addon's `action_request`.
    ActionResponse {
        /// Wire protocol version (`1`).
        v: u32,
        /// Echoed correlation ID.
        req_id: String,
        /// `true` on success; `false` on error or capability denial.
        ok: bool,
        /// Optional result payload.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
        /// Optional error payload when `ok == false`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<IpcErrorPayload>,
    },
    /// Live declarative settings update pushed from `ttl-app`.
    SettingsUpdated {
        /// Wire protocol version (`1`).
        v: u32,
        /// Updated settings JSON object.
        settings: serde_json::Value,
    },
    /// Stage 6 Automation Rule `addon_dispatch` invocation pushed to the target addon.
    RuleDispatch {
        /// Wire protocol version (`1`).
        v: u32,
        /// Automation rule ID that triggered this dispatch.
        rule_id: String,
        /// Target action name from `rules.toml`.
        action: String,
        /// Action parameters from `rules.toml`.
        params: serde_json::Value,
    },
    /// Periodic liveness probe (`5s` interval; `15s` missed-pong timeout).
    HeartbeatPing {
        /// Wire protocol version (`1`).
        v: u32,
        /// UTC millisecond timestamp.
        ts_ms: i64,
    },
}

/// Runtime locale catalog registered by an addon holding `locale:register`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredLocaleCatalog {
    /// Owning addon ID.
    pub addon_id: String,
    /// BCP-47 locale tag (e.g. `ja-JP`).
    pub locale: String,
    /// Key-value translation entries.
    pub entries: BTreeMap<String, String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addon_capabilities_roundtrip_exact_srs_strings() {
        let caps = [
            (AddonCapability::EventsRead, "\"events:read\""),
            (AddonCapability::ChatSend, "\"chat:send\""),
            (AddonCapability::ObsControl, "\"obs:control\""),
            (AddonCapability::AudioPlay, "\"audio:play\""),
            (AddonCapability::OverlayRegister, "\"overlay:register\""),
            (AddonCapability::LocaleRegister, "\"locale:register\""),
            (AddonCapability::CrmMetaWrite, "\"crm:meta_write\""),
        ];
        for (cap, expected) in caps {
            let json = serde_json::to_string(&cap).unwrap();
            assert_eq!(json, expected);
            let parsed: AddonCapability = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, cap);
        }
    }

    #[test]
    fn ipc_wire_envelopes_roundtrip_json() {
        let hello = AddonToCoreMessage::Hello {
            v: IPC_PROTOCOL_VERSION,
            addon_id: "vrchat-osc".to_owned(),
            token: "deadbeef".to_owned(),
            protocol: "json".to_owned(),
        };
        let encoded = serde_json::to_string(&hello).unwrap();
        assert!(encoded.contains("\"type\":\"hello\""));
        let decoded: AddonToCoreMessage = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, hello);

        let denied = CoreToAddonMessage::ActionResponse {
            v: IPC_PROTOCOL_VERSION,
            req_id: "req-1".to_owned(),
            ok: false,
            data: None,
            error: Some(IpcErrorPayload {
                code: "CAPABILITY_DENIED".to_owned(),
                message: "Missing audio:play".to_owned(),
            }),
        };
        let denied_json = serde_json::to_string(&denied).unwrap();
        assert!(denied_json.contains("\"CAPABILITY_DENIED\""));
        let decoded_denied: CoreToAddonMessage = serde_json::from_str(&denied_json).unwrap();
        assert_eq!(decoded_denied, denied);
    }
}
