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
//! | [`ErrorClass::Cancelled`] | caller dropped the future or aborted the task | **no** | new (tokio) |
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
    /// The operation was cancelled by the caller.
    Cancelled,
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
            Self::Cancelled => "cancelled",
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
    /// The caller cancelled the operation.
    #[error("cloud request cancelled")]
    Cancelled,
}

fn format_code(code: Option<i64>) -> String {
    code.map(|c| format!(" (code={c})")).unwrap_or_default()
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
            Self::Cancelled => ErrorClass::Cancelled,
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
            ErrorClass::Cancelled,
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
        // The error surface has no field that could hold a token; this asserts the
        // formatted strings stay free of anything secret-shaped by construction.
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
}
