//! Storage limits and the free-space probe.
//!
//! The policy is deliberately conservative: recordings are capped per file and by
//! duration, snapshots have their own small cap, and writing stops before the volume is
//! exhausted (a reserve is kept for the OS and the rest of the app). Retention/cleanup is
//! **off by default** and only runs when the owner enables it — deleting user media is
//! never implicit.

use std::path::Path;

use crate::error::StorageError;

/// One mebibyte.
pub const MIB: u64 = 1024 * 1024;

/// Byte, duration and cleanup limits for one storage root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoragePolicy {
    /// Hard cap for one recording file (default 4 GiB).
    pub max_recording_bytes: u64,
    /// Hard cap for one recording's wall-clock duration (default 6 h).
    pub max_recording_duration_ms: u64,
    /// Hard cap for one snapshot file (default 32 MiB).
    pub max_snapshot_bytes: u64,
    /// Free space that must remain on the volume (default 512 MiB).
    pub min_free_bytes: u64,
    /// Retention/cleanup is off unless the owner turns it on.
    pub retention_enabled: bool,
    /// Maximum number of finalized files kept; `0` = unlimited (only when enabled).
    pub max_files: usize,
    /// Maximum total bytes of finalized files kept; `0` = unlimited (only when enabled).
    pub max_total_bytes: u64,
    /// Maximum age of a finalized file; `0` = unlimited (only when enabled).
    pub max_age_ms: u64,
    /// Upper bound on deletions performed by one cleanup run.
    pub cleanup_max_deletes_per_run: usize,
}

impl Default for StoragePolicy {
    fn default() -> Self {
        Self {
            max_recording_bytes: 4 * 1024 * MIB,
            max_recording_duration_ms: 6 * 60 * 60 * 1000,
            max_snapshot_bytes: 32 * MIB,
            min_free_bytes: 512 * MIB,
            retention_enabled: false,
            max_files: 0,
            max_total_bytes: 0,
            max_age_ms: 0,
            cleanup_max_deletes_per_run: 32,
        }
    }
}

impl StoragePolicy {
    /// Rejects a policy whose numbers cannot be satisfied.
    pub fn validate(&self) -> Result<(), StorageError> {
        if self.max_recording_bytes < 1024 {
            return Err(StorageError::InvalidPolicy("max_recording_bytes"));
        }
        if self.max_recording_duration_ms == 0 {
            return Err(StorageError::InvalidPolicy("max_recording_duration_ms"));
        }
        if self.max_snapshot_bytes < 1024 {
            return Err(StorageError::InvalidPolicy("max_snapshot_bytes"));
        }
        if self.max_snapshot_bytes > 256 * MIB {
            return Err(StorageError::InvalidPolicy("max_snapshot_bytes"));
        }
        if self.cleanup_max_deletes_per_run == 0 {
            return Err(StorageError::InvalidPolicy("cleanup_max_deletes_per_run"));
        }
        if self.retention_enabled
            && self.max_files == 0
            && self.max_total_bytes == 0
            && self.max_age_ms == 0
        {
            return Err(StorageError::InvalidPolicy("retention_without_limits"));
        }
        Ok(())
    }
}

/// Reports available bytes for the volume holding a path.
pub trait FreeSpaceProbe: Send + Sync {
    /// Free bytes available to the current user, or `None` when the platform cannot say.
    fn free_bytes(&self, path: &Path) -> Option<u64>;
}

/// Real volume probe.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemProbe;

impl FreeSpaceProbe for SystemProbe {
    fn free_bytes(&self, path: &Path) -> Option<u64> {
        system_free_bytes(path)
    }
}

/// Deterministic probe used by tests and failure-path evidence.
#[derive(Debug, Clone, Copy)]
pub struct FixedProbe {
    /// Value returned for every query; `None` simulates an unsupported platform.
    pub free: Option<u64>,
}

impl FreeSpaceProbe for FixedProbe {
    fn free_bytes(&self, _path: &Path) -> Option<u64> {
        self.free
    }
}

/// Fails closed when the probe reports less than the configured reserve.
pub fn check_free_space(
    probe: &dyn FreeSpaceProbe,
    path: &Path,
    policy: &StoragePolicy,
) -> Result<(), StorageError> {
    match probe.free_bytes(path) {
        Some(free) if free < policy.min_free_bytes => Err(StorageError::DiskSpaceLow),
        _ => Ok(()),
    }
}

#[cfg(windows)]
fn system_free_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_bytes_available: *mut u64,
            total_bytes: *mut u64,
            total_free_bytes: *mut u64,
        ) -> i32;
    }

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut available = 0u64;
    let mut total = 0u64;
    let mut free = 0u64;
    // SAFETY: `wide` is a NUL-terminated UTF-16 path and all three out-pointers are valid
    // for the duration of the call.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
    if ok != 0 { Some(available) } else { None }
}

#[cfg(not(windows))]
fn system_free_bytes(_path: &Path) -> Option<u64> {
    // The shipping target is Windows; other hosts report "unknown" and the caller keeps
    // its byte/duration caps as the only guard rather than guessing.
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_is_bounded_and_retention_is_off() {
        let policy = StoragePolicy::default();
        policy.validate().expect("default policy");
        assert!(!policy.retention_enabled);
        assert_eq!(policy.min_free_bytes, 512 * MIB);
        assert!(policy.max_recording_bytes >= 1024 * MIB);
    }

    #[test]
    fn invalid_policies_are_rejected() {
        let policy = StoragePolicy {
            max_recording_bytes: 0,
            ..StoragePolicy::default()
        };
        assert_eq!(
            policy.validate(),
            Err(StorageError::InvalidPolicy("max_recording_bytes"))
        );
        let policy = StoragePolicy {
            max_recording_duration_ms: 0,
            ..StoragePolicy::default()
        };
        assert!(policy.validate().is_err());
        let policy = StoragePolicy {
            retention_enabled: true,
            ..StoragePolicy::default()
        };
        assert_eq!(
            policy.validate(),
            Err(StorageError::InvalidPolicy("retention_without_limits"))
        );
        let policy = StoragePolicy {
            retention_enabled: true,
            max_files: 10,
            ..StoragePolicy::default()
        };
        policy.validate().expect("bounded retention");
    }

    #[test]
    fn fixed_probe_drives_the_disk_space_gate() {
        let policy = StoragePolicy::default();
        let dir = tempfile::tempdir().expect("tempdir");
        let low = FixedProbe {
            free: Some(policy.min_free_bytes - 1),
        };
        assert_eq!(
            check_free_space(&low, dir.path(), &policy),
            Err(StorageError::DiskSpaceLow)
        );
        let ok = FixedProbe {
            free: Some(policy.min_free_bytes),
        };
        assert_eq!(check_free_space(&ok, dir.path(), &policy), Ok(()));
        let unknown = FixedProbe { free: None };
        assert_eq!(check_free_space(&unknown, dir.path(), &policy), Ok(()));
    }

    #[cfg(windows)]
    #[test]
    fn system_probe_reports_positive_free_space() {
        let dir = tempfile::tempdir().expect("tempdir");
        let free = SystemProbe.free_bytes(dir.path()).expect("free space");
        assert!(free > 0);
    }
}
