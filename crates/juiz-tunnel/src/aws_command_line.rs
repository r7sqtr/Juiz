//! Finds the `aws` command, which apps launched from Finder cannot find through `PATH`.

use std::fs::Metadata;
use std::path::{Path, PathBuf};

/// The directories searched for `aws`, in order. Also used as `PATH` for the session, so that `aws` finds the
/// Session Manager plugin.
pub fn search_directories() -> Vec<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    let user = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_default();
    vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        home.join(".nix-profile/bin"),
        PathBuf::from(format!("/etc/profiles/per-user/{user}/bin")),
        PathBuf::from("/run/current-system/sw/bin"),
        home.join(".local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ]
}

/// [`search_directories`] joined with `:`.
pub fn search_path() -> String {
    search_directories().iter().map(|directory| directory.to_string_lossy().into_owned()).collect::<Vec<_>>().join(":")
}

/// The first executable `aws` in [`search_directories`].
pub fn locate() -> Option<PathBuf> {
    search_directories().into_iter().map(|directory| directory.join("aws")).find(|path| is_executable_file(path))
}

fn is_executable_file(path: &Path) -> bool {
    path.metadata().is_ok_and(|metadata| metadata.is_file() && is_executable(&metadata))
}

#[cfg(unix)]
fn is_executable(metadata: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &Metadata) -> bool {
    true
}
