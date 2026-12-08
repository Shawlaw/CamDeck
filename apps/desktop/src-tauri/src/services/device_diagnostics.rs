//! Bounded, rotated, redacted device/cloud-failure diagnostics (C16d).
//!
//! The owner's live run failed with `device_list {refresh:true}` →
//! `{"code":"cloud","detail":{"reason":"rejected"}}` and there was no artefact anywhere to
//! say *why* Xiaomi refused. The cloud client already carried the business code; the IPC
//! detail now shows it, and this module appends one line per failure to
//! `%APPDATA%\io.camdeckfork.desktop\device-diagnostics.log` so the reason survives the UI.
//!
//! # Safety
//!
//! * The line is built by [`crate::services::account::format_device_failure_line`] from the
//!   typed error class, a **numeric** business code and a message that
//!   `camdeck-micloud`'s `sanitize_cloud_message` has already bounded and stripped of
//!   control characters. No token, `ssecurity`, `passToken`, `serviceToken`, cookie or
//!   account id exists on that path, so none can be written here.
//! * Each line is bounded again before writing and control characters are removed, so a
//!   hostile server message cannot forge a second line.
//! * The file is capped at [`MAX_DEVICE_DIAGNOSTICS_BYTES`]; at the cap it is rotated once
//!   to `device-diagnostics.log.1`, so a repeated failure cannot grow the profile without
//!   bound.
//! * Every I/O error is ignored: diagnostics must never turn a device-list failure into a
//!   crash or change the typed result the UI sees.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Diagnostics file name inside the app config directory.
pub const DEVICE_DIAGNOSTICS_FILE: &str = "device-diagnostics.log";

/// Single rotation slot name.
pub const DEVICE_DIAGNOSTICS_ROTATED_FILE: &str = "device-diagnostics.log.1";

/// Maximum size of the live diagnostics file before it is rotated (256 KiB).
pub const MAX_DEVICE_DIAGNOSTICS_BYTES: u64 = 256 * 1024;

/// Maximum length of one diagnostics line (characters).
pub const MAX_DEVICE_DIAGNOSTIC_LINE_CHARS: usize = 512;

/// Process-wide sink path, installed once by `main` after the config directory is known.
static SINK_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Installs the diagnostics file location for this process.
///
/// Called once at startup. A second call is ignored: the sink is deliberately fixed for the
/// lifetime of the process so a later subsystem cannot redirect it.
pub fn install(config_dir: &Path) {
    let _ = SINK_PATH.set(config_dir.join(DEVICE_DIAGNOSTICS_FILE));
}

/// Bounds one line and removes control characters.
pub fn bound_device_line(line: &str) -> String {
    let filtered: String = line
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_DEVICE_DIAGNOSTIC_LINE_CHARS)
        .collect();
    filtered.trim().to_string()
}

/// Appends one already-redacted line, when a sink is installed.
///
/// A no-op before [`install`] (unit tests of the cloud mapping do not touch the profile) and
/// on any I/O error.
pub fn append(line: &str) {
    let Some(path) = SINK_PATH.get() else {
        return;
    };
    append_to(path, line);
}

/// Appends one line to `path` with the bounded/rotated policy (the testable core).
pub fn append_to(path: &Path, line: &str) {
    let bounded = bound_device_line(line);
    if bounded.is_empty() {
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    rotate_if_needed(path);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{bounded}");
    }
}

/// Rotates the live file to `.1` once it reaches the cap.
fn rotate_if_needed(path: &Path) {
    let Ok(metadata) = fs::metadata(path) else {
        return;
    };
    if metadata.len() < MAX_DEVICE_DIAGNOSTICS_BYTES {
        return;
    }
    let rotated = path.with_file_name(DEVICE_DIAGNOSTICS_ROTATED_FILE);
    let _ = fs::remove_file(&rotated);
    let _ = fs::rename(path, &rotated);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(path: &Path) -> Vec<String> {
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn appends_one_bounded_control_free_line_per_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir
            .path()
            .join("io.camdeckfork.desktop")
            .join(DEVICE_DIAGNOSTICS_FILE);
        append_to(&path, "stage=device_list class=rejected cloud_code=70016");
        append_to(
            &path,
            &format!(
                "stage=device_list class=rejected cloud_code=70016\nmessage=\"{}\"",
                "x".repeat(4_000)
            ),
        );
        let written = lines(&path);
        assert_eq!(written.len(), 2, "one line per record: {written:?}");
        assert!(written[0].contains("cloud_code=70016"));
        assert!(
            written[1].chars().all(|character| !character.is_control()),
            "control characters must be stripped"
        );
        assert!(
            written[1].len() <= MAX_DEVICE_DIAGNOSTIC_LINE_CHARS,
            "line must be bounded, got {}",
            written[1].len()
        );
    }

    #[test]
    fn rotates_once_at_the_cap_and_keeps_writing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(DEVICE_DIAGNOSTICS_FILE);
        let line = "y".repeat(400);
        for _ in 0..800 {
            append_to(&path, &line);
        }
        let rotated = dir.path().join(DEVICE_DIAGNOSTICS_ROTATED_FILE);
        assert!(rotated.is_file(), "a full file is rotated to .1");
        let live_len = fs::metadata(&path).expect("live file").len();
        assert!(
            live_len < MAX_DEVICE_DIAGNOSTICS_BYTES,
            "the live file restarts below the cap after rotation, got {live_len}"
        );
        assert!(
            lines(&path).last().is_some_and(|last| last == &line),
            "the newest line is in the live file"
        );
        assert!(!dir.path().join("device-diagnostics.log.2").exists());
    }

    #[test]
    fn write_errors_and_uninstalled_sinks_are_ignored() {
        // Before `install`, `append` writes nothing and must not panic.
        append("stage=device_list class=network cloud_code=-");
        // A directory where the file should be makes the append fail; swallowed.
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join(DEVICE_DIAGNOSTICS_FILE)).expect("blocking dir");
        append_to(
            &dir.path().join(DEVICE_DIAGNOSTICS_FILE),
            "stage=device_list class=network",
        );
        // An empty/control-only line is not worth a blank row.
        let path = dir.path().join("sink").join(DEVICE_DIAGNOSTICS_FILE);
        append_to(&path, "   \n\t ");
        assert!(!path.exists(), "a blank line writes nothing");
    }
}
