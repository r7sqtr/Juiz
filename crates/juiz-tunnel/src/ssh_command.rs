//! Argument lists for the system ssh client. Pure functions, so they can be unit tested.

use crate::{SshEndpoint, SshTunnelError, SshTunnelOptions};

/// Turns off what the user's ssh configuration may enable but a tunnel never needs: handing the agent or the display
/// to a server, sharing a connection with other ssh processes, and running local commands.
const ISOLATING_OPTIONS: [&str; 5] =
    ["ForwardAgent=no", "ForwardX11=no", "ControlMaster=no", "ControlPath=none", "PermitLocalCommand=no"];

/// Arguments for a tunnel that forwards `127.0.0.1:local_port` to `target_host:target_port` as seen from the SSH server.
pub fn tunnel_arguments(
    endpoint: &SshEndpoint,
    local_port: u16,
    target_host: &str,
    target_port: u16,
    options: &SshTunnelOptions,
) -> Result<Vec<String>, SshTunnelError> {
    validate_port(local_port, "local port")?;
    validate_port(target_port, "database port")?;
    validate_token(target_host, "database host")?;
    let forward = format!("127.0.0.1:{local_port}:{}:{target_port}", bracketed_if_ipv6(target_host));
    let mut arguments = strings(&["-N", "-T", "-L"]);
    arguments.push(forward);
    arguments.extend(shared_options(options, true, !endpoint.uses_password));
    arguments.extend(password_options(endpoint));
    arguments.extend(strings(&[
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
    ]));
    arguments.extend(proxy_options(&endpoint.jump_hosts, options)?);
    arguments.extend(destination_arguments(endpoint)?);
    Ok(arguments)
}

/// Arguments that only complete the key exchange with `endpoint`, recording host keys not found in
/// `options.known_hosts_files` into `known_hosts_file`. Authentication with `endpoint` is not attempted;
/// earlier hops are used as they would be for a tunnel. Host names are recorded unhashed, so the caller can look up
/// other keys of the same host.
pub fn host_key_probe_arguments(
    endpoint: &SshEndpoint,
    known_hosts_file: &str,
    options: &SshTunnelOptions,
) -> Result<Vec<String>, SshTunnelError> {
    let mut probe_options = options.clone();
    probe_options.known_hosts_files =
        std::iter::once(known_hosts_file.to_string()).chain(options.known_hosts_files.iter().cloned()).collect();
    let mut arguments = vec!["-T".to_string()];
    arguments.extend(shared_options(&probe_options, false, true));
    arguments.extend(strings(&[
        "-o",
        "GlobalKnownHostsFile=/dev/null",
        "-o",
        "PreferredAuthentications=none",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "HashKnownHosts=no",
    ]));
    arguments.extend(proxy_options(&endpoint.jump_hosts, options)?);
    arguments.extend(destination_arguments(endpoint)?);
    arguments.push("true".to_string());
    Ok(arguments)
}

/// A `ProxyCommand` that reaches the last of `hops` through the ones before it, using the same
/// host-key files and settings as the tunnel itself (plain `-J` would ignore them for jump hosts).
pub fn proxy_command(hops: &[SshEndpoint], options: &SshTunnelOptions) -> Result<String, SshTunnelError> {
    let Some((last, before)) = hops.split_last() else {
        return Err(SshTunnelError::InvalidSetting("no jump host given".to_string()));
    };
    let mut arguments = vec![options.executable.to_string_lossy().into_owned()];
    arguments.extend(shared_options(options, true, true));
    if !before.is_empty() {
        let inner = proxy_command(before, options)?;
        arguments.push("-o".to_string());
        arguments.push(format!("ProxyCommand={inner}"));
    }
    let mut destination = destination_arguments(last)?;
    destination.truncate(destination.len().saturating_sub(2));
    arguments.extend(destination);
    let quoted: Vec<String> = arguments
        .iter()
        .map(|argument| escape_percent(argument))
        .chain([
            "-W".to_string(),
            "[%h]:%p".to_string(),
            "--".to_string(),
            escape_percent(&last.host),
        ])
        .map(|argument| shell_quoted(&argument))
        .collect();
    Ok(quoted.join(" "))
}

fn proxy_options(jump_hosts: &[SshEndpoint], options: &SshTunnelOptions) -> Result<Vec<String>, SshTunnelError> {
    if jump_hosts.is_empty() {
        return Ok(Vec::new());
    }
    Ok(vec!["-o".to_string(), format!("ProxyCommand={}", proxy_command(jump_hosts, options)?)])
}

fn password_options(endpoint: &SshEndpoint) -> Vec<String> {
    if !endpoint.uses_password {
        return Vec::new();
    }
    strings(&[
        "-o",
        "PreferredAuthentications=password,keyboard-interactive",
        "-o",
        "PubkeyAuthentication=no",
        "-o",
        "NumberOfPasswordPrompts=1",
    ])
}

fn shared_options(options: &SshTunnelOptions, strict_host_keys: bool, batch_mode: bool) -> Vec<String> {
    let seconds = options.connect_timeout.as_secs().max(1);
    let mut arguments = Vec::new();
    if let Some(config_file) = &options.config_file {
        arguments.push("-F".to_string());
        arguments.push(config_file.clone());
    }
    arguments.extend([
        "-o".to_string(),
        format!("BatchMode={}", if batch_mode { "yes" } else { "no" }),
        "-o".to_string(),
        format!("StrictHostKeyChecking={}", if strict_host_keys { "yes" } else { "accept-new" }),
        "-o".to_string(),
        format!("UserKnownHostsFile={}", known_hosts_list(&options.known_hosts_files)),
        "-o".to_string(),
        format!("ConnectTimeout={seconds}"),
    ]);
    arguments.extend(ISOLATING_OPTIONS.iter().flat_map(|option| ["-o".to_string(), (*option).to_string()]));
    arguments
}

fn destination_arguments(endpoint: &SshEndpoint) -> Result<Vec<String>, SshTunnelError> {
    validate_token(&endpoint.host, "SSH host")?;
    let mut arguments = Vec::new();
    if let Some(port) = endpoint.port {
        validate_port(port, "SSH port")?;
        arguments.push("-p".to_string());
        arguments.push(port.to_string());
    }
    if let Some(username) = endpoint.username.as_deref().filter(|username| !username.is_empty()) {
        validate_token(username, "SSH user")?;
        arguments.push("-l".to_string());
        arguments.push(username.to_string());
    }
    if let Some(identity_file) = endpoint.identity_file.as_deref().filter(|file| !file.is_empty())
        && !endpoint.uses_password
    {
        if identity_file.chars().any(is_newline) {
            return Err(SshTunnelError::InvalidSetting("the identity file path contains a line break".to_string()));
        }
        arguments.extend(["-i".to_string(), identity_file.to_string(), "-o".to_string(), "IdentitiesOnly=yes".to_string()]);
    }
    arguments.push("--".to_string());
    arguments.push(endpoint.host.clone());
    Ok(arguments)
}

fn known_hosts_list(files: &[String]) -> String {
    if files.is_empty() {
        return "/dev/null".to_string();
    }
    files.iter().map(|file| format!("\"{file}\"")).collect::<Vec<_>>().join(" ")
}

/// Quotes `value` for `/bin/sh`, which ssh uses to run a `ProxyCommand`.
pub(crate) fn shell_quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn escape_percent(value: &str) -> String {
    value.replace('%', "%%")
}

fn bracketed_if_ipv6(host: &str) -> String {
    if host.contains(':') { format!("[{host}]") } else { host.to_string() }
}

fn is_newline(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

pub(crate) fn validate_port(port: u16, name: &str) -> Result<(), SshTunnelError> {
    if port == 0 {
        return Err(SshTunnelError::InvalidSetting(format!("{name} must be between 1 and 65535")));
    }
    Ok(())
}

pub(crate) fn validate_token(value: &str, name: &str) -> Result<(), SshTunnelError> {
    if value.is_empty() {
        return Err(SshTunnelError::InvalidSetting(format!("{name} is empty")));
    }
    if value.starts_with('-') {
        return Err(SshTunnelError::InvalidSetting(format!("{name} must not start with \"-\"")));
    }
    if value.chars().any(|character| character.is_whitespace() || character == '"' || character == '\'') {
        return Err(SshTunnelError::InvalidSetting(format!("{name} must not contain spaces or quotes")));
    }
    Ok(())
}
