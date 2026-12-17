use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
use tokio::process::{Child, Command};

use crate::{SshTunnelError, process_runner};

const LSOF_TIMEOUT: Duration = Duration::from_secs(5);

/// The process group a child leads. Processes it starts join the group unless they leave it on purpose.
pub(crate) struct ProcessTree {
    group: Pid,
}

impl ProcessTree {
    /// Makes `command` start in a process group of its own.
    pub(crate) fn prepare(command: &mut Command) {
        command.process_group(0);
    }

    /// The group of a child whose command went through [`ProcessTree::prepare`].
    pub(crate) fn adopt(child: &mut Child) -> io::Result<Self> {
        child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
            .map(|group| Self { group })
            .ok_or_else(|| io::Error::other("the process ended before it could be tracked"))
    }

    /// Asks every process in the group to exit.
    pub(crate) fn request_exit(&self) {
        let _ = kill_process_group(self.group, Signal::TERM);
    }

    /// Ends every process in the group at once.
    pub(crate) fn kill(&self) {
        let _ = kill_process_group(self.group, Signal::KILL);
    }

    /// Whether any process of the group is left.
    pub(crate) fn is_alive(&self) -> bool {
        test_kill_process_group(self.group).is_ok()
    }

    /// Whether a process of the group listens on `127.0.0.1:port`, according to `lsof`.
    pub(crate) async fn owns_listener(&self, port: u16) -> Result<bool, SshTunnelError> {
        let group = self.group.as_raw_pid();
        let arguments = [
            "-nP".to_string(),
            "-w".to_string(),
            "-a".to_string(),
            "-g".to_string(),
            group.to_string(),
            format!("-iTCP@127.0.0.1:{port}"),
            "-sTCP:LISTEN".to_string(),
            "-Fpgn".to_string(),
        ];
        let output = process_runner::run(&lsof(), &arguments, LSOF_TIMEOUT).await?;
        Ok(lists_listener(&output.standard_output, group, port))
    }
}

fn lsof() -> PathBuf {
    let system = Path::new("/usr/sbin/lsof");
    if system.is_file() { system.to_path_buf() } else { PathBuf::from("lsof") }
}

/// Whether `lsof -Fpgn` output lists a socket on `127.0.0.1:port` under a process of `group`. Each process starts
/// with a `p` line followed by its `g` line, and each of its sockets has an `n` line.
pub(crate) fn lists_listener(output: &str, group: i32, port: u16) -> bool {
    let address = format!("127.0.0.1:{port}");
    let mut in_group = false;
    for line in output.lines() {
        if line.starts_with('p') {
            in_group = false;
        } else if let Some(value) = line.strip_prefix('g') {
            in_group = value.parse() == Ok(group);
        } else if let Some(name) = line.strip_prefix('n')
            && in_group
            && name == address
        {
            return true;
        }
    }
    false
}
