//! Moving what this app kept while it was named Cervus to the places Juiz uses.

use std::path::{Path, PathBuf};

use crate::directories::base_data_directory;
use crate::{ConnectionStore, PasswordStore, SecretKind, StoreError};

/// The keychain service the passwords were saved under while this app was named Cervus. Only read and cleared, by
/// [`move_from_cervus`].
pub const CERVUS_KEYCHAIN_SERVICE: &str = "local.cervus.gpui";

#[cfg(any(target_os = "macos", target_os = "windows"))]
const CERVUS_DIRECTORY_NAME: &str = "Cervus-GPUI";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const CERVUS_DIRECTORY_NAME: &str = "cervus-gpui";

/// Where this app kept its files while it was named Cervus: `~/Library/Application Support/Cervus-GPUI` on macOS,
/// `%APPDATA%\Cervus-GPUI` on Windows and `$XDG_DATA_HOME/cervus-gpui` elsewhere.
pub fn cervus_application_support_directory() -> PathBuf {
    base_data_directory().join(CERVUS_DIRECTORY_NAME)
}

/// What [`move_from_cervus`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CervusMove {
    /// Database and SSH passwords moved to the new password store.
    pub passwords_moved: usize,
    /// Passwords that could not be moved, one message per secret. They stay in the old store.
    pub password_errors: Vec<String>,
}

/// Moves the data directory `from`, which Cervus used, to `to`, then moves each saved password of its connections
/// from `from_passwords` to `to_passwords`, removing it from `from_passwords` once `to_passwords` holds it. Does
/// nothing and returns `None` when `to` already exists or `from` does not, so it runs once.
pub fn move_from_cervus(from: &Path, to: &Path, from_passwords: &dyn PasswordStore, to_passwords: &dyn PasswordStore) -> Result<Option<CervusMove>, StoreError> {
    if to.exists() || !from.is_dir() {
        return Ok(None);
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(from, to)?;
    let mut moved = CervusMove::default();
    let profiles = match ConnectionStore::new(to.join("connections.json")).load() {
        Ok(profiles) => profiles,
        Err(error) => {
            moved.password_errors.push(format!("The saved passwords were not moved because the connections could not be read: {error}"));
            return Ok(Some(moved));
        }
    };
    for profile in profiles {
        for kind in SecretKind::ALL {
            let outcome = from_passwords.password(profile.id, kind).and_then(|password| match password.filter(|password| !password.is_empty()) {
                Some(password) => {
                    to_passwords.set_password(Some(&password), profile.id, kind)?;
                    from_passwords.set_password(None, profile.id, kind)?;
                    Ok(true)
                }
                None => Ok(false),
            });
            match outcome {
                Ok(true) => moved.passwords_moved += 1,
                Ok(false) => {}
                Err(error) => moved.password_errors.push(format!("The {} password of \"{}\" was not moved: {error}", kind.raw_value(), profile.name)),
            }
        }
    }
    Ok(Some(moved))
}
