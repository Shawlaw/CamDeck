//! Bounded, rotated, redacted login-diagnostics file (C16c).
//!
//! The owner's live scan failed with "本机登录组件未就绪" and there was no artefact to say *why*.
//! `crates/micloud` now produces a one-line, names-only diagnostic for every confirm
//! failure; this module is the desktop sink that appends those lines to
//! `%APPDATA%\io.camdeckfork.desktop\login-diagnostics.log`.
//!
//! # Safety
//!
//! * The line is built by `camdeck-micloud`'s [`camdeck_micloud::diagnostics`] module: it
//!   holds the timestamp, stage, typed error class/message and a shape report built only
//!   from allowlisted field/parameter/cookie **names**. No token, `ssecurity`, account id or
//!   cookie value can appear. This sink never formats payload data itself.
//! * Each line is bounded again before writing ([`bound_diagnostic_line`]) and control
//!   characters are stripped, so a hostile server description cannot inject new lines.
//! * The file is capped at [`MAX_LOGIN_DIAGNOSTICS_BYTES`]; at the cap it is rotated once to
//!   `login-diagnostics.log.1` (replacing the previous rotation), so a repeated failing scan
//!   cannot grow the profile without bound.
//! * Every I/O error is ignored: diagnostics must never turn a login failure into a crash or
//!   change the typed result the UI sees.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use camdeck_micloud::diagnostics::bound_diagnostic_line;
use camdeck_micloud::LoginDiagnostics;

/// Diagnostics file name inside the app config directory.
pub const LOGIN_DIAGNOSTICS_FILE: &str = "login-diagnostics.log";

/// Single rotation slot name.
pub const LOGIN_DIAGNOSTICS_ROTATED_FILE: &str = "login-diagnostics.log.1";

/// Maximum size of the live diagnostics file before it is rotated (256 KiB).
pub const MAX_LOGIN_DIAGNOSTICS_BYTES: u64 = 256 * 1024;

/// Appends redacted login-diagnostic lines to a file, with a single rotation slot.
#[derive(Debug, Clone)]
pub struct FileLoginDiagnostics {
    path: PathBuf,
}

impl FileLoginDiagnostics {
    /// Creates the sink inside the app config directory (created lazily on first write).
    pub fn in_config_dir(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join(LOGIN_DIAGNOSTICS_FILE),
        }
    }

    /// Absolute path this sink writes.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Rotates the live file to `.1` once it reaches the cap.
    fn rotate_if_needed(&self) {
        let Ok(metadata) = fs::metadata(&self.path) else {
            return;
        };
        if metadata.len() < MAX_LOGIN_DIAGNOSTICS_BYTES {
            return;
        }
        let rotated = self.path.with_file_name(LOGIN_DIAGNOSTICS_ROTATED_FILE);
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(&self.path, &rotated);
    }
}

impl LoginDiagnostics for FileLoginDiagnostics {
    fn record(&self, line: &str) {
        let bounded = bound_diagnostic_line(line);
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        self.rotate_if_needed();
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(file, "{bounded}");
        }
    }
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
        let sink = FileLoginDiagnostics::in_config_dir(&dir.path().join("io.camdeckfork.desktop"));
        assert_eq!(
            sink.path(),
            dir.path()
                .join("io.camdeckfork.desktop")
                .join(LOGIN_DIAGNOSTICS_FILE)
        );
        sink.record("2026-12-08T22:40:12.123Z stage=confirm_payload class=protocol");
        sink.record(&format!(
            "2026-12-08T22:40:13.000Z stage=confirm_payload class=protocol\nerror=\"{}\"",
            "x".repeat(4_000)
        ));
        let written = lines(sink.path());
        assert_eq!(written.len(), 2, "one line per record: {written:?}");
        assert!(written[0].contains("stage=confirm_payload"));
        assert!(
            written[1].chars().all(|character| !character.is_control()),
            "control characters must be stripped"
        );
        assert!(
            written[1].len() <= camdeck_micloud::diagnostics::MAX_DIAGNOSTIC_LINE_CHARS + 4,
            "line must be bounded, got {}",
            written[1].len()
        );
    }

    #[test]
    fn rotates_once_at_the_cap_and_keeps_writing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sink = FileLoginDiagnostics::in_config_dir(dir.path());
        // Fill past the cap with 400-byte lines (about 700 lines).
        let line = "y".repeat(400);
        for _ in 0..800 {
            sink.record(&line);
        }
        let rotated = dir.path().join(LOGIN_DIAGNOSTICS_ROTATED_FILE);
        assert!(rotated.is_file(), "a full file is rotated to .1");
        let live_len = fs::metadata(sink.path()).expect("live file").len();
        assert!(
            live_len < MAX_LOGIN_DIAGNOSTICS_BYTES,
            "the live file restarts below the cap after rotation, got {live_len}"
        );
        // The most recent line is in the live file (append order preserved).
        assert!(
            lines(sink.path()).last().is_some_and(|last| last == &line),
            "the newest line is in the live file"
        );
        // No unbounded accumulation across rotations: at most one rotated slot.
        assert!(!dir.path().join("login-diagnostics.log.2").exists());
        assert!(!dir.path().join("login-diagnostics.log.3").exists());
    }

    #[test]
    fn write_errors_are_ignored_not_propagated() {
        // A directory where the file should be makes the append fail; the sink must swallow
        // it (diagnostics can never break the login flow).
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join(LOGIN_DIAGNOSTICS_FILE)).expect("blocking dir");
        let sink = FileLoginDiagnostics::in_config_dir(dir.path());
        sink.record("stage=confirm_payload class=protocol");
    }
}
