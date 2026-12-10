//! The Xiaomi cloud client: signed requests, token lifecycle, device list and PTZ.
//!
//! # Request lifecycle (one signed call)
//!
//! ```text
//!  1. snapshot credentials             ──┐ missing/stale → single-flight refresh
//!  2. nonce = base64(8B CSPRNG ‖ minutes)
//!  3. s_nonce = base64(sha256(b64d(ssecurity) ‖ b64d(nonce)))
//!  4. rc4_hash__ over the plaintext parameters
//!  5. encrypt every parameter with RC4(s_nonce)
//!  6. signature over the encrypted parameters
//!  7. POST form body / GET query, upstream headers and cookies
//!  8. 200 → decode (plain JSON or RC4)  │ 401 → refresh once, replay once
//!    429/5xx/transport → bounded retry │ other 4xx → terminal
//! ```
//!
//! # Retry policy
//!
//! Only [`ErrorClass::Network`], [`ErrorClass::Timeout`], [`ErrorClass::RateLimited`] and
//! [`ErrorClass::Server`] are retried, with exponential backoff, optional jitter and an
//! absolute attempt cap ([`RetryPolicy`]). A `401` is **not** a retry: it triggers at most
//! one refresh and one replay with the new credential (`micloud.py:343-346`); if the replay
//! also fails the caller sees [`CloudError::AuthExpired`] and must re-authenticate.
//!
//! # Single-flight refresh
//!
//! Eight concurrent calls that observe a stale credential must produce **one** refresh
//! request. The client keeps a `generation` counter: a caller that saw generation _n_
//! enters the refresh mutex, re-checks the counter, and only the first arrival performs the
//! HTTP refresh; everyone else returns as soon as the generation moves. The integration
//! test `eight_concurrent_calls_refresh_once` proves it against the mock server.
//!
//! # Cancellation
//!
//! Every await point is a plain `tokio` future: dropping the caller's future aborts the
//! request (no detached task is spawned per request). The in-flight gauge is decremented by
//! a drop guard, so a cancelled request leaks no accounting state.

use crate::device::{
    CameraSlot, CloudDevice, DeviceListResponse, DeviceProfileCatalog, expand_dual_lens,
};
use crate::error::{
    AuthRecovery, CloudError, ErrorClass, RefreshOutcome, SecretValues,
    is_business_authentication_rejection,
};
use crate::http::{EndpointSet, HttpRequest, HttpResponse, HttpTransport, RetryPolicy, Timeouts};
use crate::region::Region;
use crate::signing::{
    HttpMethod, SignedRequest, decode_get_response, decode_post_response, generate_nonce,
    quote_plus, sign_request,
};
use crate::sso::{SsoContext, bound_message};
use crate::token::{
    self as token_ops, Clock, Credentials, RefreshSchedule, SystemClock, TokenSource, TokenState,
};
use async_trait::async_trait;
use camdeck_security::SecretStore;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// User agent for signed API calls: the Android Mi Home client (`micloud.py:26`).
pub const USER_AGENT: &str =
    "Android-7.1.1-1.0.0-ONEPLUS A3010-136-1234567890ABCDEF APP/xiaomi.smarthome APPV/62830";

/// User agent for SSO/QR calls: the iOS Mi Home client (`micloud.py:27`).
pub const QR_USER_AGENT: &str =
    "APP/com.xiaomi.mihome APPV/6.0.103 iosPassportSDK/3.9.0 iOS/14.4 miHSTS";

/// Header that tells the cloud which protocol the client speaks (`micloud.py:329`).
///
/// The misspelling `protocal` is intentional: it is the header name the official client
/// sends and must be preserved byte-for-byte.
pub const CLI_PROTOCOL_HEADER: &str = "x-xiaomi-protocal-flag-cli";

/// Value of [`CLI_PROTOCOL_HEADER`] (`micloud.py:329`).
pub const CLI_PROTOCOL_VALUE: &str = "PROTOCAL-HTTP2";

/// Header that declares the RC4 encryption scheme (`micloud.py:330`).
pub const ENCRYPT_HEADER: &str = "MIOT-ENCRYPT-ALGORITHM";

/// Value of [`ENCRYPT_HEADER`] (`micloud.py:330`).
pub const ENCRYPT_VALUE: &str = "ENCRYPT-RC4";

/// Maximum number of device-list pages fetched (`micloud.py:356`, `range(10)`).
pub const MAX_DEVICE_LIST_PAGES: usize = 10;

/// Page size requested from `/v2/home/device_list_page` (`micloud.py:362`).
pub const DEVICE_LIST_PAGE_SIZE: i64 = 200;

/// Reason reported when a request or refresh is attempted after [`MiCloudClient::sign_out`].
///
/// Sign-out is terminal for the current session: an in-flight refresh that observes it
/// aborts without persisting (C06-R01), and later calls fail with this reason instead of
/// silently re-authenticating.
const SIGNED_OUT: &str = "account was signed out";

/// Configuration for one client instance.
#[derive(Debug, Clone, Default)]
pub struct ClientConfig {
    /// Region whose hosts are used (`micloud.py:29-36`).
    pub region: Region,
    /// Connect/overall timeouts.
    pub timeouts: Timeouts,
    /// Retry policy for transient classes.
    pub retry: RetryPolicy,
    /// Proactive refresh policy.
    pub refresh: RefreshSchedule,
}

/// Observable counters used by tests, diagnostics and a future status line.
#[derive(Debug, Default)]
pub struct ClientStats {
    requests: AtomicU64,
    retries: AtomicU64,
    refreshes: AtomicU64,
    refresh_failures: AtomicU64,
    auth_expired: AtomicU64,
    auth_recoveries: AtomicU64,
    auth_recovery_successes: AtomicU64,
    inflight: AtomicU64,
}

/// Point-in-time copy of [`ClientStats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClientStatsSnapshot {
    /// Requests attempted, retries included.
    pub requests: u64,
    /// Retry attempts performed.
    pub retries: u64,
    /// Successful token refreshes.
    pub refreshes: u64,
    /// Failed token refreshes.
    pub refresh_failures: u64,
    /// Requests that ended as [`CloudError::AuthExpired`].
    pub auth_expired: u64,
    /// Bounded recoveries started by a business authentication rejection (C16e).
    pub auth_recoveries: u64,
    /// Recoveries whose single replay then succeeded (C16e).
    ///
    /// The success path returns no error, so this counter is the only observable record that
    /// the replay changed the outcome for the better.
    pub auth_recovery_successes: u64,
    /// Requests currently waiting on the transport.
    pub inflight: u64,
}

impl ClientStats {
    /// Takes a snapshot of every counter.
    pub fn snapshot(&self) -> ClientStatsSnapshot {
        ClientStatsSnapshot {
            requests: self.requests.load(Ordering::Relaxed),
            retries: self.retries.load(Ordering::Relaxed),
            refreshes: self.refreshes.load(Ordering::Relaxed),
            refresh_failures: self.refresh_failures.load(Ordering::Relaxed),
            auth_expired: self.auth_expired.load(Ordering::Relaxed),
            auth_recoveries: self.auth_recoveries.load(Ordering::Relaxed),
            auth_recovery_successes: self.auth_recovery_successes.load(Ordering::Relaxed),
            inflight: self.inflight.load(Ordering::Relaxed),
        }
    }
}

/// Decrements the in-flight gauge even when the request future is dropped (cancellation).
struct InflightGuard {
    stats: Arc<ClientStats>,
}

impl InflightGuard {
    fn new(stats: Arc<ClientStats>) -> Self {
        stats.inflight.fetch_add(1, Ordering::SeqCst);
        Self { stats }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.stats.inflight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Payload of `POST /v2/home/device_list_page` (`micloud.py:357-365`).
///
/// Field order matters: the JSON is signed, so it must serialize exactly like Python's
/// `json.dumps(payload, separators=(",", ":"))` over the dict literal in upstream order.
#[derive(Debug, Clone, Serialize)]
pub struct DeviceListPageRequest {
    #[serde(rename = "getVirtualModel")]
    get_virtual_model: bool,
    #[serde(rename = "getHuamiDevices")]
    get_huami_devices: i64,
    #[serde(rename = "get_split_device")]
    get_split_device: bool,
    #[serde(rename = "support_smart_home")]
    support_smart_home: bool,
    limit: i64,
    #[serde(rename = "next_start_did", skip_serializing_if = "Option::is_none")]
    next_start_did: Option<String>,
}

impl DeviceListPageRequest {
    /// Page request; `next_start_did` is only sent from the second page on.
    pub fn new(next_start_did: Option<String>) -> Self {
        Self {
            get_virtual_model: false,
            get_huami_devices: 0,
            get_split_device: false,
            support_smart_home: true,
            limit: DEVICE_LIST_PAGE_SIZE,
            next_start_did,
        }
    }

    /// Compact JSON exactly as upstream signs it (`micloud.py:313`).
    pub fn to_json(&self) -> Result<String, CloudError> {
        serde_json::to_string(self)
            .map_err(|error| CloudError::Protocol(format!("device list payload: {error}")))
    }
}

/// Payload of `POST /home/rpc/{did}` (`micloud.py:377-379`).
#[derive(Debug, Clone, Serialize)]
pub struct RpcPayload {
    /// Request id: `int(time.time() * 1000) % 1000000` upstream.
    pub id: i64,
    /// RPC method name (`set_power`, `set_motor`, `motor_control`, …).
    pub method: String,
    /// Parameter array; every upstream call site passes an array.
    pub params: Vec<Value>,
}

impl RpcPayload {
    /// Builds an RPC payload.
    pub fn new(id: i64, method: impl Into<String>, params: Vec<Value>) -> Self {
        Self {
            id,
            method: method.into(),
            params,
        }
    }

    /// Compact JSON exactly as upstream signs it.
    pub fn to_json(&self) -> Result<String, CloudError> {
        serde_json::to_string(self)
            .map_err(|error| CloudError::Protocol(format!("rpc payload: {error}")))
    }
}

/// Payload of `POST /miotspec/action` (`micloud.py:401-403`).
#[derive(Debug, Clone, Serialize)]
pub struct MiotActionRequest {
    params: MiotActionParams,
}

#[derive(Debug, Clone, Serialize)]
struct MiotActionParams {
    did: String,
    siid: i64,
    aiid: i64,
    #[serde(rename = "in")]
    input: Vec<Value>,
}

impl MiotActionRequest {
    /// Builds a MIoT action payload (`{"params":{"did","siid","aiid","in"}}`).
    pub fn new(did: impl Into<String>, siid: i64, aiid: i64, input: Vec<Value>) -> Self {
        Self {
            params: MiotActionParams {
                did: did.into(),
                siid,
                aiid,
                input,
            },
        }
    }

    /// Compact JSON exactly as upstream signs it.
    pub fn to_json(&self) -> Result<String, CloudError> {
        serde_json::to_string(self)
            .map_err(|error| CloudError::Protocol(format!("miot payload: {error}")))
    }
}

/// Payload of `GET /common/app/m3u8` (`micloud.py:525-533`).
#[derive(Debug, Clone, Serialize)]
pub struct CloudM3u8Request {
    did: String,
    model: String,
    #[serde(rename = "fileId")]
    file_id: String,
    #[serde(rename = "isAlarm")]
    is_alarm: bool,
    #[serde(rename = "videoCodec")]
    video_codec: String,
}

impl CloudM3u8Request {
    /// Builds the playlist request; upstream pins `videoCodec` to `H265`.
    pub fn new(
        did: impl Into<String>,
        model: impl Into<String>,
        file_id: impl Into<String>,
    ) -> Self {
        Self {
            did: did.into(),
            model: model.into(),
            file_id: file_id.into(),
            is_alarm: true,
            video_codec: "H265".to_string(),
        }
    }

    /// Overrides the alarm flag (upstream CLI `--is-alarm`, `micloud.py:611-616`).
    pub fn with_alarm(mut self, is_alarm: bool) -> Self {
        self.is_alarm = is_alarm;
        self
    }

    /// Compact JSON exactly as upstream signs it.
    pub fn to_json(&self) -> Result<String, CloudError> {
        serde_json::to_string(self)
            .map_err(|error| CloudError::Protocol(format!("m3u8 payload: {error}")))
    }
}

/// PTZ direction, encoded as the upstream opcode (`micloud.py:540`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PtzDirection {
    /// `up` → 0.
    Up,
    /// `down` → 1.
    Down,
    /// `left` → 2.
    Left,
    /// `right` → 3.
    Right,
    /// `stop` → 4.
    Stop,
}

impl PtzDirection {
    /// Opcode sent as the sole RPC parameter.
    pub fn opcode(self) -> i64 {
        match self {
            Self::Up => 0,
            Self::Down => 1,
            Self::Left => 2,
            Self::Right => 3,
            Self::Stop => 4,
        }
    }

    /// Direction name accepted by the local MISS route.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
            Self::Stop => "stop",
        }
    }

    /// Parses a direction name with the upstream vocabulary (`up|down|left|right|stop`).
    pub fn parse(value: &str) -> Result<Self, CloudError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "up" => Ok(Self::Up),
            "down" => Ok(Self::Down),
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "stop" => Ok(Self::Stop),
            _ => Err(CloudError::NotConfigured("unsupported PTZ direction")),
        }
    }
}

/// The `CloudClient` seam consumed by the rest of the application.
///
/// Object-safe on purpose: the desktop shell holds `Arc<dyn CloudClient>`, so tests and
/// future alternative backends can be substituted without touching callers.
#[async_trait]
pub trait CloudClient: Send + Sync {
    /// Region this client is bound to.
    fn region(&self) -> Region;

    /// Redacted credential state for the UI.
    fn token_state(&self) -> TokenState;

    /// Refreshes the service token now, ignoring the proactive horizon.
    async fn refresh(&self) -> Result<(), CloudError>;

    /// Fetches every page of the device list.
    async fn device_list(&self) -> Result<Vec<CloudDevice>, CloudError>;

    /// Sends one classic MiIO RPC method whose params are a JSON array.
    async fn rpc(&self, did: &str, method: &str, params: Vec<Value>) -> Result<Value, CloudError>;

    /// Switches a camera on or off (`set_power`, `micloud.py:397-399`).
    async fn set_power(&self, did: &str, on: bool) -> Result<(), CloudError>;

    /// Moves the gimbal: `set_motor`, then `motor_control` on a structured rejection
    /// (`micloud.py:535-553`).
    async fn ptz_move(&self, did: &str, direction: PtzDirection) -> Result<(), CloudError>;

    /// Sends a MIoT action (`miotspec/action`, `micloud.py:401-403`).
    async fn miot_action(&self, action: MiotActionRequest) -> Result<Value, CloudError>;
}

/// Production Xiaomi cloud client.
pub struct MiCloudClient {
    transport: Arc<dyn HttpTransport>,
    endpoints: EndpointSet,
    config: ClientConfig,
    clock: Arc<dyn Clock>,
    credentials: RwLock<Option<Arc<Credentials>>>,
    /// Where the installed `serviceToken`/`ssecurity` pair came from (C16e, diagnostics only).
    ///
    /// This is *not* part of the persisted credential blob: it describes this process's
    /// knowledge of the installed pair, so the diagnostics can say whether a failed call was
    /// signed with the pair the QR confirm payload supplied or with a refreshed one.
    token_source: RwLock<TokenSource>,
    /// Which field supplied the authentication identity (C16e repair R1, diagnostics only).
    ///
    /// A stable name (`body-userId`, `cookie-userId`), never the id. It answers "did
    /// `serviceLogin` receive the identity the payload meant to give it?" — the question a
    /// silent `cUserId` substitution made unanswerable.
    identity_source: RwLock<Option<&'static str>>,
    store: Option<Arc<dyn SecretStore>>,
    refresh_lock: tokio::sync::Mutex<()>,
    generation: AtomicU64,
    /// Set by [`MiCloudClient::sign_out`] and cleared by a new login/load.
    ///
    /// An in-flight refresh checks this flag while holding `refresh_lock`, so a
    /// sign-out that happens during the SSO round-trip is never undone.
    signed_out: AtomicBool,
    stats: Arc<ClientStats>,
    catalog: DeviceProfileCatalog,
    sso: SsoContext,
}

impl std::fmt::Debug for MiCloudClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MiCloudClient")
            .field("region", &self.config.region)
            .field("endpoints", &self.endpoints)
            .field("has_credentials", &self.credentials_snapshot().is_some())
            .field("has_store", &self.store.is_some())
            .field("signed_out", &self.signed_out.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

/// Builder for [`MiCloudClient`].
///
/// Test-only seams ([`Self::endpoints`], [`Self::transport`], [`Self::clock`]) are plain
/// constructors: a production client is built with [`MiCloudClientBuilder::new`] and cannot
/// become a test double by accident.
pub struct MiCloudClientBuilder {
    endpoints: EndpointSet,
    transport: Option<Arc<dyn HttpTransport>>,
    config: ClientConfig,
    clock: Arc<dyn Clock>,
    credentials: Option<Credentials>,
    store: Option<Arc<dyn SecretStore>>,
    catalog: Option<DeviceProfileCatalog>,
}

impl Default for MiCloudClientBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl MiCloudClientBuilder {
    /// Builder with production endpoints, the platform transport and the system clock.
    pub fn new() -> Self {
        Self {
            endpoints: EndpointSet::production(),
            transport: None,
            config: ClientConfig::default(),
            clock: Arc::new(SystemClock),
            credentials: None,
            store: None,
            catalog: None,
        }
    }

    /// Overrides the endpoint policy (tests pass [`EndpointSet::loopback_test`]).
    pub fn endpoints(mut self, endpoints: EndpointSet) -> Self {
        self.endpoints = endpoints;
        self
    }

    /// Overrides the transport.
    pub fn transport(mut self, transport: Arc<dyn HttpTransport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Sets the region.
    pub fn region(mut self, region: Region) -> Self {
        self.config.region = region;
        self
    }

    /// Sets the timeouts.
    pub fn timeouts(mut self, timeouts: Timeouts) -> Self {
        self.config.timeouts = timeouts;
        self
    }

    /// Sets the retry policy.
    pub fn retry(mut self, retry: RetryPolicy) -> Self {
        self.config.retry = retry;
        self
    }

    /// Sets the proactive refresh policy.
    pub fn refresh_schedule(mut self, schedule: RefreshSchedule) -> Self {
        self.config.refresh = schedule;
        self
    }

    /// Installs an initial credential set.
    pub fn credentials(mut self, credentials: Credentials) -> Self {
        self.credentials = Some(credentials);
        self
    }

    /// Installs a secret store for persistence and account loading.
    pub fn secret_store(mut self, store: Arc<dyn SecretStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// Installs the shipped device-profile catalog.
    pub fn device_profiles(mut self, catalog: DeviceProfileCatalog) -> Self {
        self.catalog = Some(catalog);
        self
    }

    /// Uses a different clock (tests use a manual one).
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Builds the client.
    pub fn build(self) -> Result<MiCloudClient, CloudError> {
        let transport = match self.transport {
            Some(transport) => transport,
            None => default_transport(self.config.timeouts)?,
        };
        let credentials = self.credentials.map(|mut credentials| {
            credentials = credentials.with_schedule(self.config.refresh);
            Arc::new(credentials)
        });
        let sso = SsoContext::new(
            transport.clone(),
            self.endpoints.clone(),
            self.config.timeouts,
            self.clock.clone(),
        );
        Ok(MiCloudClient {
            transport,
            endpoints: self.endpoints,
            config: self.config,
            clock: self.clock,
            credentials: RwLock::new(credentials),
            token_source: RwLock::new(TokenSource::Persisted),
            identity_source: RwLock::new(None),
            store: self.store,
            refresh_lock: tokio::sync::Mutex::new(()),
            generation: AtomicU64::new(0),
            signed_out: AtomicBool::new(false),
            stats: Arc::new(ClientStats::default()),
            catalog: self.catalog.unwrap_or_default(),
            sso,
        })
    }

    /// Builds a client and loads its credential from the configured secret store.
    pub async fn build_with_stored_credentials(
        mut self,
        user_id: &str,
    ) -> Result<MiCloudClient, CloudError> {
        let store = self
            .store
            .clone()
            .ok_or(CloudError::NotConfigured("no secret store is configured"))?;
        if let Some(credentials) = token_ops::load(store.as_ref(), user_id).await? {
            self = self.credentials(credentials);
        }
        self.build()
    }
}

/// Builds the production transport when the crate feature is enabled.
#[cfg(feature = "net-reqwest")]
fn default_transport(timeouts: Timeouts) -> Result<Arc<dyn HttpTransport>, CloudError> {
    Ok(Arc::new(crate::http::ReqwestTransport::new(timeouts)?))
}

#[cfg(not(feature = "net-reqwest"))]
fn default_transport(_timeouts: Timeouts) -> Result<Arc<dyn HttpTransport>, CloudError> {
    Err(CloudError::NotConfigured(
        "this build has no HTTP transport (enable the net-reqwest feature)",
    ))
}

impl MiCloudClient {
    /// Builder entry point.
    pub fn builder() -> MiCloudClientBuilder {
        MiCloudClientBuilder::new()
    }

    /// Transport in use (diagnostics/tests).
    pub fn transport(&self) -> &Arc<dyn HttpTransport> {
        &self.transport
    }

    /// Endpoint policy in use.
    pub fn endpoints(&self) -> &EndpointSet {
        &self.endpoints
    }

    /// Statistics snapshot.
    pub fn stats(&self) -> ClientStatsSnapshot {
        self.stats.snapshot()
    }

    /// Redacted account tag for logs (truncated SHA-256 of the account id).
    pub fn account_tag(&self) -> Option<String> {
        let user_id = self.credentials_snapshot()?.user_id().to_string();
        camdeck_security::AccountId::new(user_id)
            .ok()
            .map(|account| account.namespace_tag())
    }

    fn credentials_snapshot(&self) -> Option<Arc<Credentials>> {
        self.credentials
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_credentials(&self, credentials: Option<Arc<Credentials>>) {
        *self
            .credentials
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = credentials;
    }

    /// Which source the installed token pair came from (C16e).
    ///
    /// Diagnostics only: names, never a value. `Persisted` covers a session restored from the
    /// OS secret store (the process cannot know how it was first obtained).
    pub fn token_source(&self) -> TokenSource {
        *self
            .token_source
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set_token_source(&self, source: TokenSource) {
        *self
            .token_source
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = source;
    }

    /// Which field supplied the authentication identity (C16e repair R1).
    ///
    /// Diagnostics only: a stable name such as `body-userId`, never the identifier.
    pub fn identity_source(&self) -> Option<&'static str> {
        *self
            .identity_source
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set_identity_source(&self, source: Option<&'static str>) {
        *self
            .identity_source
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = source;
    }

    /// Loads (or reloads) the credential for `user_id` from the secret store.
    ///
    /// The builder's [`RefreshSchedule`] is applied to the loaded credential, and a
    /// previous sign-out is cleared: loading a credential means the account is signed in
    /// again.
    pub async fn load_credentials(&self, user_id: &str) -> Result<TokenState, CloudError> {
        let store = self
            .store
            .as_ref()
            .ok_or(CloudError::NotConfigured("no secret store is configured"))?;
        // Serialize with any in-flight refresh: a load must not be overwritten by a
        // refresh that started before it.
        let _guard = self.refresh_lock.lock().await;
        let credentials = token_ops::load(store.as_ref(), user_id)
            .await?
            .ok_or(CloudError::NotConfigured(
                "no credential stored for this account",
            ))?
            .with_schedule(self.config.refresh);
        let state = credentials.state(self.clock.now_ms());
        self.signed_out.store(false, Ordering::SeqCst);
        self.set_credentials(Some(Arc::new(credentials)));
        self.set_token_source(TokenSource::Persisted);
        self.generation.fetch_add(1, Ordering::SeqCst);
        Ok(state)
    }

    /// Installs a credential set (for example straight from a QR login) and persists it.
    ///
    /// The builder's [`RefreshSchedule`] is applied, and a previous sign-out is cleared.
    ///
    /// This does **not** refresh: it installs exactly what the caller supplies. Use
    /// [`Self::install_login_credentials`] for a QR login, which is the path that must run the
    /// `passToken` → `pass/serviceLogin` exchange before the login is reported as successful.
    pub async fn install_credentials(&self, credentials: Credentials) -> Result<(), CloudError> {
        self.install_credentials_from(credentials, TokenSource::Persisted)
            .await
    }

    /// Installs a credential set while recording which source it came from (C16e).
    async fn install_credentials_from(
        &self,
        credentials: Credentials,
        source: TokenSource,
    ) -> Result<(), CloudError> {
        let credentials = credentials.with_schedule(self.config.refresh);
        let _guard = self.refresh_lock.lock().await;
        if let Some(store) = &self.store {
            token_ops::persist(store.as_ref(), &credentials).await?;
        }
        self.signed_out.store(false, Ordering::SeqCst);
        self.set_credentials(Some(Arc::new(credentials)));
        self.set_token_source(source);
        self.generation.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Installs the credential set of a completed QR login, refreshing it first (C16e).
    ///
    /// # Why this exists (a deliberate fork deviation)
    ///
    /// **Upstream does not do this.** Its QR flow stores the confirm payload's service token set
    /// and signs business requests with it (`server.py:2091-2100`); it runs the
    /// `passToken` → `GET pass/serviceLogin` exchange only when that pair is *missing*
    /// (`server.py:1468-1479`, `micloud.py:306-308`) or when a request is answered with **401**
    /// (`micloud.py:343-346`).
    ///
    /// The port reproduced that faithfully, and the live cloud refused the confirm payload's
    /// token: the owner's log shows `class=invalid_credentials cloud_code=70016`, a class that
    /// only `perform_refresh` (and the login-only `classify_sso_failure`) can produce. So the
    /// 401 branch *was* running, refreshing, and being refused — not skipped.
    ///
    /// The fork therefore exchanges the pair **at install time**, so the first signed call
    /// already uses a token the business API accepts. It costs one extra SSO request per login —
    /// the same request upstream makes on the first 401 — and it is validated on a real account
    /// (fresh QR scan, 21 devices, `token_source=refreshed`).
    ///
    /// # Contract
    ///
    /// * The refresh runs **before** the login is reported successful, so the very first
    ///   signed call already uses the accepted pair.
    /// * On success the fresh `serviceToken` (and `ssecurity`, when the response carries one)
    ///   are persisted and recorded as [`TokenSource::Refreshed`].
    /// * On failure the confirm payload's pair is installed as the fallback — *this* part is
    ///   upstream's behaviour (it falls back to what it has and only raises when the pair is
    ///   entirely missing) — and recorded as [`TokenSource::ConfirmPayload`]. The login still
    ///   succeeds, because the confirm pair is *usable*; it is the business API that may refuse
    ///   it.
    /// * A credential-store failure is **never** masked: persistence stays fail-closed.
    pub async fn install_login_credentials(
        &self,
        credentials: Credentials,
        identity_source: Option<&'static str>,
    ) -> Result<InstallOutcome, CloudError> {
        let credentials = credentials.with_schedule(self.config.refresh);
        self.set_identity_source(identity_source);
        // The refresh needs the pass token; without one there is nothing to exchange, so the
        // confirm payload's pair is the honest fallback (not an error: it is usable, and
        // upstream's `if not service_token` guard is about the pair being absent entirely).
        if !credentials.has_pass_token() || credentials.user_id().is_empty() {
            self.install_credentials_from(credentials, TokenSource::ConfirmPayload)
                .await?;
            return Ok(InstallOutcome {
                token_source: TokenSource::ConfirmPayload,
                refresh: RefreshOutcome::NotAttempted,
                sso_code: None,
                identity_source,
            });
        }
        // Serialize with any other refresh/login through the same lock the request path uses,
        // so a concurrent `device_list` cannot install a different pair underneath us.
        let _guard = self.refresh_lock.lock().await;
        // A sign-out that raced the QR confirm wins: never resurrect the credential.
        if self.signed_out.load(Ordering::SeqCst) {
            return Err(CloudError::NotConfigured(SIGNED_OUT));
        }
        match self.perform_refresh(&credentials).await {
            Ok(refreshed) => {
                if self.signed_out.load(Ordering::SeqCst) {
                    return Err(CloudError::NotConfigured(SIGNED_OUT));
                }
                if let Some(store) = &self.store {
                    // Fail closed: a token the next start cannot reload must not be installed.
                    token_ops::persist(store.as_ref(), &refreshed).await?;
                }
                self.signed_out.store(false, Ordering::SeqCst);
                self.set_credentials(Some(Arc::new(refreshed)));
                self.set_token_source(TokenSource::Refreshed);
                self.generation.fetch_add(1, Ordering::SeqCst);
                self.stats.refreshes.fetch_add(1, Ordering::Relaxed);
                Ok(InstallOutcome {
                    token_source: TokenSource::Refreshed,
                    refresh: RefreshOutcome::Succeeded,
                    sso_code: None,
                    identity_source,
                })
            }
            Err(error) => {
                // Fallback, not failure: keep the confirm payload's pair (upstream behaviour).
                // The SSO verdict is recorded so the diagnostics can say *why* the exchange
                // failed without ever showing a value.
                self.stats.refresh_failures.fetch_add(1, Ordering::Relaxed);
                self.install_credentials_from_locked(credentials, TokenSource::ConfirmPayload)
                    .await?;
                Ok(InstallOutcome {
                    token_source: TokenSource::ConfirmPayload,
                    refresh: RefreshOutcome::Failed(error.class()),
                    sso_code: error.business_code(),
                    identity_source,
                })
            }
        }
    }

    /// Fallback installation used by [`Self::install_login_credentials`] while it holds
    /// `refresh_lock` (the public path would deadlock on the same lock).
    async fn install_credentials_from_locked(
        &self,
        credentials: Credentials,
        source: TokenSource,
    ) -> Result<(), CloudError> {
        if let Some(store) = &self.store {
            token_ops::persist(store.as_ref(), &credentials).await?;
        }
        self.signed_out.store(false, Ordering::SeqCst);
        self.set_credentials(Some(Arc::new(credentials)));
        self.set_token_source(source);
        self.generation.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Signs out: removes the stored secret and wipes the in-memory credential.
    ///
    /// Sign-out **wins over an in-flight refresh**: the intent flag is published first, the
    /// refresh re-checks it (and the generation) after its SSO round-trip while still
    /// holding `refresh_lock`, and therefore aborts without persisting or installing a
    /// credential. Sign-out then takes the same lock before deleting the stored secret, so
    /// the store and memory cannot end up holding a token the user signed out of
    /// (regression test `sign_out_during_refresh_is_not_undone`, C06-R01).
    ///
    /// The Xiaomi-side session is **not** revoked by this call; the user must revoke it in
    /// the Mi Home app (`docs/upstream/credential-flow.md` §7 S8).
    pub async fn sign_out(&self) -> Result<(), CloudError> {
        // Publish the intent before waiting for the lock: a refresh that finishes its
        // network call from here on observes the flag and aborts.
        self.signed_out.store(true, Ordering::SeqCst);
        let _guard = self.refresh_lock.lock().await;
        let snapshot = {
            let mut guard = self
                .credentials
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take()
        };
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let (Some(store), Some(credentials)) = (&self.store, snapshot) {
            token_ops::delete(store.as_ref(), credentials.user_id()).await?;
        }
        Ok(())
    }

    /// Fetches the device list and derives the UI camera slots.
    ///
    /// Cloud-only records default to offline (`server.py:1389`); a caller that has a live
    /// engine source list passes `true` through
    /// [`Self::devices_with_online_default`] to match `server.py:1358`.
    pub async fn devices(&self) -> Result<Vec<CameraSlot>, CloudError> {
        self.devices_with_online_default(false).await
    }

    /// Derives camera slots with an explicit online default.
    pub async fn devices_with_online_default(
        &self,
        online_default: bool,
    ) -> Result<Vec<CameraSlot>, CloudError> {
        let devices = self.device_list().await?;
        expand_dual_lens(&self.catalog, &devices, online_default, &BTreeMap::new())
    }

    /// Fetches one SmartCamera HLS playlist (`GET /common/app/m3u8`, `micloud.py:523-533`).
    pub async fn cloud_m3u8(
        &self,
        did: &str,
        model: &str,
        file_id: &str,
        is_alarm: bool,
    ) -> Result<String, CloudError> {
        let request = CloudM3u8Request::new(did, model, file_id).with_alarm(is_alarm);
        let data_json = request.to_json()?;
        self.signed_get_text(SignedGetHost::Business, "/common/app/m3u8", &data_json)
            .await
    }

    /// Sends a signed `GET` and returns the decoded text (JSON or playlist).
    pub async fn signed_get_text(
        &self,
        host: SignedGetHost,
        path: &str,
        data_json: &str,
    ) -> Result<String, CloudError> {
        let url = match host {
            SignedGetHost::Business => self
                .endpoints
                .smartcamera_business_url(self.config.region, path),
            SignedGetHost::Processor => self
                .endpoints
                .smartcamera_processor_url(self.config.region, path),
        };
        self.signed_call(HttpMethod::Get, &url, path, data_json)
            .await
    }

    /// Sends a signed `POST` to the region API and returns the decoded JSON.
    pub async fn signed_post_json(&self, path: &str, data_json: &str) -> Result<Value, CloudError> {
        let url = self.endpoints.api_url(self.config.region, path);
        let text = self
            .signed_call(HttpMethod::Post, &url, path, data_json)
            .await?;
        crate::signing::parse_json(&text).map_err(|error| self.redact_cloud_error(error, data_json))
    }

    /// Sends one classic RPC payload and validates the response envelope.
    pub async fn rpc_payload(&self, did: &str, payload: &RpcPayload) -> Result<Value, CloudError> {
        let data_json = payload.to_json()?;
        let response = self
            .post_envelope_with_recovery(&format!("/home/rpc/{did}"), &data_json, &payload.method)
            .await?;
        Ok(response)
    }

    /// Sends a signed `POST`, parses the JSON and validates the envelope.
    ///
    /// The rejection is redacted with **this** request's `data` JSON (C16d repair R2-01): the
    /// caller still holds it, so no shared mutable slot is involved.
    async fn post_envelope(
        &self,
        path: &str,
        data_json: &str,
        action: &str,
    ) -> Result<Value, CloudError> {
        self.post_envelope_with_secrets(path, data_json, action, &SecretValues::default())
            .await
    }

    /// [`Self::post_envelope`] with extra secret values to scrub from a rejection (C16e).
    async fn post_envelope_with_secrets(
        &self,
        path: &str,
        data_json: &str,
        action: &str,
        extra_secrets: &SecretValues,
    ) -> Result<Value, CloudError> {
        let response = self.signed_post_json(path, data_json).await?;
        validate_envelope(&response, action).map_err(|error| {
            self.redact_cloud_error_with_secrets(error, data_json, extra_secrets)
        })?;
        Ok(response)
    }

    /// [`Self::post_envelope`] plus the bounded, single-shot authentication recovery (C16e).
    ///
    /// # Why a replay exists at all (a second, independent fork deviation)
    ///
    /// Upstream re-refreshes only on **HTTP 401** (`micloud.py:343-346`) and once when the token
    /// pair is *missing* (`micloud.py:306-308`, `server.py:1475-1479`). Neither guard covers a
    /// pair that **exists and is refused by a business envelope**: a `{"code":70016}` in an
    /// HTTP 200 body never reaches the 401 branch, so a literal port of upstream would never
    /// refresh for it and every later call would repeat the same refusal.
    ///
    /// Note what this does *not* claim: the owner's live failure was **not** that shape. Their
    /// `class=invalid_credentials` proves a 401 with a *refused* refresh (see
    /// [`Self::install_login_credentials`]); the install-time exchange is what fixed it. The
    /// replay covers the remaining case, and is kept deliberately narrow for that reason.
    ///
    /// # Why it cannot loop
    ///
    /// The guard is structural, not a counter that can be reset: this function is the **only**
    /// caller of itself and it calls [`Self::post_envelope`] for the replay, which never
    /// recovers. So one call can produce at most: attempt → (one refresh) → attempt → result.
    /// The 401 path inside `signed_call` has its own independent once-per-request flag, so a
    /// replay that hits a 401 still gets at most its own single refresh + single replay. No
    /// code path re-enters the recovery for the same call.
    ///
    /// # Why it cannot retry a genuine refusal
    ///
    /// [`is_business_authentication_rejection`] accepts only [`ErrorClass::Rejected`] with a
    /// code in [`crate::error::AUTHENTICATION_BUSINESS_CODES`] — the one code this repository
    /// has evidence for (`70016`). A device-level error, a 403, a plain 4xx and an unknown
    /// business code are returned unchanged and are **never** replayed with a new token.
    async fn post_envelope_with_recovery(
        &self,
        path: &str,
        data_json: &str,
        action: &str,
    ) -> Result<Value, CloudError> {
        // Observed **before** the attempt: a concurrent caller that already refreshed moves the
        // generation, and `refresh_single_flight` then returns without a second HTTP refresh.
        // Two in-flight calls therefore share one refresh, not two.
        let observed_generation = self.generation.load(Ordering::SeqCst);
        match self.post_envelope(path, data_json, action).await {
            Ok(response) => Ok(response),
            Err(error) => {
                self.recover_authentication_rejection(
                    error,
                    path,
                    data_json,
                    action,
                    observed_generation,
                )
                .await
            }
        }
    }

    /// Runs the bounded recovery for a business authentication rejection (C16e).
    ///
    /// Returns the **replay's** result on success. On failure it returns the replay's error
    /// annotated with [`AuthRecovery`], so the caller (and the IPC detail, and the diagnostics
    /// log) can see the class, the code, what the refresh did, which token source was used and
    /// whether the replay changed anything — none of which the number `70016` says on its own.
    async fn recover_authentication_rejection(
        &self,
        error: CloudError,
        path: &str,
        data_json: &str,
        action: &str,
        observed_generation: u64,
    ) -> Result<Value, CloudError> {
        // Anything that is not an authentication verdict, or that cannot be recovered because
        // there is no pass token / the account was signed out, is returned exactly as before.
        let has_pass_token = self
            .credentials_snapshot()
            .is_some_and(|credentials| credentials.has_pass_token());
        if !is_business_authentication_rejection(&error) || !has_pass_token {
            return Err(error);
        }
        self.stats.auth_recoveries.fetch_add(1, Ordering::Relaxed);
        // Capture the credentials the *first* attempt used before refreshing. The replay's
        // error may echo them (a server is free to repeat the previous request), and by then
        // the client only knows the refreshed pair — so both sets must be scrubbed.
        let pre_refresh_secrets = self.secret_values();
        let refresh = match self.refresh_single_flight(observed_generation).await {
            Ok(()) => RefreshOutcome::Succeeded,
            Err(refresh_error) => RefreshOutcome::Failed(refresh_error.class()),
        };
        let token_source = self.token_source();
        // Replay exactly once with whatever pair is now installed. `post_envelope` is the
        // non-recovering core, so this cannot re-enter the recovery (see the loop proof above).
        match self
            .post_envelope_with_secrets(path, data_json, action, &pre_refresh_secrets)
            .await
        {
            Ok(response) => {
                self.stats
                    .auth_recovery_successes
                    .fetch_add(1, Ordering::Relaxed);
                Ok(response)
            }
            Err(replay_error) => {
                let evidence = AuthRecovery {
                    class: replay_error.class(),
                    code: replay_error.business_code(),
                    refresh,
                    identity: self.identity_source(),
                    token_source,
                    replay_attempted: true,
                    replay_changed_outcome: replay_error.class() != error.class()
                        || replay_error.business_code() != error.business_code(),
                };
                Err(replay_error.with_auth_recovery(evidence))
            }
        }
    }

    /// The session's four secret values, for redacting server-supplied text (C16d R3).
    ///
    /// `ssecurity` is a form field of every signed request, so a response *can* echo it back.
    /// This collects the values the session actually uses — user id, `passToken`,
    /// `serviceToken`, `ssecurity` — so a server message can be scrubbed before it reaches the
    /// IPC detail or the diagnostics log.
    ///
    /// This is the *session* half. The **request** half (the `data` JSON and the exact
    /// `ssecurity` used by that call) is captured per call by [`Self::signed_call`], because a
    /// [`MiCloudClient`] is shared across concurrent requests and a shared mutable slot would
    /// be racy (C16d repair R2-01).
    pub fn secret_values(&self) -> crate::error::SecretValues {
        let credentials = self.credentials_snapshot();
        let (user_id, pass_token, service_token, ssecurity) = match credentials.as_deref() {
            Some(credentials) => (
                Some(credentials.user_id().to_string()),
                credentials.expose_pass_token().map(str::to_string),
                credentials.expose_service_token().map(str::to_string),
                credentials.expose_ssecurity_b64().map(str::to_string),
            ),
            None => (None, None, None, None),
        };
        crate::error::SecretValues::new([user_id, pass_token, service_token, ssecurity])
    }

    /// Redacts the secrets of one request from a server-supplied error (C16d R3, repair R2-01).
    ///
    /// `request_data_json` is the `data` JSON of *that* request, passed by value by the caller
    /// that sent it. That is what makes this correct for a client shared across concurrent
    /// requests: nothing here reads shared mutable state, so two in-flight calls can never see
    /// or clobber each other's payload. The earlier version kept it in an
    /// `inflight_data_json` field which `signed_call` cleared **before** returning, so every
    /// redaction site ran with an empty slot and the payload half was unreachable.
    ///
    /// The message is re-bounded and re-stripped after redaction by the `error` module.
    fn redact_cloud_error(&self, error: CloudError, request_data_json: &str) -> CloudError {
        self.redact_cloud_error_with_secrets(error, request_data_json, &SecretValues::default())
    }

    /// [`Self::redact_cloud_error`] with additional secret values to scrub (C16e).
    ///
    /// The bounded recovery refreshes the token pair **between** two attempts of the same
    /// request. A server (or middlebox) may echo the credentials of the *first* attempt in the
    /// *second* attempt's error text, and by then the client only knows the refreshed values.
    /// The recovery therefore passes the pre-refresh set here, so both pairs are scrubbed.
    ///
    /// Re-running redaction is idempotent: already-scrubbed occurrences are gone, so this only
    /// ever adds coverage.
    fn redact_cloud_error_with_secrets(
        &self,
        error: CloudError,
        request_data_json: &str,
        extra: &SecretValues,
    ) -> CloudError {
        use crate::error::{SecretValues, sanitize_cloud_message_with_secrets};
        let mut secrets = self.secret_values();
        // The request's own `data` JSON is a form field too, so the server can echo it back.
        secrets.extend(SecretValues::new([Some(request_data_json)]));
        secrets.extend(extra.clone());
        if secrets.is_empty() {
            return error;
        }
        let scrub = |message: String| sanitize_cloud_message_with_secrets(&message, &secrets);
        match error {
            CloudError::Rejected { code, message } => CloudError::Rejected {
                code,
                message: scrub(message),
            },
            CloudError::DeviceRejected { code, message } => CloudError::DeviceRejected {
                code,
                message: scrub(message),
            },
            CloudError::Protocol(detail) => CloudError::Protocol(scrub(detail)),
            // C16e: the recovery wrapper keeps the inner verdict redacted in place, so an
            // echoed secret cannot survive just because the failure carries evidence.
            CloudError::AuthenticationRejected { source, evidence } => {
                CloudError::AuthenticationRejected {
                    source: Box::new(self.redact_cloud_error_with_secrets(
                        *source,
                        request_data_json,
                        extra,
                    )),
                    evidence,
                }
            }
            other => other,
        }
    }

    /// Core signed request loop shared by `POST` and `GET`.
    ///
    /// Returns the raw decoded text. Redaction is the **caller's** job, because only the caller
    /// still holds this request's `data` JSON and so can redact *this* call's echo
    /// ([`Self::redact_cloud_error`], C16d repair R2-01).
    async fn signed_call(
        &self,
        method: HttpMethod,
        url: &str,
        path: &str,
        data_json: &str,
    ) -> Result<String, CloudError> {
        self.signed_call_with_replay(method, url, path, data_json, true)
            .await
    }

    async fn signed_call_with_replay(
        &self,
        method: HttpMethod,
        url: &str,
        path: &str,
        data_json: &str,
        replay: bool,
    ) -> Result<String, CloudError> {
        let mut attempt: u32 = 1;
        let mut refreshed_after_401 = false;

        loop {
            let (credentials, generation) = self.credentials_for_request().await?;
            let nonce = generate_nonce(self.clock.now_ms())?;
            let ssecurity = credentials
                .expose_ssecurity_b64()
                .ok_or(CloudError::NotConfigured("credential has no ssecurity"))?;
            let service_token = credentials
                .expose_service_token()
                .map(str::to_string)
                .ok_or(CloudError::NotConfigured("credential has no serviceToken"))?;
            let user_id = credentials.user_id().to_string();
            let signed = sign_request(method, path, ssecurity, &nonce, data_json)?;
            let request = self.build_request(method, url, &signed, &user_id, &service_token);

            self.stats.requests.fetch_add(1, Ordering::Relaxed);
            let outcome = self.execute(request).await;

            let error = match outcome {
                Ok(response) => match response.status {
                    200..=299 => {
                        let text = match method {
                            HttpMethod::Post => {
                                decode_post_response(&signed.s_nonce, &response.body)?
                            }
                            HttpMethod::Get => {
                                decode_get_response(&signed.s_nonce, &response.body)?
                            }
                        };
                        return Ok(text);
                    }
                    401 => {
                        if !replay || refreshed_after_401 || !credentials.has_pass_token() {
                            self.stats.auth_expired.fetch_add(1, Ordering::Relaxed);
                            return Err(CloudError::AuthExpired);
                        }
                        // One refresh, then replay with the new credential. This is
                        // re-authentication, not a retry: it does not consume an attempt.
                        match self.refresh_single_flight(generation).await {
                            Ok(()) => {
                                refreshed_after_401 = true;
                                continue;
                            }
                            Err(refresh_error) => {
                                self.stats.auth_expired.fetch_add(1, Ordering::Relaxed);
                                // C16e repair R1: this is the live shape. The owner's log shows
                                // `stage=device_list class=invalid_credentials cloud_code=70016`,
                                // and that class can only come from the SSO refresh being
                                // refused — i.e. exactly this branch. Annotate it with the
                                // names/codes evidence so one log line says whether the identity
                                // was the problem and what SSO answered. This is *diagnostic*
                                // only: no replay, so no bound is at risk.
                                let evidence = AuthRecovery {
                                    class: refresh_error.class(),
                                    code: refresh_error.business_code(),
                                    refresh: RefreshOutcome::Failed(refresh_error.class()),
                                    identity: self.identity_source(),
                                    token_source: self.token_source(),
                                    replay_attempted: false,
                                    replay_changed_outcome: false,
                                };
                                return Err(refresh_error.with_auth_recovery(evidence));
                            }
                        }
                    }
                    403 => return Err(CloudError::PermissionDenied),
                    429 => CloudError::RateLimited {
                        retry_after: response.retry_after(),
                    },
                    500..=599 => CloudError::Server {
                        status: response.status,
                    },
                    status => return Err(CloudError::Client { status }),
                },
                Err(error) => {
                    if !error.is_retryable() {
                        return Err(error);
                    }
                    error
                }
            };

            if !replay || attempt >= self.config.retry.max_attempts.max(1) {
                return Err(error);
            }
            attempt += 1;
            self.stats.retries.fetch_add(1, Ordering::Relaxed);
            let delay = self
                .config
                .retry
                .delay_with_retry_after(attempt, error.retry_after());
            tokio::time::sleep(delay).await;
        }
    }

    /// Builds the wire request with the upstream headers and cookies
    /// (`micloud.py:325-337`, `:421-432`).
    fn build_request(
        &self,
        method: HttpMethod,
        url: &str,
        signed: &SignedRequest,
        user_id: &str,
        service_token: &str,
    ) -> HttpRequest {
        let cookie = format!(
            "userId={user_id}; yetAnotherServiceToken={service_token}; \
             serviceToken={service_token}; locale=zh_CN; timezone=GMT+08:00; \
             is_daylight=0; dst_offset=0; channel=MI_APP_STORE"
        );
        let request = HttpRequest::new(method, url)
            .with_header("user-agent", USER_AGENT)
            .with_header("accept-encoding", "identity")
            .with_header(CLI_PROTOCOL_HEADER, CLI_PROTOCOL_VALUE)
            .with_header(ENCRYPT_HEADER, ENCRYPT_VALUE)
            .with_header("cookie", cookie);
        match method {
            HttpMethod::Post => request
                .with_header("content-type", "application/x-www-form-urlencoded")
                .with_form_body(signed.body.clone()),
            HttpMethod::Get => HttpRequest {
                url: format!("{url}?{}", signed.query),
                ..request
            },
        }
    }

    /// Executes one HTTP request with the overall deadline applied.
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, CloudError> {
        let _guard = InflightGuard::new(self.stats.clone());
        let deadline = self
            .config
            .timeouts
            .request
            .saturating_add(std::time::Duration::from_millis(250));
        match tokio::time::timeout(deadline, self.transport.execute(request)).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(error)) => Err(error.into_cloud_error()),
            Err(_) => Err(CloudError::Timeout),
        }
    }

    /// Returns a usable credential, refreshing proactively when due.
    async fn credentials_for_request(&self) -> Result<(Arc<Credentials>, u64), CloudError> {
        if self.signed_out.load(Ordering::SeqCst) {
            return Err(CloudError::NotConfigured(SIGNED_OUT));
        }
        let generation = self.generation.load(Ordering::SeqCst);
        let credentials = self
            .credentials_snapshot()
            .ok_or(CloudError::NotConfigured("no account credential is loaded"))?;
        let now = self.clock.now_ms();
        if !credentials.needs_refresh(now) {
            return Ok((credentials, generation));
        }
        // Proactive refresh: best effort while the credential is still usable, mandatory
        // when it is not (the upstream "client built with only a passToken" path,
        // `server.py:1475-1479`).
        match self.refresh_single_flight(generation).await {
            Ok(()) => {
                if self.signed_out.load(Ordering::SeqCst) {
                    return Err(CloudError::NotConfigured(SIGNED_OUT));
                }
                let refreshed = self
                    .credentials_snapshot()
                    .ok_or(CloudError::NotConfigured(
                        "credential disappeared during refresh",
                    ))?;
                if !refreshed.is_usable() {
                    return Err(CloudError::AuthExpired);
                }
                Ok((refreshed, self.generation.load(Ordering::SeqCst)))
            }
            Err(error) => {
                if credentials.is_usable() && !self.signed_out.load(Ordering::SeqCst) {
                    // A transient SSO outage must not break an otherwise working session;
                    // a genuine expiry still surfaces as AuthExpired on the 401 path.
                    Ok((credentials, generation))
                } else {
                    Err(error)
                }
            }
        }
    }

    /// Refreshes the credential once, even when many callers race.
    ///
    /// Returns `Ok(())` when the credential at `observed_generation` has already been
    /// replaced, so concurrent callers only wait for the winner instead of refreshing
    /// again. A refresh that races a sign-out aborts instead of resurrecting the
    /// credential (C06-R01).
    async fn refresh_single_flight(&self, observed_generation: u64) -> Result<(), CloudError> {
        if self.signed_out.load(Ordering::SeqCst) {
            return Err(CloudError::NotConfigured(SIGNED_OUT));
        }
        if self.generation.load(Ordering::SeqCst) != observed_generation {
            return Ok(());
        }
        let _guard = self.refresh_lock.lock().await;
        // Re-check under the lock: sign-out or another writer may have won while we waited.
        if self.signed_out.load(Ordering::SeqCst) {
            return Err(CloudError::NotConfigured(SIGNED_OUT));
        }
        if self.generation.load(Ordering::SeqCst) != observed_generation {
            return Ok(());
        }
        let credentials = self
            .credentials_snapshot()
            .ok_or(CloudError::NotConfigured("no account credential is loaded"))?;
        match self.perform_refresh(&credentials).await {
            Ok(refreshed) => {
                // Re-check after the network round-trip and before persisting/installing:
                // the state must still be the one we observed. Sign-out always wins; any
                // other generation movement means another writer already installed a newer
                // credential, which the caller will re-read.
                if self.signed_out.load(Ordering::SeqCst) {
                    self.stats.refresh_failures.fetch_add(1, Ordering::Relaxed);
                    return Err(CloudError::NotConfigured(SIGNED_OUT));
                }
                if self.generation.load(Ordering::SeqCst) != observed_generation {
                    return Ok(());
                }
                if let Some(store) = &self.store
                    && let Err(error) = token_ops::persist(store.as_ref(), &refreshed).await
                {
                    // Fail closed: do not keep an in-memory token the next start cannot
                    // reload from the secret store.
                    self.stats.refresh_failures.fetch_add(1, Ordering::Relaxed);
                    return Err(error);
                }
                self.set_credentials(Some(Arc::new(refreshed)));
                self.set_token_source(TokenSource::Refreshed);
                self.generation.fetch_add(1, Ordering::SeqCst);
                self.stats.refreshes.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(error) => {
                self.stats.refresh_failures.fetch_add(1, Ordering::Relaxed);
                Err(error)
            }
        }
    }

    /// Calls the SSO refresh endpoint and returns the new credential set.
    ///
    /// Mirrors `micloud.py:260-296`: cookie-authenticated `GET pass/serviceLogin`, follow
    /// `location`, read the `serviceToken` cookie, keep `ssecurity` if the server omits it.
    async fn perform_refresh(&self, credentials: &Credentials) -> Result<Credentials, CloudError> {
        let user_id = credentials.user_id().to_string();
        let pass_token = credentials
            .expose_pass_token()
            .ok_or(CloudError::NotConfigured("no passToken to refresh with"))?
            .to_string();
        let url = format!(
            "{}?sid=xiaomiio&_json=true&passive=true&hidden=false&userId={}",
            self.sso.service_login_url(),
            quote_plus(&user_id)
        );
        let cookie = format!("userId={user_id}; passToken={pass_token}");
        let (json, _response) = self
            .sso
            .get_json(&url, QR_USER_AGENT, Some(&cookie))
            .await?;
        if json.code() != 0 {
            return Err(CloudError::InvalidCredentials {
                code: Some(json.code()),
            });
        }
        let location = json
            .scalar_field("location")
            .ok_or_else(|| CloudError::Protocol("refresh response has no location".into()))?;
        // Follow the location hop for the `serviceToken` cookie (`micloud.py:280-290`).
        let mut jar = crate::http::CookieJar::new();
        self.sso
            .get_following(&location, QR_USER_AGENT, &mut jar)
            .await?;
        let service_token = jar
            .get("serviceToken")
            .map(str::to_string)
            .ok_or(CloudError::AuthExpired)?;
        let ssecurity = json
            .scalar_field("ssecurity")
            .or_else(|| credentials.expose_ssecurity_b64().map(str::to_string))
            .ok_or_else(|| CloudError::Protocol("refresh response has no ssecurity".into()))?;
        Credentials::from_login(
            user_id,
            Some(pass_token.as_str()),
            Some(service_token.as_str()),
            &ssecurity,
            self.clock.now_ms(),
        )
        .map(|credentials| credentials.with_schedule(self.config.refresh))
    }

    /// Sends one classic RPC whose params are a JSON array.
    async fn rpc_array(
        &self,
        did: &str,
        method: &str,
        params: Vec<Value>,
    ) -> Result<Value, CloudError> {
        let payload = RpcPayload::new(self.clock.now_ms().rem_euclid(1_000_000), method, params);
        self.rpc_payload(did, &payload).await
    }

    /// Physical mutations bypass retries and auth replays. Loss of the acknowledgement
    /// can happen after the device has acted.
    async fn camera_control_rpc(
        &self,
        did: &str,
        method: &str,
        parameter: Value,
    ) -> Result<(), CloudError> {
        let payload = camera_control_payload(self.clock.now_ms(), method, parameter);
        let data = payload.to_json()?;
        let path = format!("/home/rpc/{did}");
        let url = self.endpoints.api_url(self.config.region, &path);
        let text = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            self.signed_call_with_replay(HttpMethod::Post, &url, &path, &data, false),
        )
        .await
        .map_err(|_| CloudError::Timeout)??;
        let response = crate::signing::parse_json(&text)
            .map_err(|error| self.redact_cloud_error(error, &data))?;
        validate_envelope(&response, method).map_err(|error| {
            if is_business_authentication_rejection(&error) {
                CloudError::AuthExpired
            } else {
                self.redact_cloud_error(error, &data)
            }
        })?;
        if response.get("code").and_then(Value::as_i64) != Some(0) {
            return Err(CloudError::Protocol(
                "camera control acknowledgement missing".into(),
            ));
        }
        Ok(())
    }

    /// PTZ with the upstream typed fallback. The returned method is also used for stop.
    async fn ptz_send(
        &self,
        did: &str,
        direction: PtzDirection,
    ) -> (&'static str, Result<(), CloudError>) {
        let opcode = Value::from(direction.opcode());
        let result = self
            .camera_control_rpc(did, "set_motor", opcode.clone())
            .await;
        match result {
            // Business auth rejection is about the session, not motor method support.
            Err(ref error)
                if error.class() == ErrorClass::Rejected
                    && !is_business_authentication_rejection(error) =>
            {
                (
                    "motor_control",
                    self.camera_control_rpc(did, "motor_control", opcode).await,
                )
            }
            _ => ("set_motor", result),
        }
    }

    /// Runs a short step and sends stop through the motor method that may have moved.
    /// An explicit stop sends only the stop opcode.
    pub(crate) async fn ptz_step(
        &self,
        did: &str,
        direction: PtzDirection,
    ) -> Result<(), CloudError> {
        let (method, movement) = self.ptz_send(did, direction).await;
        if direction == PtzDirection::Stop
            || movement
                .as_ref()
                .is_err_and(|error| !error.camera_control_unconfirmed())
        {
            return movement;
        }
        if movement.is_ok() {
            tokio::time::sleep(std::time::Duration::from_millis(180)).await;
        }
        let stop = self
            .camera_control_rpc(did, method, Value::from(PtzDirection::Stop.opcode()))
            .await;
        movement?;
        stop.map_err(|_| CloudError::Protocol("camera stop acknowledgement missing".into()))
    }
}

/// Builds the payload one physical camera control sends.
///
/// Kept as a named helper so the exact method/argument pair is unit-testable: the wire
/// request body is RC4-encrypted, so an HTTP-level test can count requests but cannot read
/// the method or the fixed `on`/`off` / direction opcode back out of it.
fn camera_control_payload(clock_ms: i64, method: &str, parameter: Value) -> RpcPayload {
    RpcPayload::new(clock_ms.rem_euclid(1_000_000), method, vec![parameter])
}

/// Validates a cloud response envelope (`micloud.py:382-395`).
///
/// Checks the top-level `code`, the top-level `error` field and the nested
/// `result.code`/`result.error`, which is exactly what `_validate_rpc_response` unwraps.
pub fn validate_envelope(value: &Value, action: &str) -> Result<(), CloudError> {
    let Some(object) = value.as_object() else {
        return Err(CloudError::Protocol(format!(
            "{action}: response is not an object"
        )));
    };
    if let Some(code) = object.get("code").and_then(Value::as_i64)
        && code != 0
    {
        return Err(CloudError::Rejected {
            code,
            message: value_message(value),
        });
    }
    if let Some(error) = object.get("error").filter(|error| is_truthy(error)) {
        return Err(CloudError::DeviceRejected {
            code: 0,
            message: bound_message(&format!("{action}: {error}")),
        });
    }
    if let Some(result) = object.get("result").filter(|result| result.is_object()) {
        if let Some(inner_code) = result.get("code").and_then(Value::as_i64)
            && inner_code != 0
        {
            return Err(CloudError::DeviceRejected {
                code: inner_code,
                message: value_message(result),
            });
        }
        if let Some(inner_error) = result.get("error").filter(|error| is_truthy(error)) {
            return Err(CloudError::DeviceRejected {
                code: 0,
                message: bound_message(&format!("{action}: {inner_error}")),
            });
        }
    }
    Ok(())
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_i64().map(|int| int != 0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

fn value_message(value: &Value) -> String {
    for key in ["message", "desc", "error", "description"] {
        if let Some(text) = value.get(key).and_then(Value::as_str) {
            return bound_message(text);
        }
    }
    String::new()
}

#[async_trait]
impl CloudClient for MiCloudClient {
    fn region(&self) -> Region {
        self.config.region
    }

    fn token_state(&self) -> TokenState {
        match self.credentials_snapshot() {
            Some(credentials) => credentials.state(self.clock.now_ms()),
            None => TokenState {
                has_service_token: false,
                has_pass_token: false,
                has_ssecurity: false,
                issued_at_ms: 0,
                refresh_due_in_ms: None,
            },
        }
    }

    async fn refresh(&self) -> Result<(), CloudError> {
        self.refresh_single_flight(self.generation.load(Ordering::SeqCst))
            .await
    }

    async fn device_list(&self) -> Result<Vec<CloudDevice>, CloudError> {
        let mut devices = Vec::new();
        let mut next_start_did: Option<String> = None;
        for _ in 0..MAX_DEVICE_LIST_PAGES {
            let page_request = DeviceListPageRequest::new(next_start_did.clone());
            let data_json = page_request.to_json()?;
            // C16e: the first page goes through the bounded authentication recovery, because
            // this is the call that failed with a business `70016` after a *fresh* QR login.
            // Later pages reuse a pair that page 1 already validated; re-running the recovery
            // per page would multiply refreshes for a single logical read.
            let response = if devices.is_empty() && next_start_did.is_none() {
                self.post_envelope_with_recovery(
                    "/v2/home/device_list_page",
                    &data_json,
                    "device_list",
                )
                .await?
            } else {
                self.post_envelope("/v2/home/device_list_page", &data_json, "device_list")
                    .await?
            };
            let page: DeviceListResponse = serde_json::from_value(response)
                .map_err(|error| CloudError::Protocol(format!("device list response: {error}")))?;
            let result = page.result.unwrap_or_default();
            devices.extend(result.list);
            if !result.has_more.unwrap_or(false) {
                break;
            }
            next_start_did = result.next_start_did.filter(|cursor| !cursor.is_empty());
            if next_start_did.is_none() {
                break;
            }
        }
        Ok(devices)
    }

    async fn rpc(&self, did: &str, method: &str, params: Vec<Value>) -> Result<Value, CloudError> {
        self.rpc_array(did, method, params).await
    }

    async fn set_power(&self, did: &str, on: bool) -> Result<(), CloudError> {
        let parameter = Value::from(if on { "on" } else { "off" });
        self.camera_control_rpc(did, "set_power", parameter).await
    }

    async fn ptz_move(&self, did: &str, direction: PtzDirection) -> Result<(), CloudError> {
        self.ptz_send(did, direction).await.1
    }

    async fn miot_action(&self, action: MiotActionRequest) -> Result<Value, CloudError> {
        let data_json = action.to_json()?;
        // C16e: same bounded recovery as device_list / RPC — a stale pair is refused by the
        // business API with a 200 + `70016`, which the 401 branch cannot see.
        let response = self
            .post_envelope_with_recovery("/miotspec/action", &data_json, "miot_action")
            .await?;
        Ok(response)
    }
}

/// What installing a QR login's credential set accomplished (C16e).
///
/// Everything here is diagnostics metadata: a token *source name*, a refresh outcome, the SSO
/// number and an identity *source name*. No token, `ssecurity`, cookie or account id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallOutcome {
    /// Which pair won: the refreshed one or the confirm payload's own.
    pub token_source: TokenSource,
    /// What the `passToken` → `pass/serviceLogin` exchange did.
    pub refresh: RefreshOutcome,
    /// The number SSO returned when the exchange was refused, if any.
    pub sso_code: Option<i64>,
    /// Which field supplied the `userId` the exchange sent (`body-userId`, …).
    pub identity_source: Option<&'static str>,
}

/// Host a signed `GET` is addressed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedGetHost {
    /// `business.smartcamera.api.io.mi.com` (event list, m3u8; `micloud.py:456-458`).
    Business,
    /// `processor.smartcamera.api.io.mi.com` (event thumbnails; `events.go` C12).
    Processor,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{HttpResponse, TransportError, TransportErrorKind};
    use crate::test_support::{ManualClock, ScriptedResponse, ScriptedTransport};

    #[tokio::test]
    async fn proactively_refreshes_when_the_schedule_is_due() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let new_ssecurity = crate::signing::base64_encode(b"fresh-ssecurity-value");
        let refresh_body = format!(
            r#"{{"code":0,"ssecurity":"{new_ssecurity}","location":"http://127.0.0.1:9/sso/loc"}}"#
        );
        let transport = ScriptedTransport::new(vec![
            ok_json(&refresh_body),
            ScriptedResponse::Response(HttpResponse::new(
                200,
                vec![("set-cookie".into(), "serviceToken=fresh; Path=/".into())],
                b"{}".to_vec(),
            )),
            ok_json(r#"{"code":0,"result":{"list":[],"has_more":false}}"#),
        ]);
        let credentials = credentials(&clock);
        let client = MiCloudClient::builder()
            .endpoints(EndpointSet::loopback_test("http://127.0.0.1:9").expect("test endpoints"))
            .transport(transport.clone())
            .clock(clock.clone())
            .credentials(credentials)
            .refresh_schedule(RefreshSchedule::after(std::time::Duration::from_secs(60)))
            .build()
            .expect("client");
        assert_eq!(
            client.token_state().refresh_due_in_ms,
            Some(60_000),
            "the schedule is recorded on the credential"
        );
        clock.advance(61_000);
        let devices = client.device_list().await.expect("device list");
        assert!(devices.is_empty());
        let stats = client.stats();
        assert_eq!(
            stats.refreshes, 1,
            "proactive refresh happened exactly once"
        );
        assert_eq!(
            stats.requests, 1,
            "SSO requests are not counted as API requests; only the device-list POST is"
        );
        assert_eq!(stats.refresh_failures, 0);
    }

    fn credentials(clock: &ManualClock) -> Credentials {
        Credentials::from_login(
            "synthetic-uid-42",
            Some("synthetic-pass-token"),
            Some("synthetic-service-token"),
            "c3ludGhldGljLXNzZWN1cml0eQ==",
            clock.now_ms(),
        )
        .expect("credentials")
    }

    fn ok_json(body: &str) -> ScriptedResponse {
        ScriptedResponse::Response(HttpResponse::new(
            200,
            vec![("content-type".into(), "application/json".into())],
            body.as_bytes().to_vec(),
        ))
    }

    fn status(code: u16) -> ScriptedResponse {
        ScriptedResponse::Response(HttpResponse::new(code, Vec::new(), Vec::new()))
    }

    fn transport_error(kind: TransportErrorKind) -> ScriptedResponse {
        ScriptedResponse::Error(TransportError::new(kind, "synthetic failure"))
    }

    #[test]
    fn device_list_payload_matches_upstream_json() {
        let first = serde_json::to_string(&DeviceListPageRequest::new(None)).expect("json");
        assert_eq!(
            first,
            r#"{"getVirtualModel":false,"getHuamiDevices":0,"get_split_device":false,"support_smart_home":true,"limit":200}"#
        );
        let second =
            serde_json::to_string(&DeviceListPageRequest::new(Some("did-9".into()))).expect("json");
        assert!(
            second.ends_with(r#","limit":200,"next_start_did":"did-9"}"#),
            "{second}"
        );
    }

    #[test]
    fn miot_action_payload_matches_upstream_field_order() {
        let action = MiotActionRequest::new("did-1", 2, 1, vec![serde_json::json!("on")]);
        let json = serde_json::to_string(&action).expect("json");
        assert_eq!(
            json,
            r#"{"params":{"did":"did-1","siid":2,"aiid":1,"in":["on"]}}"#
        );
    }

    #[test]
    fn m3u8_payload_matches_upstream_field_order() {
        let request = CloudM3u8Request::new("did-1", "chuangmi.camera.ipc019", "file-1");
        let json = serde_json::to_string(&request).expect("json");
        assert_eq!(
            json,
            r#"{"did":"did-1","model":"chuangmi.camera.ipc019","fileId":"file-1","isAlarm":true,"videoCodec":"H265"}"#
        );
    }

    #[test]
    fn ptz_direction_encodes_upstream_opcodes() {
        assert_eq!(PtzDirection::Up.opcode(), 0);
        assert_eq!(PtzDirection::Down.opcode(), 1);
        assert_eq!(PtzDirection::Left.opcode(), 2);
        assert_eq!(PtzDirection::Right.opcode(), 3);
        assert_eq!(PtzDirection::Stop.opcode(), 4);
        assert_eq!(PtzDirection::parse("UP").expect("parse"), PtzDirection::Up);
        assert_eq!(
            PtzDirection::parse(" stop ").expect("parse"),
            PtzDirection::Stop
        );
        assert!(PtzDirection::parse("sideways").is_err());
    }

    #[test]
    fn protocol_constants_keep_the_upstream_typo() {
        assert_eq!(CLI_PROTOCOL_HEADER, "x-xiaomi-protocal-flag-cli");
        assert_eq!(CLI_PROTOCOL_VALUE, "PROTOCAL-HTTP2");
        assert_eq!(ENCRYPT_HEADER, "MIOT-ENCRYPT-ALGORITHM");
        assert_eq!(ENCRYPT_VALUE, "ENCRYPT-RC4");
        assert!(USER_AGENT.contains("xiaomi.smarthome"));
        assert!(QR_USER_AGENT.contains("com.xiaomi.mihome"));
    }

    #[test]
    fn envelope_validation_classifies_cloud_and_device_rejections() {
        let ok = serde_json::json!({"code": 0, "result": {"list": []}});
        validate_envelope(&ok, "device_list").expect("ok");

        let rejected = serde_json::json!({"code": 70016, "message": "denied"});
        let error = validate_envelope(&rejected, "device_list").expect_err("rejected");
        assert!(matches!(error, CloudError::Rejected { code: 70016, .. }));

        let device_rejected =
            serde_json::json!({"code": 0, "result": {"code": 3, "message": "motor"}});
        let error = validate_envelope(&device_rejected, "ptz").expect_err("device rejected");
        assert!(matches!(error, CloudError::DeviceRejected { code: 3, .. }));

        let not_object = serde_json::json!([1, 2]);
        assert!(validate_envelope(&not_object, "x").is_err());
    }

    #[test]
    fn stats_snapshot_is_readable() {
        let stats = ClientStats::default();
        stats.requests.fetch_add(3, Ordering::Relaxed);
        let snapshot = stats.snapshot();
        assert_eq!(snapshot.requests, 3);
        assert_eq!(snapshot.inflight, 0);
    }

    #[tokio::test]
    async fn retries_server_errors_only_up_to_the_cap() {
        let transport = ScriptedTransport::new(vec![
            status(503),
            status(500),
            ok_json(r#"{"code":0,"result":{"list":[]}}"#),
        ]);
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let client = MiCloudClient::builder()
            .endpoints(EndpointSet::loopback_test("http://127.0.0.1:9").expect("test"))
            .transport(transport.clone())
            .clock(clock.clone())
            .retry(RetryPolicy {
                max_attempts: 3,
                base_delay: std::time::Duration::from_millis(1),
                max_delay: std::time::Duration::from_millis(2),
                jitter: false,
            })
            .credentials(credentials(&clock))
            .build()
            .expect("client");
        let devices = client.device_list().await.expect("third attempt wins");
        assert!(devices.is_empty());
        let stats = client.stats();
        assert_eq!(stats.requests, 3);
        assert_eq!(stats.retries, 2);
        assert_eq!(transport.requests().len(), 3);
    }

    #[tokio::test]
    async fn does_not_retry_client_errors() {
        let transport = ScriptedTransport::new(vec![status(400), status(500)]);
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let client = client_with_credentials(transport.clone(), clock);
        let error = client.device_list().await.expect_err("400 is terminal");
        assert_eq!(error.class(), ErrorClass::Client);
        assert_eq!(client.stats().requests, 1);
        assert_eq!(transport.requests().len(), 1);
    }

    #[tokio::test]
    async fn does_not_retry_auth_failures_without_a_refresh_token() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let credentials = Credentials::from_login(
            "42",
            None,
            Some("synthetic-service-token"),
            "c3ludGhldGljLXNzZWN1cml0eQ==",
            clock.now_ms(),
        )
        .expect("credentials");
        let transport = ScriptedTransport::new(vec![status(401)]);
        let client = MiCloudClient::builder()
            .endpoints(EndpointSet::loopback_test("http://127.0.0.1:9").expect("test"))
            .transport(transport.clone())
            .clock(clock)
            .retry(RetryPolicy::single_attempt())
            .credentials(credentials)
            .build()
            .expect("client");
        let error = client.device_list().await.expect_err("terminal");
        assert_eq!(error.class(), ErrorClass::AuthExpired);
        assert_eq!(client.stats().requests, 1);
        assert_eq!(client.stats().auth_expired, 1);
    }

    #[tokio::test]
    async fn refresh_flows_through_service_login_and_location() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let transport = ScriptedTransport::new(vec![
            ok_json(
                r#"{"code":0,"ssecurity":"bmV3LXNzZWNyaXR5","location":"http://127.0.0.1:9/sso/loc"}"#,
            ),
            ScriptedResponse::Response(HttpResponse::new(
                200,
                vec![(
                    "set-cookie".into(),
                    "serviceToken=new-service-token; Path=/".into(),
                )],
                b"{}".to_vec(),
            )),
        ]);
        let client = MiCloudClient::builder()
            .endpoints(EndpointSet::loopback_test("http://127.0.0.1:9").expect("test"))
            .transport(transport.clone())
            .clock(clock.clone())
            .credentials(credentials(&clock))
            .build()
            .expect("client");
        client.refresh().await.expect("refresh");
        assert_eq!(client.stats().refreshes, 1);
        assert!(client.token_state().has_service_token);
        let requests = transport.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            requests[0].url.contains("/sso/pass/serviceLogin"),
            "{:?}",
            requests[0].url
        );
        assert_eq!(
            requests[0].header("cookie"),
            Some("userId=synthetic-uid-42; passToken=synthetic-pass-token")
        );
        assert!(requests[1].url.ends_with("/sso/loc"));
    }

    #[tokio::test]
    async fn ptz_falls_back_to_motor_control_only_on_structured_rejection() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let structured = ok_json(r#"{"code":0,"result":{"code":5,"message":"unsupported"}}"#);
        let success = ok_json(r#"{"code":0,"result":{"code":0}}"#);
        let transport = ScriptedTransport::new(vec![structured, success]);
        let client = client_with_credentials(transport.clone(), clock.clone());
        client
            .ptz_move("did-1", PtzDirection::Left)
            .await
            .expect("fallback succeeds");
        let requests = transport.requests();
        assert_eq!(requests.len(), 2, "set_motor then motor_control");
        assert!(requests[0].url.contains("/home/rpc/did-1"));
        let body = String::from_utf8(requests[0].body.clone()).expect("body");
        assert!(body.contains("data="), "{body}");

        // C20 (camera controls): a physical mutation is never retried. A transport error may
        // have reached the camera before the acknowledgement was lost, so the old retry
        // policy (3 attempts) would re-send a move the owner only asked for once. The error
        // propagates after exactly one attempt and `motor_control` is not tried.
        let transport = ScriptedTransport::new(vec![transport_error(TransportErrorKind::Network)]);
        let client = client_with_credentials(transport.clone(), clock);
        let error = client
            .ptz_move("did-1", PtzDirection::Left)
            .await
            .expect_err("transport error propagates");
        assert_eq!(error.class(), ErrorClass::Network);
        assert!(error.camera_control_unconfirmed());
        assert_eq!(
            transport.requests().len(),
            1,
            "one attempt, never re-sent, not switched to motor_control"
        );
        assert_eq!(
            client.stats().retries,
            0,
            "physical mutations are not retried"
        );
    }

    #[tokio::test]
    async fn ptz_reports_a_combined_error_when_both_methods_are_rejected() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let transport = ScriptedTransport::new(vec![
            ok_json(r#"{"code":0,"result":{"code":5,"message":"no set_motor"}}"#),
            ok_json(r#"{"code":0,"result":{"code":6,"message":"no motor_control"}}"#),
        ]);
        let client = client_with_credentials(transport.clone(), clock);
        let error = client
            .ptz_move("did-1", PtzDirection::Up)
            .await
            .expect_err("both rejected");
        assert!(matches!(error, CloudError::DeviceRejected { .. }));
        assert_eq!(transport.requests().len(), 2);
    }

    #[tokio::test]
    async fn set_power_encodes_on_off_exactly_once_with_the_fixed_argument() {
        // The request body is RC4-encrypted on the wire, so the payload shape is pinned
        // directly: one `set_power` RPC whose single argument is the fixed string.
        let on = camera_control_payload(7, "set_power", Value::from("on"))
            .to_json()
            .expect("payload");
        let off = camera_control_payload(7, "set_power", Value::from("off"))
            .to_json()
            .expect("payload");
        assert_eq!(on, r#"{"id":7,"method":"set_power","params":["on"]}"#);
        assert_eq!(off, r#"{"id":7,"method":"set_power","params":["off"]}"#);

        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let transport = ScriptedTransport::new(vec![
            ok_json(r#"{"code":0,"result":{}}"#),
            ok_json(r#"{"code":0,"result":{}}"#),
        ]);
        let client = client_with_credentials(transport.clone(), clock);
        client.set_power("did-1", true).await.expect("on");
        client.set_power("did-1", false).await.expect("off");
        let requests = transport.requests();
        assert_eq!(requests.len(), 2, "one RPC per power change");
        for request in &requests {
            assert!(request.url.contains("/home/rpc/did-1"), "{}", request.url);
        }
        assert_eq!(client.stats().retries, 0);
    }

    #[tokio::test]
    async fn set_power_is_never_retried_and_a_timeout_is_unconfirmed() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let transport = ScriptedTransport::new(vec![transport_error(TransportErrorKind::Timeout)]);
        let client = client_with_credentials(transport.clone(), clock);
        let error = client
            .set_power("did-1", true)
            .await
            .expect_err("timeout propagates");
        assert_eq!(error.class(), ErrorClass::Timeout);
        assert!(
            error.camera_control_unconfirmed(),
            "a lost acknowledgement may still have switched the camera"
        );
        assert_eq!(
            transport.requests().len(),
            1,
            "a power change is never re-sent"
        );
        assert_eq!(client.stats().retries, 0);
    }

    #[tokio::test]
    async fn set_power_does_not_replay_after_a_business_auth_rejection() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        // A business authentication refusal (`70016`) normally triggers one bounded token
        // refresh + replay. A physical mutation must not be replayed: the first request may
        // have reached the device, and the caller is told to sign in again instead.
        let transport = ScriptedTransport::new(vec![ok_json(
            r#"{"code":70016,"result":{"code":70016,"message":"auth"}}"#,
        )]);
        let client = client_with_credentials(transport.clone(), clock);
        let error = client
            .set_power("did-1", true)
            .await
            .expect_err("auth refusal");
        assert_eq!(error.class(), ErrorClass::AuthExpired);
        assert_eq!(transport.requests().len(), 1, "no replay");
        assert_eq!(client.stats().retries, 0);
    }

    #[tokio::test]
    async fn ptz_step_sends_one_bounded_step_then_a_stop_on_the_same_method() {
        // Method/opcode pairing is pinned by the payload helper; the transport proves one
        // step request and one stop request were really sent.
        let step = camera_control_payload(9, "set_motor", Value::from(PtzDirection::Left.opcode()))
            .to_json()
            .expect("payload");
        let stop = camera_control_payload(9, "set_motor", Value::from(PtzDirection::Stop.opcode()))
            .to_json()
            .expect("payload");
        assert_eq!(step, r#"{"id":9,"method":"set_motor","params":[2]}"#);
        assert_eq!(stop, r#"{"id":9,"method":"set_motor","params":[4]}"#);

        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let transport = ScriptedTransport::new(vec![
            ok_json(r#"{"code":0,"result":{"code":0}}"#),
            ok_json(r#"{"code":0,"result":{"code":0}}"#),
        ]);
        let client = client_with_credentials(transport.clone(), clock);
        client
            .ptz_step("did-1", PtzDirection::Left)
            .await
            .expect("step and stop acknowledged");
        let requests = transport.requests();
        assert_eq!(requests.len(), 2, "one step + one stop");
        assert!(
            requests
                .iter()
                .all(|request| request.url.contains("/home/rpc/did-1"))
        );
        assert_eq!(client.stats().retries, 0);
    }

    #[tokio::test]
    async fn ptz_step_after_a_timeout_stops_but_never_re_sends_the_move() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let transport = ScriptedTransport::new(vec![
            transport_error(TransportErrorKind::Timeout),
            ok_json(r#"{"code":0,"result":{"code":0}}"#),
        ]);
        let client = client_with_credentials(transport.clone(), clock);
        let error = client
            .ptz_step("did-1", PtzDirection::Right)
            .await
            .expect_err("the step outcome stays unknown");
        assert_eq!(error.class(), ErrorClass::Timeout);
        assert!(error.camera_control_unconfirmed());
        assert_eq!(
            transport.requests().len(),
            2,
            "the move is not retried; only the stop follows"
        );
        assert_eq!(client.stats().retries, 0);
    }

    #[tokio::test]
    async fn an_explicit_stop_sends_only_the_stop_command() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let transport = ScriptedTransport::new(vec![ok_json(r#"{"code":0,"result":{"code":0}}"#)]);
        let client = client_with_credentials(transport.clone(), clock);
        client
            .ptz_step("did-1", PtzDirection::Stop)
            .await
            .expect("stop acknowledged");
        assert_eq!(
            transport.requests().len(),
            1,
            "stop does not start a new step"
        );
    }

    #[tokio::test]
    async fn a_definitely_rejected_step_does_not_send_a_stop() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        // Both motor methods refused: no command reached the camera, so no stop is needed.
        let transport = ScriptedTransport::new(vec![
            ok_json(r#"{"code":0,"result":{"code":5,"message":"no set_motor"}}"#),
            ok_json(r#"{"code":0,"result":{"code":6,"message":"no motor_control"}}"#),
        ]);
        let client = client_with_credentials(transport.clone(), clock);
        client
            .ptz_step("did-1", PtzDirection::Up)
            .await
            .expect_err("rejected");
        assert_eq!(
            transport.requests().len(),
            2,
            "set_motor + motor_control fallback, no stop"
        );
    }

    #[tokio::test]
    async fn paginates_the_device_list_until_has_more_is_false() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let page_one = ok_json(
            r#"{"code":0,"result":{"list":[{"did":"d1","name":"One","model":"chuangmi.camera.ipc019"}],"has_more":true,"next_start_did":"d1"}}"#,
        );
        let page_two = ok_json(
            r#"{"code":0,"result":{"list":[{"did":"d2","name":"Two","model":"mijia.camera.v1"}],"has_more":false}}"#,
        );
        let transport = ScriptedTransport::new(vec![page_one, page_two]);
        let client = client_with_credentials(transport.clone(), clock);
        let devices = client.device_list().await.expect("pages");
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[1].did, "d2");
        assert_eq!(transport.requests().len(), 2);
    }

    #[tokio::test]
    async fn signed_get_decodes_a_plain_playlist() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let playlist = "#EXTM3U\n#EXTINF:2,\nseg.mp4\n";
        let transport = ScriptedTransport::new(vec![ScriptedResponse::Response(
            HttpResponse::new(200, Vec::new(), playlist.as_bytes().to_vec()),
        )]);
        let client = client_with_credentials(transport.clone(), clock);
        let text = client
            .cloud_m3u8("did-1", "chuangmi.camera.ipc019", "file-1", true)
            .await
            .expect("playlist");
        // The decoder trims ASCII whitespace exactly like Python `str.strip()`
        // (`micloud.py:341`).
        assert_eq!(text, playlist.trim_end());
        let request = transport.requests().remove(0);
        assert_eq!(request.method, HttpMethod::Get);
        assert!(request.url.contains("/common/app/m3u8?"), "{}", request.url);
        assert!(request.body.is_empty());
        assert_eq!(request.header(ENCRYPT_HEADER), Some(ENCRYPT_VALUE));
    }

    #[tokio::test]
    async fn cancelled_request_leaves_no_inflight_state() {
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let transport = ScriptedTransport::new(vec![ScriptedResponse::Never]);
        let client = Arc::new(client_with_credentials(transport, clock));
        let pending = {
            let client = client.clone();
            tokio::spawn(async move { client.device_list().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(client.stats().inflight, 1);
        pending.abort();
        let _ = pending.await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(client.stats().inflight, 0);
    }

    fn client_with_credentials(
        transport: Arc<ScriptedTransport>,
        clock: Arc<ManualClock>,
    ) -> MiCloudClient {
        let credentials = credentials(&clock);
        MiCloudClient::builder()
            .endpoints(EndpointSet::loopback_test("http://127.0.0.1:9").expect("test endpoints"))
            .transport(transport)
            .clock(clock)
            .retry(RetryPolicy {
                max_attempts: 3,
                base_delay: std::time::Duration::from_millis(1),
                max_delay: std::time::Duration::from_millis(2),
                jitter: false,
            })
            .credentials(credentials)
            .build()
            .expect("client")
    }

    #[tokio::test]
    async fn second_401_after_refresh_is_auth_expired_and_does_not_loop() {
        // C06 residual note (b): a successful refresh that is followed by another 401 must
        // terminate as AuthExpired, without refreshing again or retrying.
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let new_ssecurity = crate::signing::base64_encode(b"post-refresh-ssecurity");
        let refresh_body = format!(
            r#"{{"code":0,"ssecurity":"{new_ssecurity}","location":"http://127.0.0.1:9/sso/loc"}}"#
        );
        let transport = ScriptedTransport::new(vec![
            status(401),
            ok_json(&refresh_body),
            ScriptedResponse::Response(HttpResponse::new(
                200,
                vec![("set-cookie".into(), "serviceToken=refreshed-token".into())],
                b"{}".to_vec(),
            )),
            status(401),
        ]);
        let client = client_with_credentials(transport.clone(), clock);

        let error = client
            .device_list()
            .await
            .expect_err("second 401 is terminal");
        assert_eq!(error.class(), ErrorClass::AuthExpired);
        assert_eq!(client.stats().auth_expired, 1);
        assert_eq!(client.stats().refreshes, 1, "refresh happened exactly once");
        assert_eq!(client.stats().requests, 2, "two API attempts, no third");
        assert_eq!(
            transport.requests().len(),
            4,
            "401, refresh, location, replay 401 — and nothing else"
        );
    }

    #[tokio::test]
    async fn install_credentials_applies_the_builder_refresh_schedule() {
        // C06-R02: the builder's RefreshSchedule must win over the credential's default
        // horizon when a credential is installed.
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let client = MiCloudClient::builder()
            .endpoints(EndpointSet::loopback_test("http://127.0.0.1:9").expect("test endpoints"))
            .transport(ScriptedTransport::new(Vec::new()))
            .clock(clock.clone())
            .refresh_schedule(RefreshSchedule::after(std::time::Duration::from_secs(60)))
            .build()
            .expect("client");
        client
            .install_credentials(credentials(&clock))
            .await
            .expect("install");
        assert_eq!(client.token_state().refresh_due_in_ms, Some(60_000));
    }

    #[tokio::test]
    async fn load_credentials_applies_the_builder_refresh_schedule() {
        // C06-R02: a persisted credential may carry a stale/default horizon; loading it
        // must apply the builder schedule.
        use camdeck_security::store::MemorySecretStore;

        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let store = Arc::new(MemorySecretStore::default());
        crate::token::persist(store.as_ref(), &credentials(&clock))
            .await
            .expect("persist");
        let client = MiCloudClient::builder()
            .endpoints(EndpointSet::loopback_test("http://127.0.0.1:9").expect("test endpoints"))
            .transport(ScriptedTransport::new(Vec::new()))
            .clock(clock)
            .secret_store(store)
            .refresh_schedule(RefreshSchedule::after(std::time::Duration::from_secs(30)))
            .build()
            .expect("client");
        let state = client
            .load_credentials("synthetic-uid-42")
            .await
            .expect("load");
        assert_eq!(state.refresh_due_in_ms, Some(30_000));
    }

    #[tokio::test]
    async fn refresh_request_debug_never_contains_the_pass_token() {
        // C06-R03: the refresh request carries `Cookie: userId=…; passToken=…`; its Debug
        // must redact the header and the URL query.
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let transport = ScriptedTransport::new(vec![
            ok_json(
                r#"{"code":0,"ssecurity":"cG9zdC1yZWZyZXNoLXNzZWNyZWN1cml0eQ==","location":"http://127.0.0.1:9/sso/loc"}"#,
            ),
            ScriptedResponse::Response(HttpResponse::new(
                200,
                vec![("set-cookie".into(), "serviceToken=refreshed-token".into())],
                b"{}".to_vec(),
            )),
        ]);
        let client = client_with_credentials(transport.clone(), clock.clone());
        let current = credentials(&clock);
        let refreshed = client.perform_refresh(&current).await.expect("refresh");
        assert_eq!(refreshed.expose_service_token(), Some("refreshed-token"));

        let requests = transport.requests();
        let debug = format!("{:?}", requests[0]);
        assert!(
            !debug.contains("synthetic-pass-token"),
            "refresh Debug leaked the passToken: {debug}"
        );
        assert!(!debug.contains("userId="), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(debug.contains("pass/serviceLogin"), "{debug}");

        let response_debug = format!(
            "{:?}",
            HttpResponse::new(
                200,
                vec![("set-cookie".into(), "serviceToken=refreshed-token".into())],
                b"{}".to_vec(),
            )
        );
        assert!(
            !response_debug.contains("refreshed-token"),
            "{response_debug}"
        );
        assert!(response_debug.contains("<redacted>"), "{response_debug}");
    }

    #[tokio::test]
    async fn rpc_debug_handles_a_multibyte_device_id() {
        // C06-R05 public-API repro: `CameraId` accepts non-ASCII ids up to 256 bytes and the
        // RPC path embeds the id in the URL, so formatting the recorded request used to
        // panic on a `String::truncate` inside a character.
        use serde_json::Value;

        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let transport = ScriptedTransport::new(vec![ok_json(r#"{"code":0,"result":{}}"#)]);
        let client = client_with_credentials(transport.clone(), clock);
        let did = "你".repeat(60);
        client
            .rpc(&did, "set_power", vec![Value::from("on")])
            .await
            .expect("rpc");
        let requests = transport.requests();
        let debug = format!("{:?}", requests[0]);
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(debug.len() < 1024, "bounded debug output expected: {debug}");
    }
}
