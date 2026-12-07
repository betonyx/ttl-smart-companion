//! Manifest loader, validator, isolated per-addon settings persistence, and
//! safe locale catalog file loader (`./data/addons/<addon-id>/`, SRS Section 5.5).

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use tracing::warn;
use ttl_protocol::{
    ADDON_MANIFEST_SCHEMA_VERSION, AddonCapability, AddonManifest, AddonSettingType,
};

use crate::error::{AddonError, AddonResult};

/// Maximum locale JSON file size allowed from an addon (2 MiB).
const MAX_LOCALE_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// A validated addon discovered under `./data/addons/<addon-id>/`.
#[derive(Debug, Clone)]
pub struct DiscoveredAddon {
    /// Parsed and validated `manifest.json`.
    pub manifest: AddonManifest,
    /// Absolute or resolved directory `./data/addons/<addon-id>/`.
    pub data_dir: PathBuf,
}

/// Validates an addon ID string (ASCII alphanumeric, `-`, `_`, `1..=64` bytes).
#[must_use]
pub fn is_valid_addon_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Parses and validates an [`AddonManifest`] from JSON bytes.
pub fn parse_and_validate_manifest(
    raw_json: &str,
    expected_dir_name: Option<&str>,
    source_path: &Path,
) -> AddonResult<AddonManifest> {
    let manifest: AddonManifest =
        serde_json::from_str(raw_json).map_err(|source| AddonError::Json {
            path: source_path.to_path_buf(),
            source,
        })?;

    validate_manifest(&manifest, expected_dir_name)?;
    Ok(manifest)
}

/// Validates structural and security invariants on a parsed [`AddonManifest`].
pub fn validate_manifest(
    manifest: &AddonManifest,
    expected_dir_name: Option<&str>,
) -> AddonResult<()> {
    if manifest.schema_version != ADDON_MANIFEST_SCHEMA_VERSION {
        return Err(AddonError::InvalidManifest {
            addon_id: manifest.id.clone(),
            reason: format!(
                "unsupported schema_version {} (expected {})",
                manifest.schema_version, ADDON_MANIFEST_SCHEMA_VERSION
            ),
        });
    }

    if !is_valid_addon_id(&manifest.id) {
        return Err(AddonError::InvalidManifest {
            addon_id: manifest.id.clone(),
            reason: "addon id must be 1..=64 ASCII alphanumeric, '-', or '_' characters".to_owned(),
        });
    }

    if let Some(dir_name) = expected_dir_name
        && dir_name != manifest.id
    {
        return Err(AddonError::InvalidManifest {
            addon_id: manifest.id.clone(),
            reason: format!("manifest id '{}' does not match directory '{dir_name}'", manifest.id),
        });
    }

    if manifest.name.trim().is_empty() || manifest.version.trim().is_empty() {
        return Err(AddonError::InvalidManifest {
            addon_id: manifest.id.clone(),
            reason: "name and version must be non-empty".to_owned(),
        });
    }

    // Validate overlay declarations against traversal and capability requirements.
    for overlay in &manifest.overlays {
        if !is_safe_relative_subpath(&overlay.path) {
            return Err(AddonError::InvalidManifest {
                addon_id: manifest.id.clone(),
                reason: format!("unsafe overlay path '{}'", overlay.path),
            });
        }
        if !manifest.capabilities.contains(&AddonCapability::OverlayRegister) {
            return Err(AddonError::InvalidManifest {
                addon_id: manifest.id.clone(),
                reason: "declares overlays without 'overlay:register' capability".to_owned(),
            });
        }
    }

    // Validate locale declarations against traversal and capability requirements.
    for locale in &manifest.locales {
        if locale.locale.trim().is_empty() || !is_safe_relative_subpath(&locale.path) {
            return Err(AddonError::InvalidManifest {
                addon_id: manifest.id.clone(),
                reason: format!("invalid locale spec '{}':'{}'", locale.locale, locale.path),
            });
        }
        if !manifest.capabilities.contains(&AddonCapability::LocaleRegister) {
            return Err(AddonError::InvalidManifest {
                addon_id: manifest.id.clone(),
                reason: "declares locales without 'locale:register' capability".to_owned(),
            });
        }
    }

    // Validate declarative settings schema.
    let mut seen_keys = HashSet::new();
    for field in &manifest.settings_schema {
        if field.key.trim().is_empty() || field.label.trim().is_empty() {
            return Err(AddonError::InvalidManifest {
                addon_id: manifest.id.clone(),
                reason: "settings_schema entries must have non-empty key and label".to_owned(),
            });
        }
        if !seen_keys.insert(field.key.as_str()) {
            return Err(AddonError::InvalidManifest {
                addon_id: manifest.id.clone(),
                reason: format!("duplicate settings_schema key '{}'", field.key),
            });
        }
        if field.field_type == AddonSettingType::Select && field.options.is_empty() {
            return Err(AddonError::InvalidManifest {
                addon_id: manifest.id.clone(),
                reason: format!("select setting '{}' must provide non-empty options", field.key),
            });
        }
        if let (Some(min), Some(max)) = (field.min, field.max)
            && min >= max
        {
            return Err(AddonError::InvalidManifest {
                addon_id: manifest.id.clone(),
                reason: format!("setting '{}' has min ({min}) >= max ({max})", field.key),
            });
        }
    }

    Ok(())
}

/// Scans `./data/addons/` and returns all valid discovered addon manifests.
/// Malformed addons are logged and skipped without crashing Core.
#[must_use]
pub fn discover_addons(addons_dir: &Path) -> Vec<DiscoveredAddon> {
    let Ok(entries) = fs::read_dir(addons_dir) else {
        return Vec::new();
    };

    let mut discovered = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let manifest_path = path.join("manifest.json");
        if !manifest_path.is_file() {
            continue;
        }
        match fs::read_to_string(&manifest_path) {
            Ok(raw) => match parse_and_validate_manifest(&raw, Some(dir_name), &manifest_path) {
                Ok(manifest) => {
                    discovered.push(DiscoveredAddon {
                        manifest,
                        data_dir: path,
                    });
                }
                Err(err) => {
                    warn!(dir = %dir_name, error = %err, "Skipping invalid addon manifest");
                }
            },
            Err(err) => {
                warn!(dir = %dir_name, error = %err, "Failed reading addon manifest.json");
            }
        }
    }

    discovered.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    discovered
}

/// Builds the default non-secret settings map from `manifest.settings_schema` merged
/// with any persisted `./data/addons/<id>/settings.json`.
#[must_use]
pub fn load_addon_settings(
    addon_dir: &Path,
    manifest: &AddonManifest,
) -> BTreeMap<String, serde_json::Value> {
    let mut map = BTreeMap::new();
    let mut secret_keys = HashSet::new();

    for field in &manifest.settings_schema {
        if field.field_type == AddonSettingType::Secret {
            secret_keys.insert(field.key.as_str());
            continue;
        }
        let default_val = field.default.clone().unwrap_or_else(|| match field.field_type {
            AddonSettingType::String | AddonSettingType::AudioAlias => {
                serde_json::Value::String(String::new())
            }
            AddonSettingType::Int => serde_json::json!(field.min.unwrap_or(0.0) as i64),
            AddonSettingType::Float | AddonSettingType::Slider => {
                serde_json::json!(field.min.unwrap_or(0.0))
            }
            AddonSettingType::Toggle => serde_json::Value::Bool(false),
            AddonSettingType::Select => serde_json::Value::String(
                field.options.first().cloned().unwrap_or_default(),
            ),
            AddonSettingType::Secret => serde_json::Value::Null,
        });
        map.insert(field.key.clone(), default_val);
    }

    let settings_path = addon_dir.join("settings.json");
    if let Ok(raw) = fs::read_to_string(&settings_path)
        && let Ok(persisted) = serde_json::from_str::<BTreeMap<String, serde_json::Value>>(&raw)
    {
        for (k, v) in persisted {
            if !secret_keys.contains(k.as_str()) {
                map.insert(k, v);
            }
        }
    }

    map
}

/// Atomically persists non-secret addon settings to `./data/addons/<id>/settings.json`.
/// Any key declared with `type == "secret"` in `manifest` is stripped so secrets
/// never touch plaintext files.
pub fn save_addon_settings_atomic(
    addon_dir: &Path,
    manifest: &AddonManifest,
    settings: &BTreeMap<String, serde_json::Value>,
) -> AddonResult<()> {
    let secret_keys: HashSet<&str> = manifest
        .settings_schema
        .iter()
        .filter(|f| f.field_type == AddonSettingType::Secret)
        .map(|f| f.key.as_str())
        .collect();

    let filtered: BTreeMap<&String, &serde_json::Value> = settings
        .iter()
        .filter(|(k, _)| !secret_keys.contains(k.as_str()))
        .collect();

    let target_path = addon_dir.join("settings.json");
    let bytes = serde_json::to_vec_pretty(&filtered).map_err(|source| AddonError::Json {
        path: target_path.clone(),
        source,
    })?;

    let mut tmp_os = target_path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = PathBuf::from(tmp_os);

    {
        let mut file = File::create(&tmp_path).map_err(|source| AddonError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.write_all(&bytes).map_err(|source| AddonError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| AddonError::Io {
            path: tmp_path.clone(),
            source,
        })?;
    }

    fs::rename(&tmp_path, &target_path).map_err(|source| {
        let _ = fs::remove_file(&tmp_path);
        AddonError::Io {
            path: target_path,
            source,
        }
    })?;

    Ok(())
}

/// Safely loads a JSON key-value locale catalog strictly inside `<addon_dir>/locales/`.
pub fn load_addon_locale_catalog(
    addon_dir: &Path,
    rel_path: &str,
) -> AddonResult<BTreeMap<String, String>> {
    let locales_root = addon_dir.join("locales");
    let canonical_root = fs::canonicalize(&locales_root).map_err(|source| AddonError::Io {
        path: locales_root,
        source,
    })?;

    if !is_safe_relative_subpath(rel_path) {
        return Err(AddonError::InvalidManifest {
            addon_id: addon_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_owned(),
            reason: format!("unsafe locale path '{rel_path}'"),
        });
    }

    let candidate = canonical_root.join(rel_path.trim_start_matches('/'));
    let canonical_file = fs::canonicalize(&candidate).map_err(|source| AddonError::Io {
        path: candidate,
        source,
    })?;

    if !canonical_file.starts_with(&canonical_root) {
        return Err(AddonError::InvalidManifest {
            addon_id: addon_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_owned(),
            reason: format!("locale path '{rel_path}' escapes locales directory"),
        });
    }

    let meta = fs::metadata(&canonical_file).map_err(|source| AddonError::Io {
        path: canonical_file.clone(),
        source,
    })?;
    if !meta.is_file() || meta.len() > MAX_LOCALE_FILE_BYTES {
        return Err(AddonError::InvalidManifest {
            addon_id: addon_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_owned(),
            reason: "locale catalog is not a regular file or exceeds 2 MiB limit".to_owned(),
        });
    }

    let raw = fs::read_to_string(&canonical_file).map_err(|source| AddonError::Io {
        path: canonical_file.clone(),
        source,
    })?;

    serde_json::from_str(&raw).map_err(|source| AddonError::Json {
        path: canonical_file,
        source,
    })
}

fn is_safe_relative_subpath(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') {
        return false;
    }
    let trimmed = rel.trim_start_matches('/');
    if trimmed.is_empty() {
        return false;
    }
    let mut has_normal = false;
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    has_normal
}
