//! Locations of the OpenSSH commands the tunnels run.

use std::path::{Path, PathBuf};

/// The system `ssh`.
pub fn ssh() -> PathBuf {
    openssh_command("ssh")
}

/// The system `ssh-keygen`.
pub fn ssh_keygen() -> PathBuf {
    openssh_command("ssh-keygen")
}

#[cfg(not(target_os = "windows"))]
fn openssh_command(name: &str) -> PathBuf {
    PathBuf::from("/usr/bin").join(name)
}

/// The Windows OpenSSH client in `%SystemRoot%\System32\OpenSSH`. A bare name is never used, because Windows would
/// look it up in folders that other programs may write to.
#[cfg(target_os = "windows")]
fn openssh_command(name: &str) -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("OpenSSH")
        .join(format!("{name}.exe"))
}

/// Refuses to continue without the OpenSSH client, and SSH settings that the Windows build does not support yet:
/// password logins, which hand the password to ssh through a `/bin/sh` script, and jump hosts, whose `ProxyCommand`
/// is quoted for `/bin/sh`.
#[cfg(target_os = "windows")]
pub(crate) fn check_supported(endpoint: &crate::SshEndpoint, executable: &Path) -> Result<(), crate::SshTunnelError> {
    for command in [executable, ssh_keygen().as_path()] {
        if !command.is_absolute() || !command.is_file() {
            return Err(crate::SshTunnelError::InvalidSetting(
                "the Windows OpenSSH client was not found. Add \"OpenSSH Client\" in the optional features of Windows"
                    .to_string(),
            ));
        }
    }
    if endpoint.uses_password {
        return Err(crate::SshTunnelError::InvalidSetting(
            "SSH password login is not supported on Windows yet. Use a key instead".to_string(),
        ));
    }
    if !endpoint.jump_hosts.is_empty() {
        return Err(crate::SshTunnelError::InvalidSetting("jump hosts are not supported on Windows yet".to_string()));
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn check_supported(_endpoint: &crate::SshEndpoint, _executable: &Path) -> Result<(), crate::SshTunnelError> {
    Ok(())
}
