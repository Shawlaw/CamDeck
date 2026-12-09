//! Account credential set: expiry tracking and `SecretStore` persistence.
//!
//! # What is stored, and where
//!
//! Upstream keeps `userId`, `passToken`, `ssecurity` and `serviceToken` in plaintext
//! `config.json` (`server.py:2093-2100`, `micloud.py:571-602`). The port keeps the same
//! four values in one opaque blob that is written **only** through
//! [`camdeck_security::SecretStore`], under the account's namespace:
//!
//! ```text
//! blob = {"v":1,"userId":"<uid>","passToken":"…","serviceToken":"…",
//!         "ssecurity":"…","issuedAtMs":<ms>,"refreshAfterMs":<ms>}
//! ```
//!
//! The blob is serialized into a [`SecretBytes`] (zeroized on drop) and stored with
//! `SecretStore::store`. There is no file path, no environment variable and no config
//! value in this module: persistence failing means the caller is told, and nothing is
//! written (see `docs/security/credentials.md` and ADR-0002).
//!
//! # Expiry tracking
//!
//! The cloud never told upstream when `serviceToken`/`ssecurity` expire; upstream treats
//! them as permanent and only refreshes when a request fails with 401
//! (`docs/upstream/credential-flow.md` §4). The port keeps that behaviour as the
//! *correctness* path (401 → single refresh → retry once) and adds a *hygiene* path: it
//! records when the credential was issued and refreshes proactively once the configured
//! [`RefreshSchedule::refresh_after`] has elapsed, so a long-running app does not have to
//! discover expiry through a failed user action.
//!
//! Both thresholds are explicit values, not guesses about the server: the server-side TTL
//! is listed as unconfirmed in `docs/upstream/credential-flow.md` §8.

use crate::error::CloudError;
use camdeck_security::{AccountId, SecretBytes, SecretError, SecretStore};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;
use zeroize::Zeroizing;

/// Version tag of the persisted credential blob.
pub const CREDENTIAL_BLOB_VERSION: u8 = 1;

/// Default proactive refresh horizon (12 h).
///
/// Rationale: a desktop session is typically opened for a day; refreshing once per
/// half-day keeps the 401 path for genuine revocations instead of routine expiry. The
/// value is a policy choice, not a protocol constant, and is configurable through
/// [`RefreshSchedule`].
pub const DEFAULT_REFRESH_AFTER: Duration = Duration::from_secs(12 * 60 * 60);

/// Source of wall-clock milliseconds (injectable so expiry logic is testable).
pub trait Clock: Send + Sync + fmt::Debug {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> i64;
}

/// Production clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(now.as_millis()).unwrap_or(i64::MAX)
    }
}

/// When the client should refresh a credential proactively.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshSchedule {
    /// Time after issuance at which a proactive refresh is due.
    pub refresh_after: Duration,
}

impl Default for RefreshSchedule {
    fn default() -> Self {
        Self {
            refresh_after: DEFAULT_REFRESH_AFTER,
        }
    }
}

impl RefreshSchedule {
    /// A schedule with an explicit horizon.
    pub fn after(duration: Duration) -> Self {
        Self {
            refresh_after: duration,
        }
    }
}

/// Where the installed `serviceToken`/`ssecurity` pair came from (C16e).
///
/// The QR confirm payload hands out a `serviceToken` that upstream signs business requests
/// with directly (`server.py:2091-2100`). This fork instead exchanges it at login time
/// (`passToken` → `pass/serviceLogin`, `micloud.py:260-296`) because that account's cloud
/// refused the confirm-payload pair. Recording which pair is installed turns "the cloud says
/// the credentials are invalid" into an answerable question, without ever logging a value.
///
/// This is diagnostics metadata only: it is **not** persisted in the credential blob, so a
/// session restored from the OS secret store reports [`Self::Persisted`] regardless of which
/// source won when it was first installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenSource {
    /// The pair the SSO QR confirm payload handed out (installed before any refresh).
    ConfirmPayload,
    /// The pair a `passToken` → `pass/serviceLogin` refresh issued.
    Refreshed,
    /// A pair that was already stored/installed before this call (restore or plain install).
    Persisted,
}

impl TokenSource {
    /// Stable lowercase identifier used in logs and IPC detail (no secret, no value).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ConfirmPayload => "confirm-payload",
            Self::Refreshed => "refreshed",
            Self::Persisted => "persisted",
        }
    }
}

/// Redacted view of the credential state, safe for the UI and for logs.
///
/// Carries no token value, no `ssecurity`, and not the raw account id (which is personal
/// data); only flags and relative times.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenState {
    /// A usable `serviceToken` is present.
    pub has_service_token: bool,
    /// A `passToken` is present (refresh is possible without user interaction).
    pub has_pass_token: bool,
    /// `ssecurity` is present.
    pub has_ssecurity: bool,
    /// Issuance time in Unix milliseconds.
    pub issued_at_ms: i64,
    /// Milliseconds until a proactive refresh is due (`None` when not usable).
    pub refresh_due_in_ms: Option<i64>,
}

impl TokenState {
    /// Whether requests can be signed right now.
    pub fn is_usable(&self) -> bool {
        self.has_service_token && self.has_ssecurity
    }
}

/// One account's credential set.
///
/// Not `Clone`: duplicating a credential should be an explicit act, and every clone is an
/// extra heap copy of secret material.
pub struct Credentials {
    user_id: String,
    pass_token: Option<SecretBytes>,
    service_token: Option<SecretBytes>,
    ssecurity: Option<SecretBytes>,
    issued_at_ms: i64,
    refresh_after_ms: u64,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("has_pass_token", &self.pass_token.is_some())
            .field("has_service_token", &self.service_token.is_some())
            .field("has_ssecurity", &self.ssecurity.is_some())
            .field("issued_at_ms", &self.issued_at_ms)
            .field("refresh_after_ms", &self.refresh_after_ms)
            .finish()
    }
}

impl Credentials {
    /// Starts a credential set for `user_id` with every secret slot empty.
    ///
    /// An empty account id is a malformed login/blob value ([`CloudError::Protocol`]), not a
    /// local configuration problem: [`crate::error::ErrorClass::NotConfigured`] is reserved
    /// for genuinely unconfigured components (missing transport/store/region).
    pub fn new(user_id: impl Into<String>, issued_at_ms: i64) -> Result<Self, CloudError> {
        let user_id = user_id.into();
        if user_id.is_empty() {
            return Err(CloudError::Protocol(
                "login payload has an empty account id".to_string(),
            ));
        }
        Ok(Self {
            user_id,
            pass_token: None,
            service_token: None,
            ssecurity: None,
            issued_at_ms,
            refresh_after_ms: DEFAULT_REFRESH_AFTER.as_millis() as u64,
        })
    }

    /// Builds a credential set from a QR/passToken login result.
    ///
    /// Every value is copied into a zeroizing buffer; the caller's copies are its own
    /// responsibility.
    pub fn from_login(
        user_id: impl Into<String>,
        pass_token: Option<&str>,
        service_token: Option<&str>,
        ssecurity: &str,
        issued_at_ms: i64,
    ) -> Result<Self, CloudError> {
        let mut credentials = Self::new(user_id, issued_at_ms)?;
        if let Some(value) = pass_token.filter(|value| !value.is_empty()) {
            credentials.pass_token = Some(SecretBytes::from_utf8(value)?);
        }
        if let Some(value) = service_token.filter(|value| !value.is_empty()) {
            credentials.service_token = Some(SecretBytes::from_utf8(value)?);
        }
        if ssecurity.is_empty() {
            // A login/refresh response without `ssecurity` is a payload-shape failure
            // (C16c): the local component is configured, the cloud answer is incomplete.
            return Err(CloudError::Protocol(
                "login payload has no ssecurity".to_string(),
            ));
        }
        credentials.ssecurity = Some(SecretBytes::from_utf8(ssecurity)?);
        Ok(credentials)
    }

    /// Builds a credential set from already-wrapped login secrets (C16c).
    ///
    /// The token buffers move into the set (no additional plaintext copy); only the account
    /// id is stored as an ordinary `String`, as the persisted blob requires. Used by the
    /// tolerant QR confirm extraction, which keeps every field in [`SecretBytes`] from the
    /// moment it is read off the wire.
    pub fn from_login_secrets(
        user_id: SecretBytes,
        pass_token: Option<SecretBytes>,
        service_token: Option<SecretBytes>,
        ssecurity: SecretBytes,
        issued_at_ms: i64,
    ) -> Result<Self, CloudError> {
        let account = user_id.expose_secret_utf8().map_err(|_| {
            CloudError::Protocol("login payload account id is not UTF-8".to_string())
        })?;
        let mut credentials = Self::new(account, issued_at_ms)?;
        credentials.pass_token = pass_token;
        credentials.service_token = service_token;
        credentials.ssecurity = Some(ssecurity);
        Ok(credentials)
    }

    /// Sets the proactive refresh horizon.
    pub fn with_schedule(mut self, schedule: RefreshSchedule) -> Self {
        self.refresh_after_ms = schedule.refresh_after.as_millis() as u64;
        self
    }

    /// Account identifier. Personal data: do not log it.
    pub fn user_id(&self) -> &str {
        &self.user_id
    }

    /// Whether a `passToken` exists (so a refresh can succeed without the user).
    pub fn has_pass_token(&self) -> bool {
        self.pass_token.is_some()
    }

    /// Whether the credential can sign requests.
    pub fn is_usable(&self) -> bool {
        self.service_token.is_some() && self.ssecurity.is_some()
    }

    /// `ssecurity` as its base64 text, or `None` when absent.
    ///
    /// # Security
    ///
    /// This is the `Credentials` equivalent of [`SecretBytes::expose_secret`]: every call
    /// site must be reviewed, and the value must never be logged, formatted or persisted
    /// outside [`persist`]. The only production callers are the signing path (which needs
    /// the base64 text as a parameter) and the authenticated refresh request.
    pub fn expose_ssecurity_b64(&self) -> Option<&str> {
        self.ssecurity
            .as_ref()
            .and_then(|secret| secret.expose_secret_utf8().ok())
    }

    /// `serviceToken` text, or `None` when absent.
    ///
    /// # Security
    ///
    /// Same rule as [`Self::expose_ssecurity_b64`]: explicit exposure, reviewed call sites,
    /// never logged.
    pub fn expose_service_token(&self) -> Option<&str> {
        self.service_token
            .as_ref()
            .and_then(|secret| secret.expose_secret_utf8().ok())
    }

    /// `passToken` text, or `None` when absent.
    ///
    /// # Security
    ///
    /// Same rule as [`Self::expose_ssecurity_b64`]: explicit exposure, reviewed call sites,
    /// never logged.
    pub fn expose_pass_token(&self) -> Option<&str> {
        self.pass_token
            .as_ref()
            .and_then(|secret| secret.expose_secret_utf8().ok())
    }

    /// Records a successful refresh.
    ///
    /// `service_token` and `ssecurity` come from the SSO exchange; `pass_token` is kept
    /// unless the server rotated it. The issuance time restarts the proactive horizon.
    pub fn apply_refresh(
        &mut self,
        service_token: SecretBytes,
        ssecurity: SecretBytes,
        rotated_pass_token: Option<SecretBytes>,
        now_ms: i64,
    ) {
        self.service_token = Some(service_token);
        self.ssecurity = Some(ssecurity);
        if let Some(pass_token) = rotated_pass_token {
            self.pass_token = Some(pass_token);
        }
        self.issued_at_ms = now_ms;
    }

    /// Redacted state for the UI.
    pub fn state(&self, now_ms: i64) -> TokenState {
        let due = if self.is_usable() {
            Some(self.refresh_due_at_ms() - now_ms)
        } else {
            None
        };
        TokenState {
            has_service_token: self.service_token.is_some(),
            has_pass_token: self.pass_token.is_some(),
            has_ssecurity: self.ssecurity.is_some(),
            issued_at_ms: self.issued_at_ms,
            refresh_due_in_ms: due,
        }
    }

    /// Absolute time at which a proactive refresh is due.
    pub fn refresh_due_at_ms(&self) -> i64 {
        self.issued_at_ms
            .saturating_add(i64::try_from(self.refresh_after_ms).unwrap_or(i64::MAX))
    }

    /// Whether a proactive refresh should be attempted now.
    ///
    /// A credential that cannot sign requests always "needs refresh" (that is how the
    /// upstream code recovers a client constructed with only a `passToken`,
    /// `server.py:1475-1479`).
    pub fn needs_refresh(&self, now_ms: i64) -> bool {
        !self.is_usable() || now_ms >= self.refresh_due_at_ms()
    }

    /// Serializes the credential set into a `SecretBytes` blob for the secret store.
    pub fn to_blob(&self) -> Result<SecretBytes, CloudError> {
        let blob = CredentialBlob {
            version_title: CREDENTIAL_BLOB_VERSION,
            user_id: &self.user_id,
            pass_token: self.expose_pass_token(),
            service_token: self.expose_service_token(),
            ssecurity: self.expose_ssecurity_b64(),
            issued_at_ms: self.issued_at_ms,
            refresh_after_ms: self.refresh_after_ms,
        };
        let json = Zeroizing::new(
            serde_json::to_vec(&blob)
                .map_err(|error| CloudError::Protocol(format!("credential blob: {error}")))?,
        );
        Ok(SecretBytes::new(json.to_vec())?)
    }

    /// Parses a credential blob produced by [`Credentials::to_blob`].
    pub fn from_blob(blob: &SecretBytes) -> Result<Self, CloudError> {
        let text = Zeroizing::new(
            std::str::from_utf8(blob.expose_secret())
                .map_err(|_| CloudError::Protocol("credential blob is not UTF-8".into()))?
                .to_string(),
        );
        let parsed: CredentialBlobOwned = serde_json::from_str(&text)
            .map_err(|error| CloudError::Protocol(format!("credential blob: {error}")))?;
        if parsed.v != CREDENTIAL_BLOB_VERSION {
            return Err(CloudError::Protocol(
                "credential blob version is not supported".into(),
            ));
        }
        let mut credentials = Self::new(parsed.user_id, parsed.issued_at_ms)?;
        credentials.refresh_after_ms = parsed.refresh_after_ms;
        if let Some(value) = parsed.pass_token.filter(|value| !value.is_empty()) {
            credentials.pass_token = Some(SecretBytes::from_utf8(&value)?);
        }
        if let Some(value) = parsed.service_token.filter(|value| !value.is_empty()) {
            credentials.service_token = Some(SecretBytes::from_utf8(&value)?);
        }
        if let Some(value) = parsed.ssecurity.filter(|value| !value.is_empty()) {
            credentials.ssecurity = Some(SecretBytes::from_utf8(&value)?);
        }
        Ok(credentials)
    }
}

#[derive(Serialize)]
struct CredentialBlob<'a> {
    #[serde(rename = "v")]
    version_title: u8,
    #[serde(rename = "userId")]
    user_id: &'a str,
    #[serde(rename = "passToken", skip_serializing_if = "Option::is_none")]
    pass_token: Option<&'a str>,
    #[serde(rename = "serviceToken", skip_serializing_if = "Option::is_none")]
    service_token: Option<&'a str>,
    #[serde(rename = "ssecurity", skip_serializing_if = "Option::is_none")]
    ssecurity: Option<&'a str>,
    #[serde(rename = "issuedAtMs")]
    issued_at_ms: i64,
    #[serde(rename = "refreshAfterMs")]
    refresh_after_ms: u64,
}

#[derive(Deserialize)]
struct CredentialBlobOwned {
    v: u8,
    #[serde(rename = "userId")]
    user_id: String,
    #[serde(rename = "passToken", default)]
    pass_token: Option<String>,
    #[serde(rename = "serviceToken", default)]
    service_token: Option<String>,
    #[serde(rename = "ssecurity", default)]
    ssecurity: Option<String>,
    #[serde(rename = "issuedAtMs")]
    issued_at_ms: i64,
    #[serde(rename = "refreshAfterMs", default = "default_refresh_after_ms")]
    refresh_after_ms: u64,
}

fn default_refresh_after_ms() -> u64 {
    DEFAULT_REFRESH_AFTER.as_millis() as u64
}

/// Persists a credential set through the OS secret store.
///
/// Fails closed: a store error is returned as-is (mapped to
/// [`CloudError::Secret`]) and nothing is written anywhere else.
pub async fn persist(store: &dyn SecretStore, credentials: &Credentials) -> Result<(), CloudError> {
    let account = account_id(credentials.user_id())?;
    let blob = credentials.to_blob()?;
    store.store(&account, &blob).await?;
    Ok(())
}

/// Loads a credential set from the OS secret store.
///
/// `Ok(None)` means "no credential stored for this account"; a corrupt blob is an error
/// (never a partial credential).
pub async fn load(
    store: &dyn SecretStore,
    user_id: &str,
) -> Result<Option<Credentials>, CloudError> {
    let account = account_id(user_id)?;
    match store.load(&account).await {
        Ok(blob) => Ok(Some(Credentials::from_blob(&blob)?)),
        Err(SecretError::NotFound) => Ok(None),
        Err(error) => Err(CloudError::Secret(error)),
    }
}

/// Deletes the stored credential for an account (sign-out).
///
/// Missing entries are not an error: sign-out is idempotent.
pub async fn delete(store: &dyn SecretStore, user_id: &str) -> Result<(), CloudError> {
    let account = account_id(user_id)?;
    match store.delete(&account).await {
        Ok(()) | Err(SecretError::NotFound) => Ok(()),
        Err(error) => Err(CloudError::Secret(error)),
    }
}

fn account_id(user_id: &str) -> Result<AccountId, CloudError> {
    AccountId::new(user_id).map_err(CloudError::Secret)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials() -> Credentials {
        Credentials::from_login(
            "synthetic-uid-42",
            Some("synthetic-pass-token"),
            Some("synthetic-service-token"),
            "c3ludGhldGljLXNzZWN1cml0eQ==",
            1_700_000_000_000,
        )
        .expect("credentials")
    }

    #[test]
    fn debug_is_redacted_and_state_is_secret_free() {
        let credentials = credentials();
        let debug = format!("{credentials:?}");
        assert!(!debug.contains("synthetic"), "{debug}");
        assert!(debug.contains("has_pass_token: true"), "{debug}");
        let state = credentials.state(1_700_000_000_000);
        assert!(state.is_usable());
        assert_eq!(state.refresh_due_in_ms, Some(43_200_000));
        let state_debug = format!("{state:?}");
        assert!(!state_debug.contains("synthetic"), "{state_debug}");
    }

    #[test]
    fn expiry_tracking_uses_issue_time_and_schedule() {
        let mut credentials = credentials();
        assert!(!credentials.needs_refresh(1_700_000_000_000));
        assert!(credentials.needs_refresh(1_700_000_000_000 + 43_200_000));
        credentials = credentials.with_schedule(RefreshSchedule::after(Duration::from_secs(60)));
        assert!(credentials.needs_refresh(1_700_000_060_000));
        assert!(!credentials.needs_refresh(1_700_000_059_000));
    }

    #[test]
    fn credential_without_service_token_always_needs_refresh() {
        let credentials =
            Credentials::from_login("42", Some("pass"), None, "c3NlYw==", 1_700_000_000_000)
                .expect("credentials");
        assert!(!credentials.is_usable());
        assert!(credentials.needs_refresh(1_700_000_000_000));
        assert_eq!(credentials.state(1_700_000_000_000).refresh_due_in_ms, None);
    }

    #[test]
    fn blob_roundtrip_preserves_every_field() {
        let credentials = credentials();
        let blob = credentials.to_blob().expect("blob");
        let text = std::str::from_utf8(blob.expose_secret()).expect("utf8");
        assert!(text.contains("\"v\":1"), "{text}");
        assert!(text.contains("\"userId\":\"synthetic-uid-42\""), "{text}");
        let restored = Credentials::from_blob(&blob).expect("restored");
        assert_eq!(restored.user_id(), credentials.user_id());
        assert_eq!(
            restored.expose_service_token(),
            credentials.expose_service_token()
        );
        assert_eq!(
            restored.expose_ssecurity_b64(),
            credentials.expose_ssecurity_b64()
        );
        assert_eq!(restored.issued_at_ms, credentials.issued_at_ms);
    }

    #[test]
    fn blob_rejects_wrong_version_and_garbage() {
        let blob = SecretBytes::from_utf8("{\"v\":9,\"userId\":\"1\",\"issuedAtMs\":0}").unwrap();
        assert!(Credentials::from_blob(&blob).is_err());
        let garbage = SecretBytes::from_utf8("not json").unwrap();
        assert!(Credentials::from_blob(&garbage).is_err());
        let empty_user =
            SecretBytes::from_utf8("{\"v\":1,\"userId\":\"\",\"issuedAtMs\":0}").unwrap();
        assert!(Credentials::from_blob(&empty_user).is_err());
    }

    #[test]
    fn apply_refresh_advances_issue_time_and_keeps_pass_token() {
        let mut credentials = credentials();
        credentials.apply_refresh(
            SecretBytes::from_utf8("new-service-token").unwrap(),
            SecretBytes::from_utf8("bmV3LXNzZWNyaXR5").unwrap(),
            None,
            1_700_000_500_000,
        );
        assert_eq!(credentials.issued_at_ms, 1_700_000_500_000);
        assert_eq!(
            credentials.expose_service_token(),
            Some("new-service-token")
        );
        assert_eq!(
            credentials.expose_pass_token(),
            Some("synthetic-pass-token")
        );
        assert!(!credentials.needs_refresh(1_700_000_500_000));
    }

    #[tokio::test]
    async fn persistence_roundtrip_through_in_memory_store() {
        use camdeck_security::store::MemorySecretStore;

        let store = MemorySecretStore::default();
        let credentials = credentials();
        persist(&store, &credentials).await.expect("persist");
        let loaded = load(&store, "synthetic-uid-42")
            .await
            .expect("load")
            .expect("some");
        assert_eq!(
            loaded.expose_service_token(),
            credentials.expose_service_token()
        );
        assert!(load(&store, "999").await.expect("missing").is_none());
        delete(&store, "synthetic-uid-42").await.expect("delete");
        assert!(
            load(&store, "synthetic-uid-42")
                .await
                .expect("gone")
                .is_none()
        );
        delete(&store, "synthetic-uid-42")
            .await
            .expect("idempotent delete");
    }

    #[tokio::test]
    async fn persistence_fails_closed_on_unsupported_store() {
        let store = camdeck_security::UnsupportedSecretStore::default();
        let error = persist(&store, &credentials()).await.expect_err("fails");
        assert_eq!(error.class(), crate::error::ErrorClass::NotConfigured);
        assert!(matches!(error, CloudError::Secret(_)));
    }
}
