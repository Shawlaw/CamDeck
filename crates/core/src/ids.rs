//! Opaque identifiers.
//!
//! Xiaomi device ids (DID) and session ids are opaque strings for this product. They
//! appear in URLs and IPC payloads, therefore they are validated once here instead of
//! being re-validated at every call site.
//!
//! **Redaction policy:** `Debug`/`Display` for [`CameraId`] deliberately print a
//! redacted form so that a device id cannot leak into a log line or crash report by
//! accident. Callers that genuinely need the raw value use [`CameraId::as_str`].

use serde::{Deserialize, Serialize};
use std::fmt;

/// Identifier of a camera as reported by the device service.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CameraId(String);

impl CameraId {
    /// Creates a camera id, rejecting empty values and control characters.
    pub fn new(raw: impl Into<String>) -> Result<Self, crate::CoreError> {
        let raw = raw.into();
        if raw.is_empty() {
            return Err(crate::CoreError::InvalidInput("camera id is empty".into()));
        }
        if raw.len() > 256 || raw.chars().any(char::is_control) {
            return Err(crate::CoreError::InvalidInput(
                "camera id contains control characters or is too long".into(),
            ));
        }
        Ok(Self(raw))
    }

    /// Raw identifier. Use only where the protocol or IPC contract requires it.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Redacted form suitable for logs and diagnostics.
    pub fn redacted(&self) -> String {
        let len = self.0.chars().count();
        if len <= 4 {
            return "cam-****".to_string();
        }
        let tail: String = self.0.chars().skip(len - 4).collect();
        format!("cam-****{tail}")
    }
}

impl fmt::Debug for CameraId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CameraId({})", self.redacted())
    }
}

impl fmt::Display for CameraId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.redacted())
    }
}

/// Identifier for one live or recorded stream session.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(String);

impl SessionId {
    /// Creates a session id from an opaque token.
    pub fn new(raw: impl Into<String>) -> Result<Self, crate::CoreError> {
        let raw = raw.into();
        if raw.is_empty() || raw.len() > 128 || raw.chars().any(char::is_control) {
            return Err(crate::CoreError::InvalidInput(
                "session id is empty, too long or contains control characters".into(),
            ));
        }
        Ok(Self(raw))
    }

    /// Raw identifier.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SessionId({})", self.0)
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_id_rejects_empty_and_control() {
        assert!(CameraId::new("").is_err());
        assert!(CameraId::new("abc\u{0000}").is_err());
        assert!(CameraId::new("x".repeat(257)).is_err());
    }

    #[test]
    fn camera_id_display_is_redacted() {
        let id = CameraId::new("123456789").expect("valid id");
        assert_eq!(id.as_str(), "123456789");
        assert_eq!(id.redacted(), "cam-****6789");
        assert!(!format!("{id}").contains("123456789"));
        assert!(!format!("{id:?}").contains("123456789"));
    }

    #[test]
    fn short_camera_id_is_fully_redacted() {
        let id = CameraId::new("abc").expect("valid id");
        assert_eq!(id.redacted(), "cam-****");
    }

    #[test]
    fn session_id_rejects_control_chars() {
        assert!(SessionId::new("").is_err());
        assert!(SessionId::new("a\nb").is_err());
        assert!(SessionId::new("ok-123").is_ok());
    }
}
