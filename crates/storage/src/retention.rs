//! Retention and cleanup.
//!
//! Cleanup is **off by default** and only ever touches files this crate created (media file
//! plus a schema-valid sidecar). Unmanaged files in the picked directory are never deleted.
//! A cleanup run is planned first ([`plan_cleanup`]) and applied separately
//! ([`apply_cleanup`]) so the desktop shell can show the plan before deleting anything.

use std::fs;
use std::path::PathBuf;

use crate::error::StorageError;
use crate::limits::StoragePolicy;
use crate::metadata::{MediaMetadata, sidecar_path};
use crate::root::StorageRoot;

/// One finalized media file managed by this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedFile {
    /// Media path inside the storage root.
    pub media: PathBuf,
    /// Sidecar path.
    pub sidecar: PathBuf,
    /// File length.
    pub bytes: u64,
    /// Finalization time, Unix milliseconds.
    pub ended_at_ms: u64,
    /// True when the sidecar claims a structurally complete file.
    pub complete: bool,
}

/// One planned deletion with the limit that selected it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedDeletion {
    /// File to delete.
    pub file: RetainedFile,
    /// `age`, `count` or `total`.
    pub reason: &'static str,
}

/// Lists finalized, managed media files (media + valid sidecar) in the root.
///
/// Unmanaged files, reparse points and in-progress `.part` files are ignored.
pub fn list_managed(root: &StorageRoot) -> Result<Vec<RetainedFile>, StorageError> {
    let mut managed = Vec::new();
    let entries = fs::read_dir(root.path()).map_err(StorageError::from_io)?;
    for entry in entries {
        let entry = entry.map_err(StorageError::from_io)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let extension = name.rsplit_once('.').map(|(_, extension)| extension);
        if !matches!(extension, Some("mp4") | Some("jpg")) {
            continue;
        }
        let media = entry.path();
        if root.check_file(&media).is_err() {
            continue;
        }
        let sidecar = sidecar_path(&media);
        let Some(metadata) = MediaMetadata::read(&sidecar) else {
            continue;
        };
        let bytes = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        managed.push(RetainedFile {
            media,
            sidecar,
            bytes,
            ended_at_ms: metadata.ended_at_ms.unwrap_or(metadata.started_at_ms),
            complete: metadata.complete,
        });
    }
    managed.sort_by_key(|file| (file.ended_at_ms, file.media.clone()));
    Ok(managed)
}

/// Plans a cleanup run according to the policy. Returns an empty plan when retention is off.
///
/// Incomplete files are only deleted by the age rule; count/total limits never remove them,
/// so a crash-investigation artifact is not silently discarded by a space-based rule.
pub fn plan_cleanup(
    root: &StorageRoot,
    policy: &StoragePolicy,
    now_ms: u64,
) -> Result<Vec<PlannedDeletion>, StorageError> {
    policy.validate()?;
    if !policy.retention_enabled {
        return Ok(Vec::new());
    }
    let files = list_managed(root)?;
    let mut keep = vec![true; files.len()];
    let mut deletions: Vec<PlannedDeletion> = Vec::new();
    let push = |index: usize,
                reason: &'static str,
                keep: &mut [bool],
                deletions: &mut Vec<PlannedDeletion>| {
        if keep[index] {
            keep[index] = false;
            deletions.push(PlannedDeletion {
                file: files[index].clone(),
                reason,
            });
        }
    };

    if policy.max_age_ms > 0 {
        for (index, file) in files.iter().enumerate() {
            let age = now_ms.saturating_sub(file.ended_at_ms);
            if age > policy.max_age_ms {
                push(index, "age", &mut keep, &mut deletions);
            }
        }
    }

    if policy.max_files > 0 {
        let mut remaining = files
            .iter()
            .enumerate()
            .filter(|(index, file)| keep[*index] && file.complete)
            .count();
        while remaining > policy.max_files {
            let Some(index) = first_kept_complete(&files, &keep) else {
                break;
            };
            push(index, "count", &mut keep, &mut deletions);
            remaining -= 1;
        }
    }

    if policy.max_total_bytes > 0 {
        let mut total: u64 = files
            .iter()
            .enumerate()
            .filter(|(index, file)| keep[*index] && file.complete)
            .map(|(_, file)| file.bytes)
            .sum();
        while total > policy.max_total_bytes {
            let Some(index) = first_kept_complete(&files, &keep) else {
                break;
            };
            total = total.saturating_sub(files[index].bytes);
            push(index, "total", &mut keep, &mut deletions);
        }
    }

    deletions.truncate(policy.cleanup_max_deletes_per_run);
    Ok(deletions)
}

fn first_kept_complete(files: &[RetainedFile], keep: &[bool]) -> Option<usize> {
    keep.iter()
        .enumerate()
        .position(|(index, keep)| *keep && files[index].complete)
}

/// Applies a planned cleanup, deleting each file and its sidecar.
///
/// Returns the number of media files actually removed. Files that disappeared between plan
/// and apply are skipped, not treated as failures.
pub fn apply_cleanup(root: &StorageRoot, plan: &[PlannedDeletion]) -> Result<usize, StorageError> {
    let mut removed = 0usize;
    for deletion in plan {
        match root.check_file(&deletion.file.media) {
            Ok(()) => {}
            Err(StorageError::NotFound) => continue,
            Err(error) => return Err(error),
        }
        match fs::remove_file(&deletion.file.media) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(StorageError::from_io(error)),
        }
        match fs::remove_file(&deletion.file.sidecar) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(StorageError::from_io(error)),
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::{FixedProbe, FreeSpaceProbe};
    use crate::media::{RecordingWriter, store_snapshot};
    use crate::metadata::StopReason;
    use std::path::Path;

    fn probe() -> FixedProbe {
        FixedProbe {
            free: Some(StoragePolicy::default().min_free_bytes * 4),
        }
    }

    fn jpeg() -> Vec<u8> {
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend_from_slice(&[
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x10, 0x00, 0x10, 0x01, 0x01, 0x11, 0x00,
        ]);
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
        jpeg.extend_from_slice(&[0x00; 8]);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        jpeg
    }

    fn snapshot(root: &StorageRoot, policy: &StoragePolicy, now_ms: u64) -> PathBuf {
        store_snapshot(root, policy, &probe(), None, "cam_123", &jpeg(), now_ms)
            .expect("snapshot")
            .file
            .path
    }

    #[test]
    fn retention_is_off_by_default_and_deletes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        let policy = StoragePolicy::default();
        snapshot(&root, &policy, 1_000);
        let plan = plan_cleanup(&root, &policy, 10_000_000).expect("plan");
        assert!(plan.is_empty());
        assert_eq!(list_managed(&root).expect("list").len(), 1);
    }

    #[test]
    fn count_limit_deletes_oldest_files_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        let policy = StoragePolicy::default();
        let paths = [
            snapshot(&root, &policy, 1_000),
            snapshot(&root, &policy, 2_000),
            snapshot(&root, &policy, 3_000),
        ];
        let policy = StoragePolicy {
            retention_enabled: true,
            max_files: 1,
            ..policy
        };
        let plan = plan_cleanup(&root, &policy, 10_000).expect("plan");
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].reason, "count");
        assert_eq!(apply_cleanup(&root, &plan).expect("apply"), 2);
        let remaining = list_managed(&root).expect("list");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].media, paths[2]);
        assert!(!paths[0].exists() && !paths[1].exists());
    }

    #[test]
    fn total_bytes_limit_applies_to_finalized_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        let policy = StoragePolicy::default();
        snapshot(&root, &policy, 1_000);
        snapshot(&root, &policy, 2_000);
        let policy = StoragePolicy {
            retention_enabled: true,
            max_total_bytes: jpeg().len() as u64 + 1,
            ..policy
        };
        let plan = plan_cleanup(&root, &policy, 10_000).expect("plan");
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].reason, "total");
    }

    #[test]
    fn age_limit_handles_old_files_and_keeps_recent_ones() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        let policy = StoragePolicy::default();
        snapshot(&root, &policy, 1_000);
        snapshot(&root, &policy, 9_999_000);
        let policy = StoragePolicy {
            retention_enabled: true,
            max_age_ms: 60_000,
            ..policy
        };
        let plan = plan_cleanup(&root, &policy, 10_000_000).expect("plan");
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].reason, "age");
    }

    #[test]
    fn incomplete_recordings_are_never_selected_by_count_or_total() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        let policy = StoragePolicy::default();
        let probe = crate::limits::FixedProbe {
            free: Some(u64::MAX),
        };
        let mut writer =
            RecordingWriter::start(root.clone(), policy, Box::new(probe), None, "cam_123", 0)
                .expect("start");
        writer.write(b"no-init", 10).expect("write");
        writer
            .finalize(StopReason::EngineCrash, 20)
            .expect("finalize");
        snapshot(&root, &policy, 2_000);
        let policy = StoragePolicy {
            retention_enabled: true,
            max_files: 1,
            ..policy
        };
        let plan = plan_cleanup(&root, &policy, 10_000).expect("plan");
        assert!(plan.is_empty(), "incomplete file must be kept: {plan:?}");
        assert_eq!(list_managed(&root).expect("list").len(), 2);
    }

    #[test]
    fn unmanaged_and_part_files_are_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        fs::write(root.path().join("someone-elses.mp4"), b"x").expect("write");
        fs::write(root.path().join(".recording-x.part"), b"x").expect("write");
        assert!(list_managed(&root).expect("list").is_empty());
    }

    #[test]
    fn apply_tolerates_already_deleted_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        let policy = StoragePolicy::default();
        let path = snapshot(&root, &policy, 1_000);
        let policy = StoragePolicy {
            retention_enabled: true,
            max_files: 1,
            ..policy
        };
        snapshot(&root, &policy, 2_000);
        let plan = plan_cleanup(&root, &policy, 10_000).expect("plan");
        fs::remove_file(&path).expect("external delete");
        assert_eq!(apply_cleanup(&root, &plan).expect("apply"), 0);
    }

    #[test]
    fn free_space_trait_object_still_usable() {
        let _probe: Box<dyn FreeSpaceProbe> = Box::new(probe());
        let _ = Path::new(".");
    }
}
