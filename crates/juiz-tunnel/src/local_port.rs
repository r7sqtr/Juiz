use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};

use socket2::{Domain, SockAddr, Socket, Type};

use crate::SshTunnelError;
use crate::process_runner::spawn_lock;

/// Asks the kernel for a free TCP port on 127.0.0.1.
pub(crate) fn reserve() -> Result<u16, SshTunnelError> {
    let _guard = spawn_lock();
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None).map_err(|_| SshTunnelError::LocalPortUnavailable)?;
    socket.bind(&loopback_address(0)).map_err(|_| SshTunnelError::LocalPortUnavailable)?;
    socket
        .local_addr()
        .ok()
        .and_then(|address| address.as_socket_ipv4())
        .map(|address| address.port())
        .ok_or(SshTunnelError::LocalPortUnavailable)
}

/// Whether something is already bound to `127.0.0.1:port`, checked by trying to bind it
/// rather than connecting, so the database behind the tunnel never sees a probe connection.
pub(crate) fn is_in_use(port: u16) -> bool {
    let _guard = spawn_lock();
    let Ok(socket) = Socket::new(Domain::IPV4, Type::STREAM, None) else {
        return false;
    };
    match socket.bind(&loopback_address(port)) {
        Ok(()) => false,
        Err(error) => error.kind() == io::ErrorKind::AddrInUse,
    }
}

fn loopback_address(port: u16) -> SockAddr {
    SockAddr::from(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
}
