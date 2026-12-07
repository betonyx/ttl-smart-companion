//! Typed panel identifiers for the dynamic dock registry and portable layouts.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Error returned when parsing an invalid [`PanelId`] string.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PanelIdError {
    /// The string did not match `core.<name>` or `addon.<addon_id>.<surface>`.
    #[error("invalid panel id '{0}': expected 'core.<name>' or 'addon.<addon_id>.<surface>'")]
    InvalidFormat(String),
}

/// Typed identifier for any Core or Addon UI panel in the dock tree.
///
/// Serializes as its canonical dot-separated string (e.g. `"core.chat_feed"` or
/// `"addon.vrchat-osc.settings"`) so portable layout files remain human-readable
/// and preserve tombstones for uninstalled or disabled addons.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PanelId {
    /// Built-in Core panel (`core.<name>`).
    Core(String),
    /// Out-of-process addon panel (`addon.<addon_id>.<surface>`).
    Addon {
        /// Addon identifier from `manifest.json`.
        addon_id: String,
        /// Panel surface name (e.g. `settings`, `status`).
        surface: String,
    },
}

impl PanelId {
    /// Core live/replayed/synthetic chat & event feed panel.
    pub const CORE_CHAT_FEED: &'static str = "core.chat_feed";
    /// Core live gifts, leaderboard, polls, goals, and PK/Battle panel.
    pub const CORE_GIFTS_GOALS: &'static str = "core.gifts_goals";
    /// Core searchable Viewer CRM and profile inspector panel.
    pub const CORE_VIEWER_CRM: &'static str = "core.viewer_crm";
    /// Core moderation audit log, AutoMod settings, and circuit breaker control panel.
    pub const CORE_MOD_AUDIT: &'static str = "core.mod_audit";
    /// Core OBS Studio live telemetry, scene switcher, source toggles, and audio mixer panel.
    pub const CORE_OBS_CONTROL: &'static str = "core.obs_control";
    /// Core logical audio alias bindings and offline Piper TTS queue/control panel.
    pub const CORE_AUDIO_TTS: &'static str = "core.audio_tts";
    /// Core Stage 6 automation rule editor and execution inspector panel.
    pub const CORE_RULE_ENGINE: &'static str = "core.rule_engine";
    /// Core synthetic emitter and `.jsonl` session recorder/replayer panel.
    pub const CORE_SESSION_REPLAY: &'static str = "core.session_replay";
    /// Core out-of-process Addon Manager panel.
    pub const CORE_ADDON_MANAGER: &'static str = "core.addon_manager";
    /// Core storage diagnostics and `SystemHealth` monitor panel.
    pub const CORE_SYSTEM_HEALTH: &'static str = "core.system_health";

    /// Constructs a Core panel identifier (e.g. `PanelId::core("chat_feed")`).
    #[must_use]
    pub fn core(name: impl Into<String>) -> Self {
        Self::Core(name.into())
    }

    /// Constructs an Addon panel identifier.
    #[must_use]
    pub fn addon(addon_id: impl Into<String>, surface: impl Into<String>) -> Self {
        Self::Addon {
            addon_id: addon_id.into(),
            surface: surface.into(),
        }
    }

    /// Returns `true` if this panel belongs to an external addon.
    #[must_use]
    pub const fn is_addon(&self) -> bool {
        matches!(self, Self::Addon { .. })
    }

    /// Returns the canonical dot-separated string representation.
    #[must_use]
    pub fn as_canonical(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for PanelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(name) => write!(f, "core.{name}"),
            Self::Addon { addon_id, surface } => write!(f, "addon.{addon_id}.{surface}"),
        }
    }
}

impl FromStr for PanelId {
    type Err = PanelIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some(name) = s.strip_prefix("core.") {
            if !name.is_empty() && !name.contains('.') {
                return Ok(Self::Core(name.to_owned()));
            }
        } else if let Some(rest) = s.strip_prefix("addon.")
            && let Some((addon_id, surface)) = rest.split_once('.')
            && !addon_id.is_empty()
            && !surface.is_empty()
            && !surface.contains('.')
        {
            return Ok(Self::Addon {
                addon_id: addon_id.to_owned(),
                surface: surface.to_owned(),
            });
        }

        Err(PanelIdError::InvalidFormat(s.to_owned()))
    }
}

impl Serialize for PanelId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for PanelId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        PanelId::from_str(&raw).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_id_roundtrips_core_and_addon() {
        let core = PanelId::core("chat_feed");
        let core_json = serde_json::to_string(&core).unwrap();
        assert_eq!(core_json, "\"core.chat_feed\"");
        assert_eq!(serde_json::from_str::<PanelId>(&core_json).unwrap(), core);

        let addon = PanelId::addon("vrchat-osc", "settings");
        let addon_json = serde_json::to_string(&addon).unwrap();
        assert_eq!(addon_json, "\"addon.vrchat-osc.settings\"");
        assert_eq!(serde_json::from_str::<PanelId>(&addon_json).unwrap(), addon);
    }

    #[test]
    fn panel_id_rejects_malformed_strings() {
        assert!(PanelId::from_str("invalid").is_err());
        assert!(PanelId::from_str("core.").is_err());
        assert!(PanelId::from_str("addon.only_one").is_err());
    }
}
