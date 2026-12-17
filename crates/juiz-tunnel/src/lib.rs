//! Tunnels to databases that are reachable only through an SSH server or an AWS Session Manager relay.
//! The system `ssh` and `aws` commands do the work; this crate builds their arguments, starts them, waits for
//! the local port, and manages the host keys the user trusts.

pub mod aws_command_line;
mod endpoint;
mod error;
mod forwarding;
pub mod host_keys;
mod local_port;
mod process_runner;
mod process_tree;
pub mod ssh_command;
pub mod ssm_command;
mod system_command;
mod tunnel;

pub use endpoint::*;
pub use error::*;
pub use host_keys::HostKeyProbeResult;
pub use tunnel::*;

#[cfg(test)]
mod tests;
