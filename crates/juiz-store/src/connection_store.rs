use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::files::{create_private_directory, is_not_found, sorted_json, write_private_file};
use crate::{ConnectionProfile, StoreError, application_support_directory};

const CURRENT_VERSION: i64 = 1;

#[derive(Serialize)]
struct DocumentOut<'a> {
    version: i64,
    connections: &'a [ConnectionProfile],
}

#[derive(Deserialize)]
struct DocumentVersion {
    version: i64,
}

#[derive(Deserialize)]
struct DocumentIn {
    connections: Vec<ConnectionProfile>,
}

/// Reads and writes the saved connection list as JSON, in the Swift app's format:
/// `{"connections": [...], "version": 1}` with sorted keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionStore {
    file_path: PathBuf,
}

impl ConnectionStore {
    pub fn new(file_path: impl Into<PathBuf>) -> Self {
        Self { file_path: file_path.into() }
    }

    /// `connections.json` in [`application_support_directory`].
    pub fn default_file_path() -> PathBuf {
        application_support_directory().join("connections.json")
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    /// The saved connections, or an empty list when nothing has been saved yet.
    pub fn load(&self) -> Result<Vec<ConnectionProfile>, StoreError> {
        let data = match std::fs::read(&self.file_path) {
            Ok(data) => data,
            Err(error) if is_not_found(&error) => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let DocumentVersion { version } = serde_json::from_slice(&data)?;
        if version > CURRENT_VERSION {
            return Err(StoreError::UnsupportedVersion(version));
        }
        let document: DocumentIn = serde_json::from_slice(&data)?;
        Ok(document.connections)
    }

    /// Replaces the saved list. The file is written atomically and readable only by the user.
    pub fn save(&self, profiles: &[ConnectionProfile]) -> Result<(), StoreError> {
        let data = sorted_json(&DocumentOut { version: CURRENT_VERSION, connections: profiles }, true)?;
        if let Some(parent) = self.file_path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            create_private_directory(parent)?;
        }
        write_private_file(&self.file_path, &data)?;
        Ok(())
    }
}

impl Default for ConnectionStore {
    fn default() -> Self {
        Self::new(Self::default_file_path())
    }
}
