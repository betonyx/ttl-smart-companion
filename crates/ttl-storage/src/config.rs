//! Portable `config.toml` and OS-scoped `os_bindings.<os>.toml` persistence
//! with atomic write semantics (`write .tmp` -> `sync_all` -> `rename`).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
pub use ttl_protocol::{AudioAliasBinding, MissingDevicePolicy, TikTokSignerMode};
use ttl_protocol::{
    AUDIO_ALIAS_DESKTOP_MONITOR, AUDIO_ALIAS_OBS_ALERTS, AUDIO_ALIAS_VR_HEADSET, AuthBackend,
    AutoModConfig, ContextProfileConfig, CrmAutoTagConfig, CustomCommandConfig,
    DEFAULT_BROWSER_BRIDGE_PORT, DEFAULT_OBS_HOST, DEFAULT_OBS_PORT, default_context_profiles,
};

use crate::error::{StorageError, StorageResult};

/// Default EulerStream API base URL for TikTok Live WebSocket URL signing.
pub const DEFAULT_SIGNER_URL: &str = "https://api.eulerstream.com";

/// Portable application configuration stored at `./data/config.toml`.
///
/// Contains only OS-agnostic, non-sensitive settings safe to share across Windows and Linux.
/// Session credentials (`sessionid`, `tt-target-idc`), the signer API key, and the OBS WebSocket
/// password are NEVER stored here (`R.02`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Active UI locale tag (e.g. `en-US`, `es-MX`).
    pub locale: String,
    /// Name of the active portable dock layout in `./data/layouts/<name>.json`.
    pub active_layout: String,
    /// Loopback port reserved for the External Overlay Host (M5).
    pub overlay_port: u16,
    /// Loopback port for the local Browser Bridge WebSocket server (`127.0.0.1:<port>/bridge`).
    pub bridge_port: u16,
    /// TikTok Live connection / signature provider mode (`direct_local` default).
    pub signer_mode: TikTokSignerMode,
    /// Configurable HTTP signer endpoint URL (EulerStream API base or self-hosted signer).
    pub signer_url: String,
    /// Last entered TikTok Live room `@handle`.
    pub last_room_handle: String,
    /// Thresholds for automatic Viewer CRM tags (`Regular`, `VIP`, `Troll`).
    pub crm_auto_tags: CrmAutoTagConfig,
    /// Local AutoMod anti-spam filter settings.
    pub automod: AutoModConfig,
    /// User-defined chat text commands (Stage 5).
    pub custom_commands: Vec<CustomCommandConfig>,
    /// Explicit opt-in flag for authenticated TikTok outbound actions (default `false`, `R.01`).
    pub auth_enabled: bool,
    /// Preferred credential storage backend (`os_keyring` default, `encrypted_vault` opt-in, `R.02`).
    pub auth_backend: AuthBackend,
    /// OBS WebSocket v5 host address (password stored strictly in keyring/vault).
    pub obs_host: String,
    /// OBS WebSocket v5 port (default `4455`).
    pub obs_port: u16,
    /// Whether to auto-connect to OBS Studio at startup.
    pub obs_auto_connect: bool,
    /// Default local Piper TTS voice identifier (stem under `./data/tts_models/`).
    pub tts_default_voice: String,
    /// Active Context-Aware Profile identifier.
    pub active_profile: String,
    /// Configured Context-Aware Profiles.
    pub profiles: Vec<ContextProfileConfig>,
    /// Persisted list of enabled out-of-process addon IDs (M5).
    pub enabled_addons: Vec<String>,
    /// Whether borderless high-contrast VR-HUD Mode is active (M5).
    pub vr_hud_mode: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            locale: "en-US".to_owned(),
            active_layout: "desktop_moderation".to_owned(),
            overlay_port: 17845,
            bridge_port: DEFAULT_BROWSER_BRIDGE_PORT,
            signer_mode: TikTokSignerMode::DirectLocal,
            signer_url: DEFAULT_SIGNER_URL.to_owned(),
            last_room_handle: "@creator".to_owned(),
            crm_auto_tags: CrmAutoTagConfig::default(),
            automod: AutoModConfig::default(),
            custom_commands: Vec::new(),
            auth_enabled: false,
            auth_backend: AuthBackend::OsKeyring,
            obs_host: DEFAULT_OBS_HOST.to_owned(),
            obs_port: DEFAULT_OBS_PORT,
            obs_auto_connect: false,
            tts_default_voice: "en_US-lessac-medium".to_owned(),
            active_profile: "desktop_moderation".to_owned(),
            profiles: default_context_profiles(),
            enabled_addons: Vec::new(),
            vr_hud_mode: false,
        }
    }
}

/// Returns default OS-agnostic logical audio alias bindings (`vr_headset` defaults to
/// privacy-safe `Mute` when unplugged, `R.03`).
#[must_use]
pub fn default_audio_aliases() -> BTreeMap<String, AudioAliasBinding> {
    let mut map = BTreeMap::new();
    map.insert(
        AUDIO_ALIAS_VR_HEADSET.to_owned(),
        AudioAliasBinding {
            device_id: String::new(),
            missing_device_policy: MissingDevicePolicy::Mute,
        },
    );
    map.insert(
        AUDIO_ALIAS_OBS_ALERTS.to_owned(),
        AudioAliasBinding {
            device_id: String::new(),
            missing_device_policy: MissingDevicePolicy::FallbackDefault,
        },
    );
    map.insert(
        AUDIO_ALIAS_DESKTOP_MONITOR.to_owned(),
        AudioAliasBinding {
            device_id: String::new(),
            missing_device_policy: MissingDevicePolicy::FallbackDefault,
        },
    );
    map
}

/// Returns sensible default OS-scoped logical application aliases (`work_cad`, `vrchat`,
/// `competitive_game`) for the compiled target OS.
#[must_use]
pub fn default_app_aliases() -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    #[cfg(target_os = "windows")]
    {
        map.insert(
            "work_cad".to_owned(),
            vec![
                "blender.exe".to_owned(),
                "acad.exe".to_owned(),
                "revit.exe".to_owned(),
                "code.exe".to_owned(),
            ],
        );
        map.insert("vrchat".to_owned(), vec!["vrchat.exe".to_owned()]);
        map.insert(
            "competitive_game".to_owned(),
            vec![
                "valorant.exe".to_owned(),
                "cs2.exe".to_owned(),
                "r5apex.exe".to_owned(),
            ],
        );
    }
    #[cfg(not(target_os = "windows"))]
    {
        map.insert(
            "work_cad".to_owned(),
            vec![
                "blender".to_owned(),
                "freecad".to_owned(),
                "code".to_owned(),
            ],
        );
        map.insert(
            "vrchat".to_owned(),
            vec!["vrchat.exe".to_owned(), "vrchat".to_owned()],
        );
        map.insert(
            "competitive_game".to_owned(),
            vec!["cs2".to_owned(), "dota2".to_owned()],
        );
    }
    map
}

/// OS-scoped hardware, window, and process bindings stored in
/// `os_bindings.windows.toml` or `os_bindings.linux.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OsBindings {
    /// Last saved OS window X position in logical points.
    pub window_x: Option<f32>,
    /// Last saved OS window Y position in logical points.
    pub window_y: Option<f32>,
    /// Last saved OS window width in logical points.
    pub window_width: Option<f32>,
    /// Last saved OS window height in logical points.
    pub window_height: Option<f32>,
    /// Optional OS-specific DPI scaling override.
    pub dpi_scale: Option<f32>,
    /// Logical audio alias -> OS hardware device binding.
    pub audio_aliases: BTreeMap<String, AudioAliasBinding>,
    /// Logical app alias -> OS executable / process names.
    pub app_aliases: BTreeMap<String, Vec<String>>,
}

/// Writes raw bytes atomically to `target_path` by writing to a sibling `.tmp`
/// file, calling `sync_all()`, and atomically renaming over `target_path`.
pub fn write_bytes_atomic(target_path: &Path, bytes: &[u8]) -> StorageResult<()> {
    if let Some(parent) = target_path.parent() {
        fs::create_dir_all(parent).map_err(|source| StorageError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let tmp_path = temp_sibling_path(target_path);
    {
        let mut file = File::create(&tmp_path).map_err(|source| StorageError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.write_all(bytes).map_err(|source| StorageError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| StorageError::Io {
            path: tmp_path.clone(),
            source,
        })?;
    }

    fs::rename(&tmp_path, target_path).map_err(|source| {
        let _ = fs::remove_file(&tmp_path);
        StorageError::Io {
            path: target_path.to_path_buf(),
            source,
        }
    })?;

    Ok(())
}

/// Serializes `value` as pretty TOML and persists it atomically to `path`.
pub fn write_toml_atomic<T: Serialize>(path: &Path, value: &T) -> StorageResult<()> {
    let serialized = toml::to_string_pretty(value).map_err(|source| {
        StorageError::TomlSerialize {
            path: path.to_path_buf(),
            source: Box::new(source),
        }
    })?;
    write_bytes_atomic(path, serialized.as_bytes())
}

/// Loads a TOML file from `path`, returning `T::default()` if the file does not exist.
pub fn load_or_default_toml<T: DeserializeOwned + Default>(path: &Path) -> StorageResult<T> {
    if !path.exists() {
        return Ok(T::default());
    }
    let contents = fs::read_to_string(path).map_err(|source| StorageError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    toml::from_str(&contents).map_err(|source| StorageError::TomlDeserialize {
        path: path.to_path_buf(),
        source: Box::new(source),
    })
}

fn temp_sibling_path(target_path: &Path) -> PathBuf {
    let mut tmp = target_path.as_os_str().to_os_string();
    tmp.push(".tmp");
    PathBuf::from(tmp)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn atomic_toml_write_roundtrips_and_cleans_tmp() {
        let dir = TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");

        let cfg = AppConfig {
            locale: "es-MX".to_owned(),
            active_layout: "desktop_moderation".to_owned(),
            overlay_port: 18000,
            ..AppConfig::default()
        };

        write_toml_atomic(&config_path, &cfg).unwrap();
        assert!(!temp_sibling_path(&config_path).exists());

        let loaded: AppConfig = load_or_default_toml(&config_path).unwrap();
        assert_eq!(loaded, cfg);

        // Overwrite existing file atomically
        let updated = AppConfig {
            locale: "en-US".to_owned(),
            ..cfg
        };
        write_toml_atomic(&config_path, &updated).unwrap();
        let reloaded: AppConfig = load_or_default_toml(&config_path).unwrap();
        assert_eq!(reloaded, updated);
    }

    #[test]
    fn missing_toml_returns_default() {
        let dir = TempDir::new().unwrap();
        let loaded: AppConfig = load_or_default_toml(&dir.path().join("missing.toml")).unwrap();
        assert_eq!(loaded, AppConfig::default());
    }
}
