//! Snapshots, recordings and the local media layout for **CamDeck Fork**.
//!
//! This crate is the only place in the application that writes media files. It implements
//! the C09 storage requirements:
//!
//! * **Owner-picked directories only** — [`StorageRoot::open`] canonicalizes the directory
//!   returned by the native picker and refuses relative paths; every write goes through
//!   that canonical root, never through a caller-supplied path.
//! * **Symlink-safe** — reparse points/symlinks under the root are refused instead of
//!   followed, and the root is re-validated on each write ([`root`]).
//! * **Atomic writes** — hidden `.part` temporary, fsync, then rename; a failed snapshot
//!   leaves no file, a recording temporary is recovered after a crash ([`atomic`],
//!   [`media::recover_interrupted`]).
//! * **Bounded** — per-file byte caps, a recording duration cap, a free-space reserve and a
//!   retention policy that is **off by default** ([`limits`], [`retention`]).
//! * **Metadata without secrets** — a validated JSON sidecar per file; the type has no
//!   token/account/path fields at all ([`metadata`]).
//!
//! No network I/O lives in this crate: the desktop shell streams engine bytes into a
//! [`media::RecordingWriter`] and passes fetched JPEG bytes to [`media::store_snapshot`].

#![deny(missing_docs)]

pub mod atomic;
pub mod error;
pub mod limits;
pub mod media;
pub mod metadata;
pub mod naming;
pub mod retention;
pub mod root;

pub use atomic::CommittedFile;
pub use error::StorageError;
pub use limits::{FixedProbe, FreeSpaceProbe, MIB, StoragePolicy, SystemProbe};
pub use media::{
    FinalizedRecording, RecordingWriter, RecoveredRecording, StoredSnapshot, fmp4_has_init,
    jpeg_dimensions, jpeg_is_complete, recover_interrupted, store_snapshot,
};
pub use metadata::{
    MediaFormat, MediaKind, MediaMetadata, SCHEMA_VERSION, StopReason, sidecar_path,
};
pub use retention::{PlannedDeletion, RetainedFile, apply_cleanup, list_managed, plan_cleanup};
pub use root::StorageRoot;

/// Current Unix time in milliseconds (0 if the system clock is before the epoch).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
