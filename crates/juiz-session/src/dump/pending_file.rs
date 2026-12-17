//! A file that takes the place of another only once it is complete.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;

/// A new file beside `destination`, under a name nobody can guess and readable only by the user. It replaces
/// `destination` in [`PendingFile::commit`]; dropped before that, it is removed and `destination` stays as it was.
#[derive(Debug)]
pub struct PendingFile {
    file: NamedTempFile,
    destination: PathBuf,
}

impl PendingFile {
    /// Creates the file in the folder of `destination`, which must not be a folder itself.
    pub fn create(destination: &Path) -> io::Result<Self> {
        if destination.is_dir() {
            return Err(io::Error::new(io::ErrorKind::IsADirectory, format!("{} is a folder.", destination.display())));
        }
        let folder = destination.parent().filter(|folder| !folder.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let file = tempfile::Builder::new().prefix(".juiz-").suffix(".partial").rand_bytes(12).tempfile_in(folder)?;
        Ok(Self { file, destination: destination.to_path_buf() })
    }

    /// A handle that writes to the file. Flush what buffers it and drop it before [`PendingFile::commit`].
    pub fn writer(&self) -> io::Result<File> {
        self.file.as_file().try_clone()
    }

    /// Waits until the disk has the file, then puts it in the place of the destination. A symbolic link there is
    /// replaced, not followed. When this fails the file is removed and the destination stays as it was.
    pub fn commit(self) -> io::Result<()> {
        self.file.as_file().sync_all()?;
        self.file.persist(&self.destination)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn entries(folder: &Path) -> Vec<String> {
        std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect()
    }

    #[test]
    fn replaces_the_destination_only_when_committed() {
        let folder = tempfile::tempdir().unwrap();
        let destination = folder.path().join("out.sql");
        std::fs::write(&destination, "old").unwrap();

        let pending = PendingFile::create(&destination).unwrap();
        pending.writer().unwrap().write_all(b"new").unwrap();
        assert_eq!(entries(folder.path()).len(), 2);
        assert_eq!(std::fs::read(&destination).unwrap(), b"old");
        drop(pending);
        assert_eq!(entries(folder.path()), ["out.sql"]);
        assert_eq!(std::fs::read(&destination).unwrap(), b"old");

        let pending = PendingFile::create(&destination).unwrap();
        pending.writer().unwrap().write_all(b"new").unwrap();
        pending.commit().unwrap();
        assert_eq!(entries(folder.path()), ["out.sql"]);
        assert_eq!(std::fs::read(&destination).unwrap(), b"new");
    }

    #[test]
    fn refuses_folders_as_the_destination() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(PendingFile::create(folder.path()).unwrap_err().kind(), io::ErrorKind::IsADirectory);
        assert!(PendingFile::create(&folder.path().join("missing/out.sql")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn keeps_the_file_private_and_leaves_the_target_of_a_link_alone() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let target = folder.path().join("target");
        let destination = folder.path().join("out.sql");
        std::fs::write(&target, "target").unwrap();
        std::os::unix::fs::symlink(&target, &destination).unwrap();

        let pending = PendingFile::create(&destination).unwrap();
        assert_eq!(pending.writer().unwrap().metadata().unwrap().permissions().mode() & 0o777, 0o600);
        pending.commit().unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"target");
        let metadata = std::fs::symlink_metadata(&destination).unwrap();
        assert!(metadata.is_file());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    }
}
