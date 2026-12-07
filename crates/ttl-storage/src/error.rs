//! Typed error definitions for `ttl-storage`.

use std::path::PathBuf;

use thiserror::Error;

/// Result alias for `ttl-storage` operations.
pub type StorageResult<T> = Result<T, StorageError>;

/// Errors produced by portable storage, configuration, and SQLite actor operations.
#[derive(Debug, Error)]
pub enum StorageError {
    /// Failed to resolve an executable or data directory path.
    #[error("unable to resolve portable data directory: {0}")]
    PathResolution(String),

    /// Filesystem I/O failure on a specific path.
    #[error("I/O error at '{path}': {source}")]
    Io {
        /// Path involved in the failing I/O operation.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to deserialize a TOML configuration file.
    #[error("failed to parse TOML at '{path}': {source}")]
    TomlDeserialize {
        /// Configuration file path.
        path: PathBuf,
        /// Underlying TOML parse error.
        #[source]
        source: Box<toml::de::Error>,
    },

    /// Failed to serialize a TOML configuration structure.
    #[error("failed to serialize TOML for '{path}': {source}")]
    TomlSerialize {
        /// Target configuration file path.
        path: PathBuf,
        /// Underlying TOML serialization error.
        #[source]
        source: Box<toml::ser::Error>,
    },

    /// SQLite database operation failed.
    #[error("SQLite error: {0}")]
    Sqlite(#[from] Box<rusqlite::Error>),

    /// SQLite refused non-WAL journal modes (`TRUNCATE` and `DELETE`).
    #[error("unsupported SQLite journal_mode '{0}': WAL mode is prohibited on portable storage")]
    UnsupportedJournalMode(String),

    /// Attempted a write operation while in `StorageMode::ReadOnlyDegraded`.
    #[error("storage is operating in read-only degraded mode; write rejected")]
    ReadOnlyDegraded,

    /// The dedicated SQLite actor thread terminated unexpectedly.
    #[error("SQLite writer actor channel closed")]
    ActorClosed,

    /// OS native credential store (`keyring`) operation failed.
    #[error("OS credential store error: {0}")]
    Keyring(String),

    /// Encrypted dual-boot credential vault error (invalid passphrase, corrupted file, or crypto error).
    #[error("credential vault error: {0}")]
    Vault(String),
}

impl From<rusqlite::Error> for StorageError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(Box::new(value))
    }
}
