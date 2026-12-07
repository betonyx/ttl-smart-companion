//! Portable `./data/` directory resolution and OS-scoped path helpers.

use std::path::{Path, PathBuf};

use crate::error::{StorageError, StorageResult};

/// Environment variable overriding the default `<exe_dir>/data/` location.
pub const DATA_DIR_ENV_VAR: &str = "TTL_DATA_DIR";

/// Resolved portable `./data/` directory layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataPaths {
    root: PathBuf,
}

impl DataPaths {
    /// Resolves the portable data directory using SRS Section 4.3 precedence:
    /// 1. CLI `--data-dir <path>`
    /// 2. Environment variable `TTL_DATA_DIR`
    /// 3. `<executable_directory>/data/`
    pub fn resolve(cli_data_dir: Option<PathBuf>) -> StorageResult<Self> {
        let env_dir = std::env::var_os(DATA_DIR_ENV_VAR)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));

        Self::resolve_with_sources(cli_data_dir, env_dir, exe_dir)
    }

    /// Deterministic resolver accepting explicit CLI, environment, and executable
    /// directory inputs (ideal for unit tests without mutating process env vars).
    pub fn resolve_with_sources(
        cli_data_dir: Option<PathBuf>,
        env_data_dir: Option<PathBuf>,
        exe_dir: Option<PathBuf>,
    ) -> StorageResult<Self> {
        if let Some(cli) = cli_data_dir {
            return Ok(Self { root: cli });
        }
        if let Some(env) = env_data_dir {
            return Ok(Self { root: env });
        }
        if let Some(exe) = exe_dir {
            return Ok(Self {
                root: exe.join("data"),
            });
        }
        Err(StorageError::PathResolution(
            "could not determine current executable directory".to_owned(),
        ))
    }

    /// Constructs `DataPaths` directly from a known root directory.
    #[must_use]
    pub fn from_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Returns the root `./data/` path.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path to portable `./data/config.toml`.
    #[must_use]
    pub fn config_path(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    /// Path to portable `./data/rules.toml` (Stage 6 Automation Rule Engine).
    #[must_use]
    pub fn rules_path(&self) -> PathBuf {
        self.root.join("rules.toml")
    }

    /// Path to `./data/tts_models/` (local offline Piper `.onnx` + `.onnx.json` voices).
    #[must_use]
    pub fn tts_models_dir(&self) -> PathBuf {
        self.root.join("tts_models")
    }

    /// Path to the OS-scoped hardware/process bindings file:
    /// `os_bindings.windows.toml` on Windows or `os_bindings.linux.toml` on Linux.
    #[must_use]
    pub fn os_bindings_path(&self) -> PathBuf {
        self.root.join(Self::os_bindings_filename())
    }

    /// Returns the OS-scoped bindings filename for the compiled target OS.
    #[must_use]
    pub const fn os_bindings_filename() -> &'static str {
        #[cfg(target_os = "windows")]
        {
            "os_bindings.windows.toml"
        }
        #[cfg(not(target_os = "windows"))]
        {
            "os_bindings.linux.toml"
        }
    }

    /// Path to `./data/db/`.
    #[must_use]
    pub fn db_dir(&self) -> PathBuf {
        self.root.join("db")
    }

    /// Path to `./data/db/ttl.db`.
    #[must_use]
    pub fn db_path(&self) -> PathBuf {
        self.db_dir().join("ttl.db")
    }

    /// Path to `./data/db/backups/`.
    #[must_use]
    pub fn db_backups_dir(&self) -> PathBuf {
        self.db_dir().join("backups")
    }

    /// Path to `./data/sessions/`.
    #[must_use]
    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    /// Path to `./data/layouts/`.
    #[must_use]
    pub fn layouts_dir(&self) -> PathBuf {
        self.root.join("layouts")
    }

    /// Path to a specific portable layout file `./data/layouts/<name>.json`.
    #[must_use]
    pub fn layout_file(&self, name: &str) -> PathBuf {
        self.layouts_dir().join(format!("{name}.json"))
    }

    /// Path to `./data/addons/`.
    #[must_use]
    pub fn addons_dir(&self) -> PathBuf {
        self.root.join("addons")
    }

    /// Path to the bundled Chromium MV3 Browser Bridge extension (`./data/addons/browser-bridge-ext`).
    #[must_use]
    pub fn browser_bridge_ext_dir(&self) -> PathBuf {
        self.addons_dir().join("browser-bridge-ext")
    }

    /// Path to the local-only Browser Bridge auth token file (`./data/.bridge_token`).
    #[must_use]
    pub fn bridge_token_path(&self) -> PathBuf {
        self.root.join(".bridge_token")
    }

    /// Path to `./data/scripts/` (optional helper scripts such as `tiktok_bridge.py`).
    #[must_use]
    pub fn scripts_dir(&self) -> PathBuf {
        self.root.join("scripts")
    }

    /// Path to the bundled optional Python bridge script (`./data/scripts/tiktok_bridge.py`).
    #[must_use]
    pub fn python_bridge_script(&self) -> PathBuf {
        self.scripts_dir().join("tiktok_bridge.py")
    }

    /// Path to `./data/vault/`.
    #[must_use]
    pub fn vault_dir(&self) -> PathBuf {
        self.root.join("vault")
    }

    /// Path to the optional dual-boot encrypted credential vault (`./data/vault/credentials.enc`).
    #[must_use]
    pub fn vault_file(&self) -> PathBuf {
        self.vault_dir().join("credentials.enc")
    }

    /// Path to the startup dirty-mount probe file `./data/.write_probe`.
    #[must_use]
    pub fn write_probe_path(&self) -> PathBuf {
        self.root.join(".write_probe")
    }

    /// Creates the standard portable directory tree when the mount is writable.
    pub fn ensure_directories(&self) -> StorageResult<()> {
        for dir in [
            self.root.clone(),
            self.db_dir(),
            self.db_backups_dir(),
            self.sessions_dir(),
            self.layouts_dir(),
            self.addons_dir(),
            self.tts_models_dir(),
        ] {
            std::fs::create_dir_all(&dir).map_err(|source| StorageError::Io { path: dir, source })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_prefers_cli_over_env_and_exe() {
        let paths = DataPaths::resolve_with_sources(
            Some(PathBuf::from("/cli/data")),
            Some(PathBuf::from("/env/data")),
            Some(PathBuf::from("/exe/bin")),
        )
        .unwrap();
        assert_eq!(paths.root(), Path::new("/cli/data"));
    }

    #[test]
    fn resolve_prefers_env_over_exe() {
        let paths = DataPaths::resolve_with_sources(
            None,
            Some(PathBuf::from("/env/data")),
            Some(PathBuf::from("/exe/bin")),
        )
        .unwrap();
        assert_eq!(paths.root(), Path::new("/env/data"));
    }

    #[test]
    fn resolve_falls_back_to_exe_data_subdir() {
        let paths =
            DataPaths::resolve_with_sources(None, None, Some(PathBuf::from("/exe/bin"))).unwrap();
        assert_eq!(paths.root(), Path::new("/exe/bin/data"));
    }
}
