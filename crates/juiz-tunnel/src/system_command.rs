//! Locations of the OpenSSH commands the tunnels run.

use std::path::PathBuf;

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

/// The Windows OpenSSH client in `%SystemRoot%\System32\OpenSSH`, or `<name>.exe` looked up through `PATH`
/// when that client is not installed.
#[cfg(target_os = "windows")]
fn openssh_command(name: &str) -> PathBuf {
    let file_name = format!("{name}.exe");
    std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("OpenSSH").join(&file_name))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(file_name))
}

/// Refuses SSH settings that the Windows build does not support yet: password logins, which hand the password
/// to ssh through a `/bin/sh` script, and jump hosts, whose `ProxyCommand` is quoted for `/bin/sh`.
#[cfg(target_os = "windows")]
pub(crate) fn check_supported(endpoint: &crate::SshEndpoint) -> Result<(), crate::SshTunnelError> {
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
pub(crate) fn check_supported(_endpoint: &crate::SshEndpoint) -> Result<(), crate::SshTunnelError> {
    Ok(())
}
