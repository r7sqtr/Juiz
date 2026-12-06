use std::collections::HashSet;
use std::path::PathBuf;

use uuid::Uuid;

use crate::{ConnectionStore, PasswordStore, SecretKind, StoreError, swift_app_directory};

/// What an import from the Swift app did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportSummary {
    /// Connections added to this app's list.
    pub imported: usize,
    /// Connections left out because one with the same id was already saved.
    pub skipped: usize,
    /// Database and SSH passwords copied to this app's password store.
    pub passwords_copied: usize,
    /// Passwords that could not be read or written, one message per secret.
    pub password_errors: Vec<String>,
}

/// The Swift app's connection list: `~/Library/Application Support/Cervus/connections.json`.
pub fn swift_app_connections_file() -> PathBuf {
    swift_app_directory().join("connections.json")
}

/// Copies the connections in `source` (folders, tags and order included) to the end of `target`'s list, then
/// copies each of their saved passwords from `source_passwords` to `target_passwords`. The source file and the
/// source password store are only read. Connections whose id is already in `target` are left as they are, so
/// importing twice adds nothing.
pub fn import_connections(
    source: &ConnectionStore,
    source_passwords: &dyn PasswordStore,
    target: &ConnectionStore,
    target_passwords: &dyn PasswordStore,
) -> Result<ImportSummary, StoreError> {
    let incoming = source.load()?;
    let mut profiles = target.load()?;
    let mut known: HashSet<Uuid> = profiles.iter().map(|profile| profile.id).collect();
    let mut summary = ImportSummary::default();
    let mut added = Vec::new();
    for profile in incoming {
        if known.insert(profile.id) {
            added.push((profile.id, profile.name.clone()));
            profiles.push(profile);
        } else {
            summary.skipped += 1;
        }
    }
    summary.imported = added.len();
    if added.is_empty() {
        return Ok(summary);
    }
    target.save(&profiles)?;

    for (id, name) in added {
        for kind in SecretKind::ALL {
            let copied = source_passwords
                .password(id, kind)
                .and_then(|password| match password.filter(|password| !password.is_empty()) {
                    Some(password) => target_passwords.set_password(Some(&password), id, kind).map(|()| true),
                    None => Ok(false),
                });
            match copied {
                Ok(true) => summary.passwords_copied += 1,
                Ok(false) => {}
                Err(error) => summary.password_errors.push(format!(
                    "The {} password of \"{name}\" was not copied: {error}",
                    kind.raw_value()
                )),
            }
        }
    }
    Ok(summary)
}

/// Imports the Swift app's connections and passwords into `target` and `target_passwords`, reading
/// [`swift_app_connections_file`] and the keychain service [`crate::SWIFT_KEYCHAIN_SERVICE`]. Only macOS had
/// the Swift app; elsewhere this does nothing and returns an empty summary.
pub fn import_from_swift_app(
    target: &ConnectionStore,
    target_passwords: &dyn PasswordStore,
) -> Result<ImportSummary, StoreError> {
    #[cfg(target_os = "macos")]
    {
        let source = ConnectionStore::new(swift_app_connections_file());
        let source_passwords = crate::KeychainPasswordStore::new(crate::SWIFT_KEYCHAIN_SERVICE);
        import_connections(&source, &source_passwords, target, target_passwords)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (target, target_passwords);
        Ok(ImportSummary::default())
    }
}
