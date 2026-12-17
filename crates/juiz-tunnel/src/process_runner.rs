use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use crate::SshTunnelError;

pub(crate) const OUTPUT_LIMIT: usize = 16_384;
const TERMINATION_GRACE: Duration = Duration::from_secs(2);
const READER_GRACE: Duration = Duration::from_secs(2);

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Held while a port probe socket is open and while a child process is spawned. Sockets get their
/// close-on-exec flag only after they are created on macOS, so a child spawned in between would inherit the
/// socket and keep its port bound for as long as the child lives.
pub(crate) fn spawn_lock() -> MutexGuard<'static, ()> {
    SPAWN_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Spawns `command` while no port probe socket is open.
/// On Windows the child gets no console window, which a console program started from a GUI app would open.
pub(crate) fn spawn(command: &mut Command) -> io::Result<Child> {
    #[cfg(target_os = "windows")]
    command.creation_flags(CREATE_NO_WINDOW);
    let _guard = spawn_lock();
    command.spawn()
}

/// Collects a child process's output up to a size limit, keeping the most recent bytes.
pub(crate) struct OutputBuffer {
    limit: usize,
    storage: Mutex<Vec<u8>>,
}

impl OutputBuffer {
    pub(crate) fn new(limit: usize) -> Self {
        Self { limit, storage: Mutex::new(Vec::new()) }
    }

    pub(crate) fn append(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut buffer = self.storage.lock().unwrap_or_else(PoisonError::into_inner);
        buffer.extend_from_slice(data);
        if buffer.len() > self.limit {
            let excess = buffer.len() - self.limit;
            buffer.drain(..excess);
        }
    }

    /// The collected output as UTF-8 (invalid bytes replaced), without surrounding whitespace.
    pub(crate) fn text(&self) -> String {
        let buffer = self.storage.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&buffer).trim().to_string()
    }
}

/// What a finished command printed and how it exited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcessOutput {
    /// The exit code, or the signal number when the command was killed by a signal.
    pub status: i32,
    pub standard_output: String,
    pub standard_error: String,
}

/// Runs a short-lived command and waits for it, terminating it if it outlives `timeout`.
pub(crate) async fn run<S: AsRef<OsStr>>(
    executable: &Path,
    arguments: &[S],
    timeout: Duration,
) -> Result<ProcessOutput, SshTunnelError> {
    let mut command = Command::new(executable);
    command.args(arguments).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = spawn(&mut command)?;
    let standard_output = Arc::new(OutputBuffer::new(OUTPUT_LIMIT));
    let standard_error = Arc::new(OutputBuffer::new(OUTPUT_LIMIT));
    let readers = [
        child.stdout.take().map(|pipe| tokio::spawn(collect(pipe, Arc::clone(&standard_output)))),
        child.stderr.take().map(|pipe| tokio::spawn(collect(pipe, Arc::clone(&standard_error)))),
    ];
    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => status?,
        Err(_) => {
            terminate(&mut child).await;
            child.wait().await?
        }
    };
    for reader in readers.into_iter().flatten() {
        finish_reader(reader).await;
    }
    Ok(ProcessOutput {
        status: exit_code(status),
        standard_output: standard_output.text(),
        standard_error: standard_error.text(),
    })
}

/// Copies everything `pipe` delivers into `buffer` until it closes.
pub(crate) async fn collect(mut pipe: impl AsyncRead + Unpin, buffer: Arc<OutputBuffer>) {
    let mut chunk = [0_u8; 4096];
    while let Ok(count) = pipe.read(&mut chunk).await {
        if count == 0 {
            break;
        }
        buffer.append(&chunk[..count]);
    }
}

/// Waits briefly for a reader to drain its pipe; a pipe held open by a grandchild must not block the caller.
pub(crate) async fn finish_reader(mut reader: JoinHandle<()>) {
    if tokio::time::timeout(READER_GRACE, &mut reader).await.is_err() {
        reader.abort();
    }
}

/// Asks the process to exit, escalating to a forced kill if it does not exit promptly.
pub(crate) async fn terminate(child: &mut Child) {
    send_terminate(child);
    if tokio::time::timeout(TERMINATION_GRACE, child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
}

#[cfg(unix)]
fn send_terminate(child: &mut Child) {
    use rustix::process::{Pid, Signal, kill_process};
    if let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok()).and_then(Pid::from_raw) {
        let _ = kill_process(pid, Signal::TERM);
    }
}

#[cfg(not(unix))]
fn send_terminate(child: &mut Child) {
    let _ = child.start_kill();
}

/// The exit code, or the signal number when the process was killed by a signal.
pub(crate) fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.code().or_else(|| status.signal()).unwrap_or(-1)
    }
    #[cfg(not(unix))]
    {
        status.code().unwrap_or(-1)
    }
}
