//! Secret values live in the operating system's credential store
//! (macOS Keychain, Windows Credential Manager, Secret Service on Linux),
//! never in collection, environment or history files.

use std::collections::HashMap;
use std::sync::Mutex;

/// Service name used for all entries in the OS credential store.
pub const SERVICE: &str = "dev.oxide.api";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretError {
    #[error("no credential store is available on this system ({0})")]
    Unavailable(String),
    #[error("credential store error: {0}")]
    Store(String),
}

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError>;
    fn set(&self, key: &str, value: &str) -> Result<(), SecretError>;
    /// Deleting a missing entry is not an error.
    fn delete(&self, key: &str) -> Result<(), SecretError>;
}

/// The platform credential store via `keyring`.
pub struct KeyringStore;

impl KeyringStore {
    /// Returns the store, or why it cannot be used (e.g. no Secret Service running).
    pub fn open() -> Result<Self, SecretError> {
        match keyring::Entry::store_status() {
            Ok(()) => Ok(Self),
            Err(e) => Err(SecretError::Unavailable(e.to_string())),
        }
    }

    fn entry(key: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(SERVICE, key).map_err(|e| SecretError::Store(e.to_string()))
    }
}

impl SecretStore for KeyringStore {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
        match Self::entry(key)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretError::Store(e.to_string())),
        }
    }

    fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        Self::entry(key)?
            .set_password(value)
            .map_err(|e| SecretError::Store(e.to_string()))
    }

    fn delete(&self, key: &str) -> Result<(), SecretError> {
        match Self::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError::Store(e.to_string())),
        }
    }
}

/// Process-local store, for tests and for running without a credential store.
#[derive(Default)]
pub struct MemoryStore {
    values: Mutex<HashMap<String, String>>,
}

impl MemoryStore {
    /// Whether any entry holds this value (for tests).
    pub fn contains_value(&self, value: &str) -> bool {
        self.values.lock().unwrap().values().any(|v| v == value)
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
        Ok(self.values.lock().unwrap().get(key).cloned())
    }
    fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        self.values.lock().unwrap().insert(key.into(), value.into());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<(), SecretError> {
        self.values.lock().unwrap().remove(key);
        Ok(())
    }
}

/// A store that is not there: every write fails, reads find nothing.
/// Used when the OS store cannot be opened, so that secrets are reported as
/// not saved instead of silently landing on disk.
pub struct UnavailableStore(pub String);

impl SecretStore for UnavailableStore {
    fn get(&self, _key: &str) -> Result<Option<String>, SecretError> {
        Err(SecretError::Unavailable(self.0.clone()))
    }
    fn set(&self, _key: &str, _value: &str) -> Result<(), SecretError> {
        Err(SecretError::Unavailable(self.0.clone()))
    }
    fn delete(&self, _key: &str) -> Result<(), SecretError> {
        Ok(())
    }
}

pub(crate) fn request_key(request_id: &str, slot: &str) -> String {
    format!("request/{request_id}/{slot}")
}

pub(crate) fn env_key(env_id: &str, var: &str) -> String {
    format!("env/{env_id}/{var}")
}

pub(crate) fn collection_key(collection_id: &str, var: &str) -> String {
    format!("collection/{collection_id}/{var}")
}

/// Credential-store key of an auth secret of a collection (`owner` = "collection-auth")
/// or folder (`owner` = "folder-auth").
pub(crate) fn auth_key(owner: &str, id: &str, slot: &str) -> String {
    format!("{owner}/{id}/{slot}")
}
