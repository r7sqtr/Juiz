use std::io::{self, Write};
use std::path::Path;
use std::time::SystemTime;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use uuid::Uuid;

/// The id as the Swift app writes it: uppercase and hyphenated, such as `E621E1F8-C36C-495A-93FC-0C247A3E6E5F`.
pub(crate) fn uuid_string(id: Uuid) -> String {
    id.hyphenated().encode_upper(&mut Uuid::encode_buffer()).to_owned()
}

pub(crate) fn serialize_uuid<S: Serializer>(id: &Uuid, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&uuid_string(*id))
}

pub(crate) fn serialize_optional_uuid<S: Serializer>(id: &Option<Uuid>, serializer: S) -> Result<S::Ok, S::Error> {
    match id {
        Some(id) => serializer.serialize_some(&uuid_string(*id)),
        None => serializer.serialize_none(),
    }
}

/// Dates as Foundation's `.iso8601` strategy writes them: `2024-01-02T03:04:05Z`, whole seconds in UTC.
pub(crate) mod iso8601 {
    use super::*;

    pub(crate) fn serialize<S: Serializer>(date: &SystemTime, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&DateTime::<Utc>::from(*date).to_rfc3339_opts(SecondsFormat::Secs, true))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SystemTime, D::Error> {
        let text = String::deserialize(deserializer)?;
        DateTime::parse_from_rfc3339(&text).map(SystemTime::from).map_err(de::Error::custom)
    }
}

/// JSON with every object's keys sorted, like Foundation's `.sortedKeys`.
pub(crate) fn sorted_json<T: Serialize>(value: &T, pretty: bool) -> serde_json::Result<Vec<u8>> {
    let mut value = serde_json::to_value(value)?;
    value.sort_all_objects();
    if pretty { serde_json::to_vec_pretty(&value) } else { serde_json::to_vec(&value) }
}

/// Replaces `path` atomically with `data`, readable and writable only by the user.
pub fn write_private_file(path: &Path, data: &[u8]) -> io::Result<()> {
    let directory = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(data)?;
    set_owner_only(file.path())?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Replaces the contents of a file the user chose. The file keeps its permissions and, when `path` is a symbolic
/// link, the link keeps pointing at it. A failed write leaves the file as it was. New files are private to the user.
pub fn replace_file(path: &Path, data: &[u8]) -> io::Result<()> {
    let target = match std::fs::canonicalize(path) {
        Ok(target) => target,
        Err(error) if is_not_found(&error) => path.to_path_buf(),
        Err(error) => return Err(error),
    };
    let directory = target.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(data)?;
    if let Ok(metadata) = std::fs::metadata(&target) {
        std::fs::set_permissions(file.path(), metadata.permissions())?;
    }
    file.persist(&target).map_err(|error| error.error)?;
    Ok(())
}

/// Creates the app's data directory if needed and closes it, the folders with SQL text and the files in them to
/// other users, including ones an earlier version left open.
pub fn secure_data_directory(path: &Path) -> io::Result<()> {
    create_private_directory(path)?;
    restrict_directory(path)?;
    for name in ["history", "editors"] {
        let folder = path.join(name);
        if folder.is_dir() {
            restrict_directory(&folder)?;
        }
    }
    for folder in [path.to_path_buf(), path.join("history")] {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_file()) {
                set_owner_only(&entry.path())?;
            }
        }
    }
    Ok(())
}

/// Creates `path` and its missing parents, accessible only by the user.
pub fn create_private_directory(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Opens `path` for appending, readable and writable only by the user.
pub fn open_private_for_append(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    set_owner_only(path)?;
    Ok(file)
}

#[cfg(unix)]
fn set_owner_only(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(unix)]
fn restrict_directory(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn set_owner_only(_path: &Path) -> io::Result<()> {
    Ok(())
}

pub(crate) fn is_not_found(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}
