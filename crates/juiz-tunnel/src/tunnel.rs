use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::process::Command;

use crate::forwarding::{AskpassHandoff, ForwardingProcess};
use crate::{SshEndpoint, SshTunnelError, SshTunnelOptions, SsmEndpoint, aws_command_line, local_port, ssh_command, ssm_command, system_command};

const SSM_START_TIMEOUT: Duration = Duration::from_secs(45);

/// A boxed future returned by [`PortForwarder`], so forwarders can be used as trait objects.
pub type ForwarderFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Something that forwards a local port to a database reachable only through it.
pub trait PortForwarder: Send + Sync {
    /// Starts forwarding and returns the local port on 127.0.0.1.
    fn start(&self) -> ForwarderFuture<'_, Result<u16, SshTunnelError>>;
    /// Stops forwarding and closes the local port.
    fn stop(&self) -> ForwarderFuture<'_, ()>;
    /// Whether the forwarding process is still running.
    fn is_running(&self) -> bool;
    /// Checks that forwarding is still running and that its local port is served by the forwarding process rather
    /// than by another program. Call it before sending a password to the port.
    fn verify(&self) -> ForwarderFuture<'_, Result<(), SshTunnelError>>;
}

/// A local port forward through the system ssh client, alive until [`SshTunnel::stop`] is called or the
/// tunnel is dropped.
pub struct SshTunnel {
    endpoint: SshEndpoint,
    target_host: String,
    target_port: u16,
    options: SshTunnelOptions,
    password: Option<String>,
    process: ForwardingProcess,
    local_port: Mutex<Option<u16>>,
    start_gate: tokio::sync::Mutex<()>,
}

impl SshTunnel {
    /// `password` is used when `endpoint.uses_password` is set.
    pub fn new(
        endpoint: SshEndpoint,
        target_host: impl Into<String>,
        target_port: u16,
        options: SshTunnelOptions,
        password: Option<String>,
    ) -> Self {
        Self {
            endpoint,
            target_host: target_host.into(),
            target_port,
            options,
            password,
            process: ForwardingProcess::new(),
            local_port: Mutex::new(None),
            start_gate: tokio::sync::Mutex::new(()),
        }
    }

    pub fn endpoint(&self) -> &SshEndpoint {
        &self.endpoint
    }

    pub fn target_host(&self) -> &str {
        &self.target_host
    }

    pub fn target_port(&self) -> u16 {
        self.target_port
    }

    /// The local port of the running forward, if it was started.
    pub fn local_port(&self) -> Option<u16> {
        *self.local_port.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts ssh and waits until the local port accepts connections. Returns the local port.
    pub async fn start(&self) -> Result<u16, SshTunnelError> {
        let _gate = self.start_gate.lock().await;
        if let Some(port) = self.local_port()
            && self.process.is_running()
        {
            self.process.verify().await?;
            return Ok(port);
        }
        match self.launch().await {
            Err(SshTunnelError::LocalPortUnavailable) => self.launch().await,
            result => result,
        }
    }

    pub fn is_running(&self) -> bool {
        self.process.is_running()
    }

    /// Checks that the tunnel is still running and that its local port is served by the tunnel's own processes.
    pub async fn verify(&self) -> Result<(), SshTunnelError> {
        self.process.verify().await
    }

    pub async fn stop(&self) {
        self.set_local_port(None);
        self.process.stop().await;
    }

    async fn launch(&self) -> Result<u16, SshTunnelError> {
        system_command::check_supported(&self.endpoint, &self.options.executable)?;
        let password = self.password.as_deref().unwrap_or_default();
        if self.endpoint.uses_password && password.is_empty() {
            return Err(SshTunnelError::InvalidSetting("this SSH host uses a password, but none is saved".to_string()));
        }
        let port = local_port::reserve()?;
        let arguments =
            ssh_command::tunnel_arguments(&self.endpoint, port, &self.target_host, self.target_port, &self.options)?;
        let handoff = if self.endpoint.uses_password { Some(AskpassHandoff::new(password)?) } else { None };

        let mut command = Command::new(&self.options.executable);
        command.args(&arguments);
        if let Some(handoff) = &handoff {
            handoff.apply(&mut command);
        }
        let hops = u32::try_from(self.endpoint.jump_hosts.len() + 1).unwrap_or(u32::MAX);
        let timeout = self.options.connect_timeout.saturating_mul(hops) + Duration::from_secs(5);
        let host = self.endpoint.host.clone();
        self.process
            .start(
                command,
                port,
                timeout,
                |id| handoff.as_ref().map_or(Ok(()), |handoff| handoff.allow(id)),
                move |stderr, status| SshTunnelError::classify(&stderr, status, &host),
            )
            .await?;
        drop(handoff);
        self.set_local_port(Some(port));
        Ok(port)
    }

    fn set_local_port(&self, port: Option<u16>) {
        *self.local_port.lock().unwrap_or_else(PoisonError::into_inner) = port;
    }
}

impl PortForwarder for SshTunnel {
    fn start(&self) -> ForwarderFuture<'_, Result<u16, SshTunnelError>> {
        Box::pin(SshTunnel::start(self))
    }

    fn stop(&self) -> ForwarderFuture<'_, ()> {
        Box::pin(SshTunnel::stop(self))
    }

    fn is_running(&self) -> bool {
        SshTunnel::is_running(self)
    }

    fn verify(&self) -> ForwarderFuture<'_, Result<(), SshTunnelError>> {
        Box::pin(SshTunnel::verify(self))
    }
}

/// A local port forward through AWS Systems Manager Session Manager, using the `aws` command line
/// and its Session Manager plugin. Credentials come from the AWS CLI's own configuration.
pub struct SsmTunnel {
    endpoint: SsmEndpoint,
    target_host: String,
    target_port: u16,
    process: ForwardingProcess,
    local_port: Mutex<Option<u16>>,
    start_gate: tokio::sync::Mutex<()>,
}

impl SsmTunnel {
    pub fn new(endpoint: SsmEndpoint, target_host: impl Into<String>, target_port: u16) -> Self {
        Self {
            endpoint,
            target_host: target_host.into(),
            target_port,
            process: ForwardingProcess::new(),
            local_port: Mutex::new(None),
            start_gate: tokio::sync::Mutex::new(()),
        }
    }

    pub fn endpoint(&self) -> &SsmEndpoint {
        &self.endpoint
    }

    pub fn target_host(&self) -> &str {
        &self.target_host
    }

    pub fn target_port(&self) -> u16 {
        self.target_port
    }

    /// The local port of the running forward, if it was started.
    pub fn local_port(&self) -> Option<u16> {
        *self.local_port.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts `aws ssm start-session` and waits until the local port accepts connections. Returns the local port.
    pub async fn start(&self) -> Result<u16, SshTunnelError> {
        let _gate = self.start_gate.lock().await;
        if let Some(port) = self.local_port()
            && self.process.is_running()
        {
            self.process.verify().await?;
            return Ok(port);
        }
        let Some(aws) = aws_command_line::locate() else {
            return Err(SshTunnelError::InvalidSetting(
                "the aws command was not found. Install AWS CLI v2 and the Session Manager plugin.".to_string(),
            ));
        };
        let port = local_port::reserve()?;
        let arguments =
            ssm_command::port_forwarding_arguments(&self.endpoint, &self.target_host, self.target_port, port)?;
        let mut command = Command::new(aws);
        command.args(&arguments).env("PATH", aws_command_line::search_path());
        self.process
            .start(
                command,
                port,
                SSM_START_TIMEOUT,
                |_| Ok(()),
                |stderr, status| SshTunnelError::Exited { status, details: stderr },
            )
            .await?;
        self.set_local_port(Some(port));
        Ok(port)
    }

    pub fn is_running(&self) -> bool {
        self.process.is_running()
    }

    /// Checks that the tunnel is still running and that its local port is served by the tunnel's own processes.
    pub async fn verify(&self) -> Result<(), SshTunnelError> {
        self.process.verify().await
    }

    pub async fn stop(&self) {
        self.set_local_port(None);
        self.process.stop().await;
    }

    fn set_local_port(&self, port: Option<u16>) {
        *self.local_port.lock().unwrap_or_else(PoisonError::into_inner) = port;
    }
}

impl PortForwarder for SsmTunnel {
    fn start(&self) -> ForwarderFuture<'_, Result<u16, SshTunnelError>> {
        Box::pin(SsmTunnel::start(self))
    }

    fn stop(&self) -> ForwarderFuture<'_, ()> {
        Box::pin(SsmTunnel::stop(self))
    }

    fn is_running(&self) -> bool {
        SsmTunnel::is_running(self)
    }

    fn verify(&self) -> ForwarderFuture<'_, Result<(), SshTunnelError>> {
        Box::pin(SsmTunnel::verify(self))
    }
}
