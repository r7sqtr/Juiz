use std::fmt;

use juiz_core::{DatabaseKind, TlsMode};
use juiz_tunnel::{SshEndpoint, SsmEndpoint};
use uuid::Uuid;

use crate::{ConnectionProfile, ConnectionTag, ConnectionUrl, SafeMode, TagColor, is_this_computer};

/// Why a draft cannot be saved yet, in words for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationError {
    pub message: String,
}

impl ValidationError {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ValidationError {}

/// How the database is reached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TunnelKind {
    #[default]
    None,
    Ssh,
    Ssm,
}

impl TunnelKind {
    pub const ALL: [TunnelKind; 3] = [TunnelKind::None, TunnelKind::Ssh, TunnelKind::Ssm];
}

/// One SSH host on the way to the database. Ports stay as text until [`ConnectionDraft::profile`] validates them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshHop {
    pub id: Uuid,
    pub host: String,
    pub port_text: String,
    pub username: String,
    pub identity_file: String,
}

impl SshHop {
    /// A hop with a fresh id and only the host filled in.
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            host: host.into(),
            port_text: String::new(),
            username: String::new(),
            identity_file: String::new(),
        }
    }

    fn from_endpoint(endpoint: &SshEndpoint) -> Self {
        Self {
            port_text: endpoint.port.map(|port| port.to_string()).unwrap_or_default(),
            username: endpoint.username.clone().unwrap_or_default(),
            identity_file: endpoint.identity_file.clone().unwrap_or_default(),
            ..Self::new(endpoint.host.clone())
        }
    }
}

impl Default for SshHop {
    /// An empty hop with a fresh id.
    fn default() -> Self {
        Self::new("")
    }
}

/// The editable state of the connection form. Numbers stay as text until [`ConnectionDraft::profile`] validates
/// them. The engine, the production flag and the SSH hops have setters because changing them updates other
/// fields.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectionDraft {
    pub id: Uuid,
    pub name: String,
    kind: DatabaseKind,
    pub host: String,
    pub port_text: String,
    pub username: String,
    pub password: String,
    pub database: String,
    tls_mode: Option<TlsMode>,
    /// A PEM file with extra certificate authorities; empty means only the system's.
    pub tls_ca_file: String,
    /// The server is MariaDB. Only meaningful for MySQL.
    pub is_maria_db: bool,
    /// The tag's name; empty means no tag.
    pub tag_name: String,
    pub tag_color: TagColor,
    is_production: bool,
    pub notes: String,
    pub safe_mode: SafeMode,
    pub group: String,
    pub sort_index: i64,
    pub tunnel: TunnelKind,
    ssh_hops: Vec<SshHop>,
    /// Log in to the last SSH host with a password. Jump hosts always use keys.
    pub ssh_uses_password: bool,
    pub ssh_password: String,
    pub ssm_target: String,
    pub ssm_profile: String,
    pub ssm_region: String,
}

impl ConnectionDraft {
    /// A blank draft for a new connection.
    pub fn new(kind: DatabaseKind) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: String::new(),
            kind,
            host: "127.0.0.1".to_string(),
            port_text: kind.default_port().to_string(),
            username: String::new(),
            password: String::new(),
            database: String::new(),
            tls_mode: None,
            tls_ca_file: String::new(),
            is_maria_db: false,
            tag_name: String::new(),
            tag_color: TagColor::Gray,
            is_production: false,
            notes: String::new(),
            safe_mode: SafeMode::default_mode(false),
            group: String::new(),
            sort_index: 0,
            tunnel: TunnelKind::None,
            ssh_hops: vec![SshHop::default()],
            ssh_uses_password: false,
            ssh_password: String::new(),
            ssm_target: String::new(),
            ssm_profile: String::new(),
            ssm_region: String::new(),
        }
    }

    /// A draft for editing an existing connection.
    pub fn from_profile(profile: &ConnectionProfile, password: Option<&str>, ssh_password: Option<&str>) -> Self {
        let tunnel = if profile.ssm.is_some() {
            TunnelKind::Ssm
        } else if profile.ssh.is_some() {
            TunnelKind::Ssh
        } else {
            TunnelKind::None
        };
        let ssh_hops = match &profile.ssh {
            Some(ssh) => ssh.jump_hosts.iter().chain([ssh]).map(SshHop::from_endpoint).collect(),
            None => vec![SshHop::default()],
        };
        Self {
            id: profile.id,
            name: profile.name.clone(),
            kind: profile.kind,
            host: profile.host.clone(),
            port_text: profile.port.to_string(),
            username: profile.username.clone(),
            password: password.unwrap_or_default().to_string(),
            database: profile.database.clone().unwrap_or_default(),
            tls_mode: Some(profile.tls_mode),
            tls_ca_file: profile.tls_ca_file.clone().unwrap_or_default(),
            is_maria_db: profile.is_maria_db,
            tag_name: profile.tag.as_ref().map(|tag| tag.name.clone()).unwrap_or_default(),
            tag_color: profile.tag.as_ref().map_or(TagColor::Gray, |tag| tag.color),
            is_production: profile.is_production,
            notes: profile.notes.clone().unwrap_or_default(),
            safe_mode: profile.safe_mode,
            group: profile.group.clone().unwrap_or_default(),
            sort_index: profile.sort_index,
            tunnel,
            ssh_hops,
            ssh_uses_password: profile.ssh.as_ref().is_some_and(|ssh| ssh.uses_password),
            ssh_password: ssh_password.unwrap_or_default().to_string(),
            ssm_target: profile.ssm.as_ref().map(|ssm| ssm.target.clone()).unwrap_or_default(),
            ssm_profile: profile.ssm.as_ref().and_then(|ssm| ssm.aws_profile.clone()).unwrap_or_default(),
            ssm_region: profile.ssm.as_ref().and_then(|ssm| ssm.region.clone()).unwrap_or_default(),
        }
    }

    pub fn kind(&self) -> DatabaseKind {
        self.kind
    }

    /// Changes the engine. A port still at the old engine's default follows to the new engine's default.
    pub fn set_kind(&mut self, kind: DatabaseKind) {
        if self.port_text == self.kind.default_port().to_string() {
            self.port_text = kind.default_port().to_string();
        }
        self.kind = kind;
    }

    /// The chosen TLS mode. Until one is chosen, a direct connection to another computer verifies the server, and
    /// a tunnel or this computer goes without TLS.
    pub fn tls_mode(&self) -> TlsMode {
        self.tls_mode.unwrap_or_else(|| {
            if self.tunnel == TunnelKind::None && !is_this_computer(&self.host) { TlsMode::VerifyFull } else { TlsMode::Disabled }
        })
    }

    /// Whether the password and the data would cross the network unencrypted.
    pub fn is_exposed(&self) -> bool {
        self.tls_mode() == TlsMode::Disabled && self.tunnel == TunnelKind::None && !is_this_computer(&self.host)
    }

    pub fn set_tls_mode(&mut self, tls_mode: TlsMode) {
        self.tls_mode = Some(tls_mode);
    }

    pub fn is_production(&self) -> bool {
        self.is_production
    }

    /// Changes the production flag. A safe mode still at the old flag's default follows to the new default.
    pub fn set_production(&mut self, is_production: bool) {
        if self.safe_mode == SafeMode::default_mode(self.is_production) {
            self.safe_mode = SafeMode::default_mode(is_production);
        }
        self.is_production = is_production;
    }

    /// SSH hosts in connection order. The last one forwards to the database; the ones before it are jump hosts.
    /// Never empty.
    pub fn ssh_hops(&self) -> &[SshHop] {
        &self.ssh_hops
    }

    /// The hops for editing in place. Use [`Self::set_ssh_hops`] to add or remove hops.
    pub fn ssh_hops_mut(&mut self) -> &mut [SshHop] {
        &mut self.ssh_hops
    }

    /// Replaces the hops; an empty list becomes one empty hop.
    pub fn set_ssh_hops(&mut self, hops: Vec<SshHop>) {
        self.ssh_hops = if hops.is_empty() { vec![SshHop::default()] } else { hops };
    }

    /// The last SSH host, which forwards to the database.
    pub fn ssh_hop(&self) -> &SshHop {
        &self.ssh_hops[self.ssh_hops.len() - 1]
    }

    /// The last SSH host, for editing.
    pub fn ssh_hop_mut(&mut self) -> &mut SshHop {
        let last = self.ssh_hops.len() - 1;
        &mut self.ssh_hops[last]
    }

    pub fn uses_ssh(&self) -> bool {
        self.tunnel == TunnelKind::Ssh
    }

    pub fn set_uses_ssh(&mut self, uses_ssh: bool) {
        self.tunnel = if uses_ssh { TunnelKind::Ssh } else { TunnelKind::None };
    }

    /// The connection as a URL, without the password.
    pub fn connection_url(&self) -> String {
        let host = self.host.trim();
        ConnectionUrl::new(
            ConnectionUrl::scheme_for(self.kind, self.is_maria_db),
            self.username.trim(),
            None,
            if host.is_empty() { "localhost" } else { host },
            self.port_text.trim().parse().ok(),
            non_empty(&self.database),
        )
        .with_tls_mode(self.tls_mode())
        .to_string()
    }

    /// Fills the server fields from a URL. Fields the URL leaves out keep their values, except the
    /// database, and the password when the host changes, so that it is not sent to another server.
    pub fn apply(&mut self, url: &ConnectionUrl) {
        self.kind = url.kind();
        self.is_maria_db = url.is_maria_db();
        let is_other_server = !self.host.trim().eq_ignore_ascii_case(&url.host);
        self.host = url.host.clone();
        self.port_text = url.port.unwrap_or_else(|| url.kind().default_port()).to_string();
        if !url.username.is_empty() {
            self.username = url.username.clone();
        }
        if let Some(password) = &url.password {
            self.password = password.clone();
        } else if is_other_server {
            self.password.clear();
        }
        self.database = url.database.clone().unwrap_or_default();
        if let Some(tls_mode) = url.tls_mode {
            self.tls_mode = Some(tls_mode);
        }
    }

    /// The password to store, or `None` to remove it.
    pub fn password_to_store(&self) -> Option<&str> {
        if self.password.is_empty() { None } else { Some(&self.password) }
    }

    /// The SSH password to store, or `None` to remove it.
    pub fn ssh_password_to_store(&self) -> Option<&str> {
        if self.tunnel == TunnelKind::Ssh && self.ssh_uses_password && !self.ssh_password.is_empty() {
            Some(&self.ssh_password)
        } else {
            None
        }
    }

    /// Validates the fields and builds the profile to save.
    pub fn profile(&self) -> Result<ConnectionProfile, ValidationError> {
        let name = self.name.trim();
        let host = self.host.trim();
        if name.is_empty() {
            return Err(ValidationError::new("Enter a name for the connection."));
        }
        if host.is_empty() {
            return Err(ValidationError::new("Enter the database host."));
        }
        if self.username.trim().is_empty() {
            return Err(ValidationError::new("Enter the database user."));
        }
        let port = port(&self.port_text, "Port")?;

        let (ssh, ssm) = match self.tunnel {
            TunnelKind::None => (None, None),
            TunnelKind::Ssh => (Some(self.ssh_endpoint()?), None),
            TunnelKind::Ssm => {
                let target = self.ssm_target.trim();
                if target.is_empty() {
                    return Err(ValidationError::new(
                        "Enter the instance id that relays to the database, such as i-0123456789abcdef0.",
                    ));
                }
                let ssm = SsmEndpoint {
                    target: target.to_string(),
                    aws_profile: non_empty(&self.ssm_profile),
                    region: non_empty(&self.ssm_region),
                };
                (None, Some(ssm))
            }
        };

        let tag_name = self.tag_name.trim();
        Ok(ConnectionProfile {
            id: self.id,
            name: name.to_string(),
            kind: self.kind,
            host: host.to_string(),
            port,
            username: self.username.trim().to_string(),
            database: non_empty(&self.database),
            tls_mode: self.tls_mode(),
            tls_ca_file: non_empty(&self.tls_ca_file),
            is_maria_db: self.kind == DatabaseKind::MySql && self.is_maria_db,
            tag: if tag_name.is_empty() { None } else { Some(ConnectionTag::new(tag_name, self.tag_color)) },
            is_production: self.is_production,
            notes: non_empty(&self.notes),
            ssh,
            ssm,
            group: non_empty(&self.group),
            sort_index: self.sort_index,
            safe_mode: self.safe_mode,
        })
    }

    fn ssh_endpoint(&self) -> Result<SshEndpoint, ValidationError> {
        let last = self.ssh_hop();
        let ssh_host = last.host.trim();
        if ssh_host.is_empty() {
            return Err(ValidationError::new("Enter the SSH host or a Host alias from ~/.ssh/config."));
        }
        let jump_hosts = self.ssh_hops[..self.ssh_hops.len() - 1]
            .iter()
            .enumerate()
            .map(|(index, hop)| {
                let host = hop.host.trim();
                if host.is_empty() {
                    return Err(ValidationError::new(format!("Enter the host of jump host {}.", index + 1)));
                }
                Ok(SshEndpoint {
                    port: optional_port(&hop.port_text, "Jump host port")?,
                    username: non_empty(&hop.username),
                    identity_file: non_empty(&hop.identity_file),
                    ..SshEndpoint::new(host)
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(SshEndpoint {
            host: ssh_host.to_string(),
            port: optional_port(&last.port_text, "SSH port")?,
            username: non_empty(&last.username),
            identity_file: if self.ssh_uses_password { None } else { non_empty(&last.identity_file) },
            jump_hosts,
            uses_password: self.ssh_uses_password,
        })
    }
}

impl Default for ConnectionDraft {
    /// A blank MySQL draft.
    fn default() -> Self {
        Self::new(DatabaseKind::MySql)
    }
}

impl fmt::Debug for ConnectionDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConnectionDraft")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port_text", &self.port_text)
            .field("username", &self.username)
            .field("database", &self.database)
            .field("tunnel", &self.tunnel)
            .finish_non_exhaustive()
    }
}

fn port(text: &str, field: &str) -> Result<u16, ValidationError> {
    text.trim()
        .parse::<u32>()
        .ok()
        .filter(|port| (1..=65_535).contains(port))
        .and_then(|port| u16::try_from(port).ok())
        .ok_or_else(|| ValidationError::new(format!("{field} must be a number between 1 and 65535.")))
}

fn optional_port(text: &str, field: &str) -> Result<Option<u16>, ValidationError> {
    if text.trim().is_empty() { Ok(None) } else { port(text, field).map(Some) }
}

fn non_empty(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() { None } else { Some(trimmed.to_string()) }
}
