use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tempfile::TempDir;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::process_runner::{OUTPUT_LIMIT, OutputBuffer, collect, exit_code, finish_reader, spawn, terminate};
use crate::{SshTunnelError, local_port};

const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// A child process that serves a local port forward. It counts as ready once 127.0.0.1:`port` is bound.
pub(crate) struct ForwardingProcess {
    running: Mutex<Option<RunningProcess>>,
}

struct RunningProcess {
    child: Child,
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

    /// Launches `command` and waits until it listens on `port`, it exits, or `timeout` passes.
    /// `failure` turns the process's standard error and exit status into the error to return.
    /// A process started earlier is stopped first.
    pub(crate) async fn start(
        &self,
        mut command: Command,
        port: u16,
        timeout: Duration,
        failure: impl FnOnce(String, i32) -> SshTunnelError,
    ) -> Result<(), SshTunnelError> {
        self.stop().await;
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = spawn(&mut command)?;
        let standard_error = Arc::new(OutputBuffer::new(OUTPUT_LIMIT));
        let reader = child.stderr.take().map(|pipe| tokio::spawn(collect(pipe, Arc::clone(&standard_error))));
        *self.lock() = Some(RunningProcess { child, standard_error, reader });

        let deadline = Instant::now() + timeout;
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
                return Ok(());
            }
            if Instant::now() >= deadline {
                self.stop().await;
                return Err(SshTunnelError::TimedOut);
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Terminates the process, escalating to a forced kill if it does not exit promptly.
    pub(crate) async fn stop(&self) {
        let Some(mut process) = self.lock().take() else {
            return;
        };
        if let Some(reader) = process.reader.take() {
            reader.abort();
        }
        if matches!(process.child.try_wait(), Ok(None)) {
            terminate(&mut process.child).await;
        }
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

/// A one-time password handoff to ssh through `SSH_ASKPASS`.
///
/// The password is written to a file readable only by the user, inside a private temporary directory.
/// The helper script prints it once and deletes it, so the password is never placed in an environment
/// variable or a command line. The directory is removed when the handoff is dropped.
pub(crate) struct AskpassHandoff {
    _directory: TempDir,
    script: PathBuf,
    secret: PathBuf,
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
        let body = "#!/bin/sh\ncat \"$JUIZ_ASKPASS_SECRET\" 2>/dev/null\nrm -f \"$JUIZ_ASKPASS_SECRET\"\n";
        write_new_file(&script, body.as_bytes(), 0o700)?;
        Ok(Self { _directory: directory, script, secret })
    }

    /// Points ssh at the helper script.
    pub(crate) fn apply(&self, command: &mut Command) {
        command
            .env("SSH_ASKPASS", &self.script)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("JUIZ_ASKPASS_SECRET", &self.secret);
        if std::env::var_os("DISPLAY").is_none() {
            command.env("DISPLAY", ":0");
        }
    }

    #[cfg(test)]
    pub(crate) fn directory(&self) -> &Path {
        self._directory.path()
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
