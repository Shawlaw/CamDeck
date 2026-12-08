//! Metadata sidecars.
//!
//! Every media file gets a sibling `<name>.json` written atomically *after* the media file
//! is committed. The schema carries only identifiers the app already has (stream id,
//! optional model label), timestamps, sizes, dimensions, a SHA-256 digest and a typed stop
//! reason. It never contains a capability token, account UID, cookie, passToken or absolute
//! path; secret-bearing fields do not exist in the type, which is stronger than redacting
//! them later.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::StorageError;
use crate::naming;
use crate::root::StorageRoot;

/// Current sidecar schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// What produced the media file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    /// One JPEG frame.
    Snapshot,
    /// One fMP4 recording.
    Recording,
}

/// Container format of the media file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaFormat {
    /// JPEG still image.
    Jpeg,
    /// Fragmented MP4 (the engine's `/api/stream.mp4` byte stream).
    Fmp4,
}

/// Why a recording stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The user pressed stop.
    CleanStop,
    /// The tile was closed or replaced while recording.
    TileClosed,
    /// The application is exiting and finalized the file first.
    AppExit,
    /// The engine connection failed mid-recording.
    EngineCrash,
    /// The per-file size cap was reached.
    SizeLimit,
    /// The per-file duration cap was reached.
    DurationLimit,
    /// The volume reserve was reached.
    DiskFull,
    /// A write failed.
    WriteError,
    /// A previous process left the `.part` file behind.
    Interrupted,
    /// A bounded shutdown timeout elapsed.
    Shutdown,
}

impl StopReason {
    /// True when the payload is expected to be a complete, playable file.
    pub fn is_complete(self) -> bool {
        matches!(
            self,
            StopReason::CleanStop | StopReason::TileClosed | StopReason::AppExit
        )
    }

    /// Stable machine-readable code stored in the sidecar.
    pub fn code(self) -> &'static str {
        match self {
            StopReason::CleanStop => "clean_stop",
            StopReason::TileClosed => "tile_closed",
            StopReason::AppExit => "app_exit",
            StopReason::EngineCrash => "engine_crash",
            StopReason::SizeLimit => "size_limit",
            StopReason::DurationLimit => "duration_limit",
            StopReason::DiskFull => "disk_full",
            StopReason::WriteError => "write_error",
            StopReason::Interrupted => "interrupted",
            StopReason::Shutdown => "shutdown",
        }
    }
}

/// The JSON sidecar for one snapshot or recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaMetadata {
    /// Schema version of this document.
    pub schema_version: u32,
    /// Snapshot or recording.
    pub kind: MediaKind,
    /// Opaque engine stream id the media came from.
    pub stream_id: String,
    /// Optional model label (never an account id or UID).
    pub device: Option<String>,
    /// Recording start / snapshot capture time, Unix milliseconds.
    pub started_at_ms: u64,
    /// Finalization time, Unix milliseconds.
    pub ended_at_ms: Option<u64>,
    /// Recorded duration, milliseconds (0 for snapshots).
    pub duration_ms: u64,
    /// File length in bytes.
    pub bytes: u64,
    /// Lowercase hex SHA-256 of the media file.
    pub sha256: String,
    /// Container format.
    pub format: MediaFormat,
    /// JPEG width, when known.
    pub width: Option<u32>,
    /// JPEG height, when known.
    pub height: Option<u32>,
    /// True only for a cleanly stopped, structurally complete file.
    pub complete: bool,
    /// Why the file stopped; required when `complete` is false.
    pub reason: Option<StopReason>,
}

impl MediaMetadata {
    /// Validates the document before it is written or trusted after a read.
    pub fn validate(&self) -> Result<(), StorageError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(StorageError::Metadata);
        }
        naming::validate_component("stream", &self.stream_id)?;
        if let Some(device) = &self.device {
            naming::validate_component("device", device)?;
        }
        if self.bytes == 0 {
            return Err(StorageError::Metadata);
        }
        if self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(StorageError::Metadata);
        }
        match (self.complete, self.reason) {
            (true, Some(reason)) if reason.is_complete() => {}
            (true, None) => {}
            (false, Some(reason)) if !reason.is_complete() => {}
            _ => return Err(StorageError::Metadata),
        }
        if self.kind == MediaKind::Recording
            && self.complete
            && (self.format != MediaFormat::Fmp4 || self.duration_ms == 0)
        {
            return Err(StorageError::Metadata);
        }
        if self.kind == MediaKind::Snapshot && self.format != MediaFormat::Jpeg {
            return Err(StorageError::Metadata);
        }
        if let (Some(width), Some(height)) = (self.width, self.height)
            && (width == 0 || height == 0)
        {
            return Err(StorageError::Metadata);
        }
        Ok(())
    }

    /// Serializes and atomically replaces the sidecar next to `media`.
    pub fn write(&self, media: &Path) -> Result<std::path::PathBuf, StorageError> {
        self.validate()?;
        let parent = media.parent().ok_or(StorageError::OutsideRoot)?;
        let root = StorageRoot::open(parent)?;
        root.check_file(media).map_err(|error| match error {
            StorageError::NotFound => StorageError::OutsideRoot,
            other => other,
        })?;
        let file_name = media
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(StorageError::InvalidName("media"))?;
        let payload = serde_json::to_vec_pretty(self).map_err(|_| StorageError::Metadata)?;
        let mut atomic = root.create_atomic(file_name, "json")?;
        atomic.write_all(&payload)?;
        atomic.commit_replacing()
    }

    /// Reads and validates a sidecar, returning `None` when it is missing or unreadable.
    pub fn read(path: &Path) -> Option<Self> {
        let payload = std::fs::read(path).ok()?;
        let metadata: MediaMetadata = serde_json::from_slice(&payload).ok()?;
        metadata.validate().ok()?;
        Some(metadata)
    }
}

/// Sidecar path for a media file (`<media>.json`).
pub fn sidecar_path(media: &Path) -> std::path::PathBuf {
    let mut path = media.as_os_str().to_os_string();
    path.push(".json");
    std::path::PathBuf::from(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(kind: MediaKind, complete: bool, reason: Option<StopReason>) -> MediaMetadata {
        MediaMetadata {
            schema_version: SCHEMA_VERSION,
            kind,
            stream_id: "cam_123".to_string(),
            device: Some("mijia.camera.1".to_string()),
            started_at_ms: 1_796_744_020_000,
            ended_at_ms: Some(1_796_686_430_000),
            duration_ms: 10_000,
            bytes: 42,
            sha256: "a".repeat(64),
            format: MediaFormat::Fmp4,
            width: None,
            height: None,
            complete,
            reason,
        }
    }

    #[test]
    fn valid_recording_and_snapshot_pass() {
        sample(MediaKind::Recording, true, Some(StopReason::CleanStop))
            .validate()
            .expect("recording");
        sample(MediaKind::Recording, false, Some(StopReason::EngineCrash))
            .validate()
            .expect("partial recording");
        let mut snapshot = sample(MediaKind::Snapshot, true, None);
        snapshot.format = MediaFormat::Jpeg;
        snapshot.duration_ms = 0;
        snapshot.width = Some(640);
        snapshot.height = Some(480);
        snapshot.validate().expect("snapshot");
    }

    #[test]
    fn inconsistent_documents_are_rejected() {
        let mut bad = sample(MediaKind::Recording, true, None);
        bad.bytes = 0;
        assert_eq!(bad.validate(), Err(StorageError::Metadata));

        let bad = sample(MediaKind::Recording, true, Some(StopReason::EngineCrash));
        assert_eq!(bad.validate(), Err(StorageError::Metadata));

        let bad = sample(MediaKind::Recording, false, None);
        assert_eq!(bad.validate(), Err(StorageError::Metadata));

        let mut bad = sample(MediaKind::Recording, true, Some(StopReason::CleanStop));
        bad.sha256 = "not-hex".to_string();
        assert_eq!(bad.validate(), Err(StorageError::Metadata));

        let mut bad = sample(MediaKind::Recording, true, Some(StopReason::CleanStop));
        bad.schema_version = 99;
        assert_eq!(bad.validate(), Err(StorageError::Metadata));
    }

    #[test]
    fn serialized_sidecar_has_no_secret_fields() {
        let mut snapshot = sample(MediaKind::Snapshot, true, None);
        snapshot.format = MediaFormat::Jpeg;
        snapshot.duration_ms = 0;
        let json = serde_json::to_string(&snapshot).expect("json");
        for forbidden in [
            "token",
            "capability",
            "passToken",
            "serviceToken",
            "ssecurity",
            "cookie",
            "authorization",
            "secret",
            "pass-token",
        ] {
            assert!(
                !json
                    .to_ascii_lowercase()
                    .contains(&forbidden.to_ascii_lowercase()),
                "sidecar leaked {forbidden}: {json}"
            );
        }
    }

    #[test]
    fn sidecar_round_trips_through_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = StorageRoot::open(dir.path()).expect("root");
        let media = root
            .path()
            .join("recording-cam_123-20261208T153340Z-ab12.mp4");
        std::fs::write(&media, b"fmp4").expect("media");
        let metadata = sample(MediaKind::Recording, true, Some(StopReason::CleanStop));
        let sidecar = metadata.write(&media).expect("write sidecar");
        assert_eq!(sidecar, sidecar_path(&media));
        assert_eq!(MediaMetadata::read(&sidecar), Some(metadata));
        assert_eq!(
            sidecar.file_name().and_then(|name| name.to_str()),
            Some("recording-cam_123-20261208T153340Z-ab12.mp4.json")
        );
    }

    #[test]
    fn sidecar_for_missing_media_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let media = dir.path().join("missing.mp4");
        let metadata = sample(MediaKind::Recording, true, Some(StopReason::CleanStop));
        assert_eq!(metadata.write(&media), Err(StorageError::OutsideRoot));
    }
}
