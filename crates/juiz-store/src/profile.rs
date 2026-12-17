use juiz_core::{ConnectionConfiguration, DatabaseKind, TlsMode};
use juiz_tunnel::{SshEndpoint, SsmEndpoint};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ConnectionUrl;
use crate::files::serialize_uuid;

/// Whether `host` names this computer: `localhost` or a loopback address.
pub fn is_this_computer(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|address| address.is_loopback())
}

/// The seven colors a tag can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TagColor {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Gray,
}

impl TagColor {
    pub const ALL: [TagColor; 7] = [
        TagColor::Red,
        TagColor::Orange,
        TagColor::Yellow,
        TagColor::Green,
        TagColor::Blue,
        TagColor::Purple,
        TagColor::Gray,
    ];
}

/// A label the user gives a connection, such as "staging", in one of seven colors.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConnectionTag {
    pub name: String,
    pub color: TagColor,
}

impl ConnectionTag {
    pub fn new(name: impl Into<String>, color: TagColor) -> Self {
        Self { name: name.into(), color }
    }
}

/// How much a connection protects its data from accidental writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SafeMode {
    Off,
    /// Writes run only after the user confirms the statements.
    ConfirmWrites,
    /// Writes are refused, and the server session itself is read-only.
    ReadOnly,
}

impl SafeMode {
    pub const ALL: [SafeMode; 3] = [SafeMode::Off, SafeMode::ConfirmWrites, SafeMode::ReadOnly];

    /// Production connections start read-only; everything else starts unprotected.
    pub fn default_mode(is_production: bool) -> SafeMode {
        if is_production { SafeMode::ReadOnly } else { SafeMode::Off }
    }
}

/// A saved connection. The database password lives in the keychain, never in this value.
///
/// Serialized with the Swift app's keys. Files written before tags existed carry an `environment` instead;
/// only `"production"` carries over, as the production flag.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "StoredProfile")]
pub struct ConnectionProfile {
    #[serde(serialize_with = "serialize_uuid")]
    pub id: Uuid,
    pub name: String,
    pub kind: DatabaseKind,
    pub host: String,
    pub port: u16,
    pub username: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    pub tls_mode: TlsMode,
    /// A PEM file with certificate authorities to trust besides the system's when verifying the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_ca_file: Option<String>,
    /// The server is MariaDB rather than MySQL. Only meaningful when `kind` is MySQL.
    #[serde(rename = "isMariaDB")]
    pub is_maria_db: bool,
    /// The user's label for the connection, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<ConnectionTag>,
    /// Treated as production: a red band, the database name typed before writes, and a read-only start.
    pub is_production: bool,
    /// Free-form notes shown in the connection list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh: Option<SshEndpoint>,
    /// AWS Session Manager relay; used instead of `ssh` when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssm: Option<SsmEndpoint>,
    /// Folder in the connection list; `None` means ungrouped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Position within the group.
    pub sort_index: i64,
    pub safe_mode: SafeMode,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredProfile {
    id: Uuid,
    name: String,
    kind: DatabaseKind,
    host: String,
    port: Option<u16>,
    username: String,
    database: Option<String>,
    tls_mode: Option<TlsMode>,
    tls_ca_file: Option<String>,
    #[serde(rename = "isMariaDB")]
    is_maria_db: Option<bool>,
    tag: Option<ConnectionTag>,
    is_production: Option<bool>,
    environment: Option<String>,
    notes: Option<String>,
    ssh: Option<SshEndpoint>,
    ssm: Option<SsmEndpoint>,
    group: Option<String>,
    sort_index: Option<i64>,
    safe_mode: Option<SafeMode>,
}

impl From<StoredProfile> for ConnectionProfile {
    fn from(stored: StoredProfile) -> Self {
        let is_production =
            stored.is_production.unwrap_or_else(|| stored.environment.as_deref() == Some("production"));
        Self {
            id: stored.id,
            name: stored.name,
            kind: stored.kind,
            host: stored.host,
            port: stored.port.unwrap_or_else(|| stored.kind.default_port()),
            username: stored.username,
            database: stored.database,
            tls_mode: stored.tls_mode.unwrap_or_default(),
            tls_ca_file: stored.tls_ca_file,
            is_maria_db: stored.is_maria_db.unwrap_or(false),
            tag: stored.tag,
            is_production,
            notes: stored.notes,
            ssh: stored.ssh,
            ssm: stored.ssm,
            group: stored.group,
            sort_index: stored.sort_index.unwrap_or(0),
            safe_mode: stored.safe_mode.unwrap_or_else(|| SafeMode::default_mode(is_production)),
        }
    }
}

impl ConnectionProfile {
    /// A new connection with a fresh id, the engine's default port, no TLS, no tunnel, and no protection.
    pub fn new(name: impl Into<String>, kind: DatabaseKind, host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            kind,
            host: host.into(),
            port: kind.default_port(),
            username: username.into(),
            database: None,
            tls_mode: TlsMode::Disabled,
            tls_ca_file: None,
            is_maria_db: false,
            tag: None,
            is_production: false,
            notes: None,
            ssh: None,
            ssm: None,
            group: None,
            sort_index: 0,
            safe_mode: SafeMode::default_mode(false),
        }
    }

    /// "PostgreSQL", "MySQL" or "MariaDB".
    pub fn engine_name(&self) -> &'static str {
        match self.kind {
            DatabaseKind::PostgreSql => "PostgreSQL",
            DatabaseKind::MySql if self.is_maria_db => "MariaDB",
            DatabaseKind::MySql => "MySQL",
        }
    }

    /// Two letters for the engine: "PG", "My" or "Ma".
    pub fn engine_mark(&self) -> &'static str {
        match self.kind {
            DatabaseKind::PostgreSql => "PG",
            DatabaseKind::MySql if self.is_maria_db => "Ma",
            DatabaseKind::MySql => "My",
        }
    }

    /// The connection as a URL, such as `postgresql://app@db.internal:5432/shop`. The password is never included.
    pub fn connection_url(&self) -> String {
        ConnectionUrl::new(
            ConnectionUrl::scheme_for(self.kind, self.is_maria_db),
            self.username.clone(),
            None,
            self.host.clone(),
            Some(self.port),
            self.database.clone(),
        )
        .with_tls_mode(self.tls_mode)
        .to_string()
    }

    /// Whether the password and the data cross the network unencrypted: no TLS, no tunnel, and not this computer.
    pub fn is_exposed(&self) -> bool {
        self.tls_mode == TlsMode::Disabled && !self.uses_tunnel() && !is_this_computer(&self.host)
    }

    /// Whether connections go through an SSH or AWS Session Manager relay.
    pub fn uses_tunnel(&self) -> bool {
        self.ssh.is_some() || self.ssm.is_some()
    }

    /// The driver configuration for this profile. When a tunnel is in use, pass its local port;
    /// the original host is kept for TLS certificate verification.
    pub fn connection_configuration(&self, password: Option<String>, tunnel_port: Option<u16>) -> ConnectionConfiguration {
        let host = if tunnel_port.is_some() { "127.0.0.1" } else { self.host.as_str() };
        let mut configuration = ConnectionConfiguration::new(self.kind, host, self.username.clone());
        configuration.port = tunnel_port.unwrap_or(self.port);
        configuration.password = password;
        configuration.database = self.database.clone().filter(|database| !database.is_empty());
        configuration.tls_mode = self.tls_mode;
        configuration.tls_ca_file = self.tls_ca_file.clone();
        configuration.tls_server_name = tunnel_port.map(|_| self.host.clone());
        configuration
    }

    /// A copy with a new identity, for "Duplicate".
    pub fn duplicated(&self) -> ConnectionProfile {
        ConnectionProfile { id: Uuid::new_v4(), name: format!("{} copy", self.name), ..self.clone() }
    }
}
