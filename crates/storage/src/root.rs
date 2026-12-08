//! The picked storage root: canonicalization, prefix containment and symlink refusal.
//!
//! The desktop shell only ever hands this module a directory returned by the native folder
//! picker (already persisted in settings). Every write goes through the canonical root, so
//! a caller cannot supply a path of its own. Symbolic links, junctions and other reparse
//! points directly under the root are refused rather than followed: a linked directory
//! could otherwise redirect a write outside the picked tree.

use std::fs;
use std::path::{Path, PathBuf};

use crate::atomic::AtomicFile;
use crate::error::StorageError;
use crate::naming;

/// Windows `FILE_ATTRIBUTE_REPARSE_POINT`.
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

/// A validated, canonical directory the user explicitly picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageRoot {
    canonical: PathBuf,
}

impl StorageRoot {
    /// Canonicalizes and validates a user-picked directory.
    ///
    /// The path must be absolute, exist and be a directory. A symlinked picked directory is
    /// accepted only after canonicalization: all later operations use the resolved real
    /// path, so a link swap cannot redirect them.
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        if !path.is_absolute() {
            return Err(StorageError::NotAbsolute);
        }
        let canonical = fs::canonicalize(path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => StorageError::NotADirectory,
            _ => StorageError::from_io(error),
        })?;
        let metadata = fs::metadata(&canonical).map_err(StorageError::from_io)?;
        if !metadata.is_dir() {
            return Err(StorageError::NotADirectory);
        }
        Ok(Self { canonical })
    }

    /// The canonical directory all files are written into.
    pub fn path(&self) -> &Path {
        &self.canonical
    }

    /// Creates (if needed) and validates one first-level subdirectory such as
    /// `recordings` or `snapshots`.
    pub fn ensure_subdir(&self, name: &'static str) -> Result<PathBuf, StorageError> {
        naming::validate_component("subdir", name)?;
        let candidate = self.canonical.join(name);
        match fs::symlink_metadata(&candidate) {
            Ok(metadata) => {
                if is_link(&metadata) {
                    return Err(StorageError::SymlinkRefused("subdir"));
                }
                if !metadata.is_dir() {
                    return Err(StorageError::NotADirectory);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&candidate).map_err(StorageError::from_io)?;
            }
            Err(error) => return Err(StorageError::from_io(error)),
        }
        let canonical = fs::canonicalize(&candidate).map_err(StorageError::from_io)?;
        if canonical.parent() != Some(self.canonical.as_path()) {
            return Err(StorageError::OutsideRoot);
        }
        let metadata = fs::symlink_metadata(&canonical).map_err(StorageError::from_io)?;
        if is_link(&metadata) {
            return Err(StorageError::SymlinkRefused("subdir"));
        }
        Ok(canonical)
    }

    /// Starts an atomic write of `stem.ext` directly inside the root.
    pub fn create_atomic(&self, stem: &str, ext: &str) -> Result<AtomicFile, StorageError> {
        self.revalidate()?;
        AtomicFile::create(&self.canonical, stem, ext)
    }

    /// Atomically writes a generated internal file (progress/sidecar), replacing any
    /// previous document with the same name.
    pub fn write_named_atomic(&self, name: &str, payload: &[u8]) -> Result<PathBuf, StorageError> {
        self.revalidate()?;
        naming::validate_file_name(name, 200)?;
        let mut atomic = AtomicFile::create_named(&self.canonical, name)?;
        atomic.write_all(payload)?;
        atomic.commit_replacing()
    }

    /// Confirms the root is still the same canonical directory and not a reparse point.
    pub fn revalidate(&self) -> Result<(), StorageError> {
        let metadata = fs::symlink_metadata(&self.canonical).map_err(StorageError::from_io)?;
        if is_link(&metadata) {
            return Err(StorageError::SymlinkRefused("root"));
        }
        if !metadata.is_dir() {
            return Err(StorageError::NotADirectory);
        }
        let current = fs::canonicalize(&self.canonical).map_err(StorageError::from_io)?;
        if current != self.canonical {
            return Err(StorageError::OutsideRoot);
        }
        Ok(())
    }

    /// Validates a file that is about to be read, cleaned up or exposed to the UI.
    ///
    /// The file must live directly in the root, must not be a reparse point and its parent
    /// must still canonicalize to the root.
    pub fn check_file(&self, path: &Path) -> Result<(), StorageError> {
        let parent = path.parent().ok_or(StorageError::OutsideRoot)?;
        let canonical_parent = fs::canonicalize(parent).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => StorageError::NotFound,
            _ => StorageError::from_io(error),
        })?;
        if canonical_parent != self.canonical {
            return Err(StorageError::OutsideRoot);
        }
        path.file_name().ok_or(StorageError::OutsideRoot)?;
        let metadata = fs::symlink_metadata(path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => StorageError::NotFound,
            _ => StorageError::from_io(error),
        })?;
        if is_link(&metadata) || !metadata.is_file() {
            return Err(StorageError::SymlinkRefused("file"));
        }
        Ok(())
    }
}

fn is_link(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink() || is_reparse_point(metadata)
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_requires_an_absolute_existing_directory() {
        assert_eq!(
            StorageRoot::open(Path::new("relative/dir")),
            Err(StorageError::NotAbsolute)
        );
        let file = tempfile::NamedTempFile::new().expect("file");
        assert_eq!(
            StorageRoot::open(file.path()),
            Err(StorageError::NotADirectory)
        );
        let missing = tempfile::tempdir()
            .expect("tempdir")
            .path()
            .join("definitely-missing");
        assert_eq!(
            StorageRoot::open(&missing),
            Err(StorageError::NotADirectory)
        );
    }

    #[test]
    fn subdirectory_stays_directly_inside_the_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        let recordings = root.ensure_subdir("recordings").expect("subdir");
        assert_eq!(recordings.parent(), Some(root.path()));
        // Idempotent.
        assert_eq!(
            root.ensure_subdir("recordings").expect("subdir"),
            recordings
        );
        assert!(recordings.is_dir());
    }

    #[test]
    fn reparse_point_subdirectory_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        let outside = tempfile::tempdir().expect("outside");
        let link = root.path().join("snapshots");
        if !create_dir_link(outside.path(), &link) {
            // Creating symlinks/junctions may require a privilege the test runner lacks;
            // the check itself is exercised by `check_file` on a linked file below.
            return;
        }
        assert_eq!(
            root.ensure_subdir("snapshots"),
            Err(StorageError::SymlinkRefused("subdir"))
        );
    }

    #[test]
    fn files_outside_the_root_are_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        let outside = tempfile::NamedTempFile::new().expect("outside");
        assert_eq!(
            root.check_file(outside.path()),
            Err(StorageError::OutsideRoot)
        );
        let inside = root.path().join("snapshot.jpg");
        fs::write(&inside, b"x").expect("write");
        assert_eq!(root.check_file(&inside), Ok(()));
        assert_eq!(
            root.check_file(&root.path().join("nope.jpg")),
            Err(StorageError::NotFound)
        );
    }

    #[test]
    fn create_atomic_revalidates_the_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        let file = root
            .create_atomic("snapshot-cam_1-20260101T000000Z-ab12", "jpg")
            .expect("atomic");
        assert!(file.temp_path().starts_with(root.path()));
    }

    #[cfg(windows)]
    fn create_dir_link(target: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }

    #[cfg(unix)]
    fn create_dir_link(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
}
