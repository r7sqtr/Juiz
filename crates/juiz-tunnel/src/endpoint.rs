use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The SSH server a tunnel goes through. Unset fields fall back to `~/.ssh/config` and ssh's defaults.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshEndpoint {
    /// A host name, an IP address, or a `Host` alias from `~/.ssh/config`.
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// A private key path; `~` is expanded by ssh. When unset, ssh-agent and `~/.ssh/config` decide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    /// Hosts to hop through first, in order. Each hop authenticates with keys.
    #[serde(default)]
    pub jump_hosts: Vec<SshEndpoint>,
    /// Log in to `host` with a password stored in the keychain instead of a key.
    #[serde(default)]
    pub uses_password: bool,
}

impl SshEndpoint {
    /// An endpoint that leaves everything but the host to `~/.ssh/config`.
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: None,
            username: None,
            identity_file: None,
            jump_hosts: Vec::new(),
            uses_password: false,
        }
    }

    /// The hops in connection order, ending with this host, each knowing the hops before it.
    pub fn hop_chain(&self) -> Vec<SshEndpoint> {
        let mut chain: Vec<SshEndpoint> = self
            .jump_hosts
            .iter()
            .enumerate()
            .map(|(index, hop)| SshEndpoint {
                jump_hosts: self.jump_hosts[..index].to_vec(),
                uses_password: false,
                ..hop.clone()
            })
            .collect();
        chain.push(self.clone());
        chain
    }
}

/// An EC2 instance reached through AWS Systems Manager Session Manager, used as a port-forwarding relay.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SsmEndpoint {
    /// The managed instance id, such as `i-0123456789abcdef0`.
    pub target: String,
    /// A profile from `~/.aws/config`; `None` uses the default credential chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
}

impl SsmEndpoint {
    pub fn new(target: impl Into<String>) -> Self {
        Self { target: target.into(), aws_profile: None, region: None }
    }
}

/// How Juiz runs the system ssh client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshTunnelOptions {
    pub executable: PathBuf,
    /// Passed as `-F`; `None` lets ssh read `~/.ssh/config`.
    pub config_file: Option<String>,
    /// Files consulted for host keys, in order. New keys trusted through Juiz go to the first one.
    pub known_hosts_files: Vec<String>,
    pub connect_timeout: Duration,
}

impl SshTunnelOptions {
    /// `/usr/bin/ssh` with `~/.ssh/config`, the given known_hosts files, and a ten-second connect timeout.
    pub fn new(known_hosts_files: Vec<String>) -> Self {
        Self {
            executable: PathBuf::from("/usr/bin/ssh"),
            config_file: None,
            known_hosts_files,
            connect_timeout: Duration::from_secs(10),
        }
    }

    /// Juiz's own known_hosts file followed by the user's `~/.ssh/known_hosts`.
    pub fn standard(juiz_known_hosts_file: &Path) -> Self {
        let mut files = vec![juiz_known_hosts_file.to_string_lossy().into_owned()];
        if let Some(home) = dirs::home_dir() {
            files.push(home.join(".ssh").join("known_hosts").to_string_lossy().into_owned());
        }
        Self::new(files)
    }

    /// The file that receives host keys the user approves in Juiz.
    pub fn juiz_known_hosts_file(&self) -> Option<PathBuf> {
        self.known_hosts_files.first().map(PathBuf::from)
    }
}
