//! Storage failures.
//!
//! Every variant is safe to log and to surface to the UI: it carries a static reason code,
//! never a token, never a full user path and never media bytes. The desktop shell maps
//! [`StorageError::code`] onto its typed IPC errors.

/// A local-storage failure.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// The picked directory is not an absolute path.
    #[error("storage path is not absolute")]
    NotAbsolute,
    /// The picked path does not exist or is not a directory.
    #[error("storage path is not an existing directory")]
    NotADirectory,
    /// A path escaped (or would escape) the picked directory tree.
    #[error("path escapes the picked storage directory")]
    OutsideRoot,
    /// A symbolic link, junction or other reparse point was refused.
    #[error("symbolic link or reparse point refused: {0}")]
    SymlinkRefused(&'static str),
    /// A generated file name was rejected.
    #[error("invalid file name: {0}")]
    InvalidName(&'static str),
    /// The payload would exceed the configured per-file byte limit.
    #[error("file exceeds the configured size limit")]
    FileTooLarge,
    /// The recording would exceed the configured duration limit.
    #[error("recording exceeds the configured duration limit")]
    DurationLimit,
    /// The volume does not have the configured reserve of free space.
    #[error("not enough free disk space")]
    DiskSpaceLow,
    /// The media payload failed structural validation.
    #[error("invalid {0} payload")]
    InvalidMedia(&'static str),
    /// The target file already exists and could not be replaced atomically.
    #[error("target file already exists")]
    AlreadyExists,
    /// The target file does not exist.
    #[error("target file does not exist")]
    NotFound,
    /// The operating system refused the operation.
    #[error("permission denied")]
    PermissionDenied,
    /// A different I/O failure; the message is the OS category, not a path.
    #[error("I/O failure: {0}")]
    Io(#[from] std::io::Error),
    /// The metadata sidecar could not be serialized.
    #[error("metadata serialization failed")]
    Metadata,
    /// The storage policy is internally inconsistent.
    #[error("invalid storage policy: {0}")]
    InvalidPolicy(&'static str),
    /// The writer was already finalized or abandoned.
    #[error("storage writer is closed")]
    Closed,
}

impl PartialEq for StorageError {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (StorageError::Io(left), StorageError::Io(right)) => left.kind() == right.kind(),
            (StorageError::SymlinkRefused(left), StorageError::SymlinkRefused(right)) => {
                left == right
            }
            (StorageError::InvalidName(left), StorageError::InvalidName(right)) => left == right,
            (StorageError::InvalidMedia(left), StorageError::InvalidMedia(right)) => left == right,
            (StorageError::InvalidPolicy(left), StorageError::InvalidPolicy(right)) => {
                left == right
            }
            (left, right) => std::mem::discriminant(left) == std::mem::discriminant(right),
        }
    }
}

impl Eq for StorageError {}

impl StorageError {
    /// Stable machine-readable code (never contains user data).
    pub fn code(&self) -> &'static str {
        match self {
            StorageError::NotAbsolute => "not_absolute",
            StorageError::NotADirectory => "not_directory",
            StorageError::OutsideRoot => "outside_root",
            StorageError::SymlinkRefused(_) => "symlink_refused",
            StorageError::InvalidName(_) => "invalid_name",
            StorageError::FileTooLarge => "file_too_large",
            StorageError::DurationLimit => "duration_limit",
            StorageError::DiskSpaceLow => "disk_space_low",
            StorageError::InvalidMedia(_) => "invalid_media",
            StorageError::AlreadyExists => "already_exists",
            StorageError::NotFound => "not_found",
            StorageError::PermissionDenied => "permission_denied",
            StorageError::Io(_) => "io",
            StorageError::Metadata => "metadata",
            StorageError::InvalidPolicy(_) => "invalid_policy",
            StorageError::Closed => "closed",
        }
    }

    /// True when the caller should stop writing and finalize the file.
    pub fn is_limit(&self) -> bool {
        matches!(
            self,
            StorageError::FileTooLarge | StorageError::DurationLimit | StorageError::DiskSpaceLow
        )
    }

    /// Maps an I/O error onto the typed variants without leaking a path.
    pub(crate) fn from_io(error: std::io::Error) -> Self {
        match error.kind() {
            std::io::ErrorKind::PermissionDenied => StorageError::PermissionDenied,
            std::io::ErrorKind::AlreadyExists => StorageError::AlreadyExists,
            std::io::ErrorKind::NotFound => StorageError::NotFound,
            _ => StorageError::Io(error),
        }
    }
}
