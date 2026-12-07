//! Secure credential storage hierarchy (SRS `R.02`, Section 4.4):
//!
//! 1. **Primary (Default):** OS native credential store via the `keyring` crate
//!    (Windows Credential Manager; Linux Secret Service / KWallet).
//! 2. **Secondary (Explicit Opt-In for Dual-Boot):** Encrypted vault at
//!    `./data/vault/credentials.enc` using **Argon2id** key derivation +
//!    **XChaCha20-Poly1305** authenticated encryption, with `zeroize` on lock/drop.
//!
//! Session credentials (`sessionid`, `tt-target-idc`) are NEVER written to
//! `config.toml` or `.jsonl` session recordings.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::config::write_bytes_atomic;
use crate::error::{StorageError, StorageResult};

const KEYRING_SERVICE: &str = "ttl-smart-companion";
const KEYRING_ACCOUNT_SESSION_ID: &str = "tiktok_sessionid";
const KEYRING_ACCOUNT_TARGET_IDC: &str = "tiktok_tt_target_idc";
const KEYRING_ACCOUNT_OBS_PASSWORD: &str = "obs_websocket_password";
const KEYRING_ACCOUNT_SIGNER_API_KEY: &str = "tiktok_signer_api_key";

const VAULT_MAGIC: &[u8; 4] = b"TTLV";
const VAULT_VERSION: u8 = 1;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const HEADER_LEN: usize = 4 + 1 + 4 + 4 + 4 + SALT_LEN + NONCE_LEN; // 57 bytes

// OWASP-compliant Argon2id defaults (19 MiB, 2 iterations, 1 lane).
const DEFAULT_ARGON2_M_COST_KIB: u32 = 19_456;
const DEFAULT_ARGON2_T_COST: u32 = 2;
const DEFAULT_ARGON2_P_COST: u32 = 1;

/// Sensitive TikTok authenticated session cookies.
///
/// Automatically zeroized from memory on drop and always redacted in `Debug` output.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct TikTokCredentials {
    /// TikTok `sessionid` cookie value.
    pub session_id: String,
    /// TikTok `tt-target-idc` routing cookie value.
    pub tt_target_idc: String,
}

impl TikTokCredentials {
    /// Constructs a new credential pair after trimming surrounding whitespace.
    ///
    /// Supports both plain `sessionid` + separate `tt_target_idc` and the combined
    /// `sessionid|tt-target-idc` format (matching `TikTokLive` v7 `set_session(sid, idc)`).
    /// When `session_id` contains `|`, it is split on the first `|`; an explicitly provided
    /// non-empty `tt_target_idc` takes precedence over the embedded suffix.
    #[must_use]
    pub fn new(session_id: impl Into<String>, tt_target_idc: impl Into<String>) -> Self {
        let raw_sid = session_id.into();
        let raw_idc = tt_target_idc.into();
        let explicit_idc = raw_idc.trim();

        let (parsed_sid, parsed_idc) = if let Some((sid_part, idc_part)) = raw_sid.split_once('|') {
            let sid = sid_part.trim().to_owned();
            let idc = if !explicit_idc.is_empty() {
                explicit_idc.to_owned()
            } else {
                idc_part.trim().to_owned()
            };
            (sid, idc)
        } else {
            (raw_sid.trim().to_owned(), explicit_idc.to_owned())
        };

        Self {
            session_id: parsed_sid,
            tt_target_idc: parsed_idc,
        }
    }

    /// Parses a single input string that may be either plain `sessionid` or
    /// combined `sessionid|tt-target-idc`.
    #[must_use]
    pub fn parse_combined(raw: &str) -> Self {
        Self::new(raw, "")
    }

    /// Formats credentials as `sessionid|tt-target-idc` when `tt_target_idc` is non-empty,
    /// or plain `sessionid` otherwise, wrapped in [`Zeroizing`] for automatic memory scrubbing.
    #[must_use]
    pub fn to_combined_zeroizing(&self) -> Zeroizing<String> {
        if self.tt_target_idc.is_empty() {
            Zeroizing::new(self.session_id.clone())
        } else {
            Zeroizing::new(format!("{}|{}", self.session_id, self.tt_target_idc))
        }
    }

    /// Returns `true` if `session_id` is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.session_id.is_empty()
    }
}

impl fmt::Debug for TikTokCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TikTokCredentials")
            .field(
                "session_id",
                if self.session_id.is_empty() {
                    &"<empty>"
                } else {
                    &"[REDACTED]"
                },
            )
            .field(
                "tt_target_idc",
                if self.tt_target_idc.is_empty() {
                    &"<empty>"
                } else {
                    &"[REDACTED]"
                },
            )
            .finish()
    }
}

/// Sensitive OBS Studio WebSocket v5 password.
///
/// Automatically zeroized from memory on drop and always redacted in `Debug` output.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct ObsPassword(pub String);

impl ObsPassword {
    /// Constructs a new OBS password wrapper.
    #[must_use]
    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }

    /// Returns the underlying password string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns `true` if the password is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for ObsPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ObsPassword")
            .field(if self.0.is_empty() {
                &"<empty>"
            } else {
                &"[REDACTED]"
            })
            .finish()
    }
}

/// Sensitive external TikTok signer API key (e.g. EulerStream `x-api-key`).
///
/// Automatically zeroized from memory on drop and always redacted in `Debug` output.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct SignerApiKey(pub String);

impl SignerApiKey {
    /// Constructs a new signer API key wrapper after trimming surrounding whitespace.
    #[must_use]
    pub fn new(api_key: impl Into<String>) -> Self {
        Self(api_key.into().trim().to_owned())
    }

    /// Returns the underlying API key string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns `true` if the API key is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for SignerApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SignerApiKey")
            .field(if self.0.is_empty() {
                &"<empty>"
            } else {
                &"[REDACTED]"
            })
            .finish()
    }
}

/// Primary credential backend backed by the OS native credential store (`keyring`).
#[derive(Debug, Clone)]
pub struct OsKeyringStore {
    service: String,
}

impl Default for OsKeyringStore {
    fn default() -> Self {
        Self {
            service: KEYRING_SERVICE.to_owned(),
        }
    }
}

impl OsKeyringStore {
    /// Creates a store scoped to a custom keyring service name.
    #[must_use]
    pub fn with_service(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    /// Saves `sessionid` and `tt-target-idc` to the OS native credential store.
    pub fn save(&self, creds: &TikTokCredentials) -> StorageResult<()> {
        if creds.session_id.is_empty() {
            return Err(StorageError::Keyring(
                "sessionid cannot be empty".to_owned(),
            ));
        }

        let session_entry = keyring::Entry::new(&self.service, KEYRING_ACCOUNT_SESSION_ID)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        session_entry
            .set_password(&creds.session_id)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;

        let idc_entry = keyring::Entry::new(&self.service, KEYRING_ACCOUNT_TARGET_IDC)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        if creds.tt_target_idc.is_empty() {
            let _ = idc_entry.delete_credential();
        } else {
            idc_entry
                .set_password(&creds.tt_target_idc)
                .map_err(|err| StorageError::Keyring(err.to_string()))?;
        }

        Ok(())
    }

    /// Loads `sessionid` and `tt-target-idc` from the OS native credential store.
    /// Returns `Ok(None)` if no credentials are stored.
    pub fn load(&self) -> StorageResult<Option<TikTokCredentials>> {
        let session_entry = keyring::Entry::new(&self.service, KEYRING_ACCOUNT_SESSION_ID)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        let session_id = match session_entry.get_password() {
            Ok(val) => val,
            Err(keyring::Error::NoEntry) => return Ok(None),
            Err(err) => return Err(StorageError::Keyring(err.to_string())),
        };

        let idc_entry = keyring::Entry::new(&self.service, KEYRING_ACCOUNT_TARGET_IDC)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        let tt_target_idc = match idc_entry.get_password() {
            Ok(val) => val,
            Err(keyring::Error::NoEntry) => String::new(),
            Err(err) => return Err(StorageError::Keyring(err.to_string())),
        };

        Ok(Some(TikTokCredentials::new(session_id, tt_target_idc)))
    }

    /// Deletes stored credentials from the OS native credential store.
    pub fn clear(&self) -> StorageResult<()> {
        for account in [KEYRING_ACCOUNT_SESSION_ID, KEYRING_ACCOUNT_TARGET_IDC] {
            let entry = keyring::Entry::new(&self.service, account)
                .map_err(|err| StorageError::Keyring(err.to_string()))?;
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => {}
                Err(err) => return Err(StorageError::Keyring(err.to_string())),
            }
        }
        Ok(())
    }

    /// Saves the OBS WebSocket v5 password to the OS native credential store (`R.02`, SRS 5.3).
    pub fn save_obs_password(&self, password: &ObsPassword) -> StorageResult<()> {
        let entry = keyring::Entry::new(&self.service, KEYRING_ACCOUNT_OBS_PASSWORD)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        if password.is_empty() {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(err) => Err(StorageError::Keyring(err.to_string())),
            }
        } else {
            entry
                .set_password(password.as_str())
                .map_err(|err| StorageError::Keyring(err.to_string()))
        }
    }

    /// Loads the OBS WebSocket v5 password from the OS native credential store.
    /// Returns `Ok(None)` if no password is stored.
    pub fn load_obs_password(&self) -> StorageResult<Option<ObsPassword>> {
        let entry = keyring::Entry::new(&self.service, KEYRING_ACCOUNT_OBS_PASSWORD)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        match entry.get_password() {
            Ok(val) => Ok(Some(ObsPassword::new(val))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(StorageError::Keyring(err.to_string())),
        }
    }

    /// Deletes the stored OBS WebSocket v5 password from the OS native credential store.
    pub fn clear_obs_password(&self) -> StorageResult<()> {
        let entry = keyring::Entry::new(&self.service, KEYRING_ACCOUNT_OBS_PASSWORD)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(StorageError::Keyring(err.to_string())),
        }
    }

    /// Saves the external TikTok signer API key to the OS native credential store (`R.02`).
    pub fn save_signer_api_key(&self, api_key: &SignerApiKey) -> StorageResult<()> {
        let entry = keyring::Entry::new(&self.service, KEYRING_ACCOUNT_SIGNER_API_KEY)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        if api_key.is_empty() {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(err) => Err(StorageError::Keyring(err.to_string())),
            }
        } else {
            entry
                .set_password(api_key.as_str())
                .map_err(|err| StorageError::Keyring(err.to_string()))
        }
    }

    /// Loads the external TikTok signer API key from the OS native credential store.
    /// Returns `Ok(None)` if no API key is stored.
    pub fn load_signer_api_key(&self) -> StorageResult<Option<SignerApiKey>> {
        let entry = keyring::Entry::new(&self.service, KEYRING_ACCOUNT_SIGNER_API_KEY)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        match entry.get_password() {
            Ok(val) => {
                let key = SignerApiKey::new(val);
                if key.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(key))
                }
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(StorageError::Keyring(err.to_string())),
        }
    }

    /// Deletes the stored external TikTok signer API key from the OS native credential store.
    pub fn clear_signer_api_key(&self) -> StorageResult<()> {
        let entry = keyring::Entry::new(&self.service, KEYRING_ACCOUNT_SIGNER_API_KEY)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(StorageError::Keyring(err.to_string())),
        }
    }

    /// Saves a declarative `secret` setting for an addon into the OS native credential store.
    pub fn save_addon_secret(
        &self,
        addon_id: &str,
        key: &str,
        secret: &str,
    ) -> StorageResult<()> {
        let account = format!("addon:{addon_id}:{key}");
        let entry = keyring::Entry::new(&self.service, &account)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        if secret.is_empty() {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(err) => Err(StorageError::Keyring(err.to_string())),
            }
        } else {
            entry
                .set_password(secret)
                .map_err(|err| StorageError::Keyring(err.to_string()))
        }
    }

    /// Loads a declarative `secret` setting for an addon from the OS native credential store.
    pub fn load_addon_secret(
        &self,
        addon_id: &str,
        key: &str,
    ) -> StorageResult<Option<Zeroizing<String>>> {
        let account = format!("addon:{addon_id}:{key}");
        let entry = keyring::Entry::new(&self.service, &account)
            .map_err(|err| StorageError::Keyring(err.to_string()))?;
        match entry.get_password() {
            Ok(val) => Ok(Some(Zeroizing::new(val))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(StorageError::Keyring(err.to_string())),
        }
    }
}

/// Private plaintext payload serialized inside the encrypted vault.
/// Zeroized immediately on drop.
#[derive(Default, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct VaultPayload {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    tt_target_idc: String,
    #[serde(default)]
    obs_password: String,
    #[serde(default)]
    signer_api_key: String,
    #[serde(default)]
    addon_secrets: Vec<(String, String)>,
}

/// Secondary opt-in credential backend: encrypted dual-boot vault at
/// `./data/vault/credentials.enc` using Argon2id + XChaCha20-Poly1305.
#[derive(Debug, Clone)]
pub struct EncryptedVault {
    path: PathBuf,
    m_cost_kib: u32,
    t_cost: u32,
    p_cost: u32,
}

impl EncryptedVault {
    /// Creates a vault handle targeting `path` (typically `DataPaths::vault_file()`).
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            m_cost_kib: DEFAULT_ARGON2_M_COST_KIB,
            t_cost: DEFAULT_ARGON2_T_COST,
            p_cost: DEFAULT_ARGON2_P_COST,
        }
    }

    /// Returns the vault file path on disk.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns `true` if an encrypted vault file already exists on disk.
    #[must_use]
    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    /// Encrypts `creds` under `passphrase` using Argon2id + XChaCha20-Poly1305 and
    /// writes the vault atomically to disk, preserving any stored OBS password and signer API key.
    pub fn save(&self, creds: &TikTokCredentials, passphrase: &str) -> StorageResult<()> {
        if creds.session_id.is_empty() {
            return Err(StorageError::Vault(
                "sessionid cannot be empty".to_owned(),
            ));
        }
        let mut payload = if self.exists() {
            self.load_payload(passphrase).unwrap_or_default()
        } else {
            VaultPayload::default()
        };
        payload.session_id = creds.session_id.clone();
        payload.tt_target_idc = creds.tt_target_idc.clone();
        self.save_payload(&payload, passphrase)
    }

    /// Saves the OBS WebSocket v5 password inside the encrypted dual-boot vault,
    /// preserving any stored TikTok credentials and signer API key.
    pub fn save_obs_password(&self, password: &ObsPassword, passphrase: &str) -> StorageResult<()> {
        let mut payload = if self.exists() {
            self.load_payload(passphrase).unwrap_or_default()
        } else {
            VaultPayload::default()
        };
        payload.obs_password = password.as_str().to_owned();
        self.save_payload(&payload, passphrase)
    }

    /// Saves the external TikTok signer API key inside the encrypted dual-boot vault,
    /// preserving any stored TikTok credentials and OBS password.
    pub fn save_signer_api_key(
        &self,
        api_key: &SignerApiKey,
        passphrase: &str,
    ) -> StorageResult<()> {
        let mut payload = if self.exists() {
            self.load_payload(passphrase).unwrap_or_default()
        } else {
            VaultPayload::default()
        };
        payload.signer_api_key = api_key.as_str().to_owned();
        self.save_payload(&payload, passphrase)
    }

    /// Clears the stored external TikTok signer API key inside the encrypted dual-boot vault,
    /// preserving any stored TikTok credentials and OBS password.
    pub fn clear_signer_api_key(&self, passphrase: &str) -> StorageResult<()> {
        if !self.exists() {
            return Ok(());
        }
        let mut payload = self.load_payload(passphrase)?;
        payload.signer_api_key.zeroize();
        self.save_payload(&payload, passphrase)
    }

    /// Decrypts and loads `TikTokCredentials` from disk using `passphrase`.
    /// Returns `StorageError::Vault` if the passphrase is incorrect or the file is tampered.
    pub fn load(&self, passphrase: &str) -> StorageResult<TikTokCredentials> {
        let payload = self.load_payload(passphrase)?;
        Ok(TikTokCredentials::new(
            payload.session_id.clone(),
            payload.tt_target_idc.clone(),
        ))
    }

    /// Decrypts and loads the OBS WebSocket v5 password from disk using `passphrase`.
    pub fn load_obs_password(&self, passphrase: &str) -> StorageResult<Option<ObsPassword>> {
        let payload = self.load_payload(passphrase)?;
        if payload.obs_password.is_empty() {
            Ok(None)
        } else {
            Ok(Some(ObsPassword::new(payload.obs_password.clone())))
        }
    }

    /// Decrypts and loads the external TikTok signer API key from disk using `passphrase`.
    pub fn load_signer_api_key(&self, passphrase: &str) -> StorageResult<Option<SignerApiKey>> {
        let payload = self.load_payload(passphrase)?;
        if payload.signer_api_key.is_empty() {
            Ok(None)
        } else {
            Ok(Some(SignerApiKey::new(payload.signer_api_key.clone())))
        }
    }

    /// Saves a declarative `secret` setting for an addon into the encrypted dual-boot vault.
    pub fn save_addon_secret(
        &self,
        addon_id: &str,
        key: &str,
        secret: &str,
        passphrase: &str,
    ) -> StorageResult<()> {
        let mut payload = if self.exists() {
            self.load_payload(passphrase).unwrap_or_default()
        } else {
            VaultPayload::default()
        };
        let full_key = format!("addon:{addon_id}:{key}");
        payload.addon_secrets.retain(|(k, _)| k != &full_key);
        if !secret.is_empty() {
            payload.addon_secrets.push((full_key, secret.to_owned()));
        }
        self.save_payload(&payload, passphrase)
    }

    /// Decrypts and loads a declarative `secret` setting for an addon from the encrypted vault.
    pub fn load_addon_secret(
        &self,
        addon_id: &str,
        key: &str,
        passphrase: &str,
    ) -> StorageResult<Option<Zeroizing<String>>> {
        let payload = self.load_payload(passphrase)?;
        let full_key = format!("addon:{addon_id}:{key}");
        Ok(payload
            .addon_secrets
            .iter()
            .find(|(k, _)| k == &full_key)
            .map(|(_, v)| Zeroizing::new(v.clone())))
    }

    fn save_payload(&self, payload: &VaultPayload, passphrase: &str) -> StorageResult<()> {
        if passphrase.is_empty() {
            return Err(StorageError::Vault(
                "vault passphrase cannot be empty".to_owned(),
            ));
        }

        let mut salt = [0u8; SALT_LEN];
        let mut nonce_bytes = [0u8; NONCE_LEN];
        let mut rng = rand::rng();
        rng.fill_bytes(&mut salt);
        rng.fill_bytes(&mut nonce_bytes);

        let key = derive_key(
            passphrase.as_bytes(),
            &salt,
            self.m_cost_kib,
            self.t_cost,
            self.p_cost,
        )?;

        let mut header = Vec::with_capacity(HEADER_LEN);
        header.extend_from_slice(VAULT_MAGIC);
        header.push(VAULT_VERSION);
        header.extend_from_slice(&self.m_cost_kib.to_le_bytes());
        header.extend_from_slice(&self.t_cost.to_le_bytes());
        header.extend_from_slice(&self.p_cost.to_le_bytes());
        header.extend_from_slice(&salt);
        header.extend_from_slice(&nonce_bytes);

        let plaintext = Zeroizing::new(
            serde_json::to_vec(payload)
                .map_err(|err| StorageError::Vault(format!("serialize error: {err}")))?,
        );

        let cipher = XChaCha20Poly1305::new((&*key).into());
        let nonce = XNonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext.as_slice(),
                    aad: &header,
                },
            )
            .map_err(|_| StorageError::Vault("encryption failed".to_owned()))?;

        let mut blob = Vec::with_capacity(header.len() + ciphertext.len());
        blob.extend_from_slice(&header);
        blob.extend_from_slice(&ciphertext);

        write_bytes_atomic(&self.path, &blob)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600));
        }

        Ok(())
    }

    fn load_payload(&self, passphrase: &str) -> StorageResult<VaultPayload> {
        if passphrase.is_empty() {
            return Err(StorageError::Vault(
                "vault passphrase cannot be empty".to_owned(),
            ));
        }

        let blob = fs::read(&self.path).map_err(|source| StorageError::Io {
            path: self.path.clone(),
            source,
        })?;

        if blob.len() < HEADER_LEN + 16 {
            return Err(StorageError::Vault(
                "vault file is truncated or corrupted".to_owned(),
            ));
        }

        let header = &blob[..HEADER_LEN];
        if &header[0..4] != VAULT_MAGIC {
            return Err(StorageError::Vault(
                "invalid vault header magic".to_owned(),
            ));
        }
        if header[4] != VAULT_VERSION {
            return Err(StorageError::Vault(format!(
                "unsupported vault version {}",
                header[4]
            )));
        }

        let m_cost = u32::from_le_bytes([header[5], header[6], header[7], header[8]]);
        let t_cost = u32::from_le_bytes([header[9], header[10], header[11], header[12]]);
        let p_cost = u32::from_le_bytes([header[13], header[14], header[15], header[16]]);
        let salt = &header[17..17 + SALT_LEN];
        let nonce_bytes = &header[17 + SALT_LEN..HEADER_LEN];
        let ciphertext = &blob[HEADER_LEN..];

        let key = derive_key(passphrase.as_bytes(), salt, m_cost, t_cost, p_cost)?;
        let cipher = XChaCha20Poly1305::new((&*key).into());
        let nonce = XNonce::from_slice(nonce_bytes);

        let plaintext = Zeroizing::new(
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: ciphertext,
                        aad: header,
                    },
                )
                .map_err(|_| {
                    StorageError::Vault(
                        "decryption failed: incorrect passphrase or corrupted vault".to_owned(),
                    )
                })?,
        );

        serde_json::from_slice(plaintext.as_slice())
            .map_err(|err| StorageError::Vault(format!("invalid vault payload: {err}")))
    }

    /// Removes the encrypted vault file from disk if it exists.
    pub fn delete(&self) -> StorageResult<()> {
        if self.path.exists() {
            fs::remove_file(&self.path).map_err(|source| StorageError::Io {
                path: self.path.clone(),
                source,
            })?;
        }
        Ok(())
    }
}

fn derive_key(
    passphrase: &[u8],
    salt: &[u8],
    m_cost_kib: u32,
    t_cost: u32,
    p_cost: u32,
) -> StorageResult<Zeroizing<[u8; 32]>> {
    // Reject absurd KDF parameters from tampered headers before allocating memory.
    if !(8..=1_048_576).contains(&m_cost_kib) || !(1..=32).contains(&t_cost) || !(1..=16).contains(&p_cost) {
        return Err(StorageError::Vault(
            "vault KDF parameters out of safe bounds".to_owned(),
        ));
    }

    let params = Params::new(m_cost_kib, t_cost, p_cost, Some(32))
        .map_err(|err| StorageError::Vault(format!("invalid Argon2id params: {err}")))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase, salt, &mut *key)
        .map_err(|err| StorageError::Vault(format!("Argon2id derivation failed: {err}")))?;
    Ok(key)
}

/// Generates a cryptographically random 32-byte (64-char lowercase hex) token
/// for authenticating the local loopback Browser Bridge WebSocket extension.
#[must_use]
pub fn generate_bridge_token() -> Zeroizing<String> {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Zeroizing::new(hex)
}

/// Loads an existing 64-char hex Browser Bridge token from `path`, or generates
/// and persists a fresh one with restricted permissions (`0600` on Unix).
pub fn load_or_create_bridge_token(path: &Path) -> StorageResult<Zeroizing<String>> {
    if path.is_file()
        && let Ok(raw) = fs::read_to_string(path)
    {
        let trimmed = raw.trim();
        if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(Zeroizing::new(trimmed.to_ascii_lowercase()));
        }
    }
    regenerate_bridge_token(path)
}

/// Generates a fresh 32-byte random hex Browser Bridge token and persists it
/// atomically to `path` (`0600` on Unix). Never written to `config.toml` or logs.
pub fn regenerate_bridge_token(path: &Path) -> StorageResult<Zeroizing<String>> {
    let token = generate_bridge_token();
    write_bytes_atomic(path, token.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn encrypted_vault_roundtrips_and_rejects_wrong_passphrase() {
        let dir = TempDir::new().unwrap();
        let vault_path = dir.path().join("vault").join("credentials.enc");
        let vault = EncryptedVault::new(&vault_path);

        let creds = TikTokCredentials::new("sess_secret_98765", "useast2a");
        vault.save(&creds, "correct-horse-battery-staple").unwrap();
        assert!(vault.exists());

        // Raw file on disk must not contain plaintext secrets.
        let raw_bytes = fs::read(&vault_path).unwrap();
        let raw_str = String::from_utf8_lossy(&raw_bytes);
        assert!(!raw_str.contains("sess_secret_98765"));
        assert!(!raw_str.contains("useast2a"));

        // Round-trip with correct passphrase succeeds.
        let loaded = vault.load("correct-horse-battery-staple").unwrap();
        assert_eq!(loaded, creds);

        // Wrong passphrase must fail AEAD authentication.
        let err = vault.load("wrong-passphrase").unwrap_err();
        assert!(matches!(err, StorageError::Vault(_)));
    }

    #[test]
    fn encrypted_vault_detects_header_tampering() {
        let dir = TempDir::new().unwrap();
        let vault_path = dir.path().join("vault").join("credentials.enc");
        let vault = EncryptedVault::new(&vault_path);

        let creds = TikTokCredentials::new("sess_tamper_test", "eu_west");
        vault.save(&creds, "strong-pass").unwrap();

        let mut bytes = fs::read(&vault_path).unwrap();
        // Flip a bit in the nonce/header area (bound via AAD).
        bytes[HEADER_LEN - 1] ^= 0x01;
        fs::write(&vault_path, &bytes).unwrap();

        assert!(vault.load("strong-pass").is_err());
    }

    #[test]
    fn credentials_debug_redacts_secrets_and_zeroizes_on_call() {
        let mut creds = TikTokCredentials::new("super_secret_cookie", "us_east");
        let dbg = format!("{creds:?}");
        assert!(!dbg.contains("super_secret_cookie"));
        assert!(!dbg.contains("us_east"));
        assert!(dbg.contains("[REDACTED]"));

        creds.zeroize();
        assert!(creds.session_id.is_empty());
        assert!(creds.tt_target_idc.is_empty());
    }

    #[test]
    fn signer_api_key_roundtrips_in_encrypted_vault_redacts_debug_and_zeroizes() {
        let dir = TempDir::new().unwrap();
        let vault_path = dir.path().join("vault").join("credentials.enc");
        let vault = EncryptedVault::new(&vault_path);

        let mut api_key = SignerApiKey::new("  euler_live_secret_key_999  ");
        assert_eq!(api_key.as_str(), "euler_live_secret_key_999");

        // Debug must redact the raw secret.
        let dbg = format!("{api_key:?}");
        assert!(!dbg.contains("euler_live_secret_key_999"));
        assert!(dbg.contains("[REDACTED]"));

        // Save alongside TikTokCredentials and verify both survive round-trip.
        let creds = TikTokCredentials::new("sess_abc", "us_east");
        vault.save(&creds, "vault-pass-123").unwrap();
        vault.save_signer_api_key(&api_key, "vault-pass-123").unwrap();

        // Raw encrypted file must not contain plaintext API key.
        let raw_bytes = fs::read(&vault_path).unwrap();
        let raw_str = String::from_utf8_lossy(&raw_bytes);
        assert!(!raw_str.contains("euler_live_secret_key_999"));

        let loaded_key = vault.load_signer_api_key("vault-pass-123").unwrap();
        assert_eq!(loaded_key, Some(api_key.clone()));
        assert_eq!(vault.load("vault-pass-123").unwrap(), creds);

        // Clearing API key removes it while preserving TikTokCredentials.
        vault.clear_signer_api_key("vault-pass-123").unwrap();
        assert_eq!(vault.load_signer_api_key("vault-pass-123").unwrap(), None);
        assert_eq!(vault.load("vault-pass-123").unwrap(), creds);

        // Zeroization wipes in-memory secret.
        api_key.zeroize();
        assert!(api_key.is_empty());
        assert_eq!(format!("{api_key:?}"), "SignerApiKey(\"<empty>\")");
    }

    #[test]
    fn parses_combined_session_id_and_tt_target_idc_format() {
        let combined = TikTokCredentials::new("  sess_v7_token | useast2a  ", "");
        assert_eq!(combined.session_id, "sess_v7_token");
        assert_eq!(combined.tt_target_idc, "useast2a");
        assert_eq!(
            combined.to_combined_zeroizing().as_str(),
            "sess_v7_token|useast2a"
        );

        let via_helper = TikTokCredentials::parse_combined("sess_helper|eu_west");
        assert_eq!(via_helper.session_id, "sess_helper");
        assert_eq!(via_helper.tt_target_idc, "eu_west");

        // Plain sessionid remains 100% backward-compatible.
        let plain = TikTokCredentials::new("sess_plain_only", "");
        assert_eq!(plain.session_id, "sess_plain_only");
        assert!(plain.tt_target_idc.is_empty());
        assert_eq!(plain.to_combined_zeroizing().as_str(), "sess_plain_only");

        // Explicit tt_target_idc overrides embedded suffix when both are provided.
        let explicit = TikTokCredentials::new("sess_override|old_idc", "new_idc");
        assert_eq!(explicit.session_id, "sess_override");
        assert_eq!(explicit.tt_target_idc, "new_idc");
    }

    #[test]
    fn bridge_token_generates_loads_and_rotates_64_hex_chars() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(".bridge_token");

        let t1 = load_or_create_bridge_token(&path).unwrap();
        assert_eq!(t1.len(), 64);
        assert!(t1.bytes().all(|b| b.is_ascii_hexdigit()));

        let t1_reloaded = load_or_create_bridge_token(&path).unwrap();
        assert_eq!(t1_reloaded.as_str(), t1.as_str());

        let t2 = regenerate_bridge_token(&path).unwrap();
        assert_eq!(t2.len(), 64);
        assert_ne!(t2.as_str(), t1.as_str());
    }
}
