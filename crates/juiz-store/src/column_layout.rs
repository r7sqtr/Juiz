use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::files::{create_private_directory, sorted_json, uuid_string, write_private_file};
use crate::{StoreError, application_support_directory};

/// How the user arranged a table's columns in the grid.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ColumnLayout {
    /// Column names from left to right. Columns not listed keep their place after the listed ones.
    pub order: Vec<String>,
    pub widths: BTreeMap<String, f64>,
    pub hidden: BTreeSet<String>,
}

impl ColumnLayout {
    pub fn is_empty(&self) -> bool {
        self.order.is_empty() && self.widths.is_empty() && self.hidden.is_empty()
    }

    /// `columns` rearranged by `order`: listed columns first in that order, then the others as they came.
    pub fn arranged(&self, columns: &[String]) -> Vec<String> {
        let present: HashSet<&str> = columns.iter().map(String::as_str).collect();
        let listed: Vec<&String> = self.order.iter().filter(|column| present.contains(column.as_str())).collect();
        let listed_set: HashSet<&str> = listed.iter().map(|column| column.as_str()).collect();
        listed
            .into_iter()
            .chain(columns.iter().filter(|column| !listed_set.contains(column.as_str())))
            .cloned()
            .collect()
    }
}

/// Keeps column layouts per connection and table in one small file.
#[derive(Debug)]
pub struct ColumnLayoutStore {
    file_path: PathBuf,
    cache: Mutex<Option<HashMap<String, ColumnLayout>>>,
}

static SHARED: LazyLock<ColumnLayoutStore> = LazyLock::new(ColumnLayoutStore::default);

impl ColumnLayoutStore {
    pub fn new(file_path: impl Into<PathBuf>) -> Self {
        Self { file_path: file_path.into(), cache: Mutex::new(None) }
    }

    /// The store at [`Self::default_file_path`], shared by the whole app.
    pub fn shared() -> &'static ColumnLayoutStore {
        &SHARED
    }

    /// `column-layouts.json` in [`application_support_directory`].
    pub fn default_file_path() -> PathBuf {
        application_support_directory().join("column-layouts.json")
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    /// The key of a table's layout: connection id, schema and table, separated by U+001F.
    pub fn key(profile_id: Uuid, schema: Option<&str>, table: &str) -> String {
        format!("{}\u{1F}{}\u{1F}{}", uuid_string(profile_id), schema.unwrap_or(""), table)
    }

    pub fn layout(&self, key: &str) -> Option<ColumnLayout> {
        let mut cache = self.lock();
        Self::loaded(&mut cache, &self.file_path).get(key).cloned()
    }

    /// Saves `layout`, or forgets the table's layout when it is empty.
    pub fn set_layout(&self, layout: ColumnLayout, key: &str) -> Result<(), StoreError> {
        let mut cache = self.lock();
        let layouts = Self::loaded(&mut cache, &self.file_path);
        if layouts.get(key) == Some(&layout) {
            return Ok(());
        }
        if layout.is_empty() {
            layouts.remove(key);
        } else {
            layouts.insert(key.to_string(), layout);
        }
        let data = sorted_json(layouts, false)?;
        if let Some(parent) = self.file_path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            create_private_directory(parent)?;
        }
        write_private_file(&self.file_path, &data)?;
        Ok(())
    }

    /// Forgets everything saved for a connection.
    pub fn forget_connection(&self, profile_id: Uuid) -> Result<(), StoreError> {
        let mut cache = self.lock();
        let layouts = Self::loaded(&mut cache, &self.file_path);
        let prefix = format!("{}\u{1F}", uuid_string(profile_id));
        let count = layouts.len();
        layouts.retain(|key, _| !key.starts_with(&prefix));
        if layouts.len() == count {
            return Ok(());
        }
        let data = sorted_json(layouts, false)?;
        write_private_file(&self.file_path, &data)?;
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, Option<HashMap<String, ColumnLayout>>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn loaded<'a>(
        cache: &'a mut Option<HashMap<String, ColumnLayout>>,
        file_path: &Path,
    ) -> &'a mut HashMap<String, ColumnLayout> {
        cache.get_or_insert_with(|| {
            std::fs::read(file_path).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default()
        })
    }
}

impl Default for ColumnLayoutStore {
    fn default() -> Self {
        Self::new(Self::default_file_path())
    }
}
