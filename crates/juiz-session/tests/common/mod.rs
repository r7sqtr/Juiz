//! The docker test databases and SSH server from `docker/compose.yaml`. Tests run only with `JUIZ_ITEST=1`.

#![allow(dead_code)]

use std::io;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use juiz_core::{CellValue, ConnectionConfiguration, DatabaseKind};
use juiz_db::Connection;
use juiz_store::ConnectionProfile;
use juiz_tunnel::{SshEndpoint, SshTunnelOptions};
use tokio::sync::{Mutex, MutexGuard};

pub const MYSQL_PORT: u16 = 33084;
pub const MARIADB_PORT: u16 = 33114;
pub const POSTGRES_PORT: u16 = 54318;
pub const SSH_PORT: u16 = 2222;

/// Whether the integration tests should run.
pub fn enabled() -> bool {
    std::env::var("JUIZ_ITEST").as_deref() == Ok("1")
}

/// Holds the tests of one test binary to one at a time, like the Swift suites' `.serialized` trait.
pub async fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::const_new(());
    SERIAL.lock().await
}

/// The repository root, which holds `docker/`.
pub fn package_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The test password, read from `docker/secrets/test-db-password` or `JUIZ_TEST_DB_PASSWORD_FILE`.
pub fn password() -> String {
    let path = std::env::var("JUIZ_TEST_DB_PASSWORD_FILE")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../docker/secrets/test-db-password").to_string());
    std::fs::read_to_string(path).map(|contents| contents.trim().to_string()).unwrap_or_default()
}

pub fn configuration(kind: DatabaseKind, port: u16) -> ConnectionConfiguration {
    let mut configuration = ConnectionConfiguration::new(kind, "127.0.0.1", "juiz");
    configuration.port = port;
    configuration.password = Some(password());
    configuration.database = Some("juiz_test".into());
    configuration.connect_timeout = Duration::from_secs(5);
    configuration
}

pub fn mysql() -> ConnectionConfiguration {
    configuration(DatabaseKind::MySql, MYSQL_PORT)
}

pub fn mariadb() -> ConnectionConfiguration {
    configuration(DatabaseKind::MySql, MARIADB_PORT)
}

pub fn postgres() -> ConnectionConfiguration {
    configuration(DatabaseKind::PostgreSql, POSTGRES_PORT)
}

/// One test database reached directly on 127.0.0.1.
pub struct Target {
    pub name: &'static str,
    pub configuration: ConnectionConfiguration,
}

impl Target {
    pub async fn connect(&self) -> Connection {
        Connection::connect(&self.configuration).await.unwrap_or_else(|error| panic!("{}: could not connect: {error}", self.name))
    }

    pub fn is_mysql(&self) -> bool {
        self.configuration.kind == DatabaseKind::MySql
    }

    /// A saved connection to this database with no tunnel.
    pub fn profile(&self, name: &str) -> ConnectionProfile {
        let mut profile = ConnectionProfile::new(name, self.configuration.kind, self.configuration.host.clone(), self.configuration.username.clone());
        profile.port = self.configuration.port;
        profile.database = self.configuration.database.clone();
        profile
    }
}

pub fn targets() -> Vec<Target> {
    vec![
        Target { name: "MySQL 8.4", configuration: mysql() },
        Target { name: "MariaDB 11.4", configuration: mariadb() },
        Target { name: "PostgreSQL 18", configuration: postgres() },
    ]
}

/// One test database as the SSH server inside the docker network sees it.
pub struct SshTarget {
    pub name: &'static str,
    pub kind: DatabaseKind,
    pub host_in_docker_network: &'static str,
    pub port: u16,
}

pub fn ssh_targets() -> Vec<SshTarget> {
    vec![
        SshTarget { name: "MySQL 8.4", kind: DatabaseKind::MySql, host_in_docker_network: "mysql", port: 3306 },
        SshTarget { name: "MariaDB 11.4", kind: DatabaseKind::MySql, host_in_docker_network: "mariadb", port: 3306 },
        SshTarget { name: "PostgreSQL 18", kind: DatabaseKind::PostgreSql, host_in_docker_network: "postgres", port: 5432 },
    ]
}

/// The private key the test SSH server accepts for the `tunnel` user.
pub fn ssh_key_path() -> String {
    package_root().join("docker/secrets/ssh-test-key").to_string_lossy().into_owned()
}

/// A saved connection to `target` through the test SSH server, logging in as `tunnel` with the test key.
pub fn ssh_profile(target: &SshTarget) -> ConnectionProfile {
    let mut profile = ConnectionProfile::new("via ssh", target.kind, target.host_in_docker_network, "juiz");
    profile.port = target.port;
    profile.database = Some("juiz_test".into());
    profile.ssh = Some(ssh_endpoint("127.0.0.1", Some(SSH_PORT), "tunnel", Some(ssh_key_path())));
    profile
}

pub fn ssh_endpoint(host: &str, port: Option<u16>, username: &str, identity_file: Option<String>) -> SshEndpoint {
    let mut endpoint = SshEndpoint::new(host);
    endpoint.port = port;
    endpoint.username = Some(username.to_string());
    endpoint.identity_file = identity_file;
    endpoint
}

/// A known_hosts file in a fresh temporary directory, removed with the directory when dropped.
pub struct TemporaryKnownHosts {
    directory: PathBuf,
    pub path: PathBuf,
}

impl TemporaryKnownHosts {
    pub fn new() -> Self {
        let directory = std::env::temp_dir().join(format!("juiz-known-hosts-{}", uuid::Uuid::new_v4()));
        let path = directory.join("known_hosts");
        Self { directory, path }
    }

    pub fn path_string(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    /// ssh options that ignore `~/.ssh/config` and read host keys only from this file.
    pub fn ssh_options(&self) -> SshTunnelOptions {
        let mut options = SshTunnelOptions::new(vec![self.path_string()]);
        options.config_file = Some("/dev/null".into());
        options.connect_timeout = Duration::from_secs(5);
        options
    }
}

impl Drop for TemporaryKnownHosts {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// Whether something is bound to `127.0.0.1:port`, checked by binding rather than connecting.
pub fn is_in_use(port: u16) -> bool {
    matches!(TcpListener::bind(("127.0.0.1", port)), Err(error) if error.kind() == io::ErrorKind::AddrInUse)
}

/// Whether nothing listens on `127.0.0.1:port` any more.
pub fn refuses_connections(port: u16) -> bool {
    matches!(TcpStream::connect(("127.0.0.1", port)), Err(error) if error.kind() == io::ErrorKind::ConnectionRefused)
}

pub fn text(value: &str) -> CellValue {
    CellValue::Text(value.to_string())
}

/// The rows of the first result of `sql`.
pub async fn rows(connection: &Connection, sql: &str) -> Vec<Vec<CellValue>> {
    connection.execute(sql).await.unwrap().into_iter().next().map(|result| result.rows).unwrap_or_default()
}
