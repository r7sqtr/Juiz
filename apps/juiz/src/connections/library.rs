use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use juiz_store::{
    ColumnLayoutStore, ConnectionDraft, ConnectionProfile, ConnectionStore, ConnectionTag, PasswordStore, PasswordStoreError, PinnedTableStore, QueryHistoryStore, QueryTabStore,
    SecretKind, StoreError,
};
use chrono::TimeZone;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::appearance::time_text;
use crate::i18n::{tr, trf};

/// What the middle column of the connection list shows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Recent,
    All,
    Folder(String),
    Tag(String),
}

/// When a connection was last opened, and the server version it reported then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentEntry {
    /// Seconds since the Unix epoch.
    pub connected_at: u64,
    pub server_version: String,
}

/// What the list remembers beside the connection file: recent connections and folders added without connections.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ListMemory {
    recent: HashMap<Uuid, RecentEntry>,
    folders: Vec<String>,
}

impl ListMemory {
    fn load(path: &Path) -> ListMemory {
        match std::fs::read(path) {
            Ok(data) => serde_json::from_slice(&data).unwrap_or_else(|error| {
                eprintln!("Ignoring the unreadable connection list memory {}: {error}", path.display());
                ListMemory::default()
            }),
            Err(_) => ListMemory::default(),
        }
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        let data = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            juiz_store::create_private_directory(parent)?;
        }
        juiz_store::write_private_file(path, &data)
    }
}

/// Why a change to the connection list was not made.
#[derive(Debug)]
pub enum LibraryError {
    /// The list could not be read, so writing it would lose connections.
    ListUnavailable(String),
    Store(StoreError),
    Password(PasswordStoreError),
    Memory(std::io::Error),
}

impl LibraryError {
    /// The message for the user, in their language.
    pub fn message(&self) -> String {
        match self {
            LibraryError::ListUnavailable(reason) => trf("Changes were not saved because the connection list could not be read: %@", &[reason]).to_string(),
            LibraryError::Store(error) => store_error_message(error),
            LibraryError::Password(error) => trf("Keychain error: %@", &[&error.message]).to_string(),
            LibraryError::Memory(error) => error.to_string(),
        }
    }
}

impl fmt::Display for LibraryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LibraryError::ListUnavailable(reason) => write!(formatter, "the connection list could not be read: {reason}"),
            LibraryError::Store(error) => write!(formatter, "{error}"),
            LibraryError::Password(error) => write!(formatter, "{error}"),
            LibraryError::Memory(error) => write!(formatter, "{error}"),
        }
    }
}

impl From<StoreError> for LibraryError {
    fn from(error: StoreError) -> Self {
        LibraryError::Store(error)
    }
}

impl From<PasswordStoreError> for LibraryError {
    fn from(error: PasswordStoreError) -> Self {
        LibraryError::Password(error)
    }
}

/// A store error in the user's language.
pub fn store_error_message(error: &StoreError) -> String {
    match error {
        StoreError::UnsupportedVersion(version) => trf("connections.json was written by a newer Juiz (format %lld).", &[version]).to_string(),
        other => other.to_string(),
    }
}

/// Where working with a connection leaves files: its SQL and how its tables are shown.
#[derive(Clone)]
pub struct ConnectionTraces {
    pub history: Arc<QueryHistoryStore>,
    pub tabs: Arc<QueryTabStore>,
    pub pins: Arc<PinnedTableStore>,
    pub layouts: Arc<ColumnLayoutStore>,
}

impl ConnectionTraces {
    fn forget(&self, id: Uuid) -> Result<(), StoreError> {
        self.history.clear(id)?;
        self.tabs.remove_all(id)?;
        self.pins.forget_connection(id)?;
        self.layouts.forget_connection(id)
    }
}

/// The saved connections with what the list remembers about them, kept in step with `connections.json`,
/// the password store and the list's memory file. Every change is written at once.
pub struct ConnectionLibrary {
    store: ConnectionStore,
    passwords: Arc<dyn PasswordStore>,
    traces: ConnectionTraces,
    memory_path: PathBuf,
    profiles: Vec<ConnectionProfile>,
    memory: ListMemory,
    load_error: Option<String>,
}

impl ConnectionLibrary {
    /// Reads the saved connections and the list's memory.
    pub fn open(store: ConnectionStore, passwords: Arc<dyn PasswordStore>, traces: ConnectionTraces, memory_path: PathBuf) -> Self {
        let memory = ListMemory::load(&memory_path);
        let mut library = Self { store, passwords, traces, memory_path, profiles: Vec::new(), memory, load_error: None };
        library.reload();
        library
    }

    /// Reads `connections.json` again, as after an import.
    pub fn reload(&mut self) {
        match self.store.load() {
            Ok(profiles) => {
                self.profiles = profiles;
                self.load_error = None;
            }
            Err(error) => {
                self.profiles = Vec::new();
                self.load_error = Some(store_error_message(&error));
            }
        }
    }

    pub fn profiles(&self) -> &[ConnectionProfile] {
        &self.profiles
    }

    pub fn profile(&self, id: Uuid) -> Option<&ConnectionProfile> {
        self.profiles.iter().find(|profile| profile.id == id)
    }

    pub fn recents(&self) -> &HashMap<Uuid, RecentEntry> {
        &self.memory.recent
    }

    pub fn recent(&self, id: Uuid) -> Option<&RecentEntry> {
        self.memory.recent.get(&id)
    }

    pub fn added_folders(&self) -> &[String] {
        &self.memory.folders
    }

    /// Why the list could not be read, if it could not.
    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    /// Every folder by name: those with connections and those added without.
    pub fn folders(&self) -> Vec<String> {
        folders(&self.profiles, &self.memory.folders)
    }

    pub fn tags(&self) -> Vec<(ConnectionTag, usize)> {
        tags(&self.profiles)
    }

    pub fn count_in_folder(&self, folder: &str) -> usize {
        self.profiles.iter().filter(|profile| profile.group.as_deref() == Some(folder)).count()
    }

    /// The form's starting point for a saved connection, with its saved passwords. `None` when it is not saved.
    pub fn draft(&self, id: Uuid) -> Result<Option<ConnectionDraft>, LibraryError> {
        let Some(profile) = self.profile(id) else {
            return Ok(None);
        };
        let password = self.passwords.database_password(id)?;
        let ssh_password = if profile.ssh.as_ref().is_some_and(|ssh| ssh.uses_password) { self.passwords.password(id, SecretKind::Ssh)? } else { None };
        Ok(Some(ConnectionDraft::from_profile(profile, password.as_deref(), ssh_password.as_deref())))
    }

    /// Inserts or replaces the profile, then stores its passwords (`None` removes them).
    pub fn save(&mut self, profile: ConnectionProfile, password: Option<&str>, ssh_password: Option<&str>) -> Result<(), LibraryError> {
        self.ensure_loaded()?;
        let id = profile.id;
        self.write(with_profile_saved(&self.profiles, profile))?;
        self.passwords.set_database_password(password, id)?;
        self.passwords.set_password(ssh_password, id, SecretKind::Ssh)?;
        Ok(())
    }

    /// Saves a copy of the connection with its passwords, last in its folder, and returns the copy's id.
    pub fn duplicate(&mut self, id: Uuid) -> Result<Option<Uuid>, LibraryError> {
        let Some(copy) = self.profile(id).map(ConnectionProfile::duplicated) else {
            return Ok(None);
        };
        let password = self.passwords.database_password(id)?;
        let ssh_password = self.passwords.password(id, SecretKind::Ssh)?;
        let copy_id = copy.id;
        self.save(copy, password.as_deref(), ssh_password.as_deref())?;
        Ok(Some(copy_id))
    }

    /// Removes the connection with its saved passwords, query history, query tabs, pinned tables and column layouts.
    pub fn delete(&mut self, id: Uuid) -> Result<(), LibraryError> {
        self.ensure_loaded()?;
        let remaining: Vec<ConnectionProfile> = self.profiles.iter().filter(|profile| profile.id != id).cloned().collect();
        self.write(remaining)?;
        self.passwords.set_database_password(None, id)?;
        self.passwords.set_password(None, id, SecretKind::Ssh)?;
        self.traces.forget(id)?;
        if self.memory.recent.remove(&id).is_some() {
            self.write_memory()?;
        }
        Ok(())
    }

    /// Moves a connection into a folder, or out of all folders with `None`, last there.
    pub fn move_to_folder(&mut self, id: Uuid, folder: Option<&str>) -> Result<(), LibraryError> {
        self.ensure_loaded()?;
        match moved_to_folder(&self.profiles, id, folder) {
            Some(updated) => self.write(updated),
            None => Ok(()),
        }
    }

    /// Moves a connection in front of another, into that one's folder.
    pub fn move_before(&mut self, id: Uuid, target: Uuid) -> Result<(), LibraryError> {
        self.ensure_loaded()?;
        match moved_before(&self.profiles, id, target) {
            Some(updated) => self.write(updated),
            None => Ok(()),
        }
    }

    /// Adds a folder that connections can be moved into. Returns the folder's name, or `None` for a blank name.
    pub fn add_folder(&mut self, name: &str) -> Result<Option<String>, LibraryError> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(None);
        }
        if !self.folders().iter().any(|folder| folder == name) {
            self.memory.folders.push(name.to_string());
            self.write_memory()?;
        }
        Ok(Some(name.to_string()))
    }

    /// Removes a folder that holds no connections.
    pub fn remove_folder(&mut self, name: &str) -> Result<(), LibraryError> {
        if self.count_in_folder(name) > 0 {
            return Ok(());
        }
        let before = self.memory.folders.len();
        self.memory.folders.retain(|folder| folder != name);
        if self.memory.folders.len() != before {
            self.write_memory()?;
        }
        Ok(())
    }

    /// Remembers that the connection was opened at `connected_at` (seconds since the Unix epoch) and its server version.
    pub fn record_connection(&mut self, id: Uuid, server_version: &str, connected_at: u64) -> Result<(), LibraryError> {
        self.memory.recent.insert(id, RecentEntry { connected_at, server_version: server_version.to_string() });
        self.write_memory()
    }

    fn ensure_loaded(&self) -> Result<(), LibraryError> {
        match &self.load_error {
            Some(reason) => Err(LibraryError::ListUnavailable(reason.clone())),
            None => Ok(()),
        }
    }

    fn write(&mut self, profiles: Vec<ConnectionProfile>) -> Result<(), LibraryError> {
        self.store.save(&profiles)?;
        self.profiles = profiles;
        Ok(())
    }

    fn write_memory(&self) -> Result<(), LibraryError> {
        self.memory.save(&self.memory_path).map_err(LibraryError::Memory)
    }
}

/// The connections of one folder in the middle column; `group` is `None` for those in no folder.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileSection {
    pub group: Option<String>,
    pub profiles: Vec<ConnectionProfile>,
}

/// Compares names as Finder does: ignoring case, with runs of digits compared as numbers.
pub fn natural_cmp(left: &str, right: &str) -> Ordering {
    let mut lefts = left.chars().peekable();
    let mut rights = right.chars().peekable();
    loop {
        match (lefts.peek().copied(), rights.peek().copied()) {
            (None, None) => return left.cmp(right),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(a), Some(b)) if a.is_ascii_digit() && b.is_ascii_digit() => {
                let left_number = take_digits(&mut lefts);
                let right_number = take_digits(&mut rights);
                let left_trimmed = left_number.trim_start_matches('0');
                let right_trimmed = right_number.trim_start_matches('0');
                let order = left_trimmed.len().cmp(&right_trimmed.len()).then_with(|| left_trimmed.cmp(right_trimmed));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(a), Some(b)) => {
                let order = a.to_lowercase().cmp(b.to_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
                lefts.next();
                rights.next();
            }
        }
    }
}

fn take_digits(characters: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut digits = String::new();
    while let Some(character) = characters.peek().copied().filter(char::is_ascii_digit) {
        digits.push(character);
        characters.next();
    }
    digits
}

/// The profiles by their saved position, keeping the given order among equal positions.
pub fn in_saved_order<'a>(profiles: impl IntoIterator<Item = &'a ConnectionProfile>) -> Vec<ConnectionProfile> {
    let mut ordered: Vec<ConnectionProfile> = profiles.into_iter().cloned().collect();
    ordered.sort_by_key(|profile| profile.sort_index);
    ordered
}

/// Every folder: those connections are in and those added without connections, by name.
pub fn folders(profiles: &[ConnectionProfile], added: &[String]) -> Vec<String> {
    let mut names: Vec<String> = profiles.iter().filter_map(|profile| profile.group.clone()).chain(added.iter().cloned()).collect();
    names.sort_by(|left, right| natural_cmp(left, right));
    names.dedup();
    names
}

/// Tags in use by name, with the color of the first connection that has the tag and how many have it.
pub fn tags(profiles: &[ConnectionProfile]) -> Vec<(ConnectionTag, usize)> {
    let mut found: Vec<(ConnectionTag, usize)> = Vec::new();
    for tag in profiles.iter().filter_map(|profile| profile.tag.as_ref()) {
        match found.iter_mut().find(|(existing, _)| existing.name == tag.name) {
            Some((_, count)) => *count += 1,
            None => found.push((tag.clone(), 1)),
        }
    }
    found.sort_by(|(left, _), (right, _)| natural_cmp(&left.name, &right.name));
    found
}

/// Whether the search text is in the profile's name, host, user, database, SSH host, folder or tag, ignoring case.
pub fn matches_query(profile: &ConnectionProfile, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let fields = [
        Some(profile.name.as_str()),
        Some(profile.host.as_str()),
        Some(profile.username.as_str()),
        profile.database.as_deref(),
        profile.ssh.as_ref().map(|ssh| ssh.host.as_str()),
        profile.group.as_deref(),
        profile.tag.as_ref().map(|tag| tag.name.as_str()),
    ];
    fields.into_iter().flatten().any(|field| field.to_lowercase().contains(&query))
}

fn is_in_category(profile: &ConnectionProfile, recents: &HashMap<Uuid, RecentEntry>, category: &Category) -> bool {
    match category {
        Category::Recent => recents.contains_key(&profile.id),
        Category::All => true,
        Category::Folder(name) => profile.group.as_deref() == Some(name.as_str()),
        Category::Tag(name) => profile.tag.as_ref().is_some_and(|tag| &tag.name == name),
    }
}

/// The profiles in the category that match the search, in the saved file's order.
pub fn visible_profiles(profiles: &[ConnectionProfile], recents: &HashMap<Uuid, RecentEntry>, category: &Category, query: &str) -> Vec<ConnectionProfile> {
    profiles.iter().filter(|profile| is_in_category(profile, recents, category) && matches_query(profile, query)).cloned().collect()
}

/// The middle column's sections. "Recent" is one list, newest first; the others are grouped by folder, the
/// connections in no folder first, each in its saved order. Folders added without connections show in
/// "All Connections" unless searching.
pub fn sections(profiles: &[ConnectionProfile], recents: &HashMap<Uuid, RecentEntry>, added_folders: &[String], category: &Category, query: &str) -> Vec<ProfileSection> {
    let visible = visible_profiles(profiles, recents, category, query);
    if *category == Category::Recent {
        let mut ordered = visible;
        ordered.sort_by_key(|profile| std::cmp::Reverse(recents.get(&profile.id).map_or(0, |entry| entry.connected_at)));
        return vec![ProfileSection { group: None, profiles: ordered }];
    }
    let mut groups: Vec<Option<String>> = visible.iter().map(|profile| profile.group.clone()).collect();
    if *category == Category::All && query.trim().is_empty() {
        groups.extend(added_folders.iter().cloned().map(Some));
    }
    groups.sort_by(|left, right| match (left, right) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(left), Some(right)) => natural_cmp(left, right),
    });
    groups.dedup();
    groups
        .into_iter()
        .map(|group| {
            let members = in_saved_order(visible.iter().filter(|profile| profile.group == group));
            ProfileSection { group, profiles: members }
        })
        .collect()
}

/// The list with `profile` inserted or replaced. A new profile, or one that changed folders, goes last in its folder.
pub fn with_profile_saved(profiles: &[ConnectionProfile], mut profile: ConnectionProfile) -> Vec<ConnectionProfile> {
    let existing = profiles.iter().position(|candidate| candidate.id == profile.id);
    if existing.is_none_or(|index| profiles[index].group != profile.group) {
        profile.sort_index = last_index_in(profiles, profile.group.as_deref(), Some(profile.id)) + 1;
    }
    let mut updated = profiles.to_vec();
    match existing {
        Some(index) => updated[index] = profile,
        None => updated.push(profile),
    }
    updated
}

fn last_index_in(profiles: &[ConnectionProfile], group: Option<&str>, excluding: Option<Uuid>) -> i64 {
    profiles
        .iter()
        .filter(|profile| profile.group.as_deref() == group && Some(profile.id) != excluding)
        .map(|profile| profile.sort_index)
        .max()
        .unwrap_or(-1)
}

/// The list with the connection moved into `folder` (or out of all folders), last there. `None` when nothing changes.
pub fn moved_to_folder(profiles: &[ConnectionProfile], id: Uuid, folder: Option<&str>) -> Option<Vec<ConnectionProfile>> {
    let index = profiles.iter().position(|profile| profile.id == id)?;
    if profiles[index].group.as_deref() == folder {
        return None;
    }
    let mut updated = profiles.to_vec();
    updated[index].sort_index = last_index_in(profiles, folder, None) + 1;
    updated[index].group = folder.map(str::to_string);
    Some(updated)
}

/// The list with `moving` put in front of `target`, in `target`'s folder, renumbering that folder.
/// `None` when nothing changes.
pub fn moved_before(profiles: &[ConnectionProfile], moving: Uuid, target: Uuid) -> Option<Vec<ConnectionProfile>> {
    if moving == target {
        return None;
    }
    let moved = profiles.iter().find(|profile| profile.id == moving)?.clone();
    let target_group = profiles.iter().find(|profile| profile.id == target)?.group.clone();
    let mut members = in_saved_order(profiles.iter().filter(|profile| profile.group == target_group && profile.id != moving));
    let position = members.iter().position(|profile| profile.id == target)?;
    members.insert(position, moved);
    let mut updated = profiles.to_vec();
    for (order, member) in members.iter().enumerate() {
        if let Some(entry) = updated.iter_mut().find(|profile| profile.id == member.id) {
            entry.group = target_group.clone();
            entry.sort_index = order as i64;
        }
    }
    if updated == profiles { None } else { Some(updated) }
}

/// The ids of the sections' profiles in the order the list shows them, for moving the selection with the keyboard.
pub fn display_order(sections: &[ProfileSection]) -> Vec<Uuid> {
    sections.iter().flat_map(|section| section.profiles.iter().map(|profile| profile.id)).collect()
}

/// How long ago a connection was opened, for the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Age {
    JustNow,
    Minutes(u64),
    Hours(u64),
    Yesterday,
    Days(u64),
    Weeks(u64),
    Months(u64),
    Years(u64),
}

/// The age of a moment `then`, seen at `now` (both in seconds since the Unix epoch).
pub fn age(then: u64, now: u64) -> Age {
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    let elapsed = now.saturating_sub(then);
    match elapsed {
        _ if elapsed < MINUTE => Age::JustNow,
        _ if elapsed < HOUR => Age::Minutes(elapsed / MINUTE),
        _ if elapsed < DAY => Age::Hours(elapsed / HOUR),
        _ if elapsed < 2 * DAY => Age::Yesterday,
        _ if elapsed < 7 * DAY => Age::Days(elapsed / DAY),
        _ if elapsed < 30 * DAY => Age::Weeks(elapsed / (7 * DAY)),
        _ if elapsed < 365 * DAY => Age::Months((elapsed / (30 * DAY)).max(1)),
        _ => Age::Years(elapsed / (365 * DAY)),
    }
}

/// Seconds since the Unix epoch now.
pub fn now_seconds() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or(0)
}

/// The text for an age, in the user's language.
pub fn age_text(age: Age) -> String {
    match age {
        Age::JustNow => tr("Just now").to_string(),
        Age::Minutes(minutes) => trf("%lld min ago", &[&minutes]).to_string(),
        Age::Hours(hours) => trf("%lld hr ago", &[&hours]).to_string(),
        Age::Yesterday => tr("Yesterday").to_string(),
        Age::Days(days) => trf("%lld days ago", &[&days]).to_string(),
        Age::Weeks(1) => tr("Last week").to_string(),
        Age::Weeks(weeks) => trf("%lld weeks ago", &[&weeks]).to_string(),
        Age::Months(1) => tr("Last month").to_string(),
        Age::Months(months) => trf("%lld months ago", &[&months]).to_string(),
        Age::Years(years) if years <= 1 => tr("Last year").to_string(),
        Age::Years(years) => trf("%lld years ago", &[&years]).to_string(),
    }
}

/// How "Last connected" writes a date and time, such as Nov 25, 2026, 3:04 PM. Translations give their own pattern.
pub const DATE_TIME_PATTERN: &str = "%b %-d, %Y, %-I:%M %p";
/// Connections opened at least this long ago show the month and day in the list instead of how long ago.
const RELATIVE_SECONDS: u64 = 7 * 24 * 60 * 60;

/// The list's text for a connection opened at `then`, seen at `now` (seconds since 1970) on the clock of `zone`:
/// how long ago within a week, else the month and day, such as 11/25.
pub fn recent_text<Tz: TimeZone>(then: u64, now: u64, zone: &Tz) -> String
where
    Tz::Offset: fmt::Display,
{
    let relative = || age_text(age(then, now));
    if now.saturating_sub(then) < RELATIVE_SECONDS {
        return relative();
    }
    i64::try_from(then).ok().and_then(|seconds| time_text(seconds, "%-m/%-d", zone)).unwrap_or_else(relative)
}

/// The date and time a connection was opened, `then` seconds since 1970, on the clock of `zone` in the user's language.
pub fn connected_at_text<Tz: TimeZone>(then: u64, zone: &Tz) -> String
where
    Tz::Offset: fmt::Display,
{
    i64::try_from(then).ok().and_then(|seconds| time_text(seconds, &tr(DATE_TIME_PATTERN), zone)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    use juiz_core::DatabaseKind;
    use juiz_store::{
        ColumnLayoutStore, ConnectionProfile, ConnectionStore, ConnectionTag, InMemoryPasswordStore, PasswordStore, PinnedTableStore, QueryHistoryEntry, QueryHistoryStore,
        QueryTabStore, SecretKind, TagColor,
    };
    use uuid::Uuid;

    use chrono::{FixedOffset, Utc};

    use super::{
        Age, Category, ConnectionLibrary, ConnectionTraces, DATE_TIME_PATTERN, RecentEntry, age, connected_at_text, folders, moved_before, moved_to_folder, natural_cmp, recent_text, sections, tags,
        visible_profiles, with_profile_saved,
    };
    use crate::connections::appearance::time_text;

    fn profile(name: &str, group: Option<&str>, sort_index: i64) -> ConnectionProfile {
        let mut profile = ConnectionProfile::new(name, DatabaseKind::PostgreSql, format!("{name}.internal"), "app");
        profile.group = group.map(str::to_string);
        profile.sort_index = sort_index;
        profile
    }

    fn names(profiles: &[ConnectionProfile]) -> Vec<&str> {
        profiles.iter().map(|profile| profile.name.as_str()).collect()
    }

    fn scratch_directory(label: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!("juiz-connections-test-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&directory).expect("create the scratch directory");
        directory
    }

    fn library_in(directory: &std::path::Path, passwords: Arc<InMemoryPasswordStore>) -> ConnectionLibrary {
        let store = ConnectionStore::new(directory.join("connections.json"));
        let shared: Arc<dyn PasswordStore> = passwords;
        let traces = ConnectionTraces {
            history: Arc::new(QueryHistoryStore::new(directory.join("history"))),
            tabs: Arc::new(QueryTabStore::new(directory.join("editors"))),
            pins: Arc::new(PinnedTableStore::new(directory.join("pinned-tables.json"))),
            layouts: Arc::new(ColumnLayoutStore::new(directory.join("column-layouts.json"))),
        };
        ConnectionLibrary::open(store, shared, traces, directory.join("connection-list.json"))
    }

    #[test]
    fn natural_order_ignores_case_and_compares_numbers() {
        assert_eq!(natural_cmp("db2", "db10"), Ordering::Less);
        assert_eq!(natural_cmp("Alpha", "beta"), Ordering::Less);
        assert_eq!(natural_cmp("beta", "Alpha"), Ordering::Greater);
        assert_eq!(natural_cmp("shop", "shop-dev"), Ordering::Less);
    }

    #[test]
    fn folders_and_tags_are_sorted_and_counted() {
        let mut first = profile("a", Some("Shop 10"), 0);
        first.tag = Some(ConnectionTag::new("prod", TagColor::Red));
        let mut second = profile("b", Some("Shop 2"), 0);
        second.tag = Some(ConnectionTag::new("prod", TagColor::Blue));
        let mut third = profile("c", None, 0);
        third.tag = Some(ConnectionTag::new("dev", TagColor::Green));
        let profiles = vec![first, second, third];
        assert_eq!(folders(&profiles, &["Empty".to_string(), "Shop 2".to_string()]), vec!["Empty", "Shop 2", "Shop 10"]);
        let found = tags(&profiles);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0], (ConnectionTag::new("dev", TagColor::Green), 1));
        assert_eq!(found[1], (ConnectionTag::new("prod", TagColor::Red), 2));
    }

    #[test]
    fn sections_put_ungrouped_first_and_keep_saved_order() {
        let profiles = vec![profile("b", Some("Shop"), 1), profile("loose", None, 0), profile("a", Some("Shop"), 0), profile("tool", Some("Internal"), 0)];
        let recents = HashMap::new();
        let shown = sections(&profiles, &recents, &["Empty".to_string()], &Category::All, "");
        let groups: Vec<Option<&str>> = shown.iter().map(|section| section.group.as_deref()).collect();
        assert_eq!(groups, vec![None, Some("Empty"), Some("Internal"), Some("Shop")]);
        assert_eq!(names(&shown[3].profiles), vec!["a", "b"]);
        assert!(shown[1].profiles.is_empty());

        let searching = sections(&profiles, &recents, &["Empty".to_string()], &Category::All, "shop");
        let groups: Vec<Option<&str>> = searching.iter().map(|section| section.group.as_deref()).collect();
        assert_eq!(groups, vec![Some("Shop")]);
    }

    #[test]
    fn recent_lists_newest_first_and_search_matches_many_fields() {
        let mut tagged = profile("tagged", None, 0);
        tagged.tag = Some(ConnectionTag::new("Staging", TagColor::Orange));
        let profiles = vec![profile("old", None, 0), profile("new", None, 1), tagged];
        let mut recents = HashMap::new();
        recents.insert(profiles[0].id, RecentEntry { connected_at: 100, server_version: "8.0".into() });
        recents.insert(profiles[1].id, RecentEntry { connected_at: 200, server_version: "8.4".into() });
        let shown = sections(&profiles, &recents, &[], &Category::Recent, "");
        assert_eq!(names(&shown[0].profiles), vec!["new", "old"]);
        assert_eq!(names(&visible_profiles(&profiles, &recents, &Category::All, "STAG")), vec!["tagged"]);
        assert_eq!(names(&visible_profiles(&profiles, &recents, &Category::Tag("Staging".into()), "")), vec!["tagged"]);
        assert_eq!(names(&visible_profiles(&profiles, &recents, &Category::All, "old.internal")), vec!["old"]);
    }

    #[test]
    fn saving_puts_new_and_refiled_profiles_last_in_their_folder() {
        let profiles = vec![profile("a", Some("Shop"), 0), profile("b", Some("Shop"), 5), profile("c", None, 0)];
        let added = with_profile_saved(&profiles, profile("d", Some("Shop"), 0));
        assert_eq!(added.last().map(|profile| profile.sort_index), Some(6));

        let mut edited = profiles[2].clone();
        edited.name = "c2".into();
        edited.sort_index = 3;
        let renamed = with_profile_saved(&profiles, edited);
        assert_eq!(renamed[2].sort_index, 3);
        assert_eq!(renamed.len(), 3);

        let mut refiled = profiles[2].clone();
        refiled.group = Some("Shop".into());
        let moved = with_profile_saved(&profiles, refiled);
        assert_eq!(moved[2].sort_index, 6);
    }

    #[test]
    fn moving_into_a_folder_and_before_another_renumbers() {
        let profiles = vec![profile("a", Some("Shop"), 0), profile("b", Some("Shop"), 1), profile("c", None, 0), profile("d", Some("Shop"), 2)];
        let into = moved_to_folder(&profiles, profiles[2].id, Some("Shop")).expect("moved");
        assert_eq!(into[2].group.as_deref(), Some("Shop"));
        assert_eq!(into[2].sort_index, 3);
        assert!(moved_to_folder(&profiles, profiles[0].id, Some("Shop")).is_none());

        let before = moved_before(&profiles, profiles[3].id, profiles[0].id).expect("moved");
        let shop = super::in_saved_order(before.iter().filter(|profile| profile.group.as_deref() == Some("Shop")));
        assert_eq!(names(&shop), vec!["d", "a", "b"]);

        let across = moved_before(&profiles, profiles[2].id, profiles[1].id).expect("moved");
        let shop = super::in_saved_order(across.iter().filter(|profile| profile.group.as_deref() == Some("Shop")));
        assert_eq!(names(&shop), vec!["a", "c", "b", "d"]);
        assert!(moved_before(&profiles, profiles[0].id, profiles[0].id).is_none());
        assert!(moved_before(&profiles, profiles[0].id, profiles[1].id).is_none());
    }

    #[test]
    fn ages_read_like_the_list() {
        assert_eq!(age(1_000, 1_030), Age::JustNow);
        assert_eq!(age(1_000, 1_000 + 3 * 60), Age::Minutes(3));
        assert_eq!(age(0, 5 * 3600), Age::Hours(5));
        assert_eq!(age(0, 30 * 3600), Age::Yesterday);
        assert_eq!(age(0, 3 * 86_400), Age::Days(3));
        assert_eq!(age(0, 8 * 86_400), Age::Weeks(1));
        assert_eq!(age(0, 45 * 86_400), Age::Months(1));
        assert_eq!(age(0, 800 * 86_400), Age::Years(2));
        assert_eq!(age(2_000, 1_000), Age::JustNow);
    }

    #[test]
    fn library_saves_profiles_passwords_and_memory() {
        let directory = scratch_directory("library");
        let passwords = Arc::new(InMemoryPasswordStore::new());
        let mut library = library_in(&directory, passwords.clone());
        assert!(library.profiles().is_empty());

        let mut saved = profile("shop", Some("Shop"), 0);
        saved.ssh = Some(juiz_tunnel::SshEndpoint { uses_password: true, ..juiz_tunnel::SshEndpoint::new("bastion") });
        library.save(saved.clone(), Some("secret"), Some("ssh-secret")).expect("save");
        assert_eq!(passwords.database_password(saved.id).expect("read"), Some("secret".into()));
        let draft = library.draft(saved.id).expect("draft").expect("saved");
        assert_eq!(draft.password, "secret");
        assert_eq!(draft.ssh_password, "ssh-secret");

        let copy = library.duplicate(saved.id).expect("duplicate").expect("copied");
        assert_eq!(passwords.password(copy, SecretKind::Ssh).expect("read"), Some("ssh-secret".into()));
        assert_eq!(library.profile(copy).map(|profile| profile.sort_index), Some(1));

        library.record_connection(saved.id, "16.4", 42).expect("record");
        assert_eq!(library.add_folder("  Empty ").expect("add"), Some("Empty".into()));
        assert_eq!(library.add_folder("   ").expect("add"), None);

        let reopened = library_in(&directory, passwords.clone());
        assert_eq!(reopened.profiles().len(), 2);
        assert_eq!(reopened.recent(saved.id).map(|entry| entry.server_version.as_str()), Some("16.4"));
        assert_eq!(reopened.folders(), vec!["Empty", "Shop"]);

        for id in [saved.id, copy] {
            library.traces.history.append(&[QueryHistoryEntry::new("SELECT 1", true)], id).expect("append");
            library.traces.tabs.save_text("SELECT 1", id, id).expect("save");
        }
        library.delete(saved.id).expect("delete");
        assert!(library.traces.history.load(saved.id).expect("load").is_empty());
        assert_eq!(library.traces.tabs.text(saved.id, saved.id), "");
        assert_eq!(library.traces.history.load(copy).expect("load").len(), 1);
        assert_eq!(library.traces.tabs.text(copy, copy), "SELECT 1");
        assert_eq!(passwords.database_password(saved.id).expect("read"), None);
        assert_eq!(passwords.password(saved.id, SecretKind::Ssh).expect("read"), None);
        assert!(library.recent(saved.id).is_none());
        assert_eq!(library.profiles().len(), 1);

        library.remove_folder("Empty").expect("remove");
        library.remove_folder("Shop").expect("keep");
        assert_eq!(library.folders(), vec!["Shop"]);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn library_refuses_changes_when_the_list_cannot_be_read() {
        let directory = scratch_directory("unreadable");
        std::fs::write(directory.join("connections.json"), b"{ not json").expect("write");
        let mut library = library_in(&directory, Arc::new(InMemoryPasswordStore::new()));
        assert!(library.load_error().is_some());
        assert!(library.save(profile("x", None, 0), None, None).is_err());
        assert_eq!(std::fs::read(directory.join("connections.json")).expect("read"), b"{ not json");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn library_moves_between_folders_and_persists_order() {
        let directory = scratch_directory("moves");
        let passwords = Arc::new(InMemoryPasswordStore::new());
        let mut library = library_in(&directory, passwords.clone());
        let first = profile("a", Some("Shop"), 0);
        let second = profile("b", None, 0);
        library.save(first.clone(), None, None).expect("save");
        library.save(second.clone(), None, None).expect("save");
        library.move_before(second.id, first.id).expect("move");
        library.move_to_folder(first.id, None).expect("move");
        let reopened = library_in(&directory, passwords);
        assert_eq!(reopened.profile(second.id).and_then(|profile| profile.group.clone()), Some("Shop".into()));
        assert_eq!(reopened.profile(first.id).and_then(|profile| profile.group.clone()), None);
        let _ = std::fs::remove_dir_all(&directory);
    }

    fn tokyo() -> FixedOffset {
        FixedOffset::east_opt(9 * 3600).expect("a valid offset")
    }

    #[test]
    fn the_list_shows_how_long_ago_within_a_week_then_the_local_month_and_day() {
        let then = 1_700_000_000;
        assert_eq!(recent_text(then, then + 3 * 86_400, &Utc), "3 days ago");
        assert_eq!(recent_text(then, then + 7 * 86_400 - 1, &Utc), "6 days ago");
        assert_eq!(recent_text(then, then + 7 * 86_400, &Utc), "11/14");
        assert_eq!(recent_text(then, then + 40 * 86_400, &tokyo()), "11/15");
    }

    #[test]
    fn last_connected_is_a_local_date_and_time() {
        assert_eq!(connected_at_text(1_700_000_000, &Utc), "Nov 14, 2023, 10:13 PM");
        assert_eq!(connected_at_text(1_700_000_000, &tokyo()), "Nov 15, 2023, 7:13 AM");
    }

    #[test]
    fn the_japanese_date_and_time_pattern_is_valid() {
        let japanese: HashMap<String, String> = serde_json::from_str(include_str!("../../assets/i18n/ja.json")).expect("ja.json");
        let pattern = japanese.get(DATE_TIME_PATTERN).expect("a Japanese pattern");
        assert_eq!(time_text(1_700_000_000, pattern, &tokyo()).as_deref(), Some("2023年11月15日 7:13"));
    }
}
