//! Atomic file writes: write a hidden temporary file in the destination directory, fsync
//! it, then rename it into place.
//!
//! A reader never observes a half-written media file: either the final name exists with the
//! complete payload or only the `.part` temporary exists. `Drop` removes an uncommitted
//! temporary, so a failed snapshot never leaves garbage behind; recording temporaries are
//! intentionally kept for crash recovery (see [`crate::media::recover_interrupted`]).

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::StorageError;
use crate::naming;

/// Opens a fresh temporary file that can be proven dead before recovery renames it.
///
/// Windows: the handle denies all sharing, so a concurrent `recover_interrupted` open of
/// the same `.part` fails while the writer is alive (including a writer whose upstream
/// stalled with the file still open). The handle is closed before commit/abandon, which
/// releases the deny-share.
///
/// Unix: an advisory exclusive lock is taken; recovery uses `try_lock` on its own handle
/// and skips the file when the lock is held.
fn open_temp_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_* = 0: no other process may open this `.part` while it is live.
        options.share_mode(0);
    }
    let file = options.open(path)?;
    #[cfg(not(windows))]
    {
        file.try_lock()?;
    }
    Ok(file)
}

/// A committed file: the final path and the exact number of bytes written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedFile {
    /// Final path inside the picked directory.
    pub path: PathBuf,
    /// Bytes written (the file length).
    pub bytes: u64,
}

/// One in-progress atomic write.
#[derive(Debug)]
pub struct AtomicFile {
    dir: PathBuf,
    temp: PathBuf,
    final_path: PathBuf,
    file: Option<File>,
    max_bytes: Option<u64>,
    written: u64,
}

impl AtomicFile {
    /// Creates a temporary file for `stem.ext` in `dir`.
    ///
    /// `dir` must already be a canonical, validated storage directory; callers reach this
    /// constructor through [`crate::root::StorageRoot::create_atomic`], never with a raw
    /// user path.
    pub(crate) fn create(dir: &Path, stem: &str, ext: &str) -> Result<Self, StorageError> {
        naming::validate_file_name(stem, 160)?;
        naming::validate_component("extension", ext)?;
        for _ in 0..32 {
            let token = naming::random_token();
            let temp = dir.join(format!(".{stem}.{token}.part"));
            match open_temp_file(&temp) {
                Ok(file) => {
                    return Ok(Self {
                        dir: dir.to_path_buf(),
                        temp,
                        final_path: dir.join(format!("{stem}.{ext}")),
                        file: Some(file),
                        max_bytes: None,
                        written: 0,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(StorageError::from_io(error)),
            }
        }
        Err(StorageError::AlreadyExists)
    }

    /// Creates a temporary for an exact final file name (used by metadata sidecars).
    pub(crate) fn create_named(dir: &Path, final_name: &str) -> Result<Self, StorageError> {
        naming::validate_file_name(final_name, 200)?;
        for _ in 0..32 {
            let token = naming::random_token();
            let temp = dir.join(format!(".{final_name}.{token}.part"));
            match open_temp_file(&temp) {
                Ok(file) => {
                    return Ok(Self {
                        dir: dir.to_path_buf(),
                        temp,
                        final_path: dir.join(final_name),
                        file: Some(file),
                        max_bytes: None,
                        written: 0,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(StorageError::from_io(error)),
            }
        }
        Err(StorageError::AlreadyExists)
    }

    /// Sets the hard byte limit enforced on every [`AtomicFile::write_all`] call.
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = Some(max_bytes);
        self
    }

    /// Appends one media chunk, enforcing the size limit before touching the disk.
    pub fn write_all(&mut self, data: &[u8]) -> Result<(), StorageError> {
        if let Some(max) = self.max_bytes {
            let next = self.written.saturating_add(data.len() as u64);
            if next > max {
                return Err(StorageError::FileTooLarge);
            }
        }
        let file = self.file.as_mut().ok_or(StorageError::Closed)?;
        file.write_all(data).map_err(StorageError::from_io)?;
        self.written = self.written.saturating_add(data.len() as u64);
        Ok(())
    }

    /// Flushes the payload to stable storage without renaming it.
    pub fn sync(&mut self) -> Result<(), StorageError> {
        let file = self.file.as_mut().ok_or(StorageError::Closed)?;
        file.sync_all().map_err(StorageError::from_io)
    }

    /// Path of the temporary file (used for the in-progress metadata sidecar).
    pub fn temp_path(&self) -> &Path {
        &self.temp
    }

    /// Bytes written so far.
    pub fn bytes_written(&self) -> u64 {
        self.written
    }

    /// Commits the file, replacing an existing target.
    ///
    /// Used only for metadata sidecars (`<media>.json`), where overwriting the previous
    /// document is the intended semantics. Media files always use [`AtomicFile::commit`],
    /// which never replaces an existing file.
    pub(crate) fn commit_replacing(mut self) -> Result<std::path::PathBuf, StorageError> {
        self.sync()?;
        self.file.take();
        std::fs::rename(&self.temp, &self.final_path).map_err(StorageError::from_io)?;
        sync_parent(&self.dir);
        Ok(self.final_path.clone())
    }

    /// Commits the file: flush, close, then rename onto the final name.
    ///
    /// If the final name already exists (same-millisecond collision or a pre-created file),
    /// a fresh random suffix is tried instead of overwriting. Windows rename replaces an
    /// existing target, so the existence check is explicit.
    pub fn commit(mut self) -> Result<CommittedFile, StorageError> {
        self.sync()?;
        self.file.take();
        let stem = self
            .final_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or(StorageError::InvalidName("final"))?
            .to_string();
        let extension = self
            .final_path
            .extension()
            .and_then(|extension| extension.to_str())
            .ok_or(StorageError::InvalidName("extension"))?
            .to_string();
        let mut target = self.final_path.clone();
        for attempt in 0..32 {
            let occupied = fs::symlink_metadata(&target).is_ok();
            if !occupied {
                match fs::rename(&self.temp, &target) {
                    Ok(()) => {
                        sync_parent(&self.dir);
                        return Ok(CommittedFile {
                            path: target,
                            bytes: self.written,
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(StorageError::from_io(error)),
                }
            }
            target = self
                .dir
                .join(format!("{stem}-{}.{extension}", naming::random_token()));
            let _ = attempt;
        }
        Err(StorageError::AlreadyExists)
    }
}

impl Drop for AtomicFile {
    fn drop(&mut self) {
        if self.file.take().is_some() {
            // Uncommitted: remove the temporary. Recording crash recovery renames its own
            // temporary before dropping, so this only fires for abandoned/failed writes.
            let _ = fs::remove_file(&self.temp);
        }
    }
}

/// Best-effort directory fsync so a rename is durable on Unix; Windows has no portable
/// directory handle and the OS journals metadata for the volume.
fn sync_parent(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Streams a file through SHA-256 without loading it into memory.
pub(crate) fn hash_file(path: &Path) -> Result<(String, u64), StorageError> {
    use sha2::{Digest, Sha256};

    let mut file = File::open(path).map_err(StorageError::from_io)?;
    let mut hasher = Sha256::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        use std::io::Read;
        let read = file.read(&mut buffer).map_err(StorageError::from_io)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        bytes += read as u64;
    }
    Ok((hex::encode(hasher.finalize()), bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_leaves_exactly_the_final_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut file =
            AtomicFile::create(dir.path(), "snapshot-cam_1-20260101T000000Z-ab12", "jpg")
                .expect("create");
        file.write_all(b"hello").expect("write");
        let committed = file.commit().expect("commit");
        assert_eq!(committed.bytes, 5);
        assert_eq!(fs::read(&committed.path).expect("read"), b"hello");
        let names: Vec<String> = fs::read_dir(dir.path())
            .expect("read_dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names.len(), 1, "no temporary left behind: {names:?}");
        assert!(!names[0].contains(".part"));
    }

    #[test]
    fn uncommitted_drop_removes_the_temporary() {
        let dir = tempfile::tempdir().expect("tempdir");
        {
            let mut file =
                AtomicFile::create(dir.path(), "snapshot-cam_1-20260101T000000Z-ab12", "jpg")
                    .expect("create");
            file.write_all(b"partial").expect("write");
        }
        let entries: Vec<_> = fs::read_dir(dir.path())
            .expect("read_dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert!(
            entries.is_empty(),
            "temporary must be cleaned up: {entries:?}"
        );
    }

    #[test]
    fn size_limit_is_enforced_before_the_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut file =
            AtomicFile::create(dir.path(), "recording-cam_1-20260101T000000Z-ab12", "mp4")
                .expect("create")
                .with_max_bytes(8);
        file.write_all(b"1234").expect("first chunk");
        assert_eq!(file.write_all(b"56789"), Err(StorageError::FileTooLarge));
        // The rejected chunk must not have been written.
        assert_eq!(file.bytes_written(), 4);
    }

    #[test]
    fn collision_gets_a_suffixed_name_instead_of_overwriting() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stem = "snapshot-cam_1-20260101T000000Z-ab12";
        fs::write(dir.path().join(format!("{stem}.jpg")), b"existing").expect("seed");
        let mut file = AtomicFile::create(dir.path(), stem, "jpg").expect("create");
        file.write_all(b"new").expect("write");
        let committed = file.commit().expect("commit");
        assert_ne!(
            committed.path.file_name().and_then(|name| name.to_str()),
            Some("snapshot-cam_1-20260101T000000Z-ab12.jpg")
        );
        assert_eq!(
            fs::read(dir.path().join(format!("{stem}.jpg"))).expect("existing"),
            b"existing",
            "an existing file must never be overwritten"
        );
        assert_eq!(fs::read(&committed.path).expect("new"), b"new");
    }

    #[test]
    fn empty_commit_produces_an_empty_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = AtomicFile::create(dir.path(), "recording-cam_1-20260101T000000Z-ab12", "mp4")
            .expect("create");
        let committed = file.commit().expect("commit");
        assert_eq!(committed.bytes, 0);
        assert_eq!(fs::metadata(&committed.path).expect("meta").len(), 0);
    }
}
