use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};

use uuid::Uuid;

use crate::KEYCHAIN_SERVICE;
use crate::files::uuid_string;

/// Which secret of a connection is meant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SecretKind {
    Database,
    Ssh,
}

impl SecretKind {
    pub const ALL: [SecretKind; 2] = [SecretKind::Database, SecretKind::Ssh];

    /// `database` or `ssh`.
    pub fn raw_value(self) -> &'static str {
        match self {
            SecretKind::Database => "database",
            SecretKind::Ssh => "ssh",
        }
    }
}

/// Why a password could not be read or written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasswordStoreError {
    pub message: String,
}

impl fmt::Display for PasswordStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Keychain error: {}", self.message)
    }
}

impl std::error::Error for PasswordStoreError {}

impl From<keyring::Error> for PasswordStoreError {
    fn from(error: keyring::Error) -> Self {
        Self { message: error.to_string() }
    }
}

/// Where connection secrets are kept, keyed by connection id and kind.
pub trait PasswordStore: Send + Sync {
    fn password(&self, profile_id: Uuid, kind: SecretKind) -> Result<Option<String>, PasswordStoreError>;

    /// Stores `password`, or removes the entry when it is `None` or empty.
    fn set_password(&self, password: Option<&str>, profile_id: Uuid, kind: SecretKind) -> Result<(), PasswordStoreError>;

    /// The database password of a connection.
    fn database_password(&self, profile_id: Uuid) -> Result<Option<String>, PasswordStoreError> {
        self.password(profile_id, SecretKind::Database)
    }

    /// Stores or removes the database password of a connection.
    fn set_database_password(&self, password: Option<&str>, profile_id: Uuid) -> Result<(), PasswordStoreError> {
        self.set_password(password, profile_id, SecretKind::Database)
    }
}

/// The keychain account of a secret, as the Swift app named it: the uppercase connection id for the database
/// password, and the id followed by `.ssh` for the SSH password.
pub fn keychain_account(profile_id: Uuid, kind: SecretKind) -> String {
    match kind {
        SecretKind::Database => uuid_string(profile_id),
        SecretKind::Ssh => format!("{}.{}", uuid_string(profile_id), kind.raw_value()),
    }
}

/// Passwords in the operating system's credential store (the login keychain on macOS, the Credential Manager
/// on Windows, the Secret Service elsewhere): one generic password per secret under `service`, with the account
/// from [`keychain_account`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeychainPasswordStore {
    service: String,
}

impl KeychainPasswordStore {
    pub fn new(service: impl Into<String>) -> Self {
        Self { service: service.into() }
    }

    pub fn service(&self) -> &str {
        &self.service
    }

    fn entry(&self, profile_id: Uuid, kind: SecretKind) -> Result<keyring::Entry, PasswordStoreError> {
        Ok(keyring::Entry::new(&self.service, &keychain_account(profile_id, kind))?)
    }
}

impl Default for KeychainPasswordStore {
    /// The store under [`KEYCHAIN_SERVICE`].
    fn default() -> Self {
        Self::new(KEYCHAIN_SERVICE)
    }
}

impl PasswordStore for KeychainPasswordStore {
    fn password(&self, profile_id: Uuid, kind: SecretKind) -> Result<Option<String>, PasswordStoreError> {
        match self.entry(profile_id, kind)?.get_secret() {
            Ok(secret) => Ok(Some(String::from_utf8_lossy(&secret).into_owned())),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn set_password(&self, password: Option<&str>, profile_id: Uuid, kind: SecretKind) -> Result<(), PasswordStoreError> {
        let entry = self.entry(profile_id, kind)?;
        match password.filter(|password| !password.is_empty()) {
            Some(password) => Ok(entry.set_password(password)?),
            None => match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(error) => Err(error.into()),
            },
        }
    }
}

/// A password store that forgets everything when the process ends. For tests and previews.
#[derive(Default)]
pub struct InMemoryPasswordStore {
    passwords: Mutex<HashMap<String, String>>,
}

impl InMemoryPasswordStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn key(profile_id: Uuid, kind: SecretKind) -> String {
        format!("{}.{}", uuid_string(profile_id), kind.raw_value())
    }
}

impl PasswordStore for InMemoryPasswordStore {
    fn password(&self, profile_id: Uuid, kind: SecretKind) -> Result<Option<String>, PasswordStoreError> {
        let passwords = self.passwords.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(passwords.get(&Self::key(profile_id, kind)).cloned())
    }

    fn set_password(&self, password: Option<&str>, profile_id: Uuid, kind: SecretKind) -> Result<(), PasswordStoreError> {
        let key = Self::key(profile_id, kind);
        let mut passwords = self.passwords.lock().unwrap_or_else(PoisonError::into_inner);
        match password.filter(|password| !password.is_empty()) {
            Some(password) => passwords.insert(key, password.to_string()),
            None => passwords.remove(&key),
        };
        Ok(())
    }
}
