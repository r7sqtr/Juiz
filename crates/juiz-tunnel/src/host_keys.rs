//! Fetching SSH host keys for the user to confirm, and recording the ones they trust.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{SshEndpoint, SshTunnelError, SshTunnelOptions, process_runner, ssh_command, system_command};

const DEFAULT_SSH_PORT: u16 = 22;
const GLOBAL_KNOWN_HOSTS: &str = "/etc/ssh/ssh_known_hosts";
const KEYGEN_TIMEOUT: Duration = Duration::from_secs(5);

/// A server's host keys, fetched so the user can decide whether to trust them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostKeyProbeResult {
    /// Lines in known_hosts format, as ssh recorded them.
    pub known_hosts_lines: Vec<String>,
    /// Human-readable fingerprints such as `256 SHA256:… [127.0.0.1]:2222 (ED25519)`.
    pub fingerprints: Vec<String>,
    /// The host the keys belong to, as configured (a jump host or the SSH host itself).
    pub host: String,
    /// Whether another key of this host, possibly a revoked one, is already on record. The server then offers a key of
    /// a type it did not use before, which can also mean that another server answers in its place.
    pub previously_known: bool,
}

/// Finds the first hop (jump hosts first, then the SSH host) whose key is in none of the known_hosts
/// files, and returns that key for the user to confirm. Only key exchange is done with that hop;
/// hops before it are used as they would be for a tunnel, so they must already be trusted.
pub async fn probe(endpoint: &SshEndpoint, options: &SshTunnelOptions) -> Result<HostKeyProbeResult, SshTunnelError> {
    system_command::check_supported(endpoint, &options.executable)?;
    let mut last_error = String::new();
    for hop in endpoint.hop_chain() {
        let (result, standard_error) = probe_single(&hop, options).await?;
        if let Some(result) = result {
            return Ok(result);
        }
        last_error = standard_error;
    }
    Err(SshTunnelError::HostKeyProbeFailed { details: last_error })
}

async fn probe_single(
    hop: &SshEndpoint,
    options: &SshTunnelOptions,
) -> Result<(Option<HostKeyProbeResult>, String), SshTunnelError> {
    let directory = tempfile::Builder::new().prefix("juiz-hostkey-").tempdir()?;
    let known_hosts = directory.path().join("known_hosts");
    let known_hosts_path = known_hosts.to_string_lossy().into_owned();

    let arguments = ssh_command::host_key_probe_arguments(hop, &known_hosts_path, options)?;
    let hops = u32::try_from(hop.jump_hosts.len() + 1).unwrap_or(u32::MAX);
    let timeout = options.connect_timeout.saturating_mul(hops) + Duration::from_secs(5);
    let probe = process_runner::run(&options.executable, &arguments, timeout).await?;

    let recorded = fs::read_to_string(&known_hosts).unwrap_or_default();
    let lines = non_empty_lines(&recorded);
    if lines.is_empty() {
        return Ok((None, probe.standard_error));
    }

    let listing =
        process_runner::run(&system_command::ssh_keygen(), &["-l", "-f", known_hosts_path.as_str()], KEYGEN_TIMEOUT).await?;
    let fingerprints = non_empty_lines(&listing.standard_output);
    let files: Vec<PathBuf> =
        options.known_hosts_files.iter().map(PathBuf::from).chain([PathBuf::from(GLOBAL_KNOWN_HOSTS)]).collect();
    let previously_known = is_on_record(&system_command::ssh_keygen(), &recorded_names(hop, &lines), &files).await?;
    let result = HostKeyProbeResult { known_hosts_lines: lines, fingerprints, host: hop.host.clone(), previously_known };
    Ok((Some(result), probe.standard_error))
}

/// The names `hop` may have in a known_hosts file: the configured one, and the ones ssh recorded in `lines`, which
/// differ when the ssh configuration maps the host to another name or port.
pub(crate) fn recorded_names(hop: &SshEndpoint, lines: &[String]) -> Vec<String> {
    let configured = match hop.port {
        Some(port) if port != DEFAULT_SSH_PORT => format!("[{}]:{port}", hop.host),
        _ => hop.host.clone(),
    };
    let mut names = vec![configured];
    for line in lines {
        let recorded = line.split_whitespace().next().and_then(|hosts| hosts.split(',').next()).unwrap_or_default();
        if !recorded.is_empty() && !recorded.starts_with(['|', '#', '@']) && !names.iter().any(|name| name == recorded) {
            names.push(recorded.to_string());
        }
    }
    names
}

/// Whether any existing file of `files` has an entry for any of `names`, revoked keys included, according to
/// `ssh-keygen -F`, which also understands hashed names and patterns.
pub(crate) async fn is_on_record(ssh_keygen: &Path, names: &[String], files: &[PathBuf]) -> Result<bool, SshTunnelError> {
    for file in files.iter().filter(|file| file.is_file()) {
        let path = file.to_string_lossy();
        for name in names {
            let lookup = process_runner::run(ssh_keygen, &["-F", name.as_str(), "-f", &path], KEYGEN_TIMEOUT).await?;
            match lookup.status {
                0 if !lookup.standard_output.is_empty() => return Ok(true),
                0 | 1 => {}
                _ => {
                    return Err(SshTunnelError::HostKeyProbeFailed {
                        details: format!("Could not look up earlier keys in {path}. {}", lookup.standard_error),
                    });
                }
            }
        }
    }
    Ok(false)
}

/// Appends approved keys to `known_hosts_file`, creating it with owner-only permissions if needed.
pub fn trust(result: &HostKeyProbeResult, known_hosts_file: &Path) -> io::Result<()> {
    if let Some(parent) = known_hosts_file.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(known_hosts_file)?;
    let existing = fs::read(known_hosts_file)?;
    let mut text = result.known_hosts_lines.join("\n") + "\n";
    if existing.last().is_some_and(|last| *last != b'\n') {
        text.insert(0, '\n');
    }
    file.write_all(text.as_bytes())
}

fn non_empty_lines(text: &str) -> Vec<String> {
    text.lines().filter(|line| !line.is_empty()).map(str::to_string).collect()
}
