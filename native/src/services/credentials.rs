//! Secret references for AI providers and backup scheduling.
//!
//! The references are frozen by the Electron build and must keep matching, or
//! a workspace loses access to keys it already stored:
//!
//! * AI provider key: service `researchos`, account (username)
//!   `researchos/provider/<providerId>/api-key` (`modules/ai/secrets.ts`).
//! * Backup schedule: service `researchos.backup`, account `backup.<sha256>`
//!   where the digest covers the workspace root string followed by the bytes of
//!   the `.researchos` marker. A rotation appends `.<uuid>`.
//!
//! Desktop builds use the platform credential store. Tests can supply
//! an isolated store without accessing the user's credentials.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use crate::contracts::{AppError, ErrorCode};
use crate::storage::sha256;

/// Service name used by Electron's keyring adapter for provider keys.
pub const PROVIDER_SERVICE: &str = "researchos";
/// Service name used by Electron's keyring adapter for backup schedules.
pub const BACKUP_SERVICE: &str = "researchos.backup";

/// One OS credential entry: the service and its account name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyringEntry {
    pub service: String,
    pub account: String,
}

impl KeyringEntry {
    pub fn new(service: impl Into<String>, account: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
        }
    }
}

/// OS credential store contract. There is deliberately no list operation.
pub trait SecretStore: Send + Sync {
    fn set(&self, entry: &KeyringEntry, secret: &str) -> Result<(), AppError>;
    /// `None` is "no secret stored", which keeps the reference intact for an
    /// explicit reauthorization.
    fn get(&self, entry: &KeyringEntry) -> Result<Option<String>, AppError>;
    /// `Ok(false)` means the entry did not exist.
    fn delete(&self, entry: &KeyringEntry) -> Result<bool, AppError>;
}

/// The frozen reference for one provider key.
pub fn provider_key_ref(provider_id: &str) -> Result<KeyringEntry, AppError> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() || provider_id.contains('/') {
        return Err(AppError::new(
            ErrorCode::InvalidArgument,
            "provider id must be a non-empty name without '/'",
        ));
    }
    Ok(KeyringEntry::new(
        PROVIDER_SERVICE,
        format!("researchos/provider/{provider_id}/api-key"),
    ))
}

/// The frozen account name for one workspace's backup schedule.
///
/// `marker` is the raw content of `<root>/.researchos`, exactly the bytes
/// Electron hashes. `rotation` is the optional UUID suffix Electron appends
/// when it rotates a schedule so the previous credential can still be removed.
pub fn backup_account(
    root: &Path,
    marker: &[u8],
    rotation: Option<&str>,
) -> Result<String, AppError> {
    let mut input = root.to_string_lossy().as_bytes().to_vec();
    input.extend_from_slice(marker);
    let digest = sha256::hex_digest(&input);
    match rotation {
        None => Ok(format!("backup.{digest}")),
        Some(uuid) => {
            if !is_uuid_like(uuid) {
                return Err(AppError::new(
                    ErrorCode::InvalidArgument,
                    "backup credential rotation must be a UUID",
                ));
            }
            Ok(format!("backup.{digest}.{uuid}"))
        }
    }
}

/// `<config>.backup-<digest>` — the schedule file Electron writes next to the
/// app config. The digest is the same workspace digest used in the account.
pub fn backup_schedule_file(config: &Path, root: &Path, marker: &[u8]) -> std::path::PathBuf {
    let mut input = root.to_string_lossy().as_bytes().to_vec();
    input.extend_from_slice(marker);
    let digest = sha256::hex_digest(&input);
    let mut name = config.as_os_str().to_owned();
    name.push(".backup-");
    name.push(digest);
    std::path::PathBuf::from(name)
}

fn is_uuid_like(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        match index {
            8 | 13 | 18 | 23 => {
                if *byte != b'-' {
                    return false;
                }
            }
            _ => {
                if !byte.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    true
}

/// The production answer while no OS adapter is registered: refuse, never fall
/// back to a file. The reference itself is still derived and reported so the
/// renderer can show which key is missing.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableSecretStore;

impl SecretStore for UnavailableSecretStore {
    fn set(&self, _entry: &KeyringEntry, _secret: &str) -> Result<(), AppError> {
        Err(secret_unavailable())
    }

    fn get(&self, _entry: &KeyringEntry) -> Result<Option<String>, AppError> {
        Err(secret_unavailable())
    }

    fn delete(&self, _entry: &KeyringEntry) -> Result<bool, AppError> {
        Err(secret_unavailable())
    }
}

fn secret_unavailable() -> AppError {
    AppError::new(ErrorCode::SecretUnavailable, "os secret store unavailable")
}

/// In-memory store for tests and the CLI dry-run path. Values live only for the
/// process lifetime and are never written to disk or logged.
#[derive(Debug, Default)]
pub struct MemorySecretStore {
    entries: Mutex<BTreeMap<(String, String), String>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl SecretStore for MemorySecretStore {
    fn set(&self, entry: &KeyringEntry, secret: &str) -> Result<(), AppError> {
        if secret.is_empty() {
            return Err(AppError::new(
                ErrorCode::InvalidArgument,
                "secret must not be empty",
            ));
        }
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                (entry.service.clone(), entry.account.clone()),
                secret.to_owned(),
            );
        Ok(())
    }

    fn get(&self, entry: &KeyringEntry) -> Result<Option<String>, AppError> {
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(entry.service.clone(), entry.account.clone()))
            .cloned())
    }

    fn delete(&self, entry: &KeyringEntry) -> Result<bool, AppError> {
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(entry.service.clone(), entry.account.clone()))
            .is_some())
    }
}

/// Production uses the platform keyring. Isolated QA profiles are never allowed
/// to read or write entries belonging to the signed-in operating system user.
pub struct PlatformSecrets;
fn native_entry(entry: &KeyringEntry) -> Result<keyring::Entry, AppError> {
    keyring::Entry::new(&entry.service, &entry.account).map_err(|_| secret_unavailable())
}
impl SecretStore for PlatformSecrets {
    fn get(&self, entry: &KeyringEntry) -> Result<Option<String>, AppError> {
        match native_entry(entry)?.get_password() {
            Ok(val) => Ok(Some(val)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(secret_unavailable()),
        }
    }
    fn set(&self, entry: &KeyringEntry, secret: &str) -> Result<(), AppError> {
        native_entry(entry)?
            .set_password(secret)
            .map_err(|_| secret_unavailable())
    }
    fn delete(&self, entry: &KeyringEntry) -> Result<bool, AppError> {
        match native_entry(entry)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(_) => Err(secret_unavailable()),
        }
    }
}
pub fn secrets() -> &'static dyn SecretStore {
    static MEMORY: std::sync::LazyLock<MemorySecretStore> =
        std::sync::LazyLock::new(MemorySecretStore::new);
    if std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() {
        if std::env::var_os("RESEARCHOS_TEST_SECRETS").is_some() {
            return &*MEMORY;
        }
        return &UnavailableSecretStore;
    }
    &PlatformSecrets
}
