//! Redacted login diagnostics (C16c).
//!
//! When the QR confirm step fails, the owner needs enough information to tell a real
//! protocol problem from a bug in this client, and it must be safe to paste into an issue
//! or a chat. This module builds that artefact: a **names-only shape report** of the confirm
//! payload (which expected body keys were present, which `location` query parameter names
//! were present, which cookie names the jar held) plus the typed error class and message.
//!
//! # Redaction invariant
//!
//! The shape report never contains a *value*. Names are looked up from fixed allowlists
//! ([`BODY_KEY_NAMES`], [`LOCATION_PARAM_NAMES`], [`COOKIE_NAMES`]) and are emitted only
//! when present, so a hostile or non-standard server cannot smuggle a token through a key
//! name either. The error message is the [`CloudError`] `Display` text, which the error
//! surface already guarantees is secret-free (`crates/micloud/src/error.rs`, "Secret-free
//! invariant"), bounded and control-character stripped.
//!
//! # Sinks
//!
//! [`LoginDiagnostics`] is the sink seam. `camdeck-micloud` itself never writes a file (it
//! is a protocol library and must not know about `%APPDATA%`); the desktop shell implements
//! the bounded, rotated file sink, and tests use an in-memory sink. [`NoLoginDiagnostics`]
//! is the default so a bare [`crate::qr::QrLoginSession`] stays inert.

use crate::error::CloudError;
use crate::http::CookieJar;
use serde_json::Value;
use std::fmt;

/// Maximum length of one diagnostic line (bytes, UTF-8 safe truncation).
///
/// The line is a single log record; bounding it means a hostile server description or a
/// pathological field list cannot grow an unbounded file line.
pub const MAX_DIAGNOSTIC_LINE_CHARS: usize = 512;

/// Expected top-level body keys of an SSO login/confirm payload.
///
/// Presence of these names is reported; their values never are.
pub const BODY_KEY_NAMES: [&str; 16] = [
    "code",
    "desc",
    "description",
    "message",
    "userId",
    "cUserId",
    "passToken",
    "ssecurity",
    "serviceToken",
    "location",
    "qr",
    "loginUrl",
    "lp",
    "captchaUrl",
    "notificationUrl",
    "maskedPhone",
];

/// Expected query parameter names on an SSO `location` URL.
pub const LOCATION_PARAM_NAMES: [&str; 8] = [
    "ssecurity",
    "passToken",
    "serviceToken",
    "userId",
    "cUserId",
    "nonce",
    "sid",
    "_json",
];

/// Cookie names that can carry a login field.
pub const COOKIE_NAMES: [&str; 8] = [
    "serviceToken",
    "yetAnotherServiceToken",
    "passToken",
    "ssecurity",
    "userId",
    "cUserId",
    "deviceId",
    "sdkVersion",
];

/// Redacted, names-only shape report of one confirm payload.
///
/// Every name is a `'static` entry from one of the allowlists above, so formatting this
/// type can never emit a value taken from the network.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PayloadShape {
    /// Expected body keys that were present.
    body_keys: Vec<&'static str>,
    /// Expected `location` query parameter names that were present.
    location_params: Vec<&'static str>,
    /// Allowlisted cookie names the jar held.
    cookie_names: Vec<&'static str>,
}

impl PayloadShape {
    /// Inspects one payload without copying any value.
    ///
    /// `location` is the raw `location` field from the body (may be empty or malformed;
    /// only its query *names* are inspected, never the path or values).
    pub fn inspect(body: &Value, location: Option<&str>, jar: &CookieJar) -> Self {
        let body_keys = BODY_KEY_NAMES
            .iter()
            .copied()
            .filter(|name| body.get(*name).is_some())
            .collect();
        let location_params = location
            .and_then(|raw| url::Url::parse(raw).ok())
            .map(|url| {
                LOCATION_PARAM_NAMES
                    .iter()
                    .copied()
                    .filter(|name| url.query_pairs().any(|(key, _)| key == *name))
                    .collect()
            })
            .unwrap_or_default();
        let cookie_names = COOKIE_NAMES
            .iter()
            .copied()
            .filter(|name| jar.get(name).is_some())
            .collect();
        Self {
            body_keys,
            location_params,
            cookie_names,
        }
    }

    /// Body keys present, in allowlist order.
    pub fn body_keys(&self) -> &[&'static str] {
        &self.body_keys
    }

    /// `location` query parameter names present, in allowlist order.
    pub fn location_params(&self) -> &[&'static str] {
        &self.location_params
    }

    /// Cookie names present, in allowlist order.
    pub fn cookie_names(&self) -> &[&'static str] {
        &self.cookie_names
    }

    /// The names-only shape text used by the log line and the IPC detail.
    pub fn summary(&self) -> String {
        let mut text = String::with_capacity(160);
        text.push_str("body_keys=[");
        text.push_str(&self.body_keys.join(","));
        text.push_str("] location_query=[");
        text.push_str(&self.location_params.join(","));
        text.push_str("] cookies=[");
        text.push_str(&self.cookie_names.join(","));
        text.push(']');
        text
    }

    /// Shape text prefixed with the missing required fields (the UI detail).
    pub fn missing_detail(&self, missing: &[&'static str]) -> String {
        let mut text = String::with_capacity(160);
        if missing.is_empty() {
            text.push_str("missing=-");
        } else {
            text.push_str("missing=");
            text.push_str(&missing.join(","));
        }
        text.push(' ');
        text.push_str(&self.summary());
        bound_text(&text, MAX_DIAGNOSTIC_LINE_CHARS)
    }
}

/// Sink for redacted login diagnostic lines.
///
/// Implementations must never interpret or re-format the line: it is already bounded,
/// control-character-free and names-only. Writing must not block or fail the login flow;
/// a sink error is swallowed by the caller.
pub trait LoginDiagnostics: Send + Sync + fmt::Debug {
    /// Records one diagnostic line (without a trailing newline).
    fn record(&self, line: &str);
}

/// Diagnostics sink that discards everything (the library default).
#[derive(Debug, Default)]
pub struct NoLoginDiagnostics;

impl LoginDiagnostics for NoLoginDiagnostics {
    fn record(&self, _line: &str) {}
}

/// Formats the one-line diagnostic written for a failed confirm step.
///
/// Layout (stable for the runbook and for tests):
///
/// ```text
/// <RFC3339 UTC> stage=<stage> class=<class> missing=<a,b|-> body_keys=[..]
///   location_query=[..] cookies=[..] error="<bounded Display of CloudError>"
/// ```
///
/// The message is the typed error text; `missing` and the three name lists come from the
/// allowlisted [`PayloadShape`], so no token or account-id value can appear.
pub fn format_login_failure_line(
    now_ms: i64,
    stage: &str,
    error: &CloudError,
    shape: &PayloadShape,
    missing: &[&'static str],
) -> String {
    format_login_event_line(
        now_ms,
        stage,
        error.class().as_str(),
        &error.to_string(),
        shape,
        missing,
    )
}

/// Formats one diagnostic line for an event whose class is already known.
///
/// Used for QR session-lifecycle ends, where the wire-visible reason is the *mapped* one
/// (`timeout` = "the session ended, scan again"), not the internal `CloudError` class.
/// Everything else about the layout and the redaction rules is identical to
/// [`format_login_failure_line`].
pub fn format_login_event_line(
    now_ms: i64,
    stage: &str,
    class: &str,
    message: &str,
    shape: &PayloadShape,
    missing: &[&'static str],
) -> String {
    let mut line = format!(
        "{} stage={} class={} missing={} {} error=\"{}\"",
        format_utc_timestamp_ms(now_ms),
        sanitize_token(stage, 48),
        sanitize_token(class, 48),
        if missing.is_empty() {
            "-".to_string()
        } else {
            missing.join(",")
        },
        shape.summary(),
        sanitize_token(message, 200),
    );
    line = bound_text(&line, MAX_DIAGNOSTIC_LINE_CHARS);
    line
}

/// Formats the install-time refresh outcome of a QR login (C16e).
///
/// One line, names and outcome words only:
///
/// ```text
/// 2026-01-01T00:00:00.000Z stage=install_refresh identity=body-userId token_source=refreshed refresh=succeeded sso_code=-
/// ```
///
/// This exists because the token *source* is the thing the old code could not tell: whether a
/// session signed with the pair the QR confirm payload supplied or with an exchanged one, which
/// is what decides how to read a later refusal. `identity` names which field supplied the
/// `userId` that `serviceLogin` received (C16e repair R1: a numeric `userId` used to fall
/// through to `cUserId`, a different identifier), and `sso_code` is the number the exchange
/// returned.
///
/// Carries no token, `ssecurity`, cookie or account id — only names and numbers.
pub fn format_install_refresh_line(
    now_ms: i64,
    identity_source: Option<&'static str>,
    token_source: &str,
    refresh: Option<&str>,
    sso_code: Option<i64>,
) -> String {
    let line = format!(
        "{} stage=install_refresh identity={} token_source={} refresh={} sso_code={}",
        format_utc_timestamp_ms(now_ms),
        identity_source.unwrap_or("-"),
        sanitize_token(token_source, 32),
        refresh.unwrap_or("not-attempted"),
        sso_code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "-".to_string())
    );
    bound_text(&line, MAX_DIAGNOSTIC_LINE_CHARS)
}

/// Formats Unix milliseconds as an RFC 3339 UTC timestamp with millisecond precision.
///
/// Implemented locally (civil-from-days) so the protocol crate does not take a date/time
/// dependency. Negative or out-of-range input is clamped to the Unix epoch.
pub fn format_utc_timestamp_ms(now_ms: i64) -> String {
    let ms = now_ms.max(0);
    let total_seconds = ms / 1_000;
    let millis = ms % 1_000;
    let days = total_seconds / 86_400;
    let second_of_day = total_seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = second_of_day / 3_600;
    let minute = (second_of_day % 3_600) / 60;
    let second = second_of_day % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 → proleptic Gregorian date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

/// Strips control characters and bounds one field of the diagnostic line.
///
/// Used for the fixed stage token and the error message (a server-supplied `desc` can reach
/// it through [`CloudError::Rejected`]); the message is already bounded by the SSO
/// classifier, this is the second, final bound.
fn sanitize_token(text: &str, max_bytes: usize) -> String {
    let filtered: String = text
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    bound_text(&filtered, max_bytes)
}

/// Truncates `text` to at most `max_bytes` on a UTF-8 character boundary.
///
/// The ellipsis marks a cut; `crates/micloud/src/http.rs` has the same helper for URLs, kept
/// private there because the diagnostic bound must be independently testable here.
pub fn bound_text(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut bounded = text[..end].to_string();
    bounded.push('…');
    bounded
}

/// Strips control characters and bounds one diagnostic line before a sink writes it.
pub fn bound_diagnostic_line(line: &str) -> String {
    let filtered: String = line
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    bound_text(&filtered, MAX_DIAGNOSTIC_LINE_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::HttpResponse;
    use serde_json::json;

    fn jar_with(cookies: &[(&str, &str)]) -> CookieJar {
        let mut jar = CookieJar::new();
        let headers = cookies
            .iter()
            .map(|(name, value)| {
                (
                    "set-cookie".to_string(),
                    format!("{name}={value}; Path=/; HttpOnly"),
                )
            })
            .collect();
        jar.store_from(&HttpResponse::new(200, headers, Vec::new()));
        jar
    }

    #[test]
    fn timestamps_are_rfc3339_utc_with_milliseconds() {
        assert_eq!(format_utc_timestamp_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_utc_timestamp_ms(1_765_000_000_123),
            "2025-12-06T05:46:40.123Z"
        );
        assert_eq!(
            format_utc_timestamp_ms(1_704_067_200_000),
            "2024-01-01T00:00:00.000Z"
        );
        // Leap day and a negative clamp (never a panic, never a bogus date).
        assert_eq!(
            format_utc_timestamp_ms(1_709_164_800_000),
            "2024-02-29T00:00:00.000Z"
        );
        assert_eq!(format_utc_timestamp_ms(-5), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn shape_reports_names_only_from_the_allowlists() {
        let body = json!({
            "code": 0,
            "location": "https://sts.api.io.mi.com/sts?ssecurity=secret-value&cUserId=42&evil=secret",
            "cUserId": "42",
            "passToken": "pt",
            "unknownField": "should-not-appear"
        });
        let jar = jar_with(&[
            ("serviceToken", "st"),
            ("userId", "42"),
            ("attackerCookie", "secret"),
        ]);
        let shape = PayloadShape::inspect(
            &body,
            Some("https://sts.api.io.mi.com/sts?ssecurity=secret-value&cUserId=42&evil=secret"),
            &jar,
        );
        assert_eq!(
            shape.body_keys(),
            &["code", "cUserId", "passToken", "location"]
        );
        assert_eq!(shape.location_params(), &["ssecurity", "cUserId"]);
        assert_eq!(shape.cookie_names(), &["serviceToken", "userId"]);
        let summary = shape.summary();
        assert!(
            summary.contains("body_keys=[code,cUserId,passToken,location]"),
            "{summary}"
        );
        assert!(
            summary.contains("location_query=[ssecurity,cUserId]"),
            "{summary}"
        );
        assert!(
            summary.contains("cookies=[serviceToken,userId]"),
            "{summary}"
        );
        // Values and unknown names never appear.
        for value in [
            "secret",
            "42",
            "pt",
            "st",
            "unknownField",
            "attackerCookie",
            "evil",
        ] {
            assert!(!summary.contains(value), "{value} leaked into {summary}");
        }
    }

    #[test]
    fn malformed_location_is_ignored_not_echoed() {
        let body = json!({"code": 0});
        let jar = CookieJar::new();
        let shape = PayloadShape::inspect(&body, Some("not a url?token=secret"), &jar);
        assert!(shape.location_params().is_empty());
        assert_eq!(
            shape.summary(),
            "body_keys=[code] location_query=[] cookies=[]"
        );
        assert!(!shape.summary().contains("secret"));
    }

    #[test]
    fn failure_line_is_bounded_control_free_and_names_only() {
        let body = json!({"code": 0, "cUserId": "synthetic-user-id"});
        let jar = jar_with(&[("serviceToken", "synthetic-service-token")]);
        let shape = PayloadShape::inspect(&body, None, &jar);
        let error = CloudError::Protocol(
            "incomplete QR login payload: missing passToken,ssecurity".to_string(),
        );
        let line = format_login_failure_line(
            1_765_000_000_123,
            "confirm_payload",
            &error,
            &shape,
            &["passToken", "ssecurity"],
        );
        assert!(
            line.starts_with("2025-12-06T05:46:40.123Z stage=confirm_payload"),
            "{line}"
        );
        assert!(line.contains("class=protocol"), "{line}");
        assert!(line.contains("missing=passToken,ssecurity"), "{line}");
        assert!(line.contains("body_keys=[code,cUserId]"), "{line}");
        assert!(line.contains("cookies=[serviceToken]"), "{line}");
        assert!(
            line.contains("error=\"cloud protocol violation: incomplete QR login payload"),
            "{line}"
        );
        // No value from the payload may appear.
        for value in ["synthetic-user-id", "synthetic-service-token"] {
            assert!(!line.contains(value), "{value} leaked into {line}");
        }
        assert_eq!(
            line.chars().count(),
            line.chars().filter(|c| *c != '\n').count()
        );
        assert!(
            line.len() <= MAX_DIAGNOSTIC_LINE_CHARS + 4,
            "{}",
            line.len()
        );

        // A hostile server description is control-stripped and bounded.
        let hostile = CloudError::Rejected {
            code: 1,
            message: format!("bad\u{0}desc {}", "x".repeat(2_000)),
        };
        let line = format_login_failure_line(0, "confirm_status", &hostile, &shape, &[]);
        assert!(!line.contains('\u{0}'), "{line}");
        assert!(
            line.len() <= MAX_DIAGNOSTIC_LINE_CHARS + 4,
            "{}",
            line.len()
        );
    }

    #[test]
    fn missing_detail_is_redacted_and_bounded() {
        let shape = PayloadShape {
            body_keys: vec!["code"],
            ..Default::default()
        };
        let detail = shape.missing_detail(&["userId", "passToken", "ssecurity", "serviceToken"]);
        assert!(detail.starts_with("missing=userId,passToken,ssecurity,serviceToken"));
        assert!(detail.contains("body_keys=[code]"));
        assert!(detail.len() <= MAX_DIAGNOSTIC_LINE_CHARS);

        // A very long field list is truncated on a character boundary, never panics.
        let wide = PayloadShape {
            cookie_names: vec!["serviceToken"; 200],
            ..Default::default()
        };
        let detail = wide.missing_detail(&["ssecurity"]);
        assert!(detail.len() <= MAX_DIAGNOSTIC_LINE_CHARS + 4);
        assert!(detail.ends_with('…'));
    }

    #[test]
    fn no_sink_is_inert_and_public_sink_receives_the_line() {
        NoLoginDiagnostics.record("ignored");
        #[derive(Debug, Default)]
        struct Capture(std::sync::Mutex<Vec<String>>);
        impl LoginDiagnostics for Capture {
            fn record(&self, line: &str) {
                self.0.lock().expect("lock").push(line.to_string());
            }
        }
        let capture = Capture::default();
        capture.record("a line");
        assert_eq!(capture.0.lock().expect("lock").len(), 1);
    }
}
