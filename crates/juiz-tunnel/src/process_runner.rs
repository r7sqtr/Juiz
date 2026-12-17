use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::SshTunnelError;
use crate::process_tree::ProcessTree;

pub(crate) const OUTPUT_LIMIT: usize = 16_384;
const TERMINATION_GRACE: Duration = Duration::from_secs(2);
const READER_GRACE: Duration = Duration::from_secs(2);
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(20);

static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Held while a port probe socket is open and while a child process is spawned. Sockets get their
/// close-on-exec flag only after they are created on macOS, so a child spawned in between would inherit the
/// socket and keep its port bound for as long as the child lives.
pub(crate) fn spawn_lock() -> MutexGuard<'static, ()> {
    SPAWN_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Spawns `command` while no port probe socket is open, at the head of a [`ProcessTree`] of its own.
/// `command` must have `kill_on_drop` set.
pub(crate) fn spawn(command: &mut Command) -> io::Result<ManagedChild> {
    ProcessTree::prepare(command);
    let mut child = {
        let _guard = spawn_lock();
        command.spawn()?
    };
    let tree = Arc::new(ProcessTree::adopt(&mut child)?);
    Ok(ManagedChild { child, tree, ended: false })
}

/// A child process and everything it started. Whatever is left of them ends when the child exits or this is dropped.
pub(crate) struct ManagedChild {
    child: Child,
    tree: Arc<ProcessTree>,
    ended: bool,
}

impl ManagedChild {
    /// The child's process id, or `None` once it has exited.
    pub(crate) fn id(&self) -> Option<u32> {
        self.child.id()
    }

    pub(crate) fn tree(&self) -> Arc<ProcessTree> {
        Arc::clone(&self.tree)
    }

    pub(crate) fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub(crate) fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.end_tree();
        }
        Ok(status)
    }

    pub(crate) async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait().await?;
        self.end_tree();
        Ok(status)
    }

    /// Asks the child and everything it started to exit, escalating to a forced kill for those that do not exit
    /// promptly.
    pub(crate) async fn terminate(&mut self) {
        if self.ended {
            return;
        }
        self.tree.request_exit();
        let deadline = Instant::now() + TERMINATION_GRACE;
        let _ = tokio::time::timeout_at(deadline, self.child.wait()).await;
        while self.tree.is_alive() && Instant::now() < deadline {
            tokio::time::sleep(EXIT_POLL_INTERVAL).await;
        }
        self.end_tree();
        let _ = self.child.wait().await;
    }

    fn end_tree(&mut self) {
        if !self.ended {
            self.ended = true;
            self.tree.kill();
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        self.end_tree();
    }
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
        child.take_stdout().map(|pipe| tokio::spawn(collect(pipe, Arc::clone(&standard_output)))),
        child.take_stderr().map(|pipe| tokio::spawn(collect(pipe, Arc::clone(&standard_error)))),
    ];
    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => status?,
        Err(_) => {
            child.terminate().await;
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
