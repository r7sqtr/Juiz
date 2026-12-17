//! The dump file, written on a blocking thread while the dump reads the next rows.

use std::io::{BufWriter, Write};
use std::path::Path;

use juiz_db::Bytes;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::{DumpError, PendingFile, TransferProgress};

/// Small writes are gathered until there is this much to hand to the writing thread.
const CHUNK: usize = 1024 * 1024;
/// How many chunks may wait for the writing thread.
const QUEUE: usize = 16;

pub(super) struct Output {
    file: PendingFile,
    pending: Vec<u8>,
    sender: Option<mpsc::Sender<Bytes>>,
    writer: Option<JoinHandle<std::io::Result<()>>>,
    written: u64,
    progress: TransferProgress,
}

impl Output {
    /// Starts a [`PendingFile`] for `path`, so that a file already there is replaced only by a whole dump.
    pub(super) fn create(path: &Path, progress: TransferProgress) -> Result<Self, DumpError> {
        let file = PendingFile::create(path)?;
        let writable = file.writer()?;
        let (sender, mut receiver) = mpsc::channel::<Bytes>(QUEUE);
        let writer = tokio::task::spawn_blocking(move || {
            let mut file = BufWriter::with_capacity(CHUNK, writable);
            while let Some(chunk) = receiver.blocking_recv() {
                file.write_all(&chunk)?;
            }
            file.flush()
        });
        Ok(Self { file, pending: Vec::with_capacity(CHUNK + 4096), sender: Some(sender), writer: Some(writer), written: 0, progress })
    }

    /// Adds `text` to the file. Call [`Output::flush_if_full`] now and then to hand it on.
    pub(super) fn push(&mut self, text: &[u8]) {
        self.pending.extend_from_slice(text);
    }

    pub(super) fn push_str(&mut self, text: &str) {
        self.push(text.as_bytes());
    }

    /// Hands what has been pushed to the writing thread once there is enough of it.
    pub(super) async fn flush_if_full(&mut self) -> Result<(), DumpError> {
        if self.pending.len() >= CHUNK { self.flush().await } else { Ok(()) }
    }

    /// Adds a large block, such as an INSERT statement or COPY data, without copying it again.
    pub(super) async fn push_owned(&mut self, block: impl Into<Bytes>) -> Result<(), DumpError> {
        self.flush().await?;
        self.send(block.into()).await
    }

    async fn flush(&mut self) -> Result<(), DumpError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let chunk = std::mem::replace(&mut self.pending, Vec::with_capacity(CHUNK + 4096));
        self.send(Bytes::from(chunk)).await
    }

    async fn send(&mut self, chunk: Bytes) -> Result<(), DumpError> {
        if chunk.is_empty() {
            return Ok(());
        }
        let length = chunk.len() as u64;
        let sent = match &self.sender {
            Some(sender) => sender.send(chunk).await.is_ok(),
            None => false,
        };
        if !sent {
            self.sender = None;
            return Err(self.writer_error().await);
        }
        self.written += length;
        self.progress.add_bytes(length);
        Ok(())
    }

    async fn writer_error(&mut self) -> DumpError {
        match self.writer.take() {
            Some(writer) => match writer.await {
                Ok(Err(error)) => DumpError::Io(error.to_string()),
                _ => DumpError::Io("Writing the dump file stopped unexpectedly.".into()),
            },
            None => DumpError::Io("Writing the dump file stopped unexpectedly.".into()),
        }
    }

    /// Writes what is left, puts the file in its place and returns its size. When this fails, the file is removed and
    /// one that was there before stays.
    pub(super) async fn finish(mut self) -> Result<u64, DumpError> {
        if let Err(error) = self.flush().await {
            self.abandon().await;
            return Err(error);
        }
        self.sender = None;
        let stopped = || std::io::Error::other("Writing the dump file stopped unexpectedly.");
        if let Some(writer) = self.writer.take() {
            writer.await.unwrap_or_else(|_| Err(stopped()))?;
        }
        let file = self.file;
        tokio::task::spawn_blocking(move || file.commit()).await.unwrap_or_else(|_| Err(stopped()))?;
        Ok(self.written)
    }

    /// Stops writing and removes the file. One that was there before stays.
    pub(super) async fn abandon(mut self) {
        self.sender = None;
        if let Some(writer) = self.writer.take() {
            let _ = writer.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn temporary_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("juiz-output-{}-{name}", uuid::Uuid::new_v4()))
    }

    #[tokio::test]
    async fn writes_small_and_large_blocks_in_order_to_a_private_file() {
        let path = temporary_path("ok.sql");
        let progress = TransferProgress::new();
        let mut output = Output::create(&path, progress.clone()).unwrap();
        output.push_str("-- head\n");
        output.push_owned(vec![b'x'; 3 * CHUNK]).await.unwrap();
        output.push(b"\n-- tail\n");
        output.flush_if_full().await.unwrap();
        let size = output.finish().await.unwrap();
        let written = std::fs::read(&path).unwrap();
        assert_eq!(size, written.len() as u64);
        assert_eq!(progress.snapshot().bytes, size);
        assert!(written.starts_with(b"-- head\nxxx") && written.ends_with(b"x\n-- tail\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[tokio::test]
    async fn abandoning_removes_the_file() {
        let path = temporary_path("gone.sql");
        let mut output = Output::create(&path, TransferProgress::new()).unwrap();
        output.push_owned(b"partial".to_vec()).await.unwrap();
        output.abandon().await;
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn an_unfinished_dump_keeps_the_file_that_was_there() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("backup.sql");
        std::fs::write(&path, "yesterday").unwrap();
        let mut output = Output::create(&path, TransferProgress::new()).unwrap();
        output.push_owned(b"partial".to_vec()).await.unwrap();
        output.abandon().await;
        assert_eq!(std::fs::read(&path).unwrap(), b"yesterday");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);

        let mut output = Output::create(&path, TransferProgress::new()).unwrap();
        output.push_str("today");
        assert_eq!(output.finish().await.unwrap(), 5);
        assert_eq!(std::fs::read(&path).unwrap(), b"today");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    }
}
