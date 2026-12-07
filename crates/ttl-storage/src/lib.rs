//! Portable `./data/` storage, atomic TOML configuration, and dual-boot safe
//! SQLite single-writer actor for TTL Smart Companion.

pub mod config;
pub mod credentials;
pub mod crm;
pub mod db;
pub mod error;
pub mod migrations;
pub mod moderation;
pub mod paths;

pub use config::{
    AppConfig, AudioAliasBinding, DEFAULT_SIGNER_URL, MissingDevicePolicy, OsBindings,
    TikTokSignerMode, default_app_aliases, default_audio_aliases, load_or_default_toml,
    write_bytes_atomic, write_toml_atomic,
};
pub use credentials::{
    EncryptedVault, ObsPassword, OsKeyringStore, SignerApiKey, TikTokCredentials,
    generate_bridge_token, load_or_create_bridge_token, regenerate_bridge_token,
};
pub use crm::ViewerEventUpdate;
pub use db::{
    SessionRecord, StorageDiagnostics, StorageHandle, StorageOpenOptions, StorageStartup,
};
pub use error::{StorageError, StorageResult};
pub use migrations::LATEST_SCHEMA_VERSION;
pub use paths::{DATA_DIR_ENV_VAR, DataPaths};
