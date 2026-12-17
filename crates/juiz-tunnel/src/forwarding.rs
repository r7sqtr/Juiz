use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tempfile::TempDir;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::process_runner::{ManagedChild, OUTPUT_LIMIT, OutputBuffer, collect, exit_code, finish_reader, spawn};
use crate::process_tree::ProcessTree;
use crate::{SshTunnelError, local_port};

const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// How long a bound port may stay unconfirmed. ssh needs a moment to notice that another program took its port and
/// exit, which is reported as such and can be retried on another port.
const OWNERSHIP_GRACE: Duration = Duration::from_secs(2);
/// How many times [`ForwardingProcess::verify`] asks who owns the port before it gives up.
const VERIFY_ATTEMPTS: u32 = 3;

/// A child process that serves a local port forward. It counts as ready once it, or a process it started, listens on
/// 127.0.0.1:`port`.
pub(crate) struct ForwardingProcess {
    running: Mutex<Option<RunningProcess>>,
}

struct RunningProcess {
    child: ManagedChild,
    port: u16,
    standard_error: Arc<OutputBuffer>,
    reader: Option<JoinHandle<()>>,
}

enum Progress {
    Running,
    Exited(ExitStatus),
    Gone,
    Failed(io::Error),
}

impl ForwardingProcess {
    pub(crate) fn new() -> Self {
        Self { running: Mutex::new(None) }
    }

    pub(crate) fn is_running(&self) -> bool {
        self.lock().as_mut().is_some_and(|running| matches!(running.child.try_wait(), Ok(None)))
    }

    /// Checks that the process is still running and that the port it was started for is still served by it, rather
    /// than by another program that would receive the database password.
    pub(crate) async fn verify(&self) -> Result<(), SshTunnelError> {
        let mut attempts = 0;
        loop {
            let Some((tree, port)) = self.serving() else {
                return Err(SshTunnelError::Stopped);
            };
            if tree.owns_listener(port).await.unwrap_or(false) {
                return Ok(());
            }
            attempts += 1;
            if attempts >= VERIFY_ATTEMPTS {
                return Err(SshTunnelError::ListenerNotOwned { port });
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Launches `command` and waits until it listens on `port`, it exits, or `timeout` passes.
    /// `launched` receives the process id right after the launch; an error from it stops the process.
    /// `failure` turns the process's standard error and exit status into the error to return.
    /// A process started earlier is stopped first.
    pub(crate) async fn start(
        &self,
        mut command: Command,
        port: u16,
        timeout: Duration,
        launched: impl FnOnce(u32) -> io::Result<()>,
        failure: impl FnOnce(String, i32) -> SshTunnelError,
    ) -> Result<(), SshTunnelError> {
        self.stop().await;
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = spawn(&mut command)?;
        if let Some(id) = child.id()
            && let Err(error) = launched(id)
        {
            child.terminate().await;
            return Err(error.into());
        }
        let standard_error = Arc::new(OutputBuffer::new(OUTPUT_LIMIT));
        let reader = child.take_stderr().map(|pipe| tokio::spawn(collect(pipe, Arc::clone(&standard_error))));
        *self.lock() = Some(RunningProcess { child, port, standard_error, reader });

        let deadline = Instant::now() + timeout;
        let mut unconfirmed_since: Option<Instant> = None;
        loop {
            match self.progress() {
                Progress::Running => {}
                Progress::Exited(status) => {
                    let finished = self.lock().take();
                    let details = match finished {
                        Some(mut process) => {
                            if let Some(reader) = process.reader.take() {
                                finish_reader(reader).await;
                            }
                            process.standard_error.text()
                        }
                        None => String::new(),
                    };
                    return Err(failure(details, exit_code(status)));
                }
                Progress::Gone => return Err(SshTunnelError::Stopped),
                Progress::Failed(error) => {
                    self.stop().await;
                    return Err(error.into());
                }
            }
            if local_port::is_in_use(port) {
                if let Some((tree, _)) = self.serving()
                    && tree.owns_listener(port).await.unwrap_or(false)
                {
                    return Ok(());
                }
                if unconfirmed_since.get_or_insert_with(Instant::now).elapsed() >= OWNERSHIP_GRACE {
                    self.stop().await;
                    return Err(SshTunnelError::ListenerNotOwned { port });
                }
            } else {
                unconfirmed_since = None;
            }
            if Instant::now() >= deadline {
                self.stop().await;
                return Err(SshTunnelError::TimedOut);
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Terminates the process and everything it started, escalating to a forced kill if they do not exit promptly.
    pub(crate) async fn stop(&self) {
        let Some(mut process) = self.lock().take() else {
            return;
        };
        if let Some(reader) = process.reader.take() {
            reader.abort();
        }
        if matches!(process.child.try_wait(), Ok(None)) {
            process.child.terminate().await;
        }
    }

    /// The running process with everything it started, and the port it was started for.
    fn serving(&self) -> Option<(Arc<ProcessTree>, u16)> {
        let mut running = self.lock();
        let process = running.as_mut()?;
        matches!(process.child.try_wait(), Ok(None)).then(|| (process.child.tree(), process.port))
    }

    fn progress(&self) -> Progress {
        match self.lock().as_mut() {
            None => Progress::Gone,
            Some(process) => match process.child.try_wait() {
                Ok(None) => Progress::Running,
                Ok(Some(status)) => Progress::Exited(status),
                Err(error) => Progress::Failed(error),
            },
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<RunningProcess>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Prints the password only for the ssh process Juiz started. `PPID` is the process that asks, and another ssh that
/// inherited the environment, such as one `ProxyJump` starts for a jump host, has a different id. The id is written
/// right after ssh is launched, so the script waits for it for a few seconds.
const ASKPASS_SCRIPT: &str = r#"#!/bin/sh
attempts=0
while [ ! -f "$JUIZ_ASKPASS_PID" ] && [ "$attempts" -lt 50 ]; do
  sleep 0.1
  attempts=$((attempts + 1))
done
expected=$(cat "$JUIZ_ASKPASS_PID" 2>/dev/null) || exit 1
[ -n "$expected" ] && [ "$expected" = "$PPID" ] || exit 1
cat "$JUIZ_ASKPASS_SECRET" 2>/dev/null || exit 1
rm -f "$JUIZ_ASKPASS_SECRET"
"#;

/// A one-time password handoff to ssh through `SSH_ASKPASS`.
///
/// The password is written to a file readable only by the user, inside a private temporary directory.
/// The helper script prints it once, only to the process named in [`AskpassHandoff::allow`], and deletes it, so the
/// password is never placed in an environment variable or a command line. The directory is removed when the handoff
/// is dropped.
pub(crate) struct AskpassHandoff {
    directory: TempDir,
    script: PathBuf,
    secret: PathBuf,
    process_id: PathBuf,
}

impl AskpassHandoff {
    pub(crate) fn new(password: &str) -> io::Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("juiz-askpass-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir()?;
        let secret = directory.path().join("secret");
        write_new_file(&secret, password.as_bytes(), 0o600)?;
        let script = directory.path().join("askpass");
        write_new_file(&script, ASKPASS_SCRIPT.as_bytes(), 0o700)?;
        let process_id = directory.path().join("pid");
        Ok(Self { directory, script, secret, process_id })
    }

    /// Lets the helper script answer the process with this id. The file appears with its contents complete.
    pub(crate) fn allow(&self, process_id: u32) -> io::Result<()> {
        let draft = self.directory.path().join("pid.new");
        write_new_file(&draft, process_id.to_string().as_bytes(), 0o600)?;
        fs::rename(draft, &self.process_id)
    }

    /// Points ssh at the helper script.
    pub(crate) fn apply(&self, command: &mut Command) {
        command
            .env("SSH_ASKPASS", &self.script)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("JUIZ_ASKPASS_SECRET", &self.secret)
            .env("JUIZ_ASKPASS_PID", &self.process_id);
        if std::env::var_os("DISPLAY").is_none() {
            command.env("DISPLAY", ":0");
        }
    }

    #[cfg(test)]
    pub(crate) fn directory(&self) -> &Path {
        self.directory.path()
    }
}

fn write_new_file(path: &Path, contents: &[u8], mode: u32) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    options.open(path)?.write_all(contents)
}
