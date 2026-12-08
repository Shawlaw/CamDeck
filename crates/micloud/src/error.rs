//! Typed error surface and the error-classification table.
//!
//! # Why a classification enum
//!
//! Upstream (`micloud.py`) raises `RuntimeError`/`urllib` exceptions and the UI cannot
//! tell "retry later" from "re-scan the QR code". The port therefore carries one class
//! per failure, decided once at the boundary, so retry policy, UI copy and logging all
//! agree.
//!
//! | Class | Meaning | Retryable | Source |
//! |---|---|---|---|
//! | [`ErrorClass::Network`] | DNS/connect/reset, no HTTP response | yes | `micloud.py:218-227` (transient) |
//! | [`ErrorClass::Timeout`] | connect/read/overall deadline exceeded | yes | `micloud.py:149`, `:218-224` |
//! | [`ErrorClass::Tls`] | certificate/handshake failure | **no** | (fork rule: never disable TLS) |
//! | [`ErrorClass::AuthExpired`] | 401 and the refresh did not produce a token | **no** | `micloud.py:306-308`, `:343-346` |
//! | [`ErrorClass::InvalidCredentials`] | SSO rejected user/password/passToken | **no** | `micloud.py:152-155`, `:277-278` |
//! | [`ErrorClass::PermissionDenied`] | HTTP 403 from the cloud | **no** | new (fail closed) |
//! | [`ErrorClass::RateLimited`] | HTTP 429 (+ optional `Retry-After`) | yes | new (observed cloud behaviour) |
//! | [`ErrorClass::Server`] | HTTP 5xx | yes | `micloud.py:342-346` (only 401 handled) |
//! | [`ErrorClass::Client`] | other HTTP 4xx | **no** | new |
//! | [`ErrorClass::Protocol`] | malformed JSON/base64/shape | **no** | `micloud.py:350-351` |
//! | [`ErrorClass::Rejected`] | cloud `code != 0` / device `result.code != 0` | **no** | `micloud.py:382-395` |
//! | [`ErrorClass::CaptchaRequired`] | SSO wants a captcha answer | **no** (needs input) | `engine_patch` `apiAuth` captcha form field |
//! | [`ErrorClass::TwoFactorRequired`] | SSO wants a verification code | **no** (needs input) | `engine_patch` `apiAuth` verify form field |
//! | [`ErrorClass::QrExpired`] | QR session timed out / cancelled upstream | **no** | `micloud.py:229-230` |
//! | [`ErrorClass::NotConfigured`] | missing token/region/secret store | **no** | `micloud.py:306-308`, `:451-452` |
//!
//! Only `Network`, `Timeout`, `RateLimited` and `Server` are retried
//! ([`CloudError::is_retryable`]); an authentication failure is never retried
//! (`micloud.py:343-346` retries exactly once *after a successful refresh*, which is a
//! different thing: the retry carries a new credential).
//!
//! # Secret-free invariant
//!
//! No variant may carry a token, password, `ssecurity` or cookie value. Variants carry
//! an HTTP status, a Xiaomi business code, a bounded diagnostic string taken from a
//! transport error with the URL stripped (`reqwest::Error::without_url`), or an SSO
//! challenge marker (a captcha image URL is not a credential). `Debug` is derived, so
//! the invariant is reviewable variant by variant.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;

/// Coarse failure class used by retry policy, UI copy and logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    /// No HTTP response: DNS, connect, reset, proxy refusal.
    Network,
    /// A connect or read deadline elapsed.
    Timeout,
    /// TLS handshake or certificate validation failed.
    Tls,
    /// The credential was rejected by the cloud and could not be refreshed.
    AuthExpired,
    /// SSO rejected the supplied user/password/passToken.
    InvalidCredentials,
    /// The cloud answered 403.
    PermissionDenied,
    /// The cloud answered 429; `Retry-After` may be present.
    RateLimited,
    /// The cloud answered 5xx.
    Server,
    /// Any other 4xx answer (bad request, unknown path).
    Client,
    /// The response did not match the protocol (JSON, base64, field types).
    Protocol,
    /// The cloud answered with a non-zero business code.
    Rejected,
    /// SSO wants a captcha answer before it will continue.
    CaptchaRequired,
    /// SSO wants a two-factor verification code before it will continue.
    TwoFactorRequired,
    /// The QR login session expired or was cancelled.
    QrExpired,
    /// The client is not usable (no token, no secret store, unknown region).
    NotConfigured,
}

impl ErrorClass {
    /// Whether a bounded retry with backoff is allowed for this class.
    ///
    /// Auth, protocol and input errors are terminal: retrying them burns the account's
    /// rate budget and hides the real problem from the user.
    pub fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::Network | Self::Timeout | Self::RateLimited | Self::Server
        )
    }

    /// Stable lowercase identifier for logs and IPC payloads.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Timeout => "timeout",
            Self::Tls => "tls",
            Self::AuthExpired => "auth_expired",
            Self::InvalidCredentials => "invalid_credentials",
            Self::PermissionDenied => "permission_denied",
            Self::RateLimited => "rate_limited",
            Self::Server => "server",
            Self::Client => "client",
            Self::Protocol => "protocol",
            Self::Rejected => "rejected",
            Self::CaptchaRequired => "captcha_required",
            Self::TwoFactorRequired => "two_factor_required",
            Self::QrExpired => "qr_expired",
            Self::NotConfigured => "not_configured",
        }
    }
}

impl fmt::Display for ErrorClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Every failure of the Xiaomi cloud client, with its class.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CloudError {
    /// Transport-level failure without an HTTP response.
    #[error("cloud transport failed: {detail}")]
    Transport {
        /// Class decided by the transport (`Network`, `Timeout`, `Tls`).
        class: ErrorClass,
        /// Sanitized diagnostic (no URL, no secret).
        detail: String,
    },
    /// The cloud answered with a non-2xx status that no other rule claimed.
    #[error("cloud returned HTTP {status}")]
    HttpStatus {
        /// HTTP status code.
        status: u16,
        /// Class derived from the status code.
        class: ErrorClass,
    },
    /// A connect or overall deadline elapsed before an HTTP response arrived.
    ///
    /// Distinct from [`Self::Transport`] so callers can render "the cloud did not answer"
    /// without inspecting the class field.
    #[error("cloud request timed out")]
    Timeout,
    /// The cloud answered 429; a retry may succeed after `retry_after`.
    #[error("cloud rate-limited the request (retry after {retry_after:?})")]
    RateLimited {
        /// Delay requested by `Retry-After`, if the server sent one.
        retry_after: Option<Duration>,
    },
    /// The credential expired and the refresh either was impossible or failed.
    #[error("cloud session expired and could not be refreshed")]
    AuthExpired,
    /// SSO rejected the supplied user/password/passToken.
    #[error("invalid Xiaomi credentials{code_suffix}", code_suffix = format_code(*code))]
    InvalidCredentials {
        /// Xiaomi SSO business code, when the server supplied one.
        code: Option<i64>,
    },
    /// The cloud refused access to the resource (HTTP 403).
    #[error("cloud denied access to the resource")]
    PermissionDenied,
    /// The cloud answered 5xx.
    #[error("cloud server error (HTTP {status})")]
    Server {
        /// HTTP status code (500..=599).
        status: u16,
    },
    /// The cloud answered another 4xx.
    #[error("cloud rejected the request (HTTP {status})")]
    Client {
        /// HTTP status code.
        status: u16,
    },
    /// The payload or response did not match the protocol.
    #[error("cloud protocol violation: {0}")]
    Protocol(String),
    /// The cloud answered with a non-zero business code.
    #[error("cloud rejected the operation: code={code}{message_suffix}", message_suffix = format_message(*code, message))]
    Rejected {
        /// Xiaomi business code (`res["code"]`).
        code: i64,
        /// Optional server message (already sanitized by the caller).
        message: String,
    },
    /// A nested device error (`res["result"]["code"]` / `res["result"]["error"]`).
    #[error("device rejected the operation: code={code} {message}")]
    DeviceRejected {
        /// Device-level code.
        code: i64,
        /// Device-level message.
        message: String,
    },
    /// SSO wants a captcha answer.
    #[error("captcha required before login can continue")]
    CaptchaRequired {
        /// Captcha image URL supplied by SSO, if any (not a credential).
        image_url: Option<String>,
    },
    /// SSO wants a two-factor verification code.
    #[error("two-factor verification required before login can continue")]
    TwoFactorRequired {
        /// Masked phone/e-mail hint supplied by SSO, if any.
        target: Option<String>,
    },
    /// The QR session expired or was cancelled.
    #[error("QR login session expired")]
    QrExpired,
    /// The client is missing configuration it cannot obtain by itself.
    #[error("cloud client is not configured: {0}")]
    NotConfigured(&'static str),
    /// The region is not in the allowlist.
    #[error("unsupported Xiaomi cloud region: {0}")]
    InvalidRegion(String),
    /// Credential persistence failed (fail closed, never a plaintext fallback).
    #[error("credential store failed: {0}")]
    Secret(#[from] camdeck_security::SecretError),
}

fn format_code(code: Option<i64>) -> String {
    code.map(|c| format!(" (code={c})")).unwrap_or_default()
}

/// Maximum length of a cloud-supplied message kept for diagnostics and the UI.
///
/// The server message is untrusted text: it is bounded, stripped of control characters and
/// only ever used to *explain* a refusal, never parsed. 200 characters is enough for the
/// real messages observed from the API and short enough to stay one log line / one UI row.
pub const MAX_CLOUD_MESSAGE_CHARS: usize = 200;

/// A cloud business rejection with its numeric code and a bounded, sanitized message.
///
/// This is the value that used to be dropped between `crates/micloud` and the desktop IPC
/// layer (C16d): [`CloudError::Rejected`] already carried the Xiaomi business code in its
/// `Display`, but the shell mapped every rejection to a code-less `cloud/rejected`, so the
/// owner could not see *why* Xiaomi refused the device list. Carrying this struct into the
/// IPC detail and the redacted diagnostics log is the fix.
///
/// # Deliberately no "meaning" table
///
/// The repository has **no recorded meaning** for a device-list business code: the only
/// codes it can prove are the QR-poll transient codes `70016`/`70022`/`87001`
/// (`micloud.py:208-211`, "still waiting"), which are a different endpoint and must not be
/// re-labelled as device-list verdicts. Inventing a meaning would send the owner down the
/// wrong path — the exact failure mode this fix removes. The number and the server message
/// are therefore the evidence, and the UI asks for the number to be reported.
///
/// # Safety
///
/// * `code` is a number.
/// * `message` is bounded, stripped of control characters and has every **value passed to the
///   sanitiser** replaced by [`REDACTED`] (see [`SecretValues`]).
///
/// The earlier version of this note claimed the cloud "cannot echo" `ssecurity`/cookies
/// because they are "not in the request body it answers". That was wrong: `ssecurity` **is**
/// a form field of the signed request, so a server (or a middlebox) *can* echo it back. The
/// guarantee is therefore no longer argued from server behaviour — it is enforced: the caller
/// passes the values the failing call used and any occurrence is redacted before the message
/// is bounded.
///
/// What that means concretely is worth stating, because "redacted" is only as strong as the
/// set:
///
/// * the four session secrets (`passToken`, `serviceToken`, `ssecurity`, account id) and the
///   failing request's own `data` JSON **are** redacted;
/// * a secret this crate never knows about — one the server invents, or a request-derived
///   value such as the `signature`/`nonce` — is **not**. That is why the message is only ever
///   shown to the local user and never treated as content.
///
/// The `data` JSON is supplied per call by the caller that sent it, never stored on the shared
/// client: `MiCloudClient` is an `Arc` shared across concurrent requests, so a mutable slot
/// would be racy (C16d repair R2-01; the round-1 slot was additionally cleared before the
/// error path ran, so its promise was unreachable rather than merely racy).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CloudRejection {
    /// Xiaomi business code (`res["code"]`, or `res["result"]["code"]` for a device error).
    pub code: i64,
    /// Bounded, control-free, secret-redacted server message (`""` when none).
    pub message: String,
}

/// Replacement text for a redacted secret value.
pub const REDACTED: &str = "[redacted]";

/// Secret values that must never appear in a diagnostic, log line or IPC payload (C16d R3).
///
/// The cloud can echo any request field back in an error message, and `ssecurity` is a form
/// field of the signed request itself. Rather than assuming the server will not do that, the
/// caller hands over the values it actually used so they can be scrubbed from the message.
///
/// Only values that are long enough to be meaningful are kept: redacting a one-character
/// string would turn ordinary words into noise, while every real credential here (base64
/// `ssecurity`, tokens, a numeric account id) is at least [`MIN_REDACTABLE_SECRET_LEN`] long.
#[derive(Debug, Clone, Default)]
pub struct SecretValues {
    values: Vec<String>,
}

/// Shortest secret value worth redacting, so a short value cannot mangle ordinary words.
pub const MIN_REDACTABLE_SECRET_LEN: usize = 6;

impl SecretValues {
    /// Collects the non-empty, long-enough secret strings from `values`.
    pub fn new<I, S>(values: I) -> Self
    where
        I: IntoIterator<Item = Option<S>>,
        S: AsRef<str>,
    {
        let mut values: Vec<String> = values
            .into_iter()
            .flatten()
            .map(|value| value.as_ref().to_string())
            .filter(|value| value.chars().count() >= MIN_REDACTABLE_SECRET_LEN)
            .collect();
        // Longest first: redacting a shorter secret that is a substring of a longer one would
        // leave the tail of the longer value behind.
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        values.dedup();
        Self { values }
    }

    /// Whether no secret values were supplied (the redaction is then a no-op).
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Merges another set into this one, keeping the longest-first, deduplicated invariant.
    ///
    /// Used to combine the session's secrets with the per-request ones (C16d repair R2-01):
    /// the resulting set must still be ordered so a shorter value cannot redact part of a
    /// longer one and leave its tail behind.
    pub fn extend(&mut self, other: Self) {
        self.values.extend(other.values);
        self.values
            .retain(|value| value.chars().count() >= MIN_REDACTABLE_SECRET_LEN);
        self.values
            .sort_by_key(|value| std::cmp::Reverse(value.len()));
        self.values.dedup();
    }

    /// Replaces every occurrence of each known secret with [`REDACTED`].
    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_string();
        for value in &self.values {
            if out.contains(value.as_str()) {
                out = out.replace(value.as_str(), REDACTED);
            }
        }
        out
    }
}

impl CloudRejection {
    /// Builds a rejection from already-trusted text (bounding + control stripping only).
    ///
    /// Use [`Self::redacted`] on any path that derives the message from a server response.
    pub fn new(code: i64, message: &str) -> Self {
        Self {
            code,
            message: sanitize_cloud_message(message),
        }
    }

    /// Builds a rejection with the caller's secret values scrubbed from the message.
    pub fn redacted(code: i64, message: &str, secrets: &SecretValues) -> Self {
        Self {
            code,
            message: sanitize_cloud_message_with_secrets(message, secrets),
        }
    }
}

/// Bounds and sanitizes a cloud-supplied message for the UI and the diagnostics log.
///
/// Control characters are removed (they could forge log lines), the text is trimmed and the
/// result is capped at [`MAX_CLOUD_MESSAGE_CHARS`] characters on a UTF-8 boundary.
///
/// This variant knows no secret values; use [`sanitize_cloud_message_with_secrets`] wherever
/// the message came from a server response.
pub fn sanitize_cloud_message(message: &str) -> String {
    sanitize_cloud_message_with_secrets(message, &SecretValues::default())
}

/// Bounds and sanitizes a cloud-supplied message, redacting `secrets` first.
///
/// Order matters: redaction runs **before** the bound, so a truncated message cannot leave a
/// secret prefix behind, and before trimming so a value cannot survive as whitespace padding.
pub fn sanitize_cloud_message_with_secrets(message: &str, secrets: &SecretValues) -> String {
    let redacted = secrets.redact(message);
    let filtered: String = redacted
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_CLOUD_MESSAGE_CHARS)
        .collect();
    filtered.trim().to_string()
}

fn format_message(code: i64, message: &str) -> String {
    let trimmed = message.trim();
    if code == 0 || trimmed.is_empty() {
        String::new()
    } else {
        format!(" {trimmed}")
    }
}

impl CloudError {
    /// The coarse class of this failure.
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::Transport { class, .. } => *class,
            Self::HttpStatus { class, .. } => *class,
            Self::Timeout => ErrorClass::Timeout,
            Self::RateLimited { .. } => ErrorClass::RateLimited,
            Self::AuthExpired => ErrorClass::AuthExpired,
            Self::InvalidCredentials { .. } => ErrorClass::InvalidCredentials,
            Self::PermissionDenied => ErrorClass::PermissionDenied,
            Self::Server { .. } => ErrorClass::Server,
            Self::Client { .. } => ErrorClass::Client,
            Self::Protocol(_) => ErrorClass::Protocol,
            Self::Rejected { .. } | Self::DeviceRejected { .. } => ErrorClass::Rejected,
            Self::CaptchaRequired { .. } => ErrorClass::CaptchaRequired,
            Self::TwoFactorRequired { .. } => ErrorClass::TwoFactorRequired,
            Self::QrExpired => ErrorClass::QrExpired,
            Self::NotConfigured(_) | Self::InvalidRegion(_) => ErrorClass::NotConfigured,
            Self::Secret(_) => ErrorClass::NotConfigured,
        }
    }

    /// Whether the retry policy may attempt this operation again.
    pub fn is_retryable(&self) -> bool {
        match self {
            // A 401 with a usable refresh token is recovered inside the client, so an
            // `AuthExpired` that reaches the caller is terminal.
            Self::RateLimited { .. } => true,
            other => other.class().is_retryable(),
        }
    }

    /// Delay the server asked us to observe before retrying, if any.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::RateLimited { retry_after } => *retry_after,
            _ => None,
        }
    }

    /// The business rejection carried by this error, if it is one.
    ///
    /// C16d: a cloud/device refusal is the only class whose *reason* lives in the number the
    /// server sent. Callers that surface failures to a human (the desktop IPC detail and the
    /// redacted diagnostics log) use this so the code is never discarded again.
    ///
    /// `message` is re-sanitized here: it is bounded and control-free regardless of how the
    /// variant was constructed, so no caller can leak a raw server string by accident.
    pub fn rejection(&self) -> Option<CloudRejection> {
        match self {
            Self::Rejected { code, message } | Self::DeviceRejected { code, message } => {
                Some(CloudRejection::new(*code, message))
            }
            _ => None,
        }
    }

    /// The numeric code the cloud attached to this failure, when it attached one.
    ///
    /// Broader than [`Self::rejection`]: an SSO credential refusal also carries a Xiaomi code
    /// ([`Self::InvalidCredentials`]), and that number is what tells the owner whether the
    /// stored session is simply stale. `rejection()` stays limited to business refusals so
    /// the "has a server message" case is not confused with "has a number".
    pub fn business_code(&self) -> Option<i64> {
        match self {
            Self::Rejected { code, .. } | Self::DeviceRejected { code, .. } => Some(*code),
            Self::InvalidCredentials { code } => *code,
            _ => None,
        }
    }

    /// The bounded, control-free server message carried by a business rejection.
    pub fn rejection_message(&self) -> Option<String> {
        self.rejection().map(|rejection| rejection.message)
    }
}

impl From<camdeck_core::CoreError> for CloudError {
    fn from(error: camdeck_core::CoreError) -> Self {
        Self::Protocol(format!("invalid identifier: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_classes_are_exactly_the_transient_ones() {
        for class in [
            ErrorClass::Network,
            ErrorClass::Timeout,
            ErrorClass::RateLimited,
            ErrorClass::Server,
        ] {
            assert!(class.is_retryable(), "{class} must be retryable");
        }
        for class in [
            ErrorClass::Tls,
            ErrorClass::AuthExpired,
            ErrorClass::InvalidCredentials,
            ErrorClass::PermissionDenied,
            ErrorClass::Client,
            ErrorClass::Protocol,
            ErrorClass::Rejected,
            ErrorClass::CaptchaRequired,
            ErrorClass::TwoFactorRequired,
            ErrorClass::QrExpired,
            ErrorClass::NotConfigured,
        ] {
            assert!(!class.is_retryable(), "{class} must not be retryable");
        }
    }

    #[test]
    fn errors_map_to_the_documented_class() {
        assert_eq!(CloudError::AuthExpired.class(), ErrorClass::AuthExpired);
        assert_eq!(
            CloudError::Server { status: 503 }.class(),
            ErrorClass::Server
        );
        assert_eq!(
            CloudError::Client { status: 400 }.class(),
            ErrorClass::Client
        );
        assert_eq!(
            CloudError::PermissionDenied.class(),
            ErrorClass::PermissionDenied
        );
        assert_eq!(
            CloudError::RateLimited { retry_after: None }.class(),
            ErrorClass::RateLimited
        );
        assert_eq!(
            CloudError::Rejected {
                code: 70016,
                message: "bad".into()
            }
            .class(),
            ErrorClass::Rejected
        );
        assert_eq!(
            CloudError::InvalidRegion("xx".into()).class(),
            ErrorClass::NotConfigured
        );
    }

    #[test]
    fn display_never_contains_marker_secret_text() {
        let errors = [
            CloudError::AuthExpired,
            CloudError::Rejected {
                code: 1,
                message: "denied".into(),
            },
            CloudError::Protocol("bad json".into()),
            CloudError::Transport {
                class: ErrorClass::Network,
                detail: "connection reset".into(),
            },
        ];
        for error in errors {
            let text = format!("{error} / {error:?}");
            assert!(!text.contains("serviceToken"), "{text}");
            assert!(!text.contains("passToken"), "{text}");
        }
    }

    #[test]
    fn rejection_accessor_carries_the_business_code_and_a_sanitized_message() {
        // A cloud refusal keeps its number: this is the value the owner needs in the UI.
        let cloud = CloudError::Rejected {
            code: 70016,
            message: "  rejected by risk control  ".into(),
        };
        let rejection = cloud.rejection().expect("cloud rejection");
        assert_eq!(rejection.code, 70016);
        assert_eq!(rejection.message, "rejected by risk control");

        // A device refusal keeps its own number too.
        let device = CloudError::DeviceRejected {
            code: 3,
            message: "motor".into(),
        };
        assert_eq!(device.rejection().expect("device").code, 3);

        // Everything else has no rejection, so the IPC detail stays code-free for it.
        assert!(CloudError::AuthExpired.rejection().is_none());
        assert!(CloudError::Timeout.rejection().is_none());
        assert!(CloudError::Server { status: 503 }.rejection().is_none());
    }

    #[test]
    fn cloud_message_is_bounded_and_control_free() {
        // Control characters could forge a second log line; they are stripped.
        let hostile = "line one\nline two\rmore\t\tend\u{0}\u{7}";
        assert_eq!(sanitize_cloud_message(hostile), "line oneline twomoreend");

        // The bound is on characters, not bytes: a long non-ASCII message cannot panic and
        // cannot exceed the cap.
        let long = "拒".repeat(MAX_CLOUD_MESSAGE_CHARS + 50);
        let bounded = sanitize_cloud_message(&long);
        assert_eq!(bounded.chars().count(), MAX_CLOUD_MESSAGE_CHARS);
        assert!(bounded.is_char_boundary(bounded.len()));

        // A message that is only whitespace becomes empty, never a padded line.
        assert_eq!(sanitize_cloud_message("   \n  "), "");
        assert_eq!(CloudRejection::new(1, "  ok  ").message, "ok");
    }

    #[test]
    fn rejection_shapes_are_stable_for_the_wire() {
        // The desktop IPC detail and the diagnostics log both serialize this shape; it must
        // stay `{code, message}` with a number code, never a name or a formatted string.
        let value = serde_json::to_value(CloudRejection::new(70016, "denied")).expect("json");
        assert_eq!(value["code"], 70016);
        assert_eq!(value["message"], "denied");
        let keys: Vec<&String> = value.as_object().expect("object").keys().collect();
        assert_eq!(keys, ["code", "message"], "no extra fields on the wire");
    }
}
