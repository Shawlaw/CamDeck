//! Bounded, rotated, redacted player + engine diagnostics (C17).
//!
//! # Why this exists
//!
//! The owner asked: if one camera's stream freezes, can it be told from a log, and can the
//! user recover it? Before C17 the honest answer was no: the only logs were the narrow
//! login/device-list files, the engine child's stdout/stderr were discarded, the controller
//! only accumulated maxima and the stats ring buffer was never persisted or readable. A
//! frozen tile therefore produced **no artefact at all**, and the engine's own output was
//! lost in a release build (no console).
//!
//! This module is the one structured record for playback and engine lifecycles:
//!
//! ```text
//! %APPDATA%\io.camdeckfork.desktop\player-diagnostics.log        (live, cap 256 KiB)
//! %APPDATA%\io.camdeckfork.desktop\player-diagnostics.log.1      (one rotation slot)
//! ```
//!
//! Every line is `{RFC3339 UTC} source=<player|engine> event=<name> k=v ...`; engine output
//! lines carry the child's text in `line="..."`. The file is capped at
//! [`MAX_SESSION_DIAGNOSTICS_BYTES`] and rotated once to `.log.1`, so the on-disk bound is
//! about 512 KiB even if the engine or the renderer reports in a loop.
//!
//! # Redaction invariant
//!
//! * Player events are built from **closed vocabularies and numbers** (tile index, phase
//!   name, transport name, codec family, receiver/reader counters, seconds). Stream ids are
//!   never written: the caller passes a short SHA-256 prefix instead.
//! * Every text field still passes [`camdeck_engine::log::sanitize_field_value`] as defence
//!   in depth: control characters become spaces, URLs become `<url>`, token-shaped runs
//!   become `<redacted>`.
//! * Engine lines arrive already redacted by `camdeck-engine` (`crate::log` there); this
//!   sink applies its own final bound and a last-pass sanitizer, so the file's contents are
//!   independent of which writer produced them.
//! * No token, cookie, account id, device id, URL or QR payload can reach the file by
//!   construction; `services::session_diagnostics::tests` throws token-shaped values at
//!   **every** field of **every** event and asserts none of them is written.
//!
//! # Failure behaviour
//!
//! Diagnostics are best-effort: a missing sink (tests, early startup) or an I/O error is
//! ignored. Diagnostics can never turn a playback failure into a crash or change a typed
//! IPC result.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use camdeck_engine::log::{bound_chars, redact_and_bound, sanitize_field_value};
use camdeck_engine::EngineLogSink;
use camdeck_micloud::diagnostics::format_utc_timestamp_ms;

/// Diagnostics file name inside the app config directory.
pub const SESSION_DIAGNOSTICS_FILE: &str = "player-diagnostics.log";

/// Single rotation slot name.
pub const SESSION_DIAGNOSTICS_ROTATED_FILE: &str = "player-diagnostics.log.1";

/// Maximum size of the live file before it is rotated (256 KiB).
pub const MAX_SESSION_DIAGNOSTICS_BYTES: u64 = 256 * 1024;

/// Maximum length of one diagnostics line (characters).
pub const MAX_SESSION_LOG_LINE_CHARS: usize = 512;

/// Maximum number of lines returned by the in-app diagnostics view.
pub const MAX_DIAGNOSTICS_TAIL_LINES: usize = 200;

/// Process-wide sink path, installed once by `main` after the config directory is known.
static SINK_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Installs the diagnostics file location for this process.
///
/// Called once at startup. A second call is ignored: the sink is deliberately fixed for the
/// lifetime of the process so a later subsystem cannot redirect it.
pub fn install(config_dir: &Path) {
    let _ = SINK_PATH.set(config_dir.join(SESSION_DIAGNOSTICS_FILE));
}

/// The file name (not the full path: the clipboard/evidence payload stays path-free).
pub fn file_name() -> &'static str {
    SESSION_DIAGNOSTICS_FILE
}

/// Current wall clock as Unix milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// One typed value of a diagnostic field.
///
/// Text is the only variant that can carry a string, and it is always sanitized before it
/// reaches a line. Numbers/bools are rendered directly, so a numeric field cannot smuggle
/// text into the record.
#[derive(Debug, Clone, Copy)]
pub enum LogField<'a> {
    /// Bounded, sanitized text from a closed vocabulary (phase/transport/codec/stream hash).
    Text(&'a str),
    /// Non-negative integer.
    Num(u64),
    /// Signed integer (e.g. an exit code).
    Signed(i64),
    /// Boolean.
    Bool(bool),
}

impl LogField<'_> {
    /// Renders the value for the log line.
    fn render(self) -> String {
        match self {
            LogField::Text(text) => sanitize_field_value(text),
            LogField::Num(value) => value.to_string(),
            LogField::Signed(value) => value.to_string(),
            LogField::Bool(value) => value.to_string(),
        }
    }
}

/// Builds one line: `{timestamp} source=... event=... k=v ...`, bounded to one record.
pub fn format_line(now_ms: i64, body: &str) -> String {
    // The timestamp is fixed-width; the body keeps the rest of the line budget.
    let body = redact_and_bound(body, MAX_SESSION_LOG_LINE_CHARS.saturating_sub(32));
    bound_chars(
        &format!("{} {}", format_utc_timestamp_ms(now_ms), body),
        MAX_SESSION_LOG_LINE_CHARS,
    )
}

/// Builds the body of one player/engine lifecycle record (no timestamp).
pub fn format_event(source: &str, event: &str, fields: &[(&str, LogField<'_>)]) -> String {
    let mut body = format!("source={} event={}", vocab_word(source), vocab_word(event));
    for (name, value) in fields {
        body.push(' ');
        body.push_str(&vocab_word(name));
        body.push('=');
        body.push_str(&value.render());
    }
    body
}

/// Keeps a fixed vocabulary word to safe ASCII (never attacker/display text).
fn vocab_word(word: &str) -> String {
    let filtered: String = word
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '_')
        .take(32)
        .collect();
    if filtered.is_empty() {
        "-".to_string()
    } else {
        filtered
    }
}

/// Appends one already-redacted body, with the timestamp and the caps, to `path`.
///
/// This is the testable core: no global state, no panics, all errors swallowed.
pub fn append_event_to(
    path: &Path,
    now_ms: i64,
    source: &str,
    event: &str,
    fields: &[(&str, LogField<'_>)],
) {
    append_body_to(path, &format_event(source, event, fields), now_ms);
}

/// Appends one raw body to `path` (timestamped, sanitized again, bounded, rotated).
pub fn append_body_to(path: &Path, body: &str, now_ms: i64) {
    append_line_to(path, &format_line(now_ms, body));
}

/// Appends one fully formatted line to `path` with the bounded/rotated policy.
pub fn append_line_to(path: &Path, line: &str) {
    let bounded = bound_chars(line, MAX_SESSION_LOG_LINE_CHARS);
    if bounded.trim().is_empty() {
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

/// Records one player lifecycle event through the process-wide sink (no-op before `install`).
pub fn record_event(source: &str, event: &str, fields: &[(&str, LogField<'_>)]) {
    let Some(path) = SINK_PATH.get() else {
        return;
    };
    append_event_to(path, now_ms(), source, event, fields);
}

/// Records one already-formatted event body (`source=… event=… k=v`) through the sink.
///
/// For a caller that must own its field values while formatting them (C21); the body is
/// redacted and bounded again on the way in, exactly like [`record_event`].
pub fn record_body(body: &str) {
    let Some(path) = SINK_PATH.get() else {
        return;
    };
    append_body_to(path, body, now_ms());
}

/// Short stable fingerprint of an opaque id (device, stream, control target).
///
/// The id itself (a device id reveals the camera; a stream id embeds it) never reaches a
/// record, but two records for the same target can still be told apart within one run.
pub fn fingerprint(id: &str) -> String {
    camdeck_security::hashing::sha256_hex(id.as_bytes())
        .chars()
        .take(8)
        .collect()
}

/// C21: the `code` of a typed IPC error, with its `reason`/`field` when the detail carries
/// one (`invalid_argument:no_active_stream`).
///
/// Both parts come from the closed error enum vocabularies — never from engine or cloud
/// response text — so the result is safe to persist next to any operation outcome.
pub fn ipc_error_code(error: &crate::ipc::types::IpcError) -> String {
    let value = serde_json::to_value(error).unwrap_or(serde_json::Value::Null);
    let code = value.get("code").and_then(serde_json::Value::as_str).unwrap_or("unknown");
    let reason = value
        .get("detail")
        .and_then(|detail| detail.get("reason").or_else(|| detail.get("field")))
        .and_then(serde_json::Value::as_str);
    match reason {
        Some(reason) if !reason.is_empty() => format!("{code}:{reason}"),
        _ => code.to_string(),
    }
}

/// Records one already-redacted engine line through the process-wide sink.
fn record_engine_line(line: &str) {
    let Some(path) = SINK_PATH.get() else {
        return;
    };
    append_body_to(path, line, now_ms());
}

/// Rotates the live file to `.1` once it reaches the cap.
fn rotate_if_needed(path: &Path) {
    let Ok(metadata) = fs::metadata(path) else {
        return;
    };
    if metadata.len() < MAX_SESSION_DIAGNOSTICS_BYTES {
        return;
    }
    let rotated = path.with_file_name(SESSION_DIAGNOSTICS_ROTATED_FILE);
    let _ = fs::remove_file(&rotated);
    let _ = fs::rename(path, &rotated);
}

/// Returns the last `max_lines` lines of the live file (oldest first), bounded per line.
///
/// Used by the in-app diagnostics view (`player_diagnostics`). The caller can never ask for
/// an unbounded read: `max_lines` is clamped to [`MAX_DIAGNOSTICS_TAIL_LINES`].
pub fn tail(max_lines: usize) -> Vec<String> {
    match SINK_PATH.get() {
        Some(path) => tail_at(path, max_lines),
        None => Vec::new(),
    }
}

/// Testable tail implementation for one path.
pub fn tail_at(path: &Path, max_lines: usize) -> Vec<String> {
    let limit = max_lines.clamp(1, MAX_DIAGNOSTICS_TAIL_LINES);
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<String> = text
        .lines()
        .rev()
        .take(limit)
        .map(|line| bound_chars(line, MAX_SESSION_LOG_LINE_CHARS))
        .collect();
    lines.reverse();
    lines
}

/// `EngineLogSink` implementation backed by the process-wide diagnostics file.
///
/// The engine crate hands over already-redacted, bounded lines; this sink adds the shared
/// timestamp and the same rotation cap as every other record.
#[derive(Debug, Default)]
pub struct FileEngineLog;

impl EngineLogSink for FileEngineLog {
    fn record(&self, line: &str) {
        record_engine_line(line);
    }
}

/// Returns the engine log sink for this process.
pub fn engine_sink() -> Arc<dyn EngineLogSink> {
    Arc::new(FileEngineLog)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic credential-shaped values, one per field kind.
    const TOKEN_A: &str = "c1.Zml4dHVyZS1zeW50aGV0aWMtdG9rZW4tOTg3NjU0MzI";
    const TOKEN_B: &str = "fixture-synthetic-cookie-51f2e3d4c5b6a798";
    const TOKEN_C: &str = "fixture-synthetic-session-6a5b4c3d2e1f0098";
    const URL_VALUE: &str = "rtsp://fixture-user:fixture-synthetic-pass@127.0.0.1:554/live";
    const NEEDLES: [&str; 4] = [TOKEN_A, TOKEN_B, TOKEN_C, "fixture-synthetic-pass"];

    fn lines(path: &Path) -> Vec<String> {
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn one_timestamped_bounded_line_per_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(SESSION_DIAGNOSTICS_FILE);
        append_body_to(
            &path,
            "source=player event=stream_open tile=0",
            1_765_000_000_123,
        );
        append_body_to(
            &path,
            &format!(
                "source=player event=phase newline\ninjected {}",
                "x".repeat(2_000)
            ),
            1_765_000_001_000,
        );
        let written = lines(&path);
        assert_eq!(written.len(), 2, "one line per record: {written:?}");
        assert!(
            written[0].starts_with("2025-12-06T05:46:40.123Z source=player event=stream_open"),
            "{written:?}"
        );
        assert!(!written[0].contains('\n'));
        assert!(
            written[1].chars().all(|character| !character.is_control()),
            "control characters must be stripped"
        );
        assert!(
            written[1].chars().count() <= MAX_SESSION_LOG_LINE_CHARS,
            "line must be bounded: {} chars",
            written[1].chars().count()
        );
    }

    #[test]
    fn token_shaped_values_in_every_player_field_never_reach_the_file() {
        // Every event the player writes (crates::player + this shell) and every text field
        // it can carry. A hostile value in any of them must not survive.
        let cases: &[(&str, &[(&str, &str)])] = &[
            (
                "stream_open",
                &[
                    ("stream", TOKEN_A),
                    ("transport", TOKEN_B),
                    ("codec", TOKEN_C),
                    ("codec_string", URL_VALUE),
                ],
            ),
            (
                "stream_close",
                &[("phase", TOKEN_A), ("code", TOKEN_B), ("reason", URL_VALUE)],
            ),
            ("stream_reconnect", &[("plan", TOKEN_C)]),
            ("first_frame", &[("transport", TOKEN_A)]),
            (
                "phase",
                &[("from", TOKEN_B), ("to", TOKEN_C), ("code", URL_VALUE)],
            ),
            ("reader_reopen", &[("count", TOKEN_A)]),
            ("stall", &[("phase", TOKEN_B), ("codec", TOKEN_C)]),
            ("stall_recovered", &[("transport", TOKEN_A)]),
            ("tile_error", &[("code", TOKEN_B)]),
            ("engine_observed", &[("state", TOKEN_C)]),
            // C21 main-flow records.
            ("replacement", &[("result", TOKEN_A), ("reason", URL_VALUE)]),
            ("account_restore", &[("result", TOKEN_B), ("code", TOKEN_C)]),
            ("stream_plan", &[("code", TOKEN_A)]),
            ("stream_registered", &[("stream", TOKEN_B), ("model", URL_VALUE)]),
            ("account_engine", &[("step", TOKEN_C), ("code", TOKEN_A)]),
            ("ipc", &[("op", TOKEN_B), ("code", URL_VALUE), ("target", TOKEN_C)]),
        ];
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(SESSION_DIAGNOSTICS_FILE);
        for (event, fields) in cases {
            let hostile: Vec<(&str, LogField<'_>)> = fields
                .iter()
                .map(|(name, value)| (*name, LogField::Text(value)))
                .collect();
            append_event_to(&path, 1_765_000_000_000, "player", event, &hostile);
        }
        let text = fs::read_to_string(&path).expect("file");
        for needle in NEEDLES {
            assert!(
                !text.contains(needle),
                "{needle} leaked into the diagnostics file"
            );
        }
        for event in [
            "stream_open",
            "stream_close",
            "stream_reconnect",
            "first_frame",
            "phase",
            "reader_reopen",
            "stall",
            "stall_recovered",
            "tile_error",
            "engine_observed",
            "replacement",
            "account_restore",
            "stream_plan",
            "stream_registered",
            "account_engine",
            "ipc",
        ] {
            assert!(text.contains(&format!("event={event}")), "{event} missing");
        }
        assert!(
            text.contains("<redacted>") || text.contains("<url>"),
            "{text}"
        );
    }

    #[test]
    fn numeric_fields_cannot_carry_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(SESSION_DIAGNOSTICS_FILE);
        append_event_to(
            &path,
            1_765_000_000_000,
            "player",
            "stall",
            &[
                ("stall_seconds", LogField::Num(13)),
                ("presented_frames", LogField::Num(900)),
                ("width", LogField::Signed(-1)),
                ("stalled", LogField::Bool(true)),
            ],
        );
        let line = lines(&path).pop().expect("line");
        assert!(line.contains("stall_seconds=13"), "{line}");
        assert!(line.contains("presented_frames=900"), "{line}");
        assert!(line.contains("width=-1"), "{line}");
        assert!(line.contains("stalled=true"), "{line}");
    }

    #[test]
    fn fingerprints_and_error_codes_never_carry_the_id_or_free_text() {
        // C21: an opaque id is reduced to a stable short fingerprint ...
        let first = fingerprint("cam_1234567890abcdef");
        assert_eq!(first, fingerprint("cam_1234567890abcdef"));
        assert_eq!(first.len(), 8);
        assert!(first.chars().all(|character| character.is_ascii_hexdigit()));
        assert_ne!(first, fingerprint("cam_1234567890abcdee"));
        assert!(!first.contains("1234567890"));
        // ... and an error code is built from the closed enum vocabularies only.
        assert_eq!(
            ipc_error_code(&crate::ipc::types::IpcError::invalid("sd", "no_active_stream")),
            "invalid_argument:no_active_stream"
        );
        let unavailable = crate::ipc::types::IpcError::unavailable(
            crate::ipc::types::Component::EngineSupervisor,
            crate::ipc::types::UnavailableReason::Unreachable,
        );
        assert_eq!(ipc_error_code(&unavailable), "unavailable:unreachable");
        // The value is sanitized like every text field when it is recorded.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(SESSION_DIAGNOSTICS_FILE);
        append_event_to(
            &path,
            1_765_000_000_000,
            "shell",
            "account_restore",
            &[
                ("result", LogField::Text("error")),
                ("code", LogField::Text(&format!("{TOKEN_A}:x"))),
            ],
        );
        let line = lines(&path).pop().expect("line");
        assert!(!line.contains(TOKEN_A), "{line}");
        assert!(line.contains("<redacted>"), "{line}");
    }

    #[test]
    fn rotates_once_at_the_cap_and_keeps_writing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(SESSION_DIAGNOSTICS_FILE);
        let body = format!(
            "source=engine event=engine_output line=\"{}\"",
            "y".repeat(400)
        );
        for _ in 0..800 {
            append_body_to(&path, &body, 1_765_000_000_000);
        }
        let rotated = dir.path().join(SESSION_DIAGNOSTICS_ROTATED_FILE);
        assert!(rotated.is_file(), "a full file is rotated to .1");
        let live_len = fs::metadata(&path).expect("live file").len();
        assert!(
            live_len < MAX_SESSION_DIAGNOSTICS_BYTES,
            "the live file restarts below the cap after rotation, got {live_len}"
        );
        // Only one rotation slot: the on-disk bound is ~2 × cap (plus at most the one line
        // that crossed the cap before the rotation ran).
        assert!(!dir.path().join("player-diagnostics.log.2").exists());
        let rotated_len = fs::metadata(&rotated).expect("rotated").len();
        assert!(
            rotated_len <= MAX_SESSION_DIAGNOSTICS_BYTES + MAX_SESSION_LOG_LINE_CHARS as u64,
            "rotated file must stay within one line of the cap, got {rotated_len}"
        );
    }

    #[test]
    fn tail_is_bounded_and_ordered_oldest_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(SESSION_DIAGNOSTICS_FILE);
        for index in 0..50u64 {
            append_event_to(
                &path,
                1_765_000_000_000,
                "player",
                "phase",
                &[("tile", LogField::Num(index))],
            );
        }
        let tail = tail_at(&path, 5);
        assert_eq!(tail.len(), 5);
        assert!(tail[0].contains("tile=45"), "{tail:?}");
        assert!(tail[4].contains("tile=49"), "{tail:?}");
        // A caller cannot ask for more than the declared bound.
        assert_eq!(tail_at(&path, 10_000).len(), 50);
        assert!(tail_at(&path, 0).len() == 1, "clamped to at least one line");
        // Missing file → no lines, no panic.
        assert!(tail_at(&dir.path().join("missing.log"), 10).is_empty());
    }

    #[test]
    fn engine_lines_are_timestamped_and_sanitized_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(SESSION_DIAGNOSTICS_FILE);
        let raw = format!(
            "source=engine event=engine_output stream=stderr line=\"src=rtsp://user:{TOKEN_B}@host pass={TOKEN_A}\""
        );
        append_body_to(&path, &raw, 1_765_000_000_000);
        let line = lines(&path).pop().expect("line");
        assert!(line.starts_with("2025-12-06T05:46:40.000Z source=engine event=engine_output"));
        for needle in NEEDLES {
            assert!(!line.contains(needle), "{needle} leaked into {line}");
        }
    }

    #[test]
    fn write_errors_and_uninstalled_sinks_are_ignored() {
        // Before `install`, `record_event`/`tail` are inert and must not panic. (Another
        // test may have installed the process-wide sink already; the behaviour under test
        // here is that neither call panics and that write errors are swallowed.)
        record_event("player", "phase", &[("tile", LogField::Num(0))]);
        let _ = tail(10);
        FileEngineLog.record("source=engine event=engine_start");
        // A directory where the file should be makes the append fail; swallowed.
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join(SESSION_DIAGNOSTICS_FILE)).expect("blocking dir");
        append_event_to(
            &dir.path().join(SESSION_DIAGNOSTICS_FILE),
            1_765_000_000_000,
            "player",
            "phase",
            &[],
        );
        // A blank body is not worth a blank row.
        let path = dir.path().join("sink").join(SESSION_DIAGNOSTICS_FILE);
        append_body_to(&path, "   ", 1_765_000_000_000);
        assert!(fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0) > 0);
    }
}
