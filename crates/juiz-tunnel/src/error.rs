use std::fmt;

/// Why a tunnel could not be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshTunnelError {
    InvalidSetting(String),
    /// The server's host key is in none of the known_hosts files. Ask the user, then retry.
    UnknownHostKey { host: String },
    /// The server presented a different key than the one on record. Never bypassed.
    HostKeyChanged { host: String, details: String },
    AuthenticationFailed { details: String },
    LocalPortUnavailable,
    /// The local port is in use, but not by a process of the tunnel as far as Juiz can tell. Nothing was sent to it.
    ListenerNotOwned { port: u16 },
    TimedOut,
    Exited { status: i32, details: String },
    HostKeyProbeFailed { details: String },
    /// A command could not be started, or a temporary file it needs could not be written.
    Io(String),
    /// The tunnel was stopped while it was still starting.
    Stopped,
}

impl SshTunnelError {
    /// Reads ssh's standard error to tell host-key, authentication and local-port problems apart.
    pub fn classify(stderr: &str, status: i32, host: &str) -> Self {
        if stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
            || stderr.contains("has changed and you have requested strict checking")
        {
            return Self::HostKeyChanged { host: host.to_string(), details: stderr.to_string() };
        }
        if stderr.contains("Host key verification failed") {
            return Self::UnknownHostKey { host: host.to_string() };
        }
        if stderr.contains("Permission denied") {
            return Self::AuthenticationFailed { details: stderr.to_string() };
        }
        if stderr.contains("Address already in use") || stderr.contains("cannot listen to port") {
            return Self::LocalPortUnavailable;
        }
        Self::Exited { status, details: stderr.to_string() }
    }
}

impl fmt::Display for SshTunnelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSetting(reason) => write!(formatter, "SSH setting is invalid: {reason}"),
            Self::UnknownHostKey { host } => write!(formatter, "The host key of {host} is not known yet."),
            Self::HostKeyChanged { host, details } => write!(
                formatter,
                "The host key of {host} has changed. The connection was refused to protect against impersonation.\n{details}"
            ),
            Self::AuthenticationFailed { details } => write!(
                formatter,
                "SSH authentication failed. Check that the key is loaded in ssh-agent or set in ~/.ssh/config.\n{details}"
            ),
            Self::LocalPortUnavailable => formatter.write_str("Could not open a local port for the SSH tunnel."),
            Self::ListenerNotOwned { port } => write!(
                formatter,
                "Could not confirm that local port {port} belongs to the tunnel. Another program may have taken it, so no password was sent. Try connecting again."
            ),
            Self::TimedOut => formatter.write_str("Timed out waiting for the SSH tunnel."),
            Self::Exited { status, details } => write!(formatter, "ssh exited with status {status}.\n{details}"),
            Self::HostKeyProbeFailed { details } => {
                write!(formatter, "Could not read the host key from the SSH server.\n{details}")
            }
            Self::Io(message) => write!(formatter, "Could not start the tunnel: {message}"),
            Self::Stopped => formatter.write_str("The tunnel was stopped before it was ready."),
        }
    }
}

impl std::error::Error for SshTunnelError {}

impl From<std::io::Error> for SshTunnelError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}
