use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::files::{
    create_private_directory, is_not_found, serialize_optional_uuid, serialize_uuid, sorted_json, uuid_string,
    write_private_file,
};
use crate::{StoreError, application_support_directory};

/// A query tab as it is restored the next time the connection opens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedQueryTab {
    #[serde(serialize_with = "serialize_uuid")]
    pub id: Uuid,
    pub title: String,
    /// The `.sql` file the tab was opened from or saved to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

impl SavedQueryTab {
    /// A tab with a fresh id that is not tied to a file.
    pub fn new(title: impl Into<String>) -> Self {
        Self { id: Uuid::new_v4(), title: title.into(), file_path: None }
    }
}

/// A connection's query tabs and which one is selected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryTabsDocument {
    pub tabs: Vec<SavedQueryTab>,
    #[serde(
        rename = "selectedID",
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_optional_uuid"
    )]
    pub selected_id: Option<Uuid>,
}

impl QueryTabsDocument {
    pub fn new(tabs: Vec<SavedQueryTab>, selected_id: Option<Uuid>) -> Self {
        Self { tabs, selected_id }
    }
}

/// Keeps a connection's query tabs and the text of each, so they come back the next time the connection opens.
/// Files live in `<directory>/<connection id>/`: `tabs.json` and one `<tab id>.sql` per tab, readable only by the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryTabStore {
    directory: PathBuf,
}

impl QueryTabStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self { directory: directory.into() }
    }

    /// `editors` in [`application_support_directory`].
    pub fn default_directory() -> PathBuf {
        application_support_directory().join("editors")
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// The saved tabs, or one empty "Query 1" tab when none were saved. Text saved by earlier versions
    /// (one editor per connection, `<directory>/<connection id>.sql`) becomes that first tab's text.
    pub fn load(&self, profile_id: Uuid) -> QueryTabsDocument {
        let saved = std::fs::read(self.folder(profile_id).join("tabs.json"))
            .ok()
            .and_then(|data| serde_json::from_slice::<QueryTabsDocument>(&data).ok())
            .filter(|document| !document.tabs.is_empty());
        if let Some(document) = saved {
            return document;
        }
        let tab = SavedQueryTab::new("Query 1");
        let legacy = self.directory.join(format!("{}.sql", uuid_string(profile_id)));
        if let Ok(text) = std::fs::read_to_string(legacy)
            && !text.is_empty()
        {
            let _ = self.save_text(&text, tab.id, profile_id);
        }
        QueryTabsDocument { selected_id: Some(tab.id), tabs: vec![tab] }
    }

    pub fn save(&self, document: &QueryTabsDocument, profile_id: Uuid) -> Result<(), StoreError> {
        let data = sorted_json(document, true)?;
        self.write(&data, &self.folder(profile_id).join("tabs.json"))
    }

    /// The tab's text, or an empty string when none was saved.
    pub fn text(&self, tab_id: Uuid, profile_id: Uuid) -> String {
        std::fs::read_to_string(self.text_path(tab_id, profile_id)).unwrap_or_default()
    }

    pub fn save_text(&self, text: &str, tab_id: Uuid, profile_id: Uuid) -> Result<(), StoreError> {
        self.write(text.as_bytes(), &self.text_path(tab_id, profile_id))
    }

    /// Forgets the tab's text. Text that was never saved is not an error.
    pub fn remove_text(&self, tab_id: Uuid, profile_id: Uuid) -> Result<(), StoreError> {
        match std::fs::remove_file(self.text_path(tab_id, profile_id)) {
            Err(error) if !is_not_found(&error) => Err(error.into()),
            _ => Ok(()),
        }
    }

    fn folder(&self, profile_id: Uuid) -> PathBuf {
        self.directory.join(uuid_string(profile_id))
    }

    fn text_path(&self, tab_id: Uuid, profile_id: Uuid) -> PathBuf {
        self.folder(profile_id).join(format!("{}.sql", uuid_string(tab_id)))
    }

    fn write(&self, data: &[u8], path: &Path) -> Result<(), StoreError> {
        if let Some(parent) = path.parent() {
            create_private_directory(parent)?;
        }
        write_private_file(path, data)?;
        Ok(())
    }
}

impl Default for QueryTabStore {
    fn default() -> Self {
        Self::new(Self::default_directory())
    }
}
