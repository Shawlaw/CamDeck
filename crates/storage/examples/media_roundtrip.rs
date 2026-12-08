//! C09 storage round-trip probe.
//!
//! Feeds a synthetic fragmented-MP4 byte stream through [`RecordingWriter`] and stores a
//! synthetic JPEG through [`store_snapshot`], printing one JSON line per artifact. The
//! integration script `scripts/integration/c09_storage_verify.py` runs this binary and then
//! verifies the artifacts with `ffprobe`.
//!
//! Usage:
//! ```text
//! media_roundtrip --dir <existing-dir> --fmp4 <file.mp4> [--jpeg <file.jpg>]
//!                 [--duration-ms 4000] [--free-bytes <n>] [--read-only-dir-check]
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use camdeck_storage::{
    RecordingWriter, StopReason, StoragePolicy, StorageRoot, SystemProbe, store_snapshot,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, message)) => {
            eprintln!("error[{code}]: {message}");
            ExitCode::from(code)
        }
    }
}

fn run() -> Result<(), (u8, String)> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let mut dir = None;
    let mut fmp4 = None;
    let mut jpeg = None;
    let mut duration_ms = 4_000u64;
    let mut free_bytes: Option<u64> = None;
    let mut index = 0;
    while index < args.len() {
        let value = |index: usize| -> Result<String, (u8, String)> {
            args.get(index + 1)
                .cloned()
                .ok_or((2, format!("missing value for {}", args[index])))
        };
        match args[index].as_str() {
            "--dir" => {
                dir = Some(PathBuf::from(value(index)?));
                index += 2;
            }
            "--fmp4" => {
                fmp4 = Some(PathBuf::from(value(index)?));
                index += 2;
            }
            "--jpeg" => {
                jpeg = Some(PathBuf::from(value(index)?));
                index += 2;
            }
            "--duration-ms" => {
                duration_ms = value(index)?
                    .parse()
                    .map_err(|_| (2, "bad duration".into()))?;
                index += 2;
            }
            "--free-bytes" => {
                free_bytes = Some(
                    value(index)?
                        .parse()
                        .map_err(|_| (2, "bad free bytes".into()))?,
                );
                index += 2;
            }
            "--read-only-dir-check" => {
                // The caller points --dir at a file to prove the not-a-directory error.
                index += 1;
            }
            other => return Err((2, format!("unknown argument {other}"))),
        }
    }
    let dir = dir.ok_or((2, "missing --dir".to_string()))?;
    let root = StorageRoot::open(&dir).map_err(|error| (3, format!("root: {}", error.code())))?;

    if let Some(fmp4) = fmp4 {
        let payload = std::fs::read(&fmp4).map_err(|error| (4, format!("fmp4 read: {error}")))?;
        let policy = StoragePolicy::default();
        let probe: Box<dyn camdeck_storage::FreeSpaceProbe> = match free_bytes {
            Some(free) => Box::new(camdeck_storage::FixedProbe { free: Some(free) }),
            None => Box::new(SystemProbe),
        };
        let started = camdeck_storage::now_ms();
        let mut writer = RecordingWriter::start(
            root.clone(),
            policy,
            probe,
            Some("synthetic.camera"),
            "cam_c09",
            started,
        )
        .map_err(|error| (5, format!("recording start: {}", error.code())))?;
        let chunk = 64 * 1024;
        let total = payload.len().max(1) as u64;
        let mut written = 0usize;
        while written < payload.len() {
            let end = (written + chunk).min(payload.len());
            let elapsed = (written as u64).saturating_mul(duration_ms) / total;
            writer
                .write(&payload[written..end], started + elapsed)
                .map_err(|error| (6, format!("recording write: {}", error.code())))?;
            written = end;
        }
        let finalized = writer
            .finalize(StopReason::CleanStop, started + duration_ms)
            .map_err(|error| (7, format!("recording finalize: {}", error.code())))?;
        let json = serde_json::json!({
            "kind": "recording",
            "path": finalized.file.path.to_string_lossy(),
            "metadataPath": finalized.metadata_path.to_string_lossy(),
            "bytes": finalized.metadata.bytes,
            "sha256": finalized.metadata.sha256,
            "durationMs": finalized.metadata.duration_ms,
            "complete": finalized.metadata.complete,
            "reason": finalized.metadata.reason.map(|reason| reason.code()),
        });
        println!("{json}");
        if !finalized.metadata.complete {
            return Err((8, "recording finalized incomplete".to_string()));
        }
    }

    if let Some(jpeg) = jpeg {
        let payload = std::fs::read(&jpeg).map_err(|error| (9, format!("jpeg read: {error}")))?;
        let policy = StoragePolicy::default();
        let stored = store_snapshot(
            &root,
            &policy,
            &SystemProbe,
            Some("synthetic.camera"),
            "cam_c09",
            &payload,
            camdeck_storage::now_ms(),
        )
        .map_err(|error| (10, format!("snapshot: {}", error.code())))?;
        let json = serde_json::json!({
            "kind": "snapshot",
            "path": stored.file.path.to_string_lossy(),
            "metadataPath": stored.metadata_path.to_string_lossy(),
            "bytes": stored.file.bytes,
            "sha256": stored.metadata.sha256,
            "width": stored.width,
            "height": stored.height,
        });
        println!("{json}");
    }
    Ok(())
}
