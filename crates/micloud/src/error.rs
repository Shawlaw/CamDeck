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

use crate::token::TokenSource;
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
    /// The cloud rejected the call for authentication **and** the bounded recovery ran (C16e).
    ///
    /// This is a transparent wrapper: [`Self::class`], [`Self::rejection`],
    /// [`Self::business_code`] and [`Display`](fmt::Display) all report the inner failure
    /// unchanged, so every existing classifier keeps working. What it adds is
    /// [`Self::auth_recovery`] — the names-and-codes-only record of what the recovery did
    /// (refresh attempted? which token source won? did the replay change anything?).
    ///
    /// It exists because `70016` carries no message: without this record the diagnostics log
    /// cannot distinguish "the confirm-payload token was refused, we refreshed, the new token
    /// was refused too" from "we never refreshed at all" — the two verdicts that decide what
    /// the owner should do next.
    ///
    /// The evidence is carried **per call**, never in a slot on the shared client: the same
    /// reason the C16d redaction payload is passed by value (C16d repair R2-01).
    #[error("{source}")]
    AuthenticationRejected {
        /// The failure the cloud (or the refresh) produced.
        source: Box<CloudError>,
        /// Names/codes-only record of the bounded recovery that ran.
        evidence: AuthRecovery,
    },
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

/// Xiaomi business codes a **signed business call** answers when the credentials were refused.
///
/// # Why a fixed, evidence-only list
///
/// The repository can prove exactly one code for this verdict: `70016`. It is
/// [`crate::sso::SSO_CODE_INVALID_CREDENTIAL`] (the SSO "wrong credentials" code), it is one of
/// the QR-poll transient codes (`micloud.py:208-211`), and it is the code the owner's live
/// `device_list` runs recorded next to `class=invalid_credentials` (C16d/C16e evidence).
///
/// Treating any *other* non-zero code as a credential verdict would be a guess, and guessing is
/// exactly what turns a genuine permission refusal into a pointless re-login. Codes outside this
/// list are therefore **never** replayed: see [`is_business_authentication_rejection`].
pub const AUTHENTICATION_BUSINESS_CODES: [i64; 1] = [70016];

/// Whether a business rejection means "these credentials were refused" (C16e).
///
/// This is the **only** trigger for the bounded, single-shot token recovery in
/// [`crate::client::MiCloudClient`]: one refresh plus one replay. Three cases are deliberately
/// excluded, because a new token cannot change their outcome:
///
/// * [`CloudError::DeviceRejected`] — a device (`result.code`) error is the device talking;
/// * [`CloudError::Rejected`] codes outside [`AUTHENTICATION_BUSINESS_CODES`] — a genuine
///   permission/business refusal (the fork must not burn a refresh on it);
/// * [`CloudError::AuthExpired`] — the HTTP 401 path already refreshed and replayed once inside
///   the signed request; doing it again here would be the second attempt the 401 path forbids.
///
/// The list is evidence-only on purpose: a code this repository has not observed is treated as
/// a business refusal, which is the conservative (non-retrying) verdict.
pub fn is_business_authentication_rejection(error: &CloudError) -> bool {
    matches!(error, CloudError::Rejected { code, .. } if AUTHENTICATION_BUSINESS_CODES.contains(code))
}

/// What the `passToken` → `pass/serviceLogin` refresh did during a bounded recovery (C16e).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// No refresh was attempted (no `passToken`, a signed-out client, or the class was not an
    /// authentication verdict).
    NotAttempted,
    /// The refresh succeeded; the replay was signed with the new pair.
    Succeeded,
    /// The refresh itself failed, with this class. The caller still sees the **original**
    /// rejection, so its code is not replaced by the refresh's verdict.
    Failed(ErrorClass),
}

impl RefreshOutcome {
    /// Stable lowercase identifier for the diagnostics summary.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotAttempted => "not-attempted",
            Self::Succeeded => "succeeded",
            Self::Failed(_) => "failed",
        }
    }
}

/// Names-and-codes-only evidence that the bounded authentication recovery ran (C16e).
///
/// `70016` arrives with an empty message, so the number alone does not say what happened. This
/// record answers the questions that do, without ever carrying a value: which class and code
/// came back, whether a refresh was attempted and how it went, which source the token came
/// from, and whether replaying the request changed the outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthRecovery {
    /// Class of the failure the caller receives.
    pub class: ErrorClass,
    /// Business code of that failure, when it carried one.
    pub code: Option<i64>,
    /// What the token refresh did.
    pub refresh: RefreshOutcome,
    /// Which source the token pair came from when the replayed request was signed.
    pub token_source: TokenSource,
    /// Which field supplied the authentication identity of the session (C16e repair R1).
    ///
    /// A stable name (`body-userId`, `cookie-userId`), never the id itself. A numeric `userId`
    /// used to be dropped by the strict accessor and silently replaced with `cUserId`, so the
    /// refresh sent the wrong identifier to `serviceLogin` and SSO answered `70016`.
    pub identity: Option<&'static str>,
    /// The same request was replayed once.
    pub replay_attempted: bool,
    /// ...and the replay produced a different verdict than the first attempt.
    pub replay_changed_outcome: bool,
}

impl AuthRecovery {
    /// One-line, names/codes-only summary for the diagnostics log and the IPC detail.
    ///
    /// Shape (stable for the runbook and for tests):
    ///
    /// ```text
    /// class=rejected code=70016 refresh=succeeded refresh_class=- identity=body-userId token_source=refreshed replay=unchanged
    /// ```
    ///
    /// `refresh` is `not-attempted`/`succeeded`/`failed`; `refresh_class` is the failing
    /// refresh's class or `-`; `identity` names the field the refresh identity came from (or
    /// `-`); `replay` is `changed`/`unchanged`/`not-run`.
    pub fn summary(&self) -> String {
        let refresh_class = match self.refresh {
            RefreshOutcome::Failed(class) => class.as_str(),
            _ => "-",
        };
        let replay = if !self.replay_attempted {
            "not-run"
        } else if self.replay_changed_outcome {
            "changed"
        } else {
            "unchanged"
        };
        format!(
            "class={} code={} refresh={} refresh_class={refresh_class} identity={} token_source={} replay={replay}",
            self.class.as_str(),
            self.code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "-".to_string()),
            self.refresh.as_str(),
            self.identity.unwrap_or("-"),
            self.token_source.as_str()
        )
    }
}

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
            // C16e: the recovery wrapper is transparent — the class is the inner verdict's
            // class, so retry policy, IPC reason and log lines are unchanged by the annotation.
            Self::AuthenticationRejected { source, .. } => source.class(),
            Self::NotConfigured(_) | Self::InvalidRegion(_) => ErrorClass::NotConfigured,
            Self::Secret(_) => ErrorClass::NotConfigured,
        }
    }

    /// Whether a physical control might have reached the camera without confirmation.
    pub fn camera_control_unconfirmed(&self) -> bool {
        matches!(
            self.class(),
            ErrorClass::Network
                | ErrorClass::Timeout
                | ErrorClass::Tls
                | ErrorClass::Server
                | ErrorClass::Protocol
        ) || matches!(self, Self::Client { status: 408 })
    }

    /// Whether the retry policy may attempt this operation again.
    pub fn is_retryable(&self) -> bool {
        match self {
            // A 401 with a usable refresh token is recovered inside the client, so an
            // `AuthExpired` that reaches the caller is terminal.
            Self::RateLimited { .. } => true,
            // The recovery already ran once; a retry policy pass on top of it would be the
            // second attempt the bounded recovery forbids.
            Self::AuthenticationRejected { .. } => false,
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
            // C16e: the recovery wrapper never changes the verdict, only annotates it.
            Self::AuthenticationRejected { source, .. } => source.rejection(),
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
            Self::AuthenticationRejected { source, .. } => source.business_code(),
            _ => None,
        }
    }

    /// The bounded, control-free server message carried by a business rejection.
    pub fn rejection_message(&self) -> Option<String> {
        self.rejection().map(|rejection| rejection.message)
    }

    /// The bounded-recovery evidence attached to this failure, if the recovery ran (C16e).
    ///
    /// `None` for every failure that did not go through the authentication recovery, so the
    /// IPC detail and the diagnostics log stay exactly as they were for those.
    pub fn auth_recovery(&self) -> Option<AuthRecovery> {
        match self {
            Self::AuthenticationRejected { evidence, .. } => Some(*evidence),
            _ => None,
        }
    }

    /// Wraps this failure in the recovery evidence, keeping the inner verdict intact.
    ///
    /// Used only by the single-shot recovery in [`crate::client::MiCloudClient`]; it is public
    /// so tests can build the wrapped shape without re-implementing the retry logic.
    pub fn with_auth_recovery(self, evidence: AuthRecovery) -> Self {
        Self::AuthenticationRejected {
            source: Box::new(self),
            evidence,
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

    fn recovery() -> AuthRecovery {
        AuthRecovery {
            class: ErrorClass::Rejected,
            code: Some(70016),
            refresh: RefreshOutcome::Succeeded,
            identity: Some("body-userId"),
            token_source: TokenSource::ConfirmPayload,
            replay_attempted: true,
            replay_changed_outcome: false,
        }
    }

    /// C16e: the recovery wrapper must be transparent — same class, same rejection, same code,
    /// same `Display`. Anything else would change IPC reasons and log lines just because a
    /// retry was annotated.
    #[test]
    fn the_auth_recovery_wrapper_delegates_every_verdict() {
        let inner = CloudError::Rejected {
            code: 70016,
            message: "denied".to_string(),
        };
        let wrapped = inner.clone().with_auth_recovery(recovery());

        assert_eq!(wrapped.class(), inner.class());
        assert_eq!(wrapped.class(), ErrorClass::Rejected);
        assert_eq!(wrapped.rejection(), inner.rejection());
        assert_eq!(wrapped.rejection_message(), inner.rejection_message());
        assert_eq!(wrapped.business_code(), Some(70016));
        assert_eq!(wrapped.to_string(), inner.to_string());
        // The annotation is reachable only through its own accessor.
        assert!(inner.auth_recovery().is_none());
        assert_eq!(wrapped.auth_recovery(), Some(recovery()));
        // ...and the recovery already ran once, so no retry policy may start a third attempt.
        assert!(!wrapped.is_retryable());
    }

    /// C16e: the wrapper must also delegate for a non-rejection inner error, or the IPC reason
    /// would silently change class when evidence is attached.
    #[test]
    fn the_auth_recovery_wrapper_delegates_a_token_refusal() {
        let inner = CloudError::InvalidCredentials { code: Some(70016) };
        let wrapped = inner.clone().with_auth_recovery(AuthRecovery {
            refresh: RefreshOutcome::Failed(ErrorClass::InvalidCredentials),
            ..recovery()
        });
        assert_eq!(wrapped.class(), ErrorClass::InvalidCredentials);
        assert!(wrapped.rejection().is_none());
        assert_eq!(wrapped.business_code(), Some(70016));
        assert!(!wrapped.is_retryable());
    }

    /// C16e: only the one code this repository has evidence for counts as a recoverable
    /// authentication rejection. Everything else must be surfaced, never replayed.
    #[test]
    fn only_70016_is_an_authentication_business_code() {
        assert!(is_business_authentication_rejection(
            &CloudError::Rejected {
                code: 70016,
                message: String::new(),
            }
        ));
        for error in [
            CloudError::Rejected {
                code: 1_000_003,
                message: String::new(),
            },
            CloudError::DeviceRejected {
                code: 70016,
                message: String::new(),
            },
            CloudError::AuthExpired,
            CloudError::InvalidCredentials { code: Some(70016) },
            CloudError::PermissionDenied,
            CloudError::Timeout,
        ] {
            assert!(
                !is_business_authentication_rejection(&error),
                "{error} must not be treated as a recoverable authentication rejection"
            );
        }
    }

    /// C16e: the summary is a fixed shape of names and codes, safe to log and to ship in the
    /// IPC detail.
    #[test]
    fn the_auth_recovery_summary_shape_is_stable() {
        let summary = recovery().summary();
        assert_eq!(
            summary,
            "class=rejected code=70016 refresh=succeeded refresh_class=- \
             identity=body-userId token_source=confirm-payload replay=unchanged"
        );

        let no_code = AuthRecovery {
            class: ErrorClass::Timeout,
            code: None,
            refresh: RefreshOutcome::NotAttempted,
            replay_attempted: false,
            ..recovery()
        };
        let summary = no_code.summary();
        assert!(summary.contains("code=-"), "{summary}");
        assert!(summary.contains("refresh=not-attempted"), "{summary}");
        assert!(summary.contains("refresh_class=-"), "{summary}");
        assert!(summary.contains("replay=not-run"), "{summary}");

        let failed = AuthRecovery {
            refresh: RefreshOutcome::Failed(ErrorClass::InvalidCredentials),
            replay_changed_outcome: true,
            ..recovery()
        };
        let summary = failed.summary();
        assert!(summary.contains("refresh=failed"), "{summary}");
        assert!(
            summary.contains("refresh_class=invalid_credentials"),
            "{summary}"
        );
        assert!(summary.contains("replay=changed"), "{summary}");
    }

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
