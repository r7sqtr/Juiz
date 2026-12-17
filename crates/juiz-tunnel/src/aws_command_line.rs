//! Finds the `aws` command, which apps launched from Finder cannot find through `PATH`.

use std::ffi::OsString;
use std::fs::Metadata;
use std::path::{Path, PathBuf};

#[cfg(not(target_os = "windows"))]
const AWS_FILE_NAME: &str = "aws";
#[cfg(target_os = "windows")]
const AWS_FILE_NAME: &str = "aws.exe";

/// The directories searched for `aws`, in order. Also used as `PATH` for the session, so that `aws` finds the
/// Session Manager plugin.
#[cfg(not(target_os = "windows"))]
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

/// The directories searched for `aws.exe`, in order: the default install folders of AWS CLI v2 and the Session
/// Manager plugin, then the process's own `PATH`. Also used as `PATH` for the session.
#[cfg(target_os = "windows")]
pub fn search_directories() -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(program_files) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
        directories.push(program_files.join("Amazon").join("AWSCLIV2"));
        directories.push(program_files.join("Amazon").join("SessionManagerPlugin").join("bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        directories.extend(std::env::split_paths(&path));
    }
    directories
}

/// [`search_directories`] joined with the platform's `PATH` separator, leaving out directories that cannot be
/// part of a `PATH`.
pub fn search_path() -> OsString {
    let directories =
        search_directories().into_iter().filter(|directory| std::env::join_paths([directory]).is_ok());
    std::env::join_paths(directories).unwrap_or_default()
}

/// The first executable `aws` in [`search_directories`].
pub fn locate() -> Option<PathBuf> {
    search_directories().into_iter().map(|directory| directory.join(AWS_FILE_NAME)).find(|path| is_executable_file(path))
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
