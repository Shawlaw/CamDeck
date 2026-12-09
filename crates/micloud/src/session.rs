//! Account session orchestration: QR login → OS secret store → device list → engine plan.
//!
//! This module is the glue between the protocol pieces ([`crate::qr`], [`crate::token`],
//! [`crate::client`]) and the desktop shell. It owns exactly one *active* account and one
//! *pending* QR session, and it never exposes a credential:
//!
//! ```text
//!  start_qr()           create the SSO QR session, remember the QR image URL + expiry
//!  poll_qr(session_id)  one long-poll step; on success persist the credential set,
//!                       build the signed cloud client, remember the active account
//!  restore()            rebuild the active account from the secret store at startup
//!  devices(refresh)     cached cloud device list (bounded TTL) + expanded camera slots
//!  stream_plan()        engine registrations for the active account:
//!                       `xiaomi://<uid>:<region>@<localip>?did=…&model=…`
//!                       plus the pass token the engine's `xiaomi:` section needs
//!  logout()             delete the stored credential set + the account marker
//! ```
//!
//! # Secret invariants
//!
//! * The credential set is persisted only through
//!   [`camdeck_security::SecretStore`] ([`crate::token::persist`]); a store failure is
//!   returned and the in-memory session is **not** installed (fail closed).
//! * The "which account is signed in" marker is itself stored in the OS secret store, not
//!   in a config file: the account id is personal data and must not be written in
//!   plaintext next to the app.
//! * [`SessionAccount`], [`SessionStatus`], [`QrLoginStart`] and [`QrLoginPoll`] carry no
//!   token, `ssecurity`, cookie or QR-image URL. `Debug` for the internal state prints
//!   only flags.
//! * The engine plan carries the pass token as [`SecretBytes`] so the one place that must
//!   render it (the in-memory engine YAML on the inherited pipe) has to call
//!   `expose_secret()` explicitly; nothing in this module logs it or puts it in a URL.
//!
//! # Region
//!
//! Upstream defaults the account region to `cn` and lets the user pick another region in
//! the login UI (`server.py:318`, `:2424`). C16's frozen command shapes carry no region
//! argument, so this build defaults to [`Region::Cn`]; [`AccountSession::with_region`]
//! exists for a future account-switch/region-selection command. A wrong region shows up as
//! a typed cloud error on `devices()`, never as a silent empty list.
//!
//! # Device→engine mapping
//!
//! The local minimal engine pulls a Xiaomi camera through its native `xiaomi:` source: it
//! needs the account pass token in its `xiaomi:` config section and a stream source
//! `xiaomi://<uid>:<region>@<camera local IP>?did=<did>&model=<model>` (the exact format
//! upstream CamDeck builds at `server.py:1374`; the engine-side shape is validated by
//! `internal/camdeck/config.go` in the C10 patch). [`AccountSession::stream_plan`] builds
//! that plan from the cached device list. Cameras without a usable LAN address or with a
//! model/id outside the safe alphabet are skipped: the renderer cannot play them, but they
//! still appear in the device list with their cloud state.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use camdeck_security::{AccountId, SecretBytes, SecretError, SecretStore};

use crate::client::{CloudClient, MiCloudClient, MiCloudClientBuilder};
use crate::device::{CameraSlot, CloudDevice, DeviceProfileCatalog, expand_dual_lens};
use crate::diagnostics::{
    LoginDiagnostics, NoLoginDiagnostics, PayloadShape, format_login_event_line,
};
use crate::error::{CloudError, ErrorClass};
use crate::http::{EndpointSet, HttpRequest, HttpTransport, Timeouts};
use crate::qr::{QR_SESSION_LIFETIME, QrLoginSession, QrPollOutcome};
use crate::region::{Region, is_allowed_qr_image_url};
use crate::signing::HttpMethod;
use crate::token::{Clock, Credentials};

/// Secret-store key that records which account is currently signed in.
///
/// It is an [`AccountId`] namespace like any other, but its blob is the account id (not a
/// token), so the "last account" never lands in a plaintext file in the app directory.
pub const ACTIVE_ACCOUNT_MARKER: &str = "camdeck.active-account";

/// How long a fetched device list is served from memory before a cloud round-trip.
pub const DEVICE_CACHE_TTL_MS: i64 = 30_000;

/// Maximum accepted QR PNG size (the real image is a few KiB).
pub const MAX_QR_PNG_BYTES: usize = 256 * 1024;

/// Observable QR state handed to the UI (`account_qr_poll`).
///
/// `scanned` is part of the frozen C16 contract. The ported Xiaomi long-poll protocol
/// (`micloud.py:208-227`) only distinguishes "still waiting" from success/expired, so this
/// build reports `pending` until it can report `confirmed`; `scanned` is reserved for a
/// future protocol signal and is never emitted today.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QrLoginState {
    /// Waiting for the user to scan/confirm.
    Pending,
    /// Reserved: the QR code was scanned but not confirmed (no ported signal yet).
    Scanned,
    /// Login completed; the account is now signed in.
    Confirmed,
    /// The 240 s session deadline elapsed or the server rejected the QR code.
    Expired,
    /// The flow failed; see [`QrLoginPoll::failure`].
    Failed,
}

impl QrLoginState {
    /// Stable snake_case identifier used on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Scanned => "scanned",
            Self::Confirmed => "confirmed",
            Self::Expired => "expired",
            Self::Failed => "failed",
        }
    }
}

/// Typed reason for [`QrLoginState::Failed`] (never a raw server string).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QrFailureReason {
    /// No HTTP response (DNS/connect/reset).
    Network,
    /// Deadline elapsed, or the QR session ended and must be restarted.
    Timeout,
    /// Cloud refused (auth/permission/credentials).
    Rejected,
    /// Cloud asked to retry later.
    RateLimited,
    /// Cloud server error.
    Upstream,
    /// Malformed response, including an incomplete confirm payload (C16c).
    Protocol,
    /// The OS secret store refused to persist the session.
    SecretStore,
    /// Local configuration problem (missing transport/store). Never used for a payload.
    NotConfigured,
}

impl QrFailureReason {
    /// Stable snake_case identifier used on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Timeout => "timeout",
            Self::Rejected => "rejected",
            Self::RateLimited => "rate_limited",
            Self::Upstream => "upstream",
            Self::Protocol => "protocol",
            Self::SecretStore => "secret_store",
            Self::NotConfigured => "not_configured",
        }
    }

    /// Classifies a cloud error into the typed QR failure vocabulary.
    ///
    /// C16c: [`ErrorClass::NotConfigured`] now reaches this function only for genuinely
    /// unconfigured local components; a session-lifecycle message is mapped to
    /// [`Self::Timeout`] (the session ended and the user must scan again) and a payload
    /// shape problem is already [`ErrorClass::Protocol`].
    pub fn from_error(error: &CloudError) -> Self {
        match error.class() {
            ErrorClass::Network => Self::Network,
            ErrorClass::Timeout => Self::Timeout,
            ErrorClass::RateLimited => Self::RateLimited,
            ErrorClass::Server | ErrorClass::Tls => Self::Upstream,
            ErrorClass::Protocol => Self::Protocol,
            ErrorClass::NotConfigured => match error {
                CloudError::Secret(_) => Self::SecretStore,
                CloudError::NotConfigured(message) if is_qr_session_lifecycle_error(message) => {
                    Self::Timeout
                }
                _ => Self::NotConfigured,
            },
            ErrorClass::AuthExpired
            | ErrorClass::InvalidCredentials
            | ErrorClass::PermissionDenied
            | ErrorClass::Client
            | ErrorClass::Rejected
            | ErrorClass::CaptchaRequired
            | ErrorClass::TwoFactorRequired
            | ErrorClass::QrExpired => Self::Rejected,
        }
    }
}

/// Whether a `NotConfigured` message is the QR session lifecycle talking, not a missing
/// local component (C16c).
///
/// These strings are internal, fixed and produced by [`crate::qr`] / [`AccountSession`]; a
/// finished session ("unknown QR session", "no QR session is pending", "QR session was not
/// started") must map to an expired session (`timeout`), never to `not_configured`.
pub fn is_qr_session_lifecycle_error(message: &str) -> bool {
    message == "unknown QR session"
        || message == "no QR session is pending"
        || message == "QR session was not started"
}

/// Public projection of the active account (never a token).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAccount {
    /// Xiaomi account id (personal data: display, do not log).
    pub account_id: String,
    /// Display name; empty for a QR login (the SSO does not return one).
    pub display_name: String,
    /// Cloud region in use.
    pub region: Region,
}

/// `account_session_status` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStatus {
    /// An account session with a usable token is active.
    pub signed_in: bool,
    /// Active account when `signed_in`.
    pub account: Option<SessionAccount>,
    /// The cloud rejected the session and a re-login is required.
    pub expired: bool,
}

/// `account_qr_start` payload (the QR bytes are served same-origin, not here).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrLoginStart {
    /// Session id to poll (opaque, random).
    pub session_id: String,
    /// Expiry of this QR session, Unix milliseconds.
    pub expires_at_ms: u64,
}

/// `account_qr_poll` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrLoginPoll {
    /// Current state.
    pub state: QrLoginState,
    /// Typed failure reason when `state == Failed`.
    pub failure: Option<QrFailureReason>,
    /// Redacted, names-only detail when the confirm payload was unusable (C16c).
    ///
    /// Carries the allowlisted field/parameter/cookie *names* that were present plus the
    /// required fields that were missing — never a token or account-id value. `None` for
    /// every state other than a failed confirm.
    pub detail: Option<String>,
    /// Account when `state == Confirmed`.
    pub account: Option<SessionAccount>,
}

/// One cached device-list read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSnapshot {
    /// Camera slots (dual-lens expanded, capabilities derived).
    pub slots: Vec<CameraSlot>,
    /// Cloud records the slots were derived from.
    pub devices: Vec<CloudDevice>,
    /// Unix milliseconds of the fetch.
    pub fetched_at_ms: i64,
    /// Served from the in-memory cache.
    pub from_cache: bool,
}

/// One engine stream registration for the active account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineStream {
    /// Engine stream id (`cam_<did>` / `cam_<did>_ch2`).
    pub stream_id: String,
    /// `xiaomi://` source URL (no credential; the token travels in the engine `xiaomi:` section).
    pub source: String,
}

/// Everything the engine needs to pull the active account's cameras.
#[derive(Clone, PartialEq, Eq)]
pub struct EngineStreamPlan {
    /// Account id the plan belongs to.
    pub account_id: String,
    /// Region code used in the source URLs.
    pub region: Region,
    /// Account pass token for the engine `xiaomi:` config section.
    ///
    /// Shared as an [`Arc`] because [`SecretBytes`] is deliberately not `Clone`; it
    /// zeroizes on drop and redacts `Debug`. The supervisor is the only consumer and renders
    /// it into the in-memory YAML on the inherited pipe.
    pub pass_token: Arc<SecretBytes>,
    /// Stream registrations in device-list order.
    pub streams: Vec<EngineStream>,
    /// Cameras skipped because they had no usable LAN address / safe identifier.
    pub skipped: usize,
}

impl std::fmt::Debug for EngineStreamPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // SecretBytes already redacts, but keep the plan's Debug deliberately shape-only.
        f.debug_struct("EngineStreamPlan")
            .field("account_id", &"<redacted>")
            .field("region", &self.region)
            .field("pass_token", &"<redacted>")
            .field("streams", &self.streams.len())
            .field("skipped", &self.skipped)
            .finish()
    }
}

struct ActiveAccount {
    account: SessionAccount,
    client: Arc<MiCloudClient>,
    pass_token: Option<Arc<SecretBytes>>,
    expired: AtomicBool,
}

struct QrRecord {
    session_id: String,
    /// Only the allowlisted SSO image URL; never rendered in a response.
    image_url: String,
    expires_at_ms: u64,
}

struct DeviceCache {
    devices: Vec<CloudDevice>,
    slots: Vec<CameraSlot>,
    fetched_at_ms: i64,
}

/// Account session orchestrator.
///
/// Cheap to clone through [`Arc`]; every method is safe to call from the control-API
/// threads. Async methods must run on a Tokio runtime (the shell owns a private one).
pub struct AccountSession {
    store: Arc<dyn SecretStore>,
    transport: Arc<dyn HttpTransport>,
    endpoints: EndpointSet,
    timeouts: Timeouts,
    clock: Arc<dyn Clock>,
    region: Region,
    catalog: DeviceProfileCatalog,
    login_diagnostics: Arc<dyn LoginDiagnostics>,
    active: Mutex<Option<ActiveAccount>>,
    cache: Mutex<Option<DeviceCache>>,
    qr: tokio::sync::Mutex<Option<QrLoginSession>>,
    qr_record: Mutex<Option<QrRecord>>,
    qr_png: Mutex<Option<(String, Vec<u8>)>>,
    qr_lifetime: Duration,
}

impl std::fmt::Debug for AccountSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountSession")
            .field("region", &self.region)
            .field("endpoints", &self.endpoints)
            .field("signed_in", &self.signed_in())
            .finish_non_exhaustive()
    }
}

impl AccountSession {
    /// Creates a session against production endpoints and a platform transport.
    pub fn new(
        store: Arc<dyn SecretStore>,
        transport: Arc<dyn HttpTransport>,
        clock: Arc<dyn Clock>,
        region: Region,
        catalog: DeviceProfileCatalog,
    ) -> Self {
        Self {
            store,
            transport,
            endpoints: EndpointSet::production(),
            timeouts: Timeouts::default(),
            clock,
            region,
            catalog,
            login_diagnostics: Arc::new(NoLoginDiagnostics),
            active: Mutex::new(None),
            cache: Mutex::new(None),
            qr: tokio::sync::Mutex::new(None),
            qr_record: Mutex::new(None),
            qr_png: Mutex::new(None),
            qr_lifetime: QR_SESSION_LIFETIME,
        }
    }

    /// Installs the redacted login-diagnostics sink (C16c).
    ///
    /// The shell supplies a bounded, rotated `%APPDATA%` file sink; tests supply a capture.
    /// Every QR session created after this call records its confirm failures there.
    pub fn with_login_diagnostics(mut self, diagnostics: Arc<dyn LoginDiagnostics>) -> Self {
        self.login_diagnostics = diagnostics;
        self
    }

    /// Overrides the endpoint policy (tests use [`EndpointSet::loopback_test`]).
    pub fn with_endpoints(mut self, endpoints: EndpointSet) -> Self {
        self.endpoints = endpoints;
        self
    }

    /// Overrides transport timeouts.
    pub fn with_timeouts(mut self, timeouts: Timeouts) -> Self {
        self.timeouts = timeouts;
        self
    }

    /// Overrides the QR session lifetime (tests; production uses [`QR_SESSION_LIFETIME`]).
    pub fn with_qr_lifetime(mut self, lifetime: Duration) -> Self {
        self.qr_lifetime = lifetime;
        self
    }

    /// Region used for signed API calls and `xiaomi:` sources.
    pub fn region(&self) -> Region {
        self.region
    }

    /// Whether an account is signed in (a token is installed).
    pub fn signed_in(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    fn lock_active(&self) -> std::sync::MutexGuard<'_, Option<ActiveAccount>> {
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn builder(&self) -> MiCloudClientBuilder {
        MiCloudClient::builder()
            .endpoints(self.endpoints.clone())
            .transport(Arc::clone(&self.transport))
            .clock(Arc::clone(&self.clock))
            .timeouts(self.timeouts)
            .region(self.region)
            .secret_store(Arc::clone(&self.store))
            .device_profiles(self.catalog.clone())
    }

    fn sso_context(&self) -> crate::sso::SsoContext {
        crate::sso::SsoContext::new(
            Arc::clone(&self.transport),
            self.endpoints.clone(),
            self.timeouts,
            Arc::clone(&self.clock),
        )
    }

    async fn marker_account(&self) -> Result<Option<String>, CloudError> {
        let account = AccountId::new(ACTIVE_ACCOUNT_MARKER).map_err(CloudError::Secret)?;
        match self.store.load(&account).await {
            Ok(blob) => {
                let raw = blob.expose_secret_utf8().map_err(|_| {
                    CloudError::Protocol("active-account marker is not UTF-8".into())
                })?;
                AccountId::new(raw).map_err(CloudError::Secret)?;
                Ok(Some(raw.to_string()))
            }
            Err(SecretError::NotFound) => Ok(None),
            Err(error) => Err(CloudError::Secret(error)),
        }
    }

    async fn write_marker(&self, account_id: &str) -> Result<(), CloudError> {
        let account = AccountId::new(ACTIVE_ACCOUNT_MARKER).map_err(CloudError::Secret)?;
        let value = SecretBytes::from_utf8(account_id)?;
        self.store
            .store(&account, &value)
            .await
            .map_err(CloudError::Secret)
    }

    async fn clear_marker(&self) -> Result<(), CloudError> {
        let account = AccountId::new(ACTIVE_ACCOUNT_MARKER).map_err(CloudError::Secret)?;
        match self.store.delete(&account).await {
            Ok(()) | Err(SecretError::NotFound) => Ok(()),
            Err(error) => Err(CloudError::Secret(error)),
        }
    }

    fn install_active(
        &self,
        client: MiCloudClient,
        account: SessionAccount,
        pass_token: Option<SecretBytes>,
    ) {
        *self.lock_active() = Some(ActiveAccount {
            account,
            client: Arc::new(client),
            pass_token: pass_token.map(Arc::new),
            expired: AtomicBool::new(false),
        });
        *self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// Rebuilds the active account from the secret store at startup.
    ///
    /// A stale marker (no stored credential set) is deleted so the next start is clean.
    pub async fn restore(&self) -> Result<Option<SessionAccount>, CloudError> {
        let Some(account_id) = self.marker_account().await? else {
            return Ok(None);
        };
        let Some(credentials) = crate::token::load(self.store.as_ref(), &account_id).await? else {
            self.clear_marker().await?;
            return Ok(None);
        };
        let pass_token = credentials
            .expose_pass_token()
            .map(SecretBytes::from_utf8)
            .transpose()?;
        let account = SessionAccount {
            account_id: account_id.clone(),
            display_name: String::new(),
            region: self.region,
        };
        let client = self.builder().credentials(credentials).build()?;
        if !client.token_state().is_usable() {
            // A stored passToken without a serviceToken is not a usable session; do not
            // present a signed-in UI state that cannot list devices.
            self.install_active(client, account.clone(), pass_token);
            self.mark_expired();
            return Ok(Some(account));
        }
        self.install_active(client, account.clone(), pass_token);
        Ok(Some(account))
    }

    /// Current public session status.
    pub fn status(&self) -> SessionStatus {
        let guard = self.lock_active();
        match guard.as_ref() {
            Some(active) => SessionStatus {
                signed_in: active.client.token_state().is_usable(),
                account: Some(active.account.clone()),
                expired: active.expired.load(Ordering::SeqCst),
            },
            None => SessionStatus {
                signed_in: false,
                account: None,
                expired: false,
            },
        }
    }

    fn mark_expired(&self) {
        if let Some(active) = self.lock_active().as_ref() {
            active.expired.store(true, Ordering::SeqCst);
        }
    }

    /// Creates a QR login session. Replaces any pending session.
    pub async fn start_qr(&self) -> Result<QrLoginStart, CloudError> {
        let mut session = QrLoginSession::new(self.sso_context())?
            .with_diagnostics(Arc::clone(&self.login_diagnostics));
        let start = session.start().await?;
        let expires_at_ms = u64::try_from(
            session
                .created_at_ms()
                .saturating_add(i64::try_from(self.qr_lifetime.as_millis()).unwrap_or(i64::MAX)),
        )
        .unwrap_or(u64::MAX);
        {
            let mut record = self
                .qr_record
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *record = Some(QrRecord {
                session_id: start.id.clone(),
                image_url: start.qr_url.clone(),
                expires_at_ms,
            });
        }
        *self
            .qr_png
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self.qr.lock().await = Some(session);
        Ok(QrLoginStart {
            session_id: start.id,
            expires_at_ms,
        })
    }

    /// Performs exactly one QR long-poll step.
    ///
    /// On `confirmed` the credential set is persisted in the OS secret store and the
    /// signed client is installed. A persistence failure leaves no in-memory session.
    ///
    /// C16c: a session that has already ended (`unknown QR session`, `no QR session is
    /// pending`, `QR session was not started`) is reported as `expired` + `timeout`, never as
    /// `failed` + `not_configured`; a confirm payload that cannot produce a usable token set
    /// is reported as `failed` + `protocol` with the redacted `detail`.
    pub async fn poll_qr(&self, session_id: &str) -> Result<QrLoginPoll, CloudError> {
        if !self.qr_matches(session_id) {
            return Ok(self.session_ended_poll("unknown QR session"));
        }
        // C16-R1-04: enforce the advertised `expiresAtMs` in the poll state machine. The
        // asset route already 404s after expiry; the poll must not keep saying `pending`.
        if self.qr_expired(session_id) {
            self.finish_qr();
            *self.qr.lock().await = None;
            return Ok(QrLoginPoll {
                state: QrLoginState::Expired,
                failure: Some(QrFailureReason::Timeout),
                detail: None,
                account: None,
            });
        }
        let mut guard = self.qr.lock().await;
        let Some(session) = guard.as_mut() else {
            return Ok(self.session_ended_poll("no QR session is pending"));
        };
        if session.id() != session_id {
            return Ok(self.session_ended_poll("unknown QR session"));
        }
        let outcome = session.poll_once().await;
        match outcome {
            Ok(QrPollOutcome::Waiting) => {
                // A long-poll can outlive the session deadline; report expiry, not pending.
                if self.qr_expired(session_id) {
                    self.finish_qr();
                    *guard = None;
                    return Ok(QrLoginPoll {
                        state: QrLoginState::Expired,
                        failure: Some(QrFailureReason::Timeout),
                        detail: None,
                        account: None,
                    });
                }
                Ok(QrLoginPoll {
                    state: QrLoginState::Pending,
                    failure: None,
                    detail: None,
                    account: None,
                })
            }
            Ok(QrPollOutcome::Expired) => {
                self.finish_qr();
                Ok(QrLoginPoll {
                    state: QrLoginState::Expired,
                    failure: None,
                    detail: None,
                    account: None,
                })
            }
            Ok(QrPollOutcome::Success) => {
                let credentials = session
                    .take_credentials()
                    .ok_or_else(|| CloudError::Protocol("QR success without credentials".into()))?;
                // C16e R1: which field supplied the identity the refresh will send to SSO.
                let identity_source = session.identity_source();
                match self.install_login(credentials, identity_source).await {
                    Ok(account) => {
                        self.finish_qr();
                        Ok(QrLoginPoll {
                            state: QrLoginState::Confirmed,
                            failure: None,
                            detail: None,
                            account: Some(account),
                        })
                    }
                    Err(error) => {
                        // Fail closed: no in-memory token survives a persistence failure.
                        self.finish_qr();
                        Err(error)
                    }
                }
            }
            Err(error)
                if matches!(
                    &error,
                    CloudError::NotConfigured(message)
                        if is_qr_session_lifecycle_error(message)
                ) =>
            {
                // A finished session is a normal end of the flow: `expired` + `timeout` so
                // the UI says "scan again", not "the local login component is broken".
                self.finish_qr();
                Ok(QrLoginPoll {
                    state: QrLoginState::Expired,
                    failure: Some(QrFailureReason::Timeout),
                    detail: None,
                    account: None,
                })
            }
            Err(error) => {
                // Transient transport/HTTP failures are swallowed by `poll_once` as
                // `Waiting`; anything that surfaces here set the session's terminal error
                // state, so the UI sees a typed `failed` (never a silent hang). An
                // incomplete confirm payload is `protocol` with the redacted detail.
                let failure = QrFailureReason::from_error(&error);
                let detail = session.failure_detail().map(str::to_string);
                let expired = matches!(error.class(), ErrorClass::QrExpired);
                self.finish_qr();
                Ok(QrLoginPoll {
                    state: if expired {
                        QrLoginState::Expired
                    } else {
                        QrLoginState::Failed
                    },
                    failure: Some(failure),
                    detail,
                    account: None,
                })
            }
        }
    }

    /// Builds the `expired` + `timeout` poll for a session that no longer exists.
    ///
    /// C16c: this used to be `Err(NotConfigured(..))`, which the UI rendered as "本机登录组件
    /// 未就绪" (local component not ready) even though nothing was misconfigured. It also
    /// records one redacted diagnostic line naming the lifecycle stage and the wire reason
    /// (`timeout`), so a finished session cannot read as a broken local component in the log
    /// either.
    fn session_ended_poll(&self, message: &'static str) -> QrLoginPoll {
        let reason = QrFailureReason::Timeout;
        let line = format_login_event_line(
            self.clock.now_ms(),
            "session_lifecycle",
            reason.as_str(),
            message,
            &PayloadShape::default(),
            &[],
        );
        self.login_diagnostics.record(&line);
        QrLoginPoll {
            state: QrLoginState::Expired,
            failure: Some(reason),
            detail: None,
            account: None,
        }
    }

    /// Whether the pending QR session exists and its deadline has passed.
    fn qr_expired(&self, session_id: &str) -> bool {
        let now = u64::try_from(self.clock.now_ms()).unwrap_or(u64::MAX);
        self.qr_record
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_some_and(|record| record.session_id == session_id && now >= record.expires_at_ms)
    }

    fn qr_matches(&self, session_id: &str) -> bool {
        self.qr_record
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_some_and(|record| record.session_id == session_id)
    }

    fn finish_qr(&self) {
        *self
            .qr_record
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *self
            .qr_png
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// Installs a completed QR login and reports it as successful.
    ///
    /// # C16e: the token pair is refreshed **before** the login is announced (a fork deviation)
    ///
    /// Upstream's QR flow stores the confirm payload's pair and signs business requests with it
    /// (`server.py:2091-2100`), exchanging it only when the pair is missing
    /// (`server.py:1468-1479`) or on a 401 (`micloud.py:343-346`). The port reproduced that, and
    /// the live cloud refused the pair: the owner's log shows
    /// `class=invalid_credentials cloud_code=70016`, a class only `perform_refresh` (and the
    /// login-only `classify_sso_failure`) can produce — so the 401 branch was running and being
    /// refused, not skipped.
    ///
    /// The fork therefore exchanges the pair here, before the login is reported successful, so
    /// the first signed call already uses a token the business API accepts. It costs one extra
    /// SSO request per login — the same request upstream makes on its first 401 — and is
    /// validated on a real account (fresh scan, 21 devices, `token_source=refreshed`).
    ///
    /// [`MiCloudClient::install_login_credentials`] runs the exchange and persists the fresh
    /// pair, falling back to the confirm payload's pair when the exchange fails (that fallback
    /// *is* upstream's behaviour). The winning source is kept on the client for diagnostics.
    ///
    /// A secret-store failure still fails the whole login (fail closed): no in-memory token
    /// survives a persistence error.
    async fn install_login(
        &self,
        credentials: Credentials,
        identity_source: Option<&'static str>,
    ) -> Result<SessionAccount, CloudError> {
        let account_id = credentials.user_id().to_string();
        let pass_token = credentials
            .expose_pass_token()
            .map(SecretBytes::from_utf8)
            .transpose()?;
        let account = SessionAccount {
            account_id: account_id.clone(),
            display_name: String::new(),
            region: self.region,
        };
        let client = self.builder().build()?;
        // Persists the winning pair first; a store failure returns before the client keeps it.
        let outcome = client
            .install_login_credentials(credentials, identity_source)
            .await?;
        // C16e: record which source won, and (repair R1) which field supplied the identity the
        // exchange sent plus the number SSO answered. The next live `device_list` refusal can
        // then be read against this line, which is what `cloud_code=70016` cannot say.
        self.login_diagnostics
            .record(&crate::diagnostics::format_install_refresh_line(
                self.clock.now_ms(),
                outcome.identity_source,
                outcome.token_source.as_str(),
                Some(outcome.refresh.as_str()),
                outcome.sso_code,
            ));
        self.write_marker(&account_id).await?;
        self.install_active(client, account.clone(), pass_token);
        Ok(account)
    }

    /// Fetches (or serves from cache) the active account's device list.
    pub async fn devices(&self, refresh: bool) -> Result<DeviceSnapshot, CloudError> {
        let client = {
            let guard = self.lock_active();
            let Some(active) = guard.as_ref() else {
                return Err(CloudError::NotConfigured("no account is signed in"));
            };
            Arc::clone(&active.client)
        };
        if !refresh
            && let Some(cached) = self
                .cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
        {
            let age = self.clock.now_ms().saturating_sub(cached.fetched_at_ms);
            if age < DEVICE_CACHE_TTL_MS {
                return Ok(DeviceSnapshot {
                    slots: cached.slots.clone(),
                    devices: cached.devices.clone(),
                    fetched_at_ms: cached.fetched_at_ms,
                    from_cache: true,
                });
            }
        }
        let devices = match client.device_list().await {
            Ok(devices) => devices,
            Err(error) => {
                if error.class() == ErrorClass::AuthExpired {
                    self.mark_expired();
                }
                return Err(error);
            }
        };
        let slots = expand_dual_lens(&self.catalog, &devices, false, &BTreeMap::new())?;
        let fetched_at_ms = self.clock.now_ms();
        *self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(DeviceCache {
            devices: devices.clone(),
            slots: slots.clone(),
            fetched_at_ms,
        });
        Ok(DeviceSnapshot {
            slots,
            devices,
            fetched_at_ms,
            from_cache: false,
        })
    }

    /// Refreshes the device list and returns one camera by slot id.
    ///
    /// The cloud has no "reconnect" call for a camera; the honest local action is a device
    /// list refresh, which is what the engine's pull/retry then uses. The returned state is
    /// the cloud's view (online/offline), never a fabricated "online".
    pub async fn reconnect(&self, stream_id: &str) -> Result<CameraSlot, CloudError> {
        let snapshot = self.devices(true).await?;
        snapshot
            .slots
            .into_iter()
            .find(|slot| slot.stream_id == stream_id)
            .ok_or(CloudError::NotConfigured(
                "camera is not in the device list",
            ))
    }

    /// Loads a stored account's credential set and makes it active.
    pub async fn switch_account(&self, account_id: &str) -> Result<SessionAccount, CloudError> {
        AccountId::new(account_id).map_err(CloudError::Secret)?;
        let Some(credentials) = crate::token::load(self.store.as_ref(), account_id).await? else {
            return Err(CloudError::NotConfigured(
                "no stored credential set for that account",
            ));
        };
        let pass_token = credentials
            .expose_pass_token()
            .map(SecretBytes::from_utf8)
            .transpose()?;
        let client = self.builder().credentials(credentials).build()?;
        let account = SessionAccount {
            account_id: account_id.to_string(),
            display_name: String::new(),
            region: self.region,
        };
        self.write_marker(account_id).await?;
        self.install_active(client, account.clone(), pass_token);
        Ok(account)
    }

    /// Signs the active account out: deletes the stored credential set and the marker.
    ///
    /// The Xiaomi-side session is not revoked (there is no proven revoke endpoint); the UI
    /// must not claim otherwise.
    pub async fn logout(&self) -> Result<(), CloudError> {
        let snapshot = self.lock_active().take();
        let mut first_error = None;
        if let Some(active) = snapshot
            && let Err(error) = active.client.sign_out().await
        {
            first_error = Some(error);
        }
        if let Err(error) = self.clear_marker().await {
            first_error.get_or_insert(error);
        }
        *self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.finish_qr();
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Builds the engine stream plan for the active account.
    ///
    /// Returns `None` when no account is signed in. Requires a device-list read first
    /// ([`Self::devices`]); the plan is built from the cache so it never performs I/O.
    pub fn stream_plan(&self) -> Result<Option<EngineStreamPlan>, CloudError> {
        let (account_id, region, pass_token) = {
            let guard = self.lock_active();
            let Some(active) = guard.as_ref() else {
                return Ok(None);
            };
            let Some(token) = active.pass_token.as_ref() else {
                return Err(CloudError::NotConfigured(
                    "the active session has no pass token for the engine",
                ));
            };
            (
                active.account.account_id.clone(),
                self.region,
                token.clone(),
            )
        };
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|cache| cache.devices.clone());
        let Some(devices) = cache else {
            return Ok(None);
        };
        let mut streams = Vec::new();
        let mut skipped = 0usize;
        for device in &devices {
            match streams_for_device(device, &account_id, region) {
                Ok(mut device_streams) => streams.append(&mut device_streams),
                Err(_) => skipped += 1,
            }
        }
        Ok(Some(EngineStreamPlan {
            account_id,
            region,
            pass_token,
            streams,
            skipped,
        }))
    }

    /// Fetches the pending QR PNG from the SSO image host and returns its bytes.
    ///
    /// The image is served same-origin by the shell so the frozen `img-src 'self'` CSP needs
    /// no `data:` or remote source. Only the allowlisted SSO image host is contacted; the
    /// response must be a bounded PNG. Returns an error once the session is no longer
    /// pending (the asset route then serves 404).
    pub async fn qr_png(&self, session_id: &str) -> Result<Vec<u8>, CloudError> {
        let record = {
            let guard = self
                .qr_record
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.as_ref() {
                Some(record) if record.session_id == session_id => {
                    let now = u64::try_from(self.clock.now_ms()).unwrap_or(u64::MAX);
                    if now >= record.expires_at_ms {
                        return Err(CloudError::QrExpired);
                    }
                    record.image_url.clone()
                }
                _ => return Err(CloudError::NotConfigured("no pending QR session")),
            }
        };
        if let Some((cached_id, bytes)) = self
            .qr_png
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            && cached_id == session_id
        {
            return Ok(bytes.clone());
        }
        if self.endpoints.is_test() {
            self.endpoints.validate_server_url(&record)?;
        } else if !is_allowed_qr_image_url(&record) {
            return Err(CloudError::Protocol(
                "QR image URL is outside the allowlist".into(),
            ));
        }
        let request =
            HttpRequest::new(HttpMethod::Get, record.clone()).with_header("accept", "image/png");
        let response = self
            .transport
            .execute(request)
            .await
            .map_err(|error| error.into_cloud_error())?;
        if response.status != 200 {
            return Err(CloudError::HttpStatus {
                status: response.status,
                class: ErrorClass::Client,
            });
        }
        if response.body.is_empty() || response.body.len() > MAX_QR_PNG_BYTES {
            return Err(CloudError::Protocol(
                "QR image has an unsupported size".into(),
            ));
        }
        crate::session::validate_png(&response.body)?;
        *self
            .qr_png
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some((session_id.to_string(), response.body.clone()));
        Ok(response.body)
    }
}

/// Validates the PNG signature of the QR image bytes (no image decoder needed here).
pub fn validate_png(bytes: &[u8]) -> Result<(), CloudError> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if bytes.len() < SIGNATURE.len() || bytes[..SIGNATURE.len()] != SIGNATURE {
        return Err(CloudError::Protocol("QR image is not a PNG".into()));
    }
    Ok(())
}

/// Builds the engine stream registrations for one cloud device.
fn streams_for_device(
    device: &CloudDevice,
    uid: &str,
    region: Region,
) -> Result<Vec<EngineStream>, CloudError> {
    let did = device.did.trim();
    let model = device.model.trim();
    let host = device.localip.trim();
    if !safe_engine_id(did) || !safe_model(model) {
        return Err(CloudError::NotConfigured(
            "device id or model is not engine-safe",
        ));
    }
    let address: std::net::IpAddr = host
        .parse()
        .map_err(|_| CloudError::NotConfigured("camera has no usable LAN address"))?;
    let host = match address {
        std::net::IpAddr::V4(ip) => ip.to_string(),
        std::net::IpAddr::V6(ip) => format!("[{ip}]"),
    };
    let mut base = format!("xiaomi://{uid}:{region}@{host}");
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("did", did)
        .append_pair("model", model)
        .finish();
    base.push('?');
    base.push_str(&query);
    let mut streams = vec![EngineStream {
        stream_id: format!("cam_{did}"),
        source: base.clone(),
    }];
    if crate::device::is_dual_lens_camera(model, None) {
        streams.push(EngineStream {
            stream_id: format!("cam_{did}_ch2"),
            source: format!("{base}&channel=2"),
        });
    }
    Ok(streams)
}

/// Engine-safe opaque id alphabet (no query separators, no whitespace).
fn safe_engine_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Engine-safe model alphabet (`chuangmi.camera.ipc019`, `isa.camera.hlmax`, …).
fn safe_model(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::ManualClock;
    use camdeck_security::UnsupportedSecretStore;

    fn session() -> AccountSession {
        AccountSession::new(
            Arc::new(UnsupportedSecretStore::default()),
            Arc::new(crate::test_support::NullTransport),
            Arc::new(ManualClock::new(1_700_000_000_000)),
            Region::Cn,
            DeviceProfileCatalog::empty(),
        )
    }

    fn device(did: &str, model: &str, localip: &str) -> CloudDevice {
        CloudDevice {
            did: did.to_string(),
            name: "Camera".into(),
            model: model.to_string(),
            localip: localip.to_string(),
            is_online: Some(true),
            pid: None,
            parent_id: None,
            parent_model: None,
            shared_from: None,
        }
    }

    #[test]
    fn png_signature_is_enforced() {
        assert!(validate_png(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0]).is_ok());
        assert!(validate_png(b"GIF89a").is_err());
        assert!(validate_png(b"").is_err());
    }

    #[test]
    fn stream_source_matches_the_upstream_shape() {
        let plan = streams_for_device(
            &device("did-1", "chuangmi.camera.ipc019", "192.168.1.50"),
            "12345",
            Region::Cn,
        )
        .expect("streams");
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].stream_id, "cam_did-1");
        assert_eq!(
            plan[0].source,
            "xiaomi://12345:cn@192.168.1.50?did=did-1&model=chuangmi.camera.ipc019"
        );
    }

    #[test]
    fn dual_lens_device_gets_a_channel_two_stream() {
        let plan = streams_for_device(
            &device("did-2", "chuangmi.camera.dual", "10.0.0.2"),
            "9",
            Region::Us,
        )
        .expect("streams");
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[1].stream_id, "cam_did-2_ch2");
        assert!(plan[1].source.ends_with("&channel=2"), "{}", plan[1].source);
        assert!(plan[1].source.starts_with("xiaomi://9:us@10.0.0.2?"));
    }

    #[test]
    fn ipv6_lan_address_is_bracketed_and_encoded() {
        let plan = streams_for_device(
            &device("did-3", "chuangmi.camera.ipc019", "fe80::1"),
            "1",
            Region::Cn,
        )
        .expect("streams");
        assert!(plan[0].source.contains("@[fe80::1]?"), "{}", plan[0].source);
    }

    #[test]
    fn unsafe_identifiers_and_missing_lan_address_are_skipped() {
        for device in [
            device("did 1", "chuangmi.camera.ipc019", "192.168.1.50"),
            device("did-1", "chuangmi camera", "192.168.1.50"),
            device("did-1", "chuangmi.camera.ipc019", ""),
            device("did-1", "chuangmi.camera.ipc019", "camera.local"),
        ] {
            assert!(
                streams_for_device(&device, "1", Region::Cn).is_err(),
                "{device:?} must not become an engine source"
            );
        }
    }

    #[test]
    fn unsigned_session_reports_signed_out_and_no_plan() {
        let session = session();
        assert!(!session.signed_in());
        assert_eq!(
            session.status(),
            SessionStatus {
                signed_in: false,
                account: None,
                expired: false
            }
        );
        assert!(session.stream_plan().expect("no plan").is_none());
    }

    #[tokio::test]
    async fn qr_png_is_refused_without_a_pending_session() {
        let session = session();
        let error = session.qr_png("nope").await.expect_err("no session");
        assert_eq!(error.class(), ErrorClass::NotConfigured);
    }

    #[tokio::test]
    async fn unsupported_store_fails_closed_on_login() {
        // The unsupported store cannot persist; installing a login must fail and leave no
        // in-memory session behind.
        let session = session();
        let credentials = Credentials::from_login(
            "12345",
            Some("synthetic-pass-token"),
            Some("synthetic-service-token"),
            "c3ludGhldGljLXNzZWN1cml0eQ==",
            1_700_000_000_000,
        )
        .expect("credentials");
        assert!(session.install_login(credentials, None).await.is_err());
        assert!(!session.signed_in());
        assert!(session.stream_plan().expect("no plan").is_none());
    }
}
