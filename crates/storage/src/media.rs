//! Media validation, snapshot storage and the recording writer.
//!
//! * Snapshots are one validated JPEG, written atomically with a sidecar.
//! * Recordings stream fMP4 bytes from the engine's `/api/stream.mp4` consumer into a
//!   `.part` file, enforce byte/duration/disk limits, and finalize with a typed stop reason.
//!   A clean stop is only reported when the payload actually starts with an fMP4 init
//!   segment (`ftyp` + `moov`); anything else is finalized as incomplete, never silently.
//! * [`recover_interrupted`] handles a previous process that died mid-recording: the
//!   `.part` file is renamed to a final `-incomplete.mp4` and its sidecar records
//!   [`StopReason::Interrupted`].

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::atomic::{AtomicFile, CommittedFile, hash_file};
use crate::error::StorageError;
use crate::limits::{FreeSpaceProbe, StoragePolicy, check_free_space};
use crate::metadata::{MediaFormat, MediaKind, MediaMetadata, SCHEMA_VERSION, StopReason};
use crate::naming;
use crate::root::StorageRoot;

/// How many leading bytes are inspected to recognize an fMP4 init segment.
const FMP4_INIT_SCAN_BYTES: usize = 256 * 1024;
/// How many leading bytes are inspected to read JPEG headers.
const JPEG_HEADER_SCAN_BYTES: usize = 1024 * 1024;
/// How often (in bytes) the free-space reserve is re-checked while recording.
const DISK_CHECK_INTERVAL_BYTES: u64 = 1024 * 1024;

/// A stored snapshot plus its sidecar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSnapshot {
    /// The committed JPEG.
    pub file: CommittedFile,
    /// Validated sidecar document.
    pub metadata: MediaMetadata,
    /// Sidecar path on disk.
    pub metadata_path: PathBuf,
    /// JPEG width.
    pub width: u32,
    /// JPEG height.
    pub height: u32,
}

/// A finalized recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizedRecording {
    /// The committed MP4 (possibly structurally incomplete when `metadata.complete` is false).
    pub file: CommittedFile,
    /// Validated sidecar document.
    pub metadata: MediaMetadata,
    /// Sidecar path on disk.
    pub metadata_path: PathBuf,
}

/// A recording recovered from a previous process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredRecording {
    /// Final path of the recovered file.
    pub file: PathBuf,
    /// Sidecar path.
    pub metadata_path: PathBuf,
    /// Bytes recovered.
    pub bytes: u64,
}

/// Returns `(width, height)` from the first JPEG SOF marker.
///
/// Supports the baseline/progressive/lossless SOF markers a camera or ffmpeg can emit.
/// Returns `None` when the payload is not a JPEG or has no readable frame header.
pub fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if !jpeg_is_complete(bytes) {
        return None;
    }
    let scan = &bytes[..bytes.len().min(JPEG_HEADER_SCAN_BYTES)];
    let mut index = 2usize;
    while index + 4 <= scan.len() {
        if scan[index] != 0xFF {
            return None;
        }
        let marker = scan[index + 1];
        // Standalone markers without a length field.
        if matches!(marker, 0xD8 | 0xD9 | 0x01 | 0xD0..=0xD7) {
            index += 2;
            continue;
        }
        if index + 4 > scan.len() {
            return None;
        }
        let length = usize::from(u16::from_be_bytes([scan[index + 2], scan[index + 3]]));
        if length < 2 || index + 2 + length > scan.len() {
            return None;
        }
        if is_sof_marker(marker) {
            if length < 7 {
                return None;
            }
            let height = usize::from(u16::from_be_bytes([scan[index + 5], scan[index + 6]]));
            let width = usize::from(u16::from_be_bytes([scan[index + 7], scan[index + 8]]));
            if width == 0 || height == 0 {
                return None;
            }
            return Some((width as u32, height as u32));
        }
        if marker == 0xDA {
            // Start of scan before any SOF: no frame header to read.
            return None;
        }
        index += 2 + length;
    }
    None
}

fn is_sof_marker(marker: u8) -> bool {
    matches!(
        marker,
        0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF
    )
}

/// True when the payload starts with `FF D8` and ends with `FF D9` (allowing a short
/// trailer, as some encoders emit padding).
pub fn jpeg_is_complete(bytes: &[u8]) -> bool {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return false;
    }
    bytes[bytes.len() - 2..] == [0xFF, 0xD9]
}

/// True when the first bytes contain both an `ftyp` box and a `moov` box.
///
/// The engine's `/api/stream.mp4` starts with `ftyp`+`moov`+`moof` fragments. A recording
/// that never received the init segment is not a playable MP4 and is marked incomplete.
pub fn fmp4_has_init(bytes: &[u8]) -> bool {
    let scan = &bytes[..bytes.len().min(FMP4_INIT_SCAN_BYTES)];
    let mut index = 0usize;
    let mut has_ftyp = false;
    let mut has_moov = false;
    while index + 8 <= scan.len() {
        let size32 = u32::from_be_bytes([
            scan[index],
            scan[index + 1],
            scan[index + 2],
            scan[index + 3],
        ]);
        let kind = &scan[index + 4..index + 8];
        let mut size = u64::from(size32);
        let mut header = 8usize;
        if size32 == 1 {
            if index + 16 > scan.len() {
                break;
            }
            size = u64::from_be_bytes([
                scan[index + 8],
                scan[index + 9],
                scan[index + 10],
                scan[index + 11],
                scan[index + 12],
                scan[index + 13],
                scan[index + 14],
                scan[index + 15],
            ]);
            header = 16;
        } else if size32 == 0 {
            size = scan.len() as u64 - index as u64;
        }
        if kind == b"ftyp" {
            has_ftyp = true;
        } else if kind == b"moov" {
            has_moov = true;
        }
        if has_ftyp && has_moov {
            return true;
        }
        if size < header as u64 || size > scan.len() as u64 - index as u64 {
            break;
        }
        index += size as usize;
    }
    false
}

/// Stores one validated JPEG snapshot with a sidecar.
pub fn store_snapshot(
    root: &StorageRoot,
    policy: &StoragePolicy,
    probe: &dyn FreeSpaceProbe,
    device: Option<&str>,
    stream_id: &str,
    jpeg: &[u8],
    now_ms: u64,
) -> Result<StoredSnapshot, StorageError> {
    policy.validate()?;
    if !jpeg_is_complete(jpeg) {
        return Err(StorageError::InvalidMedia("jpeg"));
    }
    let (width, height) = jpeg_dimensions(jpeg).ok_or(StorageError::InvalidMedia("jpeg"))?;
    if jpeg.len() as u64 > policy.max_snapshot_bytes {
        return Err(StorageError::FileTooLarge);
    }
    check_free_space(probe, root.path(), policy)?;
    let stem = naming::media_stem("snapshot", device, stream_id, now_ms)?;
    let mut atomic = root
        .create_atomic(&stem, "jpg")?
        .with_max_bytes(policy.max_snapshot_bytes);
    atomic.write_all(jpeg)?;
    let file = atomic.commit()?;
    let (sha256, bytes) = hash_file(&file.path)?;
    let metadata = MediaMetadata {
        schema_version: SCHEMA_VERSION,
        kind: MediaKind::Snapshot,
        stream_id: stream_id.to_string(),
        device: device.map(str::to_string),
        started_at_ms: now_ms,
        ended_at_ms: Some(now_ms),
        duration_ms: 0,
        bytes,
        sha256,
        format: MediaFormat::Jpeg,
        width: Some(width),
        height: Some(height),
        complete: true,
        reason: None,
    };
    let metadata_path = metadata.write(&file.path)?;
    Ok(StoredSnapshot {
        file,
        metadata,
        metadata_path,
        width,
        height,
    })
}

/// Progress document written next to the `.part` file while recording.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordingProgress {
    schema_version: u32,
    stream_id: String,
    device: Option<String>,
    started_at_ms: u64,
}

/// Streams fMP4 bytes into an atomically committed MP4 recording.
pub struct RecordingWriter {
    root: StorageRoot,
    policy: StoragePolicy,
    probe: Box<dyn FreeSpaceProbe>,
    atomic: Option<AtomicFile>,
    hasher: Sha256,
    progress_path: Option<PathBuf>,
    metadata: MediaMetadata,
    started_at_ms: u64,
    bytes_since_disk_check: u64,
    finalized: bool,
}

impl RecordingWriter {
    /// Starts a recording with enforced limits and an in-progress sidecar.
    pub fn start(
        root: StorageRoot,
        policy: StoragePolicy,
        probe: Box<dyn FreeSpaceProbe>,
        device: Option<&str>,
        stream_id: &str,
        now_ms: u64,
    ) -> Result<Self, StorageError> {
        policy.validate()?;
        check_free_space(probe.as_ref(), root.path(), &policy)?;
        let stem = naming::media_stem("recording", device, stream_id, now_ms)?;
        let atomic = root
            .create_atomic(&stem, "mp4")?
            .with_max_bytes(policy.max_recording_bytes);
        let progress_path = append_extension(atomic.temp_path(), "json");
        let progress = RecordingProgress {
            schema_version: SCHEMA_VERSION,
            stream_id: stream_id.to_string(),
            device: device.map(str::to_string),
            started_at_ms: now_ms,
        };
        let payload = serde_json::to_vec(&progress).map_err(|_| StorageError::Metadata)?;
        root.write_named_atomic(
            progress_path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or(StorageError::InvalidName("progress"))?,
            &payload,
        )?;
        Ok(Self {
            root,
            policy,
            probe,
            atomic: Some(atomic),
            hasher: Sha256::new(),
            progress_path: Some(progress_path),
            metadata: MediaMetadata {
                schema_version: SCHEMA_VERSION,
                kind: MediaKind::Recording,
                stream_id: stream_id.to_string(),
                device: device.map(str::to_string),
                started_at_ms: now_ms,
                ended_at_ms: None,
                duration_ms: 0,
                bytes: 0,
                sha256: String::new(),
                format: MediaFormat::Fmp4,
                width: None,
                height: None,
                complete: false,
                reason: None,
            },
            started_at_ms: now_ms,
            bytes_since_disk_check: 0,
            finalized: false,
        })
    }

    /// Appends one chunk, enforcing the duration, disk and byte limits first.
    pub fn write(&mut self, chunk: &[u8], now_ms: u64) -> Result<(), StorageError> {
        if self.finalized {
            return Err(StorageError::Closed);
        }
        let elapsed = now_ms.saturating_sub(self.started_at_ms);
        if elapsed > self.policy.max_recording_duration_ms {
            return Err(StorageError::DurationLimit);
        }
        let atomic = self.atomic.as_mut().ok_or(StorageError::Closed)?;
        atomic.write_all(chunk)?;
        self.hasher.update(chunk);
        self.metadata.bytes = self.metadata.bytes.saturating_add(chunk.len() as u64);
        self.metadata.duration_ms = elapsed;
        self.bytes_since_disk_check += chunk.len() as u64;
        if self.bytes_since_disk_check >= DISK_CHECK_INTERVAL_BYTES {
            self.bytes_since_disk_check = 0;
            check_free_space(self.probe.as_ref(), self.root.path(), &self.policy)?;
        }
        Ok(())
    }

    /// Bytes written so far.
    pub fn bytes_written(&self) -> u64 {
        self.metadata.bytes
    }

    /// Finalizes the file: commit, structural check, sidecar, progress cleanup.
    ///
    /// A clean stop whose payload lacks the fMP4 init segment is downgraded to
    /// [`StopReason::WriteError`] with `complete: false` instead of claiming a playable file.
    pub fn finalize(
        mut self,
        reason: StopReason,
        now_ms: u64,
    ) -> Result<FinalizedRecording, StorageError> {
        self.finalize_inner(reason, now_ms)
    }

    /// Discards the recording and its `.part`/progress files (used when start is rolled back).
    pub fn abandon(mut self) {
        self.finalized = true;
        self.atomic.take();
        if let Some(progress) = self.progress_path.take() {
            let _ = fs::remove_file(progress);
        }
    }

    fn finalize_inner(
        &mut self,
        reason: StopReason,
        now_ms: u64,
    ) -> Result<FinalizedRecording, StorageError> {
        self.finalized = true;
        let mut reason = reason;
        let atomic = self.atomic.take().ok_or(StorageError::Closed)?;
        let bytes_written = atomic.bytes_written();
        let file = atomic.commit()?;
        let (sha256, bytes) = hash_file(&file.path)?;
        if reason.is_complete() {
            let prefix = read_prefix(&file.path, FMP4_INIT_SCAN_BYTES)?;
            if !fmp4_has_init(&prefix) {
                reason = StopReason::WriteError;
            }
        }
        let ended_at_ms = now_ms.max(self.started_at_ms);
        self.metadata.ended_at_ms = Some(ended_at_ms);
        self.metadata.duration_ms = ended_at_ms.saturating_sub(self.started_at_ms);
        self.metadata.bytes = bytes.max(bytes_written);
        self.metadata.sha256 = sha256;
        self.metadata.complete = reason.is_complete();
        self.metadata.reason = Some(reason);
        let metadata_path = match self.metadata.write(&file.path) {
            Ok(path) => path,
            Err(error) => {
                // The media file is already committed; surface the failure but keep it.
                return Err(error);
            }
        };
        if let Some(progress) = self.progress_path.take() {
            let _ = fs::remove_file(progress);
        }
        Ok(FinalizedRecording {
            file,
            metadata: self.metadata.clone(),
            metadata_path,
        })
    }
}

impl Drop for RecordingWriter {
    fn drop(&mut self) {
        if self.finalized {
            return;
        }
        // Best effort: a writer dropped without an explicit stop still finalizes as
        // `shutdown` so a process-level cleanup does not leave an unexplained `.part`.
        let now = crate::now_ms();
        let _ = self.finalize_inner(StopReason::Shutdown, now);
    }
}

/// Proves no live writer still owns a `.part` before recovery renames it (C09B-R2-02).
///
/// The writer keeps its temporary handle for the whole recording: on Windows the handle
/// denies sharing, on other platforms it holds an advisory exclusive lock (see
/// [`crate::atomic`]). Recovery only proceeds when it can acquire that same handle/lock
/// itself; any failure (sharing violation, lock held, permission) is treated as "live" and
/// the temporary is skipped. An old mtime alone is never used as a liveness proof.
fn has_no_live_writer(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        match fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(path)
        {
            Ok(handle) => {
                drop(handle);
                true
            }
            Err(_) => false,
        }
    }
    #[cfg(not(windows))]
    {
        let Ok(handle) = fs::OpenOptions::new().read(true).write(true).open(path) else {
            return false;
        };
        match handle.try_lock() {
            Ok(()) => true,
            Err(_) => false,
        }
    }
}

/// Recovers `.part` recordings left behind by a process that died.
///
/// A temporary is considered only when older than `stale_after_ms`, and is renamed only
/// after [`has_no_live_writer`] proves the writer's handle/lock is gone (C09B-R2-02). The
/// recovered file is named `...-incomplete.mp4` and its sidecar records
/// [`StopReason::Interrupted`] with `complete: false`.
pub fn recover_interrupted(
    root: &StorageRoot,
    stale_after_ms: u64,
    now_ms: u64,
) -> Result<Vec<RecoveredRecording>, StorageError> {
    let mut recovered = Vec::new();
    let entries = match fs::read_dir(root.path()) {
        Ok(entries) => entries,
        Err(error) => return Err(StorageError::from_io(error)),
    };
    for entry in entries {
        let entry = entry.map_err(StorageError::from_io)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with('.') || !name.ends_with(".part") {
            continue;
        }
        let temp = entry.path();
        let metadata = match fs::symlink_metadata(&temp) {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if !metadata.is_file() {
            continue;
        }
        let modified_ms = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0);
        if now_ms.saturating_sub(modified_ms) < stale_after_ms {
            continue;
        }
        // C09B-R2-02: an old mtime is not proof the writer is dead — a stalled upstream can
        // leave the file untouched for hours while its handle/lock stays open. Never rename
        // a temporary that still has a live writer; skip it and try again on a later sweep.
        if !has_no_live_writer(&temp) {
            continue;
        }
        let progress = read_progress(&append_extension(&temp, "json"));
        let stem = derive_recovered_stem(name).ok_or(StorageError::InvalidName("part"))?;
        let final_name = format!("{stem}-incomplete.mp4");
        let final_path = root.path().join(&final_name);
        let (sha256, bytes) = hash_file(&temp)?;
        fs::rename(&temp, &final_path).map_err(StorageError::from_io)?;
        let metadata_doc = MediaMetadata {
            schema_version: SCHEMA_VERSION,
            kind: MediaKind::Recording,
            stream_id: progress
                .as_ref()
                .map(|progress| progress.stream_id.clone())
                .unwrap_or_else(|| "unknown".to_string()),
            device: progress
                .as_ref()
                .and_then(|progress| progress.device.clone()),
            started_at_ms: progress
                .as_ref()
                .map(|progress| progress.started_at_ms)
                .unwrap_or(modified_ms),
            ended_at_ms: Some(now_ms),
            duration_ms: now_ms.saturating_sub(
                progress
                    .as_ref()
                    .map(|progress| progress.started_at_ms)
                    .unwrap_or(modified_ms),
            ),
            bytes,
            sha256,
            format: MediaFormat::Fmp4,
            width: None,
            height: None,
            complete: false,
            reason: Some(StopReason::Interrupted),
        };
        let metadata_path = metadata_doc.write(&final_path)?;
        let _ = fs::remove_file(append_extension(&temp, "json"));
        recovered.push(RecoveredRecording {
            file: final_path,
            metadata_path,
            bytes,
        });
    }
    Ok(recovered)
}

fn derive_recovered_stem(temp_name: &str) -> Option<String> {
    let without_dot = temp_name.strip_prefix('.')?;
    let without_part = without_dot.strip_suffix(".part")?;
    // `.stem.<token>.part` -> drop the temporary token suffix.
    let stem = without_part.rsplit_once('.')?.0;
    if stem.is_empty() {
        return None;
    }
    naming::validate_component("stem", stem).ok()?;
    Some(stem.to_string())
}

fn read_progress(path: &Path) -> Option<RecordingProgress> {
    let payload = fs::read(path).ok()?;
    let progress: RecordingProgress = serde_json::from_slice(&payload).ok()?;
    (progress.schema_version == SCHEMA_VERSION).then_some(progress)
}

fn append_extension(path: &Path, extension: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".");
    name.push(extension);
    PathBuf::from(name)
}

fn read_prefix(path: &Path, max: usize) -> Result<Vec<u8>, StorageError> {
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(StorageError::from_io)?;
    let mut buffer = vec![0u8; max];
    let mut filled = 0usize;
    while filled < max {
        let read = file
            .read(&mut buffer[filled..])
            .map_err(StorageError::from_io)?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    buffer.truncate(filled);
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::FixedProbe;
    use crate::metadata::sidecar_path;

    /// Minimal but structurally valid JPEG: SOI, SOF0 (8-bit, 320x240), SOS, EOI.
    fn synthetic_jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
        jpeg.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        jpeg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        jpeg.extend_from_slice(&height.to_be_bytes());
        jpeg.extend_from_slice(&width.to_be_bytes());
        jpeg.extend_from_slice(&[0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
        jpeg.extend_from_slice(&[0x00; 16]);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        jpeg
    }

    fn synthetic_fmp4() -> Vec<u8> {
        let mut payload = Vec::new();
        // ftyp (24 bytes)
        payload.extend_from_slice(&24u32.to_be_bytes());
        payload.extend_from_slice(b"ftypisom");
        payload.extend_from_slice(&[0, 0, 0, 0, b'i', b's', b'o', b'm', 0, 0, 0, 0]);
        // moov (8 bytes, empty but well-formed for the scan)
        payload.extend_from_slice(&8u32.to_be_bytes());
        payload.extend_from_slice(b"moov");
        // a fragment
        payload.extend_from_slice(&16u32.to_be_bytes());
        payload.extend_from_slice(b"moof");
        payload.extend_from_slice(&[0; 8]);
        payload
    }

    fn root() -> (tempfile::TempDir, StorageRoot) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        (dir, root)
    }

    fn probe() -> Box<dyn FreeSpaceProbe> {
        Box::new(FixedProbe {
            free: Some(StoragePolicy::default().min_free_bytes * 4),
        })
    }

    #[test]
    fn jpeg_dimensions_read_the_sof_header() {
        assert_eq!(jpeg_dimensions(&synthetic_jpeg(320, 240)), Some((320, 240)));
        assert_eq!(
            jpeg_dimensions(&synthetic_jpeg(1920, 1080)),
            Some((1920, 1080))
        );
        assert_eq!(jpeg_dimensions(b"not a jpeg"), None);
        let mut truncated = synthetic_jpeg(320, 240);
        truncated.truncate(truncated.len() - 2);
        assert_eq!(jpeg_dimensions(&truncated), None);
    }

    #[test]
    fn fmp4_init_detection_requires_ftyp_and_moov() {
        assert!(fmp4_has_init(&synthetic_fmp4()));
        assert!(!fmp4_has_init(b""));
        let mut only_ftyp = synthetic_fmp4();
        only_ftyp.truncate(24);
        assert!(!fmp4_has_init(&only_ftyp));
        assert!(!fmp4_has_init(&[0u8; 64]));
    }

    #[test]
    fn snapshot_is_stored_with_dimensions_hash_and_sidecar() {
        let (_dir, root) = root();
        let policy = StoragePolicy::default();
        let jpeg = synthetic_jpeg(640, 480);
        let stored = store_snapshot(
            &root,
            &policy,
            probe().as_ref(),
            Some("mijia.camera.1"),
            "cam_123",
            &jpeg,
            1_796_686_420_000,
        )
        .expect("snapshot");
        assert_eq!((stored.width, stored.height), (640, 480));
        assert_eq!(stored.file.bytes, jpeg.len() as u64);
        assert_eq!(fs::read(&stored.file.path).expect("read"), jpeg);
        assert_eq!(stored.metadata.width, Some(640));
        assert_eq!(stored.metadata.format, MediaFormat::Jpeg);
        assert!(stored.metadata.complete);
        assert_eq!(stored.metadata_path, sidecar_path(&stored.file.path));
        let metadata = MediaMetadata::read(&stored.metadata_path).expect("sidecar");
        assert_eq!(metadata.sha256, stored.metadata.sha256);
        assert_eq!(metadata.sha256.len(), 64);
    }

    #[test]
    fn snapshot_rejects_non_jpeg_and_oversized_payloads() {
        let (_dir, root) = root();
        let policy = StoragePolicy::default();
        let probe = probe();
        assert_eq!(
            store_snapshot(
                &root,
                &policy,
                probe.as_ref(),
                None,
                "cam_123",
                b"not a jpeg",
                0
            ),
            Err(StorageError::InvalidMedia("jpeg"))
        );
        let small_policy = StoragePolicy {
            max_snapshot_bytes: 1024,
            ..StoragePolicy::default()
        };
        let jpeg = synthetic_jpeg(64, 64);
        let padded = if jpeg.len() < 2048 {
            let mut padded = jpeg.clone();
            padded.splice(
                jpeg.len() - 2..jpeg.len() - 2,
                std::iter::repeat_n(0u8, 4096),
            );
            padded
        } else {
            jpeg
        };
        assert_eq!(
            store_snapshot(
                &root,
                &small_policy,
                probe.as_ref(),
                None,
                "cam_123",
                &padded,
                0
            ),
            Err(StorageError::FileTooLarge)
        );
    }

    #[test]
    fn disk_full_blocks_snapshot_and_recording_start() {
        let (_dir, root) = root();
        let policy = StoragePolicy::default();
        let low = FixedProbe { free: Some(0) };
        let jpeg = synthetic_jpeg(320, 240);
        assert_eq!(
            store_snapshot(&root, &policy, &low, None, "cam_123", &jpeg, 0),
            Err(StorageError::DiskSpaceLow)
        );
        let started =
            RecordingWriter::start(root.clone(), policy, Box::new(low), None, "cam_123", 0);
        assert!(
            matches!(started, Err(StorageError::DiskSpaceLow)),
            "disk gate must fail closed"
        );
    }

    #[test]
    fn recording_finalizes_a_complete_file_with_sidecar() {
        let (_dir, root) = root();
        let policy = StoragePolicy::default();
        let mut writer = RecordingWriter::start(
            root.clone(),
            policy,
            probe(),
            Some("mijia.camera.1"),
            "cam_123",
            1_000,
        )
        .expect("start");
        writer.write(&synthetic_fmp4(), 1_100).expect("write");
        writer.write(&[0u8; 128], 1_200).expect("write");
        let finalized = writer
            .finalize(StopReason::CleanStop, 2_000)
            .expect("finalize");
        assert!(finalized.metadata.complete);
        assert_eq!(finalized.metadata.reason, Some(StopReason::CleanStop));
        assert_eq!(finalized.metadata.duration_ms, 1_000);
        assert!(finalized.metadata.bytes > 0);
        assert_eq!(finalized.file.bytes, finalized.metadata.bytes);
        assert!(finalized.file.path.extension().and_then(|ext| ext.to_str()) == Some("mp4"));
        assert_eq!(
            MediaMetadata::read(&finalized.metadata_path),
            Some(finalized.metadata.clone())
        );
        // Progress sidecar is gone, media + sidecar remain.
        let names: Vec<String> = fs::read_dir(root.path())
            .expect("read_dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names.len(), 2, "media + sidecar only: {names:?}");
        assert!(names.iter().all(|name| !name.contains(".part")));
    }

    #[test]
    fn clean_stop_without_init_segment_is_marked_incomplete() {
        let (_dir, root) = root();
        let mut writer =
            RecordingWriter::start(root, StoragePolicy::default(), probe(), None, "cam_123", 0)
                .expect("start");
        writer.write(b"garbage-no-init-box", 10).expect("write");
        let finalized = writer
            .finalize(StopReason::CleanStop, 20)
            .expect("finalize");
        assert!(!finalized.metadata.complete);
        assert_eq!(finalized.metadata.reason, Some(StopReason::WriteError));
    }

    #[test]
    fn size_and_duration_limits_stop_the_writer() {
        let (_dir, root) = root();
        let policy = StoragePolicy {
            max_recording_bytes: 1024,
            max_recording_duration_ms: 5_000,
            ..StoragePolicy::default()
        };
        let mut writer =
            RecordingWriter::start(root, policy, probe(), None, "cam_123", 0).expect("start");
        writer.write(&synthetic_fmp4(), 1_000).expect("write");
        assert_eq!(
            writer.write(&[0u8; 4096], 2_000),
            Err(StorageError::FileTooLarge)
        );
        assert_eq!(
            writer.write(&[0u8; 8], 6_000),
            Err(StorageError::DurationLimit)
        );
        let finalized = writer
            .finalize(StopReason::SizeLimit, 6_100)
            .expect("finalize");
        assert!(!finalized.metadata.complete);
    }

    #[test]
    fn disk_reserve_is_rechecked_while_recording() {
        struct Shrinking {
            checks: std::sync::Mutex<u32>,
            min: u64,
        }
        impl FreeSpaceProbe for Shrinking {
            fn free_bytes(&self, _path: &Path) -> Option<u64> {
                let mut checks = self.checks.lock().expect("lock");
                *checks += 1;
                if *checks <= 1 {
                    Some(self.min * 4)
                } else {
                    Some(0)
                }
            }
        }
        let (_dir, root) = root();
        let policy = StoragePolicy::default();
        let probe = Shrinking {
            checks: std::sync::Mutex::new(0),
            min: policy.min_free_bytes,
        };
        let mut writer = RecordingWriter::start(root, policy, Box::new(probe), None, "cam_123", 0)
            .expect("start");
        let chunk = vec![0u8; DISK_CHECK_INTERVAL_BYTES as usize];
        assert_eq!(writer.write(&chunk, 10), Err(StorageError::DiskSpaceLow));
        writer.abandon();
    }

    #[test]
    fn interrupted_part_file_is_recovered_as_incomplete() {
        let (_dir, root) = root();
        // Simulate a process that died: no live handle/lock exists on the temporary.
        let temp = root
            .path()
            .join(".recording-cam_123-20260101T000000Z.a1b2c3d4.part");
        let payload = synthetic_fmp4();
        fs::write(&temp, &payload).expect("write part");
        let progress = RecordingProgress {
            schema_version: SCHEMA_VERSION,
            stream_id: "cam_123".to_string(),
            device: None,
            started_at_ms: 1_000,
        };
        fs::write(
            append_extension(&temp, "json"),
            serde_json::to_vec(&progress).expect("progress json"),
        )
        .expect("write progress");
        // Only the stale window gates a no-writer temporary.
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3_600);
        set_modified(&temp, old);
        let now = crate::now_ms();
        let recovered = recover_interrupted(&root, 60_000, now).expect("recover");
        assert_eq!(recovered.len(), 1);
        assert!(
            recovered[0]
                .file
                .to_string_lossy()
                .ends_with("-incomplete.mp4")
        );
        assert_eq!(recovered[0].bytes, payload.len() as u64);
        let metadata = MediaMetadata::read(&recovered[0].metadata_path).expect("sidecar");
        assert!(!metadata.complete);
        assert_eq!(metadata.reason, Some(StopReason::Interrupted));
        assert_eq!(metadata.stream_id, "cam_123");
        assert!(!temp.exists());
    }

    #[test]
    fn stalled_live_writer_is_never_stolen_even_after_the_stale_window() {
        let (_dir, root) = root();
        let mut writer = RecordingWriter::start(
            root.clone(),
            StoragePolicy::default(),
            probe(),
            None,
            "cam_live",
            0,
        )
        .expect("start");
        writer.write(&synthetic_fmp4(), 10).expect("first chunk");
        // A stalled upstream (socket open, no bytes) ages the mtime beyond the stale
        // window; mtime is not a liveness proof (C09B-R2-02). The writer still holds the
        // `.part` handle, so recovery must skip it.
        let now = crate::now_ms() + 3_600_000;
        let recovered = recover_interrupted(&root, 60_000, now).expect("recover");
        assert!(
            recovered.is_empty(),
            "a live (stalled) writer's temporary was stolen"
        );
        // The live writer can still append and finalize, and the sidecar agrees with the
        // file bytes (no rename-under-a-live-handle corruption).
        writer.write(&synthetic_fmp4(), 20).expect("second chunk");
        let finalized = writer
            .finalize(StopReason::CleanStop, 30)
            .expect("finalize");
        assert!(finalized.metadata.complete);
        assert_eq!(
            finalized.metadata.bytes,
            fs::metadata(&finalized.file.path).expect("stat").len()
        );
    }

    #[test]
    fn fresh_part_file_is_not_stolen() {
        let (_dir, root) = root();
        let writer = RecordingWriter::start(
            root.clone(),
            StoragePolicy::default(),
            probe(),
            None,
            "cam_123",
            0,
        )
        .expect("start");
        let now = crate::now_ms();
        let recovered = recover_interrupted(&root, 60_000, now).expect("recover");
        assert!(recovered.is_empty());
        assert!(writer.atomic.is_some());
    }

    #[test]
    fn abandonment_removes_temporaries() {
        let (_dir, root) = root();
        let writer = RecordingWriter::start(
            root.clone(),
            StoragePolicy::default(),
            probe(),
            None,
            "cam_123",
            0,
        )
        .expect("start");
        writer.abandon();
        let entries: Vec<_> = fs::read_dir(root.path())
            .expect("read_dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert!(entries.is_empty(), "no files after abandon: {entries:?}");
    }

    #[test]
    fn drop_finalizes_with_shutdown_reason_instead_of_leaving_a_part() {
        let (_dir, root) = root();
        {
            let mut writer = RecordingWriter::start(
                root.clone(),
                StoragePolicy::default(),
                probe(),
                None,
                "cam_123",
                0,
            )
            .expect("start");
            writer.write(&synthetic_fmp4(), 10).expect("write");
        }
        let entries: Vec<String> = fs::read_dir(root.path())
            .expect("read_dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(entries.len(), 2, "media + sidecar: {entries:?}");
        let sidecar = entries
            .iter()
            .find(|name| name.ends_with(".json"))
            .expect("sidecar");
        let metadata = MediaMetadata::read(&root.path().join(sidecar)).expect("read");
        assert!(!metadata.complete);
        assert_eq!(metadata.reason, Some(StopReason::Shutdown));
    }

    #[cfg(windows)]
    fn set_modified(path: &Path, time: std::time::SystemTime) {
        use std::fs::FileTimes;
        let file = fs::OpenOptions::new().write(true).open(path).expect("open");
        file.set_times(FileTimes::new().set_modified(time))
            .expect("set_times");
    }

    #[cfg(unix)]
    fn set_modified(path: &Path, time: std::time::SystemTime) {
        let modified = time
            .duration_since(std::time::UNIX_EPOCH)
            .expect("epoch")
            .as_secs();
        let output = std::process::Command::new("touch")
            .arg("-d")
            .arg(format!("@{modified}"))
            .arg(path)
            .status();
        let _ = output;
    }
}
