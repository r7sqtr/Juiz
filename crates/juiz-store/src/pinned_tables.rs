use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

use crate::StoreError;
use crate::files::{create_private_directory, sorted_json, uuid_string, write_private_file};

/// Keeps the tables pinned to the top of the sidebar, per connection and schema, in one small file.
#[derive(Debug)]
pub struct PinnedTableStore {
    file_path: PathBuf,
    cache: Mutex<Option<HashMap<String, BTreeSet<String>>>>,
}

impl PinnedTableStore {
    pub fn new(file_path: impl Into<PathBuf>) -> Self {
        Self { file_path: file_path.into(), cache: Mutex::new(None) }
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    /// The key of a schema's pinned tables: connection id and schema, separated by U+001F.
    pub fn key(profile_id: Uuid, schema: &str) -> String {
        format!("{}\u{1F}{}", uuid_string(profile_id), schema)
    }

    pub fn pinned(&self, key: &str) -> BTreeSet<String> {
        let mut cache = self.lock();
        Self::loaded(&mut cache, &self.file_path).get(key).cloned().unwrap_or_default()
    }

    /// Saves the schema's pinned tables, or forgets the schema when none are pinned.
    pub fn set_pinned(&self, tables: BTreeSet<String>, key: &str) -> Result<(), StoreError> {
        let mut cache = self.lock();
        let pinned = Self::loaded(&mut cache, &self.file_path);
        if pinned.get(key).map_or(tables.is_empty(), |saved| *saved == tables) {
            return Ok(());
        }
        if tables.is_empty() {
            pinned.remove(key);
        } else {
            pinned.insert(key.to_string(), tables);
        }
        let data = sorted_json(pinned, false)?;
        if let Some(parent) = self.file_path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            create_private_directory(parent)?;
        }
        write_private_file(&self.file_path, &data)?;
        Ok(())
    }

    /// Forgets everything saved for a connection.
    pub fn forget_connection(&self, profile_id: Uuid) -> Result<(), StoreError> {
        let mut cache = self.lock();
        let pinned = Self::loaded(&mut cache, &self.file_path);
        let prefix = format!("{}\u{1F}", uuid_string(profile_id));
        let count = pinned.len();
        pinned.retain(|key, _| !key.starts_with(&prefix));
        if pinned.len() == count {
            return Ok(());
        }
        let data = sorted_json(pinned, false)?;
        write_private_file(&self.file_path, &data)?;
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, Option<HashMap<String, BTreeSet<String>>>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn loaded<'a>(cache: &'a mut Option<HashMap<String, BTreeSet<String>>>, file_path: &Path) -> &'a mut HashMap<String, BTreeSet<String>> {
        cache.get_or_insert_with(|| std::fs::read(file_path).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default())
    }
}
