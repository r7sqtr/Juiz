use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use juiz_core::{ConnectionConfiguration, DatabaseError, DatabaseKind, ErrorKind};
use juiz_db::{Connection, RouteCheck};
use juiz_store::{ConnectionProfile, SafeMode, application_support_directory};
use juiz_tunnel::{HostKeyProbeResult, PortForwarder, SshTunnel, SshTunnelError, SshTunnelOptions, SsmTunnel, host_keys};

const TUNNEL_STOPPED: &str = "The SSH or AWS tunnel stopped.";

/// Whether a session can still reach its server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionHealth {
    Alive,
    /// The tunnel stopped, the server did not answer in time, or the connection failed, with the reason.
    Lost(String),
}

/// Why a session could not be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionError {
    Tunnel(SshTunnelError),
    Database(DatabaseError),
}

impl SessionError {
    /// Whether the SSH server's host key is not trusted yet, so the user should be asked to confirm it.
    pub fn is_unknown_host_key(&self) -> bool {
        matches!(self, SessionError::Tunnel(SshTunnelError::UnknownHostKey { .. }))
    }

    /// Whether the SSH server refused the login, so the SSH password may be wrong.
    pub fn is_ssh_authentication_failure(&self) -> bool {
        matches!(self, SessionError::Tunnel(SshTunnelError::AuthenticationFailed { .. }))
    }
}

impl fmt::Display for SessionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::Tunnel(error) => error.fmt(formatter),
            SessionError::Database(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<SshTunnelError> for SessionError {
    fn from(error: SshTunnelError) -> Self {
        SessionError::Tunnel(error)
    }
}

impl From<DatabaseError> for SessionError {
    fn from(error: DatabaseError) -> Self {
        SessionError::Database(error)
    }
}

impl From<SessionError> for DatabaseError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::Database(error) => error,
            SessionError::Tunnel(error) => DatabaseError::new(ErrorKind::ConnectionFailed, error.to_string()),
        }
    }
}

/// An open connection to a saved profile, together with the SSH or AWS tunnel it runs through, if any.
pub struct DatabaseSession {
    profile: ConnectionProfile,
    connection: Connection,
    tunnel_port: Option<u16>,
    tunnel: Option<Arc<dyn PortForwarder>>,
}

impl DatabaseSession {
    pub fn profile(&self) -> &ConnectionProfile {
        &self.profile
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// The local port of the tunnel, or `None` for a direct connection.
    pub fn tunnel_port(&self) -> Option<u16> {
        self.tunnel_port
    }

    /// Opens another connection to the same database through the same tunnel.
    /// The caller closes it before closing the session.
    /// `read_only` makes the server session read-only; `None` follows the profile's safe mode.
    pub async fn open_connection(&self, password: Option<String>, read_only: Option<bool>) -> Result<Connection, DatabaseError> {
        let configuration = self.profile.connection_configuration(password, self.tunnel_port);
        self.connect_with(configuration, read_only).await
    }

    /// Like [`DatabaseSession::open_connection`], connected to `database` instead of the profile's database when it
    /// is not empty.
    pub async fn open_connection_to(&self, database: &str, password: Option<String>, read_only: Option<bool>) -> Result<Connection, DatabaseError> {
        let mut configuration = self.profile.connection_configuration(password, self.tunnel_port);
        if !database.is_empty() {
            configuration.database = Some(database.to_string());
        }
        self.connect_with(configuration, read_only).await
    }

    async fn connect_with(&self, configuration: ConnectionConfiguration, read_only: Option<bool>) -> Result<Connection, DatabaseError> {
        let connection = match &self.tunnel {
            Some(tunnel) => {
                ensure_tunnel(tunnel.as_ref()).await?;
                Connection::connect_through(&configuration, route_check(tunnel)).await?
            }
            None => Connection::connect(&configuration).await?,
        };
        if read_only.unwrap_or(self.profile.safe_mode == SafeMode::ReadOnly)
            && let Err(error) = make_read_only(&connection).await
        {
            let _ = connection.close().await;
            return Err(error);
        }
        Ok(connection)
    }

    /// Whether the SSH or AWS tunnel is still running. Always `true` for a direct connection.
    pub fn is_tunnel_running(&self) -> bool {
        self.tunnel.as_ref().is_none_or(|tunnel| tunnel.is_running())
    }

    /// Checks the tunnel, then runs `SELECT 1` on the connection and waits at most `timeout` for the answer.
    /// A statement already running on the connection delays the answer, so call it while the connection is idle.
    pub async fn check_health(&self, timeout: Duration) -> SessionHealth {
        if !self.is_tunnel_running() {
            return SessionHealth::Lost(TUNNEL_STOPPED.into());
        }
        match tokio::time::timeout(timeout, self.connection.execute("SELECT 1")).await {
            Ok(Ok(_)) => SessionHealth::Alive,
            Ok(Err(error)) => SessionHealth::Lost(error.to_string()),
            Err(_) => SessionHealth::Lost(format!("The server did not answer for {} seconds.", timeout.as_secs())),
        }
    }

    /// Closes the database connection, then the tunnel. Safe to call more than once.
    pub async fn close(&self) {
        let _ = self.connection.close().await;
        if let Some(tunnel) = &self.tunnel {
            tunnel.stop().await;
        }
    }
}

/// Fails unless `tunnel` is running and serves its local port itself. The database password must not be sent to the
/// port otherwise, because any program can take it once the tunnel is gone.
async fn ensure_tunnel(tunnel: &dyn PortForwarder) -> Result<(), DatabaseError> {
    let outcome = if tunnel.is_running() { tunnel.verify().await } else { Err(SshTunnelError::Stopped) };
    match outcome {
        Ok(()) => Ok(()),
        Err(SshTunnelError::Stopped) => Err(DatabaseError::new(ErrorKind::ConnectionFailed, TUNNEL_STOPPED)),
        Err(error) => Err(SessionError::Tunnel(error).into()),
    }
}

/// Tells a connection whether its tunnel still runs, without keeping the tunnel open.
fn route_check(tunnel: &Arc<dyn PortForwarder>) -> RouteCheck {
    let tunnel = Arc::downgrade(tunnel);
    Arc::new(move || tunnel.upgrade().is_some_and(|tunnel| tunnel.is_running()))
}

/// The statement that makes later transactions on a connection read-only or writable.
pub fn session_access_sql(kind: DatabaseKind, read_only: bool) -> String {
    let access = if read_only { "READ ONLY" } else { "READ WRITE" };
    match kind {
        DatabaseKind::MySql => format!("SET SESSION TRANSACTION {access}"),
        DatabaseKind::PostgreSql => format!("SET SESSION CHARACTERISTICS AS TRANSACTION {access}"),
    }
}

/// Makes every later transaction on the connection read-only, so the server refuses writes even if
/// the client-side check misses one.
pub async fn make_read_only(connection: &Connection) -> Result<(), DatabaseError> {
    connection.execute(&session_access_sql(connection.kind(), true)).await.map(|_| ())
}

/// Opens sessions for saved profiles.
#[derive(Clone, Debug)]
pub struct SessionFactory {
    pub ssh_options: SshTunnelOptions,
}

impl SessionFactory {
    pub fn new(ssh_options: SshTunnelOptions) -> Self {
        Self { ssh_options }
    }

    /// The factory the app uses: ssh reads `~/.ssh/config`, and approved host keys go to Juiz's own known_hosts file.
    pub fn standard() -> Self {
        Self::new(SshTunnelOptions::standard(&Self::known_hosts_file()))
    }

    /// Where host keys the user approved in Juiz are kept.
    pub fn known_hosts_file() -> PathBuf {
        application_support_directory().join("known_hosts")
    }

    /// Opens a tunnel when the profile needs one, then connects. Nothing is left running if any step fails.
    /// `ssh_password` is used when the profile's SSH host logs in with a password.
    pub async fn open(&self, profile: &ConnectionProfile, password: Option<String>, ssh_password: Option<String>) -> Result<DatabaseSession, SessionError> {
        let tunnel: Option<Arc<dyn PortForwarder>> = if let Some(ssm) = &profile.ssm {
            Some(Arc::new(SsmTunnel::new(ssm.clone(), profile.host.clone(), profile.port)))
        } else {
            profile
                .ssh
                .as_ref()
                .map(|ssh| Arc::new(SshTunnel::new(ssh.clone(), profile.host.clone(), profile.port, self.ssh_options.clone(), ssh_password)) as Arc<dyn PortForwarder>)
        };
        let tunnel_port = match &tunnel {
            Some(tunnel) => Some(tunnel.start().await?),
            None => None,
        };
        let configuration = profile.connection_configuration(password, tunnel_port);
        let outcome = match &tunnel {
            Some(tunnel) => Connection::connect_through(&configuration, route_check(tunnel)).await,
            None => Connection::connect(&configuration).await,
        };
        let connection = match outcome {
            Ok(connection) => connection,
            Err(error) => {
                if let Some(tunnel) = &tunnel {
                    tunnel.stop().await;
                }
                return Err(error.into());
            }
        };
        if profile.safe_mode == SafeMode::ReadOnly
            && let Err(error) = make_read_only(&connection).await
        {
            let _ = connection.close().await;
            if let Some(tunnel) = &tunnel {
                tunnel.stop().await;
            }
            return Err(error.into());
        }
        Ok(DatabaseSession { profile: profile.clone(), connection, tunnel_port, tunnel })
    }

    /// Connects, reads the server version, and disconnects.
    pub async fn test(&self, profile: &ConnectionProfile, password: Option<String>, ssh_password: Option<String>) -> Result<String, SessionError> {
        let session = self.open(profile, password, ssh_password).await?;
        let version = session.connection().server_version().to_string();
        session.close().await;
        Ok(version)
    }

    /// Fetches the SSH server's host key for the user to confirm.
    pub async fn probe_host_key(&self, profile: &ConnectionProfile) -> Result<HostKeyProbeResult, SshTunnelError> {
        let Some(endpoint) = &profile.ssh else {
            return Err(SshTunnelError::InvalidSetting("this connection does not use SSH".into()));
        };
        host_keys::probe(endpoint, &self.ssh_options).await
    }

    /// Records host keys the user approved, in Juiz's own known_hosts file.
    pub fn trust(&self, host_keys: &HostKeyProbeResult) -> Result<(), SshTunnelError> {
        let Some(file) = self.ssh_options.juiz_known_hosts_file() else {
            return Err(SshTunnelError::InvalidSetting("no known_hosts file is configured".into()));
        };
        host_keys::trust(host_keys, &file).map_err(|error| SshTunnelError::Io(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use juiz_tunnel::ForwarderFuture;

    use super::*;

    struct FakeTunnel {
        running: AtomicBool,
        verification: Result<(), SshTunnelError>,
    }

    impl FakeTunnel {
        fn new(running: bool, verification: Result<(), SshTunnelError>) -> Self {
            Self { running: AtomicBool::new(running), verification }
        }
    }

    impl PortForwarder for FakeTunnel {
        fn start(&self) -> ForwarderFuture<'_, Result<u16, SshTunnelError>> {
            Box::pin(async { Ok(40000) })
        }

        fn stop(&self) -> ForwarderFuture<'_, ()> {
            Box::pin(async { self.running.store(false, Ordering::SeqCst) })
        }

        fn is_running(&self) -> bool {
            self.running.load(Ordering::SeqCst)
        }

        fn verify(&self) -> ForwarderFuture<'_, Result<(), SshTunnelError>> {
            Box::pin(async { self.verification.clone() })
        }
    }

    #[tokio::test]
    async fn refuses_to_connect_unless_the_tunnel_serves_its_port() {
        assert_eq!(ensure_tunnel(&FakeTunnel::new(true, Ok(()))).await, Ok(()));
        assert_eq!(ensure_tunnel(&FakeTunnel::new(false, Ok(()))).await.unwrap_err().message, TUNNEL_STOPPED);
        let stopped = FakeTunnel::new(true, Err(SshTunnelError::Stopped));
        assert_eq!(ensure_tunnel(&stopped).await.unwrap_err().message, TUNNEL_STOPPED);

        let error = ensure_tunnel(&FakeTunnel::new(true, Err(SshTunnelError::ListenerNotOwned { port: 40000 }))).await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::ConnectionFailed);
        assert!(error.message.contains("40000"));
    }

    #[tokio::test]
    async fn route_check_follows_the_tunnel_without_keeping_it_open() {
        let tunnel: Arc<dyn PortForwarder> = Arc::new(FakeTunnel::new(true, Ok(())));
        let check = route_check(&tunnel);
        assert!(check());
        tunnel.stop().await;
        assert!(!check());

        let tunnel: Arc<dyn PortForwarder> = Arc::new(FakeTunnel::new(true, Ok(())));
        let check = route_check(&tunnel);
        drop(tunnel);
        assert!(!check());
    }

    #[test]
    fn writes_session_access_statements_for_each_engine() {
        assert_eq!(session_access_sql(DatabaseKind::MySql, true), "SET SESSION TRANSACTION READ ONLY");
        assert_eq!(session_access_sql(DatabaseKind::PostgreSql, false), "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE");
    }

    #[test]
    fn tunnel_errors_become_connection_failures() {
        let error: DatabaseError = SessionError::Tunnel(SshTunnelError::TimedOut).into();
        assert_eq!(error.kind, ErrorKind::ConnectionFailed);
        assert!(SessionError::Tunnel(SshTunnelError::UnknownHostKey { host: "db".into() }).is_unknown_host_key());
    }
}
