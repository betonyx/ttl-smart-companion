//! Portable `config.toml` and OS-scoped `os_bindings.<os>.toml` persistence
//! with atomic write semantics (`write .tmp` -> `sync_all` -> `rename`).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use ttl_protocol::{AuthBackend, AutoModConfig, CrmAutoTagConfig, CustomCommandConfig};

use crate::error::{StorageError, StorageResult};

/// Default community signer endpoint URL for TikTok Live WebSocket URL signing.
pub const DEFAULT_SIGNER_URL: &str = "https://tiktok.eulerstream.com/webcast/fetch";

/// Portable application configuration stored at `./data/config.toml`.
///
/// Contains only OS-agnostic, non-sensitive settings safe to share across Windows and Linux.
/// Session credentials (`sessionid`, `tt-target-idc`) are NEVER stored here (`R.02`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Active UI locale tag (e.g. `en-US`, `es-MX`).
    pub locale: String,
    /// Name of the active portable dock layout in `./data/layouts/<name>.json`.
    pub active_layout: String,
    /// Loopback port reserved for the External Overlay Host (M5).
    pub overlay_port: u16,
    /// Configurable HTTP signer endpoint URL (e.g. EulerStream or self-hosted signer).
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
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            locale: "en-US".to_owned(),
            active_layout: "desktop_moderation".to_owned(),
            overlay_port: 17845,
            signer_url: DEFAULT_SIGNER_URL.to_owned(),
            last_room_handle: "@creator".to_owned(),
            crm_auto_tags: CrmAutoTagConfig::default(),
            automod: AutoModConfig::default(),
            custom_commands: Vec::new(),
            auth_enabled: false,
            auth_backend: AuthBackend::OsKeyring,
        }
    }
}

/// Policy applied when an OS-bound audio device is unplugged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MissingDevicePolicy {
    /// Silence playback rather than leaking private headset audio to speakers.
    #[default]
    Mute,
    /// Fall back to the operating system's default output device.
    FallbackDefault,
}

/// OS-specific binding for a logical audio alias (e.g. `vr_headset`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioAliasBinding {
    /// OS-specific hardware device identifier.
    pub device_id: String,
    /// Behavior when the bound device is unavailable.
    #[serde(default)]
    pub missing_device_policy: MissingDevicePolicy,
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
