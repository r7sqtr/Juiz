use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::files::{create_private_directory, is_not_found, iso8601, open_private_for_append, serialize_uuid, uuid_string, write_private_file};
use crate::{StoreError, application_support_directory};

/// One statement run from the SQL editor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryHistoryEntry {
    #[serde(serialize_with = "serialize_uuid")]
    pub id: Uuid,
    /// When it ran. Saved to whole seconds, as the Swift app does.
    #[serde(with = "iso8601")]
    pub date: SystemTime,
    pub sql: String,
    pub succeeded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_milliseconds: Option<i64>,
    /// The database (MySQL) or schema (PostgreSQL) selected when it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

impl QueryHistoryEntry {
    /// An entry with a fresh id, dated now, without duration or namespace.
    pub fn new(sql: impl Into<String>, succeeded: bool) -> Self {
        Self {
            id: Uuid::new_v4(),
            date: SystemTime::now(),
            sql: sql.into(),
            succeeded,
            duration_milliseconds: None,
            namespace: None,
        }
    }
}

/// Keeps the SQL editor's history per connection as JSON Lines (`<connection id>.jsonl`), readable only by the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryHistoryStore {
    directory: PathBuf,
}

impl QueryHistoryStore {
    /// Entries kept per connection.
    pub const LIMIT: usize = 2_000;
    const COMPACTION_SIZE: u64 = 4_000_000;

    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self { directory: directory.into() }
    }

    /// `history` in [`application_support_directory`].
    pub fn default_directory() -> PathBuf {
        application_support_directory().join("history")
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Entries for a connection, newest first, at most [`Self::LIMIT`]. Lines that cannot be read are skipped.
    pub fn load(&self, profile_id: Uuid) -> Result<Vec<QueryHistoryEntry>, StoreError> {
        let text = match std::fs::read_to_string(self.file_path(profile_id)) {
            Ok(text) => text,
            Err(error) if is_not_found(&error) => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let entries: Vec<QueryHistoryEntry> =
            text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        let skipped = entries.len().saturating_sub(Self::LIMIT);
        Ok(entries.into_iter().skip(skipped).rev().collect())
    }

    /// Appends entries, trimming the file back to [`Self::LIMIT`] once it grows well past it.
    pub fn append(&self, entries: &[QueryHistoryEntry], profile_id: Uuid) -> Result<(), StoreError> {
        if entries.is_empty() {
            return Ok(());
        }
        let text = Self::lines(entries.iter())?;
        create_private_directory(&self.directory)?;
        let mut file = open_private_for_append(&self.file_path(profile_id))?;
        file.write_all(text.as_bytes())?;
        if file.metadata()?.len() > Self::COMPACTION_SIZE {
            self.compact(profile_id)?;
        }
        Ok(())
    }

    /// Replaces the SQL of saved entries with what `change` returns, where it returns something.
    pub fn rewrite_sql(&self, profile_id: Uuid, change: impl Fn(&str) -> Option<String>) -> Result<(), StoreError> {
        let mut entries = self.load(profile_id)?;
        let mut has_changed = false;
        for entry in &mut entries {
            if let Some(sql) = change(&entry.sql) {
                entry.sql = sql;
                has_changed = true;
            }
        }
        if has_changed {
            write_private_file(&self.file_path(profile_id), Self::lines(entries.iter().rev())?.as_bytes())?;
        }
        Ok(())
    }

    pub fn clear(&self, profile_id: Uuid) -> Result<(), StoreError> {
        match std::fs::remove_file(self.file_path(profile_id)) {
            Err(error) if !is_not_found(&error) => Err(error.into()),
            _ => Ok(()),
        }
    }

    fn compact(&self, profile_id: Uuid) -> Result<(), StoreError> {
        let kept = self.load(profile_id)?;
        let text = Self::lines(kept.iter().rev())?;
        write_private_file(&self.file_path(profile_id), text.as_bytes())?;
        Ok(())
    }

    fn lines<'a>(entries: impl Iterator<Item = &'a QueryHistoryEntry>) -> Result<String, StoreError> {
        let mut text = String::new();
        for entry in entries {
            text.push_str(&serde_json::to_string(entry)?);
            text.push('\n');
        }
        Ok(text)
    }

    fn file_path(&self, profile_id: Uuid) -> PathBuf {
        self.directory.join(format!("{}.jsonl", uuid_string(profile_id)))
    }
}

impl Default for QueryHistoryStore {
    fn default() -> Self {
        Self::new(Self::default_directory())
    }
}
