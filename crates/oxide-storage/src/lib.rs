//! Local persistence for Oxide API.
//!
//! - [`files`]: collections and environments as TOML files, one file per request
//! - [`secret_store`]: secret values in the OS credential store, never in files
//! - [`history`]: sent requests in SQLite, secrets removed, size and age limited
//! - [`settings`]: UI preferences
//!
//! Nothing here talks to the network.

pub mod files;
mod fsutil;
pub mod history;
pub mod secret_store;
pub mod settings;

use std::path::PathBuf;

pub use files::{FileStore, Note, StorageError};
pub use history::{History, HistoryEntry, HistoryError, HistoryLimits, Outcome};
pub use secret_store::{KeyringStore, MemoryStore, SecretError, SecretStore, UnavailableStore};
pub use settings::{Settings, ThemeChoice};

/// The directory for the user's data: `OXIDE_DATA_DIR` if set, otherwise the
/// platform's data directory (`~/.local/share/oxide-api`,
/// `~/Library/Application Support/Oxide API`, `%APPDATA%\Oxide API`).
pub fn default_data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("OXIDE_DATA_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let name = if cfg!(any(target_os = "macos", windows)) {
        "Oxide API"
    } else {
        "oxide-api"
    };
    dirs::data_dir().map(|d| d.join(name))
}
