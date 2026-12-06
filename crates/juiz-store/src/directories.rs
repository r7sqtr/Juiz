use std::path::PathBuf;

/// The keychain service of the passwords this app saves.
pub const KEYCHAIN_SERVICE: &str = "local.juiz.app";

/// The keychain service the Swift app saved its passwords under. Only read, for the import.
pub const SWIFT_KEYCHAIN_SERVICE: &str = "local.cervus.app";

#[cfg(any(target_os = "macos", target_os = "windows"))]
const APP_DIRECTORY_NAME: &str = "Juiz";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const APP_DIRECTORY_NAME: &str = "juiz";

/// Where this app keeps its files: `~/Library/Application Support/Juiz` on macOS,
/// `%APPDATA%\Juiz` on Windows, and `$XDG_DATA_HOME/juiz` (usually `~/.local/share/juiz`)
/// elsewhere. Kept apart from the Swift app's directory.
pub fn application_support_directory() -> PathBuf {
    base_data_directory().join(APP_DIRECTORY_NAME)
}

/// `~/Library/Application Support/Cervus`, where the Swift app keeps its files.
pub fn swift_app_directory() -> PathBuf {
    base_data_directory().join("Cervus")
}

pub(crate) fn base_data_directory() -> PathBuf {
    dirs::data_dir().or_else(dirs::home_dir).unwrap_or_default()
}
