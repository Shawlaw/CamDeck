//! Deterministic, secret-free file names.
//!
//! Names are generated only from typed, validated values:
//! `camdeck-<device>-<stream>-<UTC timestamp>-<random>.<ext>`. The device label and stream
//! id are re-validated here (fail closed) so no caller can smuggle a path separator, a
//! control character or a token-shaped value into a file name. Nothing from a user's
//! directory selection is ever interpolated into a name.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::StorageError;

/// Maximum accepted length of one generated name component.
pub const MAX_COMPONENT: usize = 64;

/// Validates a generated **file name** (not a single identifier component).
///
/// Allows dots and a leading dot (temporary/progress names are hidden) but still refuses
/// separators, control characters, `..` and overlong names.
pub fn validate_file_name(name: &str, max: usize) -> Result<(), StorageError> {
    if name.is_empty() || name.len() > max || name == "." || name == ".." {
        return Err(StorageError::InvalidName("file"));
    }
    if name.contains("..") || name.ends_with('.') || name.ends_with(' ') {
        return Err(StorageError::InvalidName("file"));
    }
    if !name.bytes().all(|byte| {
        byte.is_ascii_graphic()
            && !matches!(
                byte,
                b'/' | b'\\' | b':' | b'*' | b'?' | b'"' | b'<' | b'>' | b'|'
            )
    }) {
        return Err(StorageError::InvalidName("file"));
    }
    Ok(())
}

/// Validates one identifier component (`device` or `stream`).
///
/// Accepts ASCII letters, digits, `-`, `_` and `.`, rejects everything else, rejects
/// leading/trailing dots and `..` so the result cannot traverse directories or hide as a
/// Windows special name. Fails closed instead of silently rewriting the value.
pub fn validate_component(field: &'static str, raw: &str) -> Result<(), StorageError> {
    if raw.is_empty() || raw.len() > MAX_COMPONENT {
        return Err(StorageError::InvalidName(field));
    }
    if raw.starts_with('.') || raw.ends_with('.') || raw.contains("..") {
        return Err(StorageError::InvalidName(field));
    }
    if !raw
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(StorageError::InvalidName(field));
    }
    Ok(())
}

/// Formats a Unix millisecond timestamp as a filesystem-safe UTC stamp.
///
/// `20261208T153340Z`: sortable, timezone-explicit and free of `:`/space characters that
/// are illegal or awkward on Windows and exFAT SD cards.
pub fn utc_stamp(now_ms: u64) -> String {
    let seconds = now_ms / 1000;
    let days = (seconds / 86_400) as i64;
    let second_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = second_of_day / 3_600;
    let minute = (second_of_day % 3_600) / 60;
    let second = second_of_day % 60;
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// Howard Hinnant's civil-from-days algorithm (proleptic Gregorian, UTC only).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

/// A short random token for collision-free names (not a security primitive).
pub(crate) fn random_token() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mix = splitmix64(now ^ u64::from(std::process::id()).rotate_left(32));
    format!("{mix:016x}")
}

/// SplitMix64 finalizer: cheap, deterministic given the seed, no dependency.
fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

/// Builds the stem for a snapshot/recording file.
///
/// `device` is optional (the offline/synthetic build has no model label); when absent the
/// literal `cam` is used instead of any account or UID value.
pub fn media_stem(
    kind: &'static str,
    device: Option<&str>,
    stream_id: &str,
    started_at_ms: u64,
) -> Result<String, StorageError> {
    validate_component("device", device.unwrap_or("cam"))?;
    validate_component("stream", stream_id)?;
    if kind.is_empty()
        || !kind
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    {
        return Err(StorageError::InvalidName("kind"));
    }
    Ok(format!(
        "{kind}-{}-{stream_id}-{}-{}",
        device.unwrap_or("cam"),
        utc_stamp(started_at_ms),
        random_token()
    ))
}

/// File extension for one supported media kind.
pub fn extension(kind: &'static str) -> &'static str {
    match kind {
        "snapshot" => "jpg",
        _ => "mp4",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn component_validation_fails_closed() {
        for bad in [
            "",
            "../escape",
            "a/b",
            "a\\b",
            ".hidden",
            "trailing.",
            "a..b",
            "has space",
            "nul\0byte",
            "中文",
            &"a".repeat(MAX_COMPONENT + 1),
        ] {
            assert!(
                validate_component("stream", bad).is_err(),
                "accepted unsafe component {bad:?}"
            );
        }
        assert!(validate_component("stream", "cam_1-lens2.v1").is_ok());
    }

    #[test]
    fn utc_stamp_is_sortable_and_epoch_anchored() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        // 2026-12-08T15:33:40Z, the C09 recording session time.
        assert_eq!(utc_stamp(1_796_744_020_000), "20261208T153340Z");
        // A leap day, to pin the calendar arithmetic.
        assert_eq!(utc_stamp(1_709_164_800_000), "20240229T000000Z");
    }

    #[test]
    fn stems_are_unique_safe_and_stable_in_shape() {
        let first = media_stem(
            "snapshot",
            Some("mijia.camera.1"),
            "cam_123",
            1_796_744_020_000,
        )
        .expect("stem");
        let second = media_stem(
            "snapshot",
            Some("mijia.camera.1"),
            "cam_123",
            1_796_744_020_000,
        )
        .expect("stem");
        assert_ne!(
            first, second,
            "same millisecond must still be collision-free"
        );
        assert!(first.starts_with("snapshot-mijia.camera.1-cam_123-20261208T153340Z-"));
        assert!(first.bytes().all(|byte| byte.is_ascii_graphic()));
        assert!(!first.contains('/') && !first.contains('\\'));
    }

    #[test]
    fn stem_rejects_bad_stream_ids() {
        assert!(media_stem("snapshot", None, "../x", 0).is_err());
        assert!(media_stem("snapshot", Some("../x"), "cam_1", 0).is_err());
    }

    #[test]
    fn extensions_match_supported_formats() {
        assert_eq!(extension("snapshot"), "jpg");
        assert_eq!(extension("recording"), "mp4");
    }
}
