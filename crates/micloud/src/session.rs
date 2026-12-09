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
//! that plan from the cached device list.
//!
//! Not every cloud record is a camera: upstream keeps a record only when its model contains
//! `camera` or `ipc` (`server.py:1371`), so the same filter gates the device list and the plan.
//! A camera with no usable LAN address is still supported: the source is rendered without a
//! host (`xiaomi://<uid>:<region>@?did=…&model=…`) and the engine's CS2 producer falls back to
//! WAN direct / Xiaomi cloud relay (the patched `cs2.DialOptions`). A camera with a
//! *malformed* host or an id/model outside the safe alphabet is skipped, and the plan reports
//! a per-reason breakdown ([`StreamPlanDiagnostics`]) instead of swallowing the failure.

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
    /// Names/codes-only summary of how the plan was built (what was filtered/skipped and why).
    pub diagnostics: StreamPlanDiagnostics,
}

/// Why one cloud camera record could not become an engine stream.
///
/// Each value is a stable, low-cardinality code suitable for a log line; no device name,
/// id, account id or token appears in [`StreamSkipReason::as_code`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamSkipReason {
    /// `did` is empty or outside the engine-safe opaque-id alphabet.
    UnsafeId,
    /// `model` is empty or outside the engine-safe model alphabet.
    UnsafeModel,
    /// The account id is not all ASCII digits, which the engine `xiaomi:` section requires.
    NonNumericUid,
    /// `localip` is present but is not an IPv4/IPv6 literal (an empty address is *not* a
    /// skip: it is a cloud-only camera and is rendered as a hostless source).
    UnsafeLanHost,
}

impl StreamSkipReason {
    /// Stable snake_case code for diagnostics.
    pub fn as_code(self) -> &'static str {
        match self {
            Self::UnsafeId => "unsafe_id",
            Self::UnsafeModel => "unsafe_model",
            Self::NonNumericUid => "non_numeric_uid",
            Self::UnsafeLanHost => "unsafe_lan_host",
        }
    }
}

/// Names/codes-only build summary of an [`EngineStreamPlan`].
///
/// This is the line the desktop shell logs on every account reconcile; it must stay free of
/// device names, ids, account ids and tokens so it can be pasted into an issue. The counts
/// answer the owner's question "why did my 21 devices produce N tiles?":
///
/// * `total_devices` — cloud records on the account;
/// * `filtered` — records whose model is not a camera (`camera`/`ipc` substring rule);
/// * `cameras` — records that passed the filter;
/// * `built` — engine streams produced (a dual-lens camera yields two);
/// * `skipped` — cameras that could not be streamed, split by `reasons=…`;
/// * `cloud_only_cameras` — cameras whose streams were built without a LAN host (engine
///   WAN/cloud-relay path). This counts **cameras**, not streams: a cloud-only dual-lens
///   camera contributes two streams to `built` but one to this counter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamPlanDiagnostics {
    /// Cloud records in the cached device list.
    pub total_devices: usize,
    /// Records filtered out because their model is not a camera.
    pub filtered: usize,
    /// Records that passed the camera-model filter.
    pub cameras: usize,
    /// Engine streams produced.
    pub built: usize,
    /// Cameras skipped (sum of the per-reason counters).
    pub skipped: usize,
    /// Cameras whose streams were built without a LAN host (cloud-only cameras).
    ///
    /// Unit: **cameras**, not streams. A cloud-only dual-lens camera is one camera here and
    /// two entries in [`Self::built`]. The diagnostic label is `cloud_only_cameras` so the two
    /// units cannot be confused when reading the line.
    pub cloud_only_cameras: usize,
    /// Skipped because `did` is outside the safe alphabet.
    pub skipped_unsafe_id: usize,
    /// Skipped because `model` is outside the safe alphabet.
    pub skipped_unsafe_model: usize,
    /// Skipped because the account id is not all ASCII digits.
    pub skipped_non_numeric_uid: usize,
    /// Skipped because `localip` is present but is not an IP literal.
    pub skipped_unsafe_lan_host: usize,
}

impl StreamPlanDiagnostics {
    /// Records one skipped camera under its reason.
    pub fn record_skip(&mut self, reason: StreamSkipReason) {
        self.skipped = self.skipped.saturating_add(1);
        let counter = match reason {
            StreamSkipReason::UnsafeId => &mut self.skipped_unsafe_id,
            StreamSkipReason::UnsafeModel => &mut self.skipped_unsafe_model,
            StreamSkipReason::NonNumericUid => &mut self.skipped_non_numeric_uid,
            StreamSkipReason::UnsafeLanHost => &mut self.skipped_unsafe_lan_host,
        };
        *counter = counter.saturating_add(1);
    }

    /// One-line, names/codes-only diagnostic for the shell log.
    pub fn diagnostic_line(&self) -> String {
        format!(
            "stage=stream_plan total={} filtered={} cameras={} built={} skipped={} cloud_only_cameras={} reasons=unsafe_id:{},unsafe_model:{},non_numeric_uid:{},unsafe_lan_host:{}",
            self.total_devices,
            self.filtered,
            self.cameras,
            self.built,
            self.skipped,
            self.cloud_only_cameras,
            self.skipped_unsafe_id,
            self.skipped_unsafe_model,
            self.skipped_non_numeric_uid,
            self.skipped_unsafe_lan_host,
        )
    }
}

impl std::fmt::Debug for EngineStreamPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // SecretBytes already redacts, but keep the plan's Debug deliberately shape-only.
        f.debug_struct("EngineStreamPlan")
            .field("account_id", &"<redacted>")
            .field("region", &self.region)
            .field("pass_token", &"<redacted>")
            .field("streams", &self.streams.len())
            .field("diagnostics", &self.diagnostics)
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
        let mut diagnostics = StreamPlanDiagnostics {
            total_devices: devices.len(),
            ..StreamPlanDiagnostics::default()
        };
        for device in &devices {
            // Upstream's device filter (`server.py:1371`): only camera records are listed or
            // streamed. A filtered record is counted here and appears nowhere else — no tile,
            // no rail row, no slot, no engine stream.
            if !device.looks_like_camera() {
                diagnostics.filtered = diagnostics.filtered.saturating_add(1);
                continue;
            }
            diagnostics.cameras = diagnostics.cameras.saturating_add(1);
            match streams_for_device(device, &account_id, region) {
                Ok(built) => {
                    diagnostics.built = diagnostics.built.saturating_add(built.streams.len());
                    if built.cloud_only {
                        diagnostics.cloud_only_cameras =
                            diagnostics.cloud_only_cameras.saturating_add(1);
                    }
                    streams.extend(built.streams);
                }
                Err(reason) => diagnostics.record_skip(reason),
            }
        }
        Ok(Some(EngineStreamPlan {
            account_id,
            region,
            pass_token,
            streams,
            diagnostics,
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

/// One camera's engine streams plus whether they were built without a LAN host.
#[derive(Debug)]
struct BuiltDeviceStreams {
    streams: Vec<EngineStream>,
    cloud_only: bool,
}

/// Builds the engine stream registrations for one cloud camera.
///
/// Returns a typed [`StreamSkipReason`] instead of a bare error so
/// [`AccountSession::stream_plan`] can report a per-reason breakdown. An empty `localip` is a
/// **cloud-only** camera, not a skip: the source is rendered hostless and the engine's CS2
/// producer uses its WAN direct / Xiaomi relay path (see
/// [`StreamPlanDiagnostics::cloud_only_cameras`]).
fn streams_for_device(
    device: &CloudDevice,
    uid: &str,
    region: Region,
) -> Result<BuiltDeviceStreams, StreamSkipReason> {
    let did = device.did.trim();
    let model = device.model.trim();
    if !safe_engine_id(did) {
        return Err(StreamSkipReason::UnsafeId);
    }
    if !safe_model(model) {
        return Err(StreamSkipReason::UnsafeModel);
    }
    // The engine renders the account id into its `xiaomi:` section and `xiaomi://` sources;
    // a non-numeric id is not a Xiaomi user id and would be refused at registration time.
    if uid.is_empty() || !uid.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(StreamSkipReason::NonNumericUid);
    }
    let host = device.localip.trim();
    let (host, cloud_only) = if host.is_empty() {
        (None, true)
    } else {
        let address: std::net::IpAddr =
            host.parse().map_err(|_| StreamSkipReason::UnsafeLanHost)?;
        let host = match address {
            std::net::IpAddr::V4(ip) => ip.to_string(),
            std::net::IpAddr::V6(ip) => format!("[{ip}]"),
        };
        (Some(host), false)
    };
    let mut base = format!("xiaomi://{uid}:{region}@");
    if let Some(host) = host {
        base.push_str(&host);
    }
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
    Ok(BuiltDeviceStreams {
        streams,
        cloud_only,
    })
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

    /// A session with an installed account and a cached device list (no network I/O).
    fn signed_in_session(devices: Vec<CloudDevice>) -> AccountSession {
        let session = session();
        let client = session.builder().build().expect("client");
        *session.lock_active() = Some(ActiveAccount {
            account: SessionAccount {
                account_id: "12345".to_string(),
                display_name: String::new(),
                region: Region::Cn,
            },
            client: Arc::new(client),
            pass_token: Some(Arc::new(
                SecretBytes::from_utf8("synthetic-pass-token").expect("secret"),
            )),
            expired: AtomicBool::new(false),
        });
        *session
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(DeviceCache {
            devices,
            slots: Vec::new(),
            fetched_at_ms: 0,
        });
        session
    }

    #[test]
    fn png_signature_is_enforced() {
        assert!(validate_png(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0]).is_ok());
        assert!(validate_png(b"GIF89a").is_err());
        assert!(validate_png(b"").is_err());
    }

    #[test]
    fn stream_source_matches_the_upstream_shape() {
        let built = streams_for_device(
            &device("did-1", "chuangmi.camera.ipc019", "192.168.1.50"),
            "12345",
            Region::Cn,
        )
        .expect("streams");
        assert!(!built.cloud_only);
        assert_eq!(built.streams.len(), 1);
        assert_eq!(built.streams[0].stream_id, "cam_did-1");
        assert_eq!(
            built.streams[0].source,
            "xiaomi://12345:cn@192.168.1.50?did=did-1&model=chuangmi.camera.ipc019"
        );
    }

    #[test]
    fn dual_lens_device_gets_a_channel_two_stream() {
        let built = streams_for_device(
            &device("did-2", "chuangmi.camera.dual", "10.0.0.2"),
            "9",
            Region::Us,
        )
        .expect("streams");
        assert_eq!(built.streams.len(), 2);
        assert_eq!(built.streams[1].stream_id, "cam_did-2_ch2");
        assert!(
            built.streams[1].source.ends_with("&channel=2"),
            "{}",
            built.streams[1].source
        );
        assert!(
            built.streams[1]
                .source
                .starts_with("xiaomi://9:us@10.0.0.2?")
        );
    }

    #[test]
    fn ipv6_lan_address_is_bracketed_and_encoded() {
        let built = streams_for_device(
            &device("did-3", "chuangmi.camera.ipc019", "fe80::1"),
            "1",
            Region::Cn,
        )
        .expect("streams");
        assert!(
            built.streams[0].source.contains("@[fe80::1]?"),
            "{}",
            built.streams[0].source
        );
    }

    #[test]
    fn every_stream_skip_reason_is_typed() {
        for (device, expected) in [
            (
                device("did 1", "chuangmi.camera.ipc019", "192.168.1.50"),
                StreamSkipReason::UnsafeId,
            ),
            (
                device("did-1", "chuangmi camera", "192.168.1.50"),
                StreamSkipReason::UnsafeModel,
            ),
            (
                device("did-1", "chuangmi.camera.ipc019", "camera.local"),
                StreamSkipReason::UnsafeLanHost,
            ),
        ] {
            assert_eq!(
                streams_for_device(&device, "1", Region::Cn).unwrap_err(),
                expected,
                "{device:?}"
            );
            assert!(
                !format!("{expected:?}").contains("did"),
                "no ids in the reason"
            );
        }
        // The account id is validated before the source is rendered: the engine's `xiaomi:`
        // section only accepts a numeric user id.
        assert_eq!(
            streams_for_device(
                &device("did-1", "chuangmi.camera.ipc019", "192.168.1.50"),
                "account-abc",
                Region::Cn
            )
            .unwrap_err(),
            StreamSkipReason::NonNumericUid
        );
        assert_eq!(StreamSkipReason::NonNumericUid.as_code(), "non_numeric_uid");
        assert_eq!(StreamSkipReason::UnsafeLanHost.as_code(), "unsafe_lan_host");
    }

    #[test]
    fn a_cloud_only_camera_is_built_without_a_lan_host() {
        // Empty `localip` is not a skip: the engine's CS2 producer falls back to WAN direct /
        // Xiaomi cloud relay when the `xiaomi://` source has no host. The upstream handler
        // only calls the cloud MISS/P2P lookup when the userinfo is present, which it is.
        let built = streams_for_device(
            &device("did-4", "chuangmi.camera.ipc019", ""),
            "12345",
            Region::Cn,
        )
        .expect("cloud-only camera");
        assert!(built.cloud_only);
        assert_eq!(
            built.streams[0].source,
            "xiaomi://12345:cn@?did=did-4&model=chuangmi.camera.ipc019"
        );
        // A dual-lens cloud-only camera keeps the channel query parameter.
        let dual = streams_for_device(
            &device("did-5", "chuangmi.camera.dual", ""),
            "12345",
            Region::Cn,
        )
        .expect("cloud-only dual lens");
        assert_eq!(dual.streams.len(), 2);
        assert!(dual.streams[1].source.ends_with("&channel=2"));
        assert!(dual.streams[1].source.starts_with("xiaomi://12345:cn@?"));
    }

    /// C16F-R03: `built` counts streams, `cloud_only_cameras` counts cameras. A cloud-only
    /// dual-lens camera must therefore show `built=2` next to `cloud_only_cameras=1`, and the
    /// diagnostic label names the unit so the line cannot be misread.
    #[test]
    fn cloud_only_cameras_are_counted_as_cameras_while_built_counts_streams() {
        let session = signed_in_session(vec![
            device("did-dual-cloud", "chuangmi.camera.dual", ""),
            device("did-single-cloud", "chuangmi.camera.ipc019", ""),
        ]);
        let plan = session.stream_plan().expect("plan").expect("signed in");
        assert_eq!(plan.diagnostics.cameras, 2);
        assert_eq!(
            plan.diagnostics.built, 3,
            "the dual-lens camera yields 2 streams"
        );
        assert_eq!(
            plan.diagnostics.cloud_only_cameras, 2,
            "two cloud-only cameras, not three streams"
        );
        let line = plan.diagnostics.diagnostic_line();
        assert!(line.contains("built=3"), "{line}");
        assert!(line.contains("cloud_only_cameras=2"), "{line}");
        assert!(
            !line.contains("cloud_only="),
            "the old ambiguous label is gone: {line}"
        );
    }

    /// The owner's 21-device account, reduced to the cases that matter: camera records,
    /// non-camera records, and each skip reason. The diagnostic line must explain all of it
    /// without naming a device, id or account.
    #[test]
    fn plan_reports_the_device_filter_and_every_skip_reason() {
        let devices = vec![
            device("did-cam-lan", "chuangmi.camera.81acl", "192.168.1.50"),
            device("did-cam-cloud", "chuangmi.camera.ipc019", ""),
            device("did-cam-bad-host", "chuangmi.camera.ipc019", "camera.local"),
            device("did 1", "chuangmi.camera.ipc019", "192.168.1.50"),
            device("owner-speaker", "xiaomi.wifispeaker.l06a", ""),
            device("owner-vacuum", "xiaomi.vacuum.c101", ""),
            device("owner-lamp", "yeelink.light.lamp15", ""),
            device("owner-tv", "mitv.tv.ir01", ""),
            device("owner-plug", "cuco.plug.cp1d", ""),
            device("owner-scale", "yunmai.scales.m1690", ""),
        ];
        let session = signed_in_session(devices);
        let plan = session.stream_plan().expect("plan").expect("signed in");
        let diagnostics = &plan.diagnostics;
        assert_eq!(diagnostics.total_devices, 10);
        assert_eq!(diagnostics.filtered, 6, "six non-camera records");
        assert_eq!(diagnostics.cameras, 4);
        assert_eq!(diagnostics.built, 2, "LAN + cloud-only streams");
        assert_eq!(
            diagnostics.cloud_only_cameras, 1,
            "cloud-only cameras (unit: cameras, not streams)"
        );
        assert_eq!(diagnostics.skipped, 2);
        assert_eq!(diagnostics.skipped_unsafe_id, 1);
        assert_eq!(diagnostics.skipped_unsafe_lan_host, 1);
        assert_eq!(diagnostics.skipped_unsafe_model, 0);
        assert_eq!(diagnostics.skipped_non_numeric_uid, 0);
        assert_eq!(plan.streams.len(), 2);
        assert!(
            plan.streams
                .iter()
                .all(|stream| stream.stream_id.starts_with("cam_")),
            "filtered records never become streams: {plan:?}"
        );

        let line = diagnostics.diagnostic_line();
        assert!(line.contains("stage=stream_plan"), "{line}");
        assert!(
            line.contains("total=10 filtered=6 cameras=4 built=2 skipped=2 cloud_only_cameras=1"),
            "{line}"
        );
        assert!(
            line.contains("reasons=unsafe_id:1,unsafe_model:0"),
            "{line}"
        );
        assert!(
            line.contains("non_numeric_uid:0,unsafe_lan_host:1"),
            "{line}"
        );
        assert!(!line.contains("did-cam"), "never a device id: {line}");
        assert!(!line.contains("192.168.1.50"), "never an address: {line}");
        assert!(!line.contains("12345"), "never an account id: {line}");
    }

    #[test]
    fn a_non_numeric_account_id_skips_every_camera_with_its_own_reason() {
        let session = signed_in_session(vec![
            device("did-1", "chuangmi.camera.ipc019", "192.168.1.50"),
            device("did-2", "chuangmi.camera.ipc019", ""),
        ]);
        if let Some(active) = session.lock_active().as_mut() {
            active.account.account_id = "account-abc".to_string();
        }
        let plan = session.stream_plan().expect("plan").expect("signed in");
        assert!(plan.streams.is_empty());
        assert_eq!(plan.diagnostics.cameras, 2);
        assert_eq!(plan.diagnostics.built, 0);
        assert_eq!(plan.diagnostics.skipped_non_numeric_uid, 2);
        assert_eq!(plan.diagnostics.skipped, 2);
        assert!(
            plan.diagnostics
                .diagnostic_line()
                .contains("non_numeric_uid:2")
        );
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
