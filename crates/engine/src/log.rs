//! Bounded, redacted engine log seam (C17).
//!
//! Before C17 the supervisor discarded the engine child's stdout/stderr (`Stdio::null()`)
//! and the shell persisted nothing about the engine lifecycle, so an engine-side failure
//! left no artefact after the fact. This module is the **sink seam**: `camdeck-engine`
//! formats one bounded, names-and-numbers-only line per lifecycle event or engine output
//! line and hands it to an [`EngineLogSink`]. The library never learns about the app config
//! directory; the desktop shell implements the rotated file sink (the same design as
//! `camdeck-micloud`'s login diagnostics).
//!
//! # Redaction invariant
//!
//! Engine output is third-party text (go2rtc/patch logs) and may contain a source URL with
//! embedded credentials, a pass token, a cookie or a session key. Every line therefore goes
//! through [`redact_and_bound`] before it can reach a sink:
//!
//! * control characters are replaced with spaces (a hostile line cannot forge a second
//!   line), and the line is bounded to [`MAX_ENGINE_LOG_LINE_CHARS`] characters;
//! * a URL token (`scheme://...`) becomes `<url>` — this is what covers an RTSP/Xiaomi
//!   source address with an embedded user or pass token;
//! * a `key=value`/`key:value` token whose key names a credential (token, pass token,
//!   `ssecurity`, `serviceToken`, cookie, authorization, session key, signature) keeps the
//!   key and loses the value;
//! * a long token-shaped run (32+ characters of base64/URL-safe alphabet containing a
//!   digit) becomes `<redacted>`.
//!
//! The sink implementation must treat the line as opaque: it may add a timestamp and its
//! own final bound, but it must not interpret the text.
//!
//! # Bounded output
//!
//! `Stdio::piped()` means a chatty engine could otherwise make the supervisor copy without
//! limit. [`crate::supervisor`] forwards at most [`ENGINE_OUTPUT_LINE_BUDGET`] lines per
//! child and then records one `event=engine_output_truncated` line; the file sink
//! additionally rotates at a fixed cap.
//!
//! # Timestamps
//!
//! Lines produced here carry **no** timestamp: the sink owns the wall clock (one writer,
//! one format). Formatting a timestamp locally would duplicate the shell's formatter.

use std::fmt;

/// Maximum length (characters) of one engine log line.
///
/// A line is one record; bounding it means a hostile or pathological engine line cannot
/// grow a record or a file line without bound.
pub const MAX_ENGINE_LOG_LINE_CHARS: usize = 512;

/// Maximum engine stdout/stderr lines forwarded per spawned child.
///
/// With [`MAX_ENGINE_LOG_LINE_CHARS`] this bounds one engine run to about 1 MiB of copied
/// text before the sink's own rotation cap applies; an engine that logs in a loop cannot
/// fill the disk through this pipe.
pub const ENGINE_OUTPUT_LINE_BUDGET: usize = 2_000;

/// Key fragments that mark the **value** of a `key=value` pair as a credential.
const SENSITIVE_KEY_FRAGMENTS: [&str; 12] = [
    "token",
    "password",
    "secret",
    "ssecurity",
    "cookie",
    "authorization",
    "session_key",
    "apikey",
    "api_key",
    "signature",
    "passwd",
    "pass",
];

/// Sink for redacted engine log lines.
///
/// Implementations must never interpret or re-format the line and must never fail the
/// supervisor: a write error is swallowed by the supervisor. The desktop shell implements
/// the rotated file sink; tests use an in-memory capture.
pub trait EngineLogSink: Send + Sync + fmt::Debug {
    /// Records one already-redacted, bounded line (without a trailing newline).
    fn record(&self, line: &str);
}

/// Sink that discards everything (the library default).
#[derive(Debug, Default)]
pub struct NoEngineLog;

impl EngineLogSink for NoEngineLog {
    fn record(&self, _line: &str) {}
}

/// Truncates `text` to at most `max_chars` characters on a character boundary.
pub fn bound_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut bounded: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    bounded.push('…');
    bounded
}

/// Strips control characters (replaced with a space) and bounds one line.
pub fn bound_line(text: &str, max_chars: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    bound_chars(cleaned.trim(), max_chars)
}

/// Redacts one whitespace-delimited token (URL / credential pair / token-shaped run).
fn redact_token(token: &str) -> String {
    if token.contains("://") {
        return "<url>".to_string();
    }
    for separator in ['=', ':'] {
        if let Some(index) = token.find(separator) {
            let key = token[..index]
                .trim_matches(|character| character == '"' || character == '\'')
                .to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            if SENSITIVE_KEY_FRAGMENTS
                .iter()
                .any(|fragment| key.contains(fragment))
            {
                if token[index + 1..].is_empty() {
                    return token.to_string();
                }
                return format!("{}=<redacted>", &token[..index]);
            }
        }
    }
    redact_opaque_runs(token)
}

/// Whether `character` can appear in an opaque token run (base64/URL-safe alphabet).
fn is_opaque_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '=' | '_' | '-' | '.')
}

/// Replaces every long, token-shaped run inside `token`, keeping its punctuation.
///
/// This is what catches a secret glued to JSON punctuation. Short words and numbers
/// (`code`, `401`, `next`) are untouched, so the record stays readable and bounded.
fn redact_opaque_runs(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    let mut run = String::new();
    fn flush(run: &mut String, out: &mut String) {
        if run.is_empty() {
            return;
        }
        if is_token_shaped(run) {
            out.push_str("<redacted>");
        } else {
            out.push_str(run);
        }
        run.clear();
    }
    for character in token.chars() {
        if is_opaque_char(character) {
            run.push(character);
        } else {
            flush(&mut run, &mut out);
            out.push(character);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// Whether `token` looks like an opaque credential (long, base64/URL-safe, has a digit).
fn is_token_shaped(token: &str) -> bool {
    if token.chars().count() < 32 {
        return false;
    }
    token.chars().all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '=' | '_' | '-' | '.')
    }) && token.chars().any(|character| character.is_ascii_digit())
}

/// Redacts and bounds one line of third-party text.
///
/// The result contains no control characters, no URL, no credential value and no
/// token-shaped run, and is at most `max_chars` characters long.
pub fn redact_and_bound(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let mut out = String::with_capacity(cleaned.len().min(max_chars.saturating_mul(2)));
    for (index, token) in cleaned.split_whitespace().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        out.push_str(&redact_token(token));
    }
    bound_chars(&out, max_chars)
}

/// Sanitizes one field value: control-free, credential-redacted and bounded to 64 chars.
///
/// Used for the numeric/enum-shaped fields this crate logs: even if a caller passes a
/// hostile value, it cannot inject a line break or a secret into the record.
pub fn sanitize_field_value(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let redacted = if cleaned.contains("://") {
        "<url>".to_string()
    } else if is_token_shaped(cleaned.trim()) {
        "<redacted>".to_string()
    } else {
        cleaned
    };
    bound_chars(redacted.trim(), 64)
}

/// Keeps a fixed-vocabulary word (`event`, `stream`, field name) to safe ASCII.
fn safe_word(word: &str) -> String {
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

/// Formats one engine lifecycle event: `source=engine event=<name> k=v ...`.
///
/// Every field value is sanitized ([`sanitize_field_value`]) and the whole line is bounded,
/// so the record contains names and numeric codes only.
pub fn format_engine_lifecycle_line(event: &str, fields: &[(&str, String)]) -> String {
    let mut line = format!("source=engine event={}", safe_word(event));
    for (name, value) in fields {
        line.push(' ');
        line.push_str(&safe_word(name));
        line.push('=');
        line.push_str(&sanitize_field_value(value));
    }
    redact_and_bound(&line, MAX_ENGINE_LOG_LINE_CHARS)
}

/// Formats one captured engine stdout/stderr line.
///
/// The third-party text is redacted and bounded; the `stream` word (`stdout`/`stderr`) is
/// a fixed vocabulary chosen by the supervisor, never by the child.
pub fn format_engine_output_line(stream: &str, raw: &str) -> String {
    let body = redact_and_bound(raw, MAX_ENGINE_LOG_LINE_CHARS - 64);
    format!(
        "source=engine event=engine_output stream={} line=\"{}\"",
        safe_word(stream),
        body
    )
}

/// Formats the truncation marker written once when a child exceeds the output budget.
pub fn format_engine_output_truncated_line(forwarded: usize) -> String {
    format_engine_lifecycle_line(
        "engine_output_truncated",
        &[("forwarded_lines", forwarded.to_string())],
    )
}

/// Stable class name for a supervisor failure, safe to log (no path, no message text).
pub fn supervisor_error_class(error: &crate::supervisor::SupervisorError) -> &'static str {
    use crate::supervisor::SupervisorError as Error;
    match error {
        Error::RelativeBinaryPath => "relative_binary_path",
        Error::InvalidBinaryPath => "invalid_binary_path",
        Error::RelativeWorkingDirectory => "relative_working_directory",
        Error::BinaryMissing(_) => "binary_missing",
        Error::Job(_) => "job_object",
        Error::Spawn(_) => "spawn",
        Error::Handshake(_) => "handshake",
        Error::Config(_) => "config",
        Error::Health(_) => "health",
        Error::StartupTimeout => "startup_timeout",
        Error::ExitedDuringStartup { .. } => "exited_during_startup",
        Error::Failed { .. } => "failed",
        Error::NotRunning => "not_running",
        Error::StopTimeout => "stop_timeout",
        Error::SupervisorTaskFailed => "supervisor_task_failed",
        Error::Unsupported => "unsupported",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic credential-shaped values that must never survive into a record.
    const TOKEN_A: &str = "c1.Zml4dHVyZS1zeW50aGV0aWMtdG9rZW4tYTFiMmMzZDQ";
    const TOKEN_B: &str = "fixture-synthetic-session-key-9f8e7d6c5b4a3210";
    const TOKEN_C: &str = "Zml4dHVyZS1wYXNzLXRva2VuLTQ1Njc4OWFiY2RlZg";
    const SECURITY_VALUE: &str = "fixture-synthetic-ssecurity-value";
    const COOKIE_VALUE: &str = "fixture-synthetic-cookie-value";

    const NEEDLES: [&str; 5] = [TOKEN_A, TOKEN_B, TOKEN_C, SECURITY_VALUE, COOKIE_VALUE];

    fn assert_clean(line: &str) {
        for needle in NEEDLES {
            assert!(!line.contains(needle), "{needle} leaked into {line}");
        }
        assert!(
            !line.chars().any(|character| character.is_control()),
            "control character in {line}"
        );
        assert!(
            line.chars().count() <= MAX_ENGINE_LOG_LINE_CHARS + 4,
            "line not bounded: {} chars",
            line.chars().count()
        );
    }

    #[test]
    fn sensitive_pairs_lose_their_value_but_keep_the_key() {
        let raw = format!(
            "open pass_token={TOKEN_A} serviceToken:{TOKEN_C} ssecurity={SECURITY_VALUE} \
             cookie={COOKIE_VALUE} authorization=Bearer"
        );
        let line = redact_and_bound(&raw, MAX_ENGINE_LOG_LINE_CHARS);
        for key in [
            "pass_token",
            "serviceToken",
            "ssecurity",
            "cookie",
            "authorization",
        ] {
            assert!(line.contains(key), "{key} missing from {line}");
        }
        assert_clean(&line);
        assert!(line.matches("<redacted>").count() >= 4, "{line}");
    }

    #[test]
    fn urls_and_token_shaped_runs_are_redacted() {
        let raw =
            format!("source=rtsp://camera-user:{TOKEN_B}@10.0.0.5:554/live retry after {TOKEN_B}");
        let line = redact_and_bound(&raw, MAX_ENGINE_LOG_LINE_CHARS);
        assert!(line.contains("<url>"), "{line}");
        assert_clean(&line);

        // A long opaque run with no key is still a credential shape.
        let line = redact_and_bound(&format!("key {TOKEN_B}"), MAX_ENGINE_LOG_LINE_CHARS);
        assert!(line.contains("<redacted>"), "{line}");
        assert_clean(&line);
    }

    #[test]
    fn json_glued_opaque_values_are_redacted_with_punctuation_kept() {
        // Synthetic value in the shape the owner's log had: a long opaque value glued to
        // JSON quotes/colons/braces/commas, inside one whitespace-delimited token.
        let opaque = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
        let raw = format!(r#"{{"code":401,"auth":"{opaque}","next":"ok"}}"#);
        let line = redact_and_bound(&raw, MAX_ENGINE_LOG_LINE_CHARS);
        assert!(!line.contains(opaque), "{line}");
        assert!(line.contains("<redacted>"), "{line}");
        // Punctuation and harmless fields survive, so the record is still readable.
        assert!(line.contains("\"code\":401"), "{line}");
        assert!(line.contains("\"next\":\"ok\""), "{line}");
        assert_clean(&line);
    }

    #[test]
    fn json_glued_secret_pairs_lose_their_value() {
        // A secret-keyed pair whose value is too short to look token-shaped.
        let raw = r#"{"pass_token":"shortvalue","x":"y"}"#;
        let line = redact_and_bound(raw, MAX_ENGINE_LOG_LINE_CHARS);
        assert!(!line.contains("shortvalue"), "{line}");
        assert_clean(&line);
    }

    #[test]
    fn punctuation_and_plain_numbers_are_not_over_redacted() {
        let raw = r#"{"code":401,"count":12,"ok":true}"#;
        assert_eq!(redact_and_bound(raw, MAX_ENGINE_LOG_LINE_CHARS), raw);
    }

    #[test]
    fn control_characters_cannot_forge_a_second_record() {
        let raw = "first\r\nsource=engine event=engine_running pid=1\u{0}third";
        let line = redact_and_bound(raw, MAX_ENGINE_LOG_LINE_CHARS);
        assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
        assert_clean(&line);
    }

    #[test]
    fn long_lines_are_bounded_on_a_character_boundary() {
        let raw = "é".repeat(4_000);
        let line = redact_and_bound(&raw, MAX_ENGINE_LOG_LINE_CHARS);
        assert!(line.chars().count() <= MAX_ENGINE_LOG_LINE_CHARS);
        assert!(line.ends_with('…'));
    }

    #[test]
    fn lifecycle_and_output_lines_are_names_and_codes_only() {
        let line = format_engine_lifecycle_line(
            "engine_running",
            &[
                ("attempt", "0".to_string()),
                ("pid", "4242".to_string()),
                ("port", "53001".to_string()),
            ],
        );
        assert_eq!(
            line,
            "source=engine event=engine_running attempt=0 pid=4242 port=53001"
        );
        assert_clean(&line);

        let raw = format!(
            "warn src=rtsp://camera-user:{TOKEN_B}@127.0.0.1/x pass_token={TOKEN_A} \
             cookie={COOKIE_VALUE} ssecurity={SECURITY_VALUE}"
        );
        let line = format_engine_output_line("stderr", &raw);
        assert!(
            line.starts_with("source=engine event=engine_output stream=stderr"),
            "{line}"
        );
        assert_clean(&line);

        // A hostile "event" or field name cannot escape the fixed vocabulary either.
        let line = format_engine_lifecycle_line(
            "event=evil\nsource=player",
            &[("k\nv", TOKEN_C.to_string())],
        );
        assert_clean(&line);
        assert!(!line.contains('\n'), "{line}");
    }

    #[test]
    fn output_budget_marker_is_a_lifecycle_line() {
        assert_eq!(
            format_engine_output_truncated_line(ENGINE_OUTPUT_LINE_BUDGET),
            format!(
                "source=engine event=engine_output_truncated forwarded_lines={ENGINE_OUTPUT_LINE_BUDGET}"
            )
        );
    }

    #[test]
    fn no_sink_is_inert() {
        NoEngineLog.record("dropped");
    }
}
