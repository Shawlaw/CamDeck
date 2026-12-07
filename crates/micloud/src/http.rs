//! HTTP transport boundary, endpoint resolution and URL policy.
//!
//! # Why a trait
//!
//! The protocol client must be testable without the internet and without weakening TLS.
//! [`HttpTransport`] is the seam: production builds use [`ReqwestTransport`] (reqwest +
//! rustls with the platform trust store, TLS verification always on), while this crate's
//! tests point the very same transport at a plaintext loopback mock server. There is no
//! "disable certificate checks" switch anywhere in this crate.
//!
//! # Endpoint policy
//!
//! [`EndpointSet`] has exactly two modes:
//!
//! - [`EndpointSet::production`] — the pinned hosts from [`crate::region`], and every URL
//!   a server hands back (SSO `location`, QR long-poll `lp`) must pass
//!   [`crate::region::is_allowed_sso_url`]: HTTPS, port 443, no userinfo, allowlisted
//!   host. This is stricter than upstream, which followed any `location` URL
//!   (`micloud.py:188-196`) and only allowlisted the QR *image* URL
//!   (`server.py:413-424`).
//! - [`EndpointSet::loopback_test`] — every host is rewritten to one `http://127.0.0.1`
//!   mock origin. Server-supplied URLs are still validated, but the rule becomes
//!   "loopback only", so a compromised mock cannot redirect the client to the internet.
//!
//! The test mode is a constructor, not a runtime toggle: a production client cannot be
//! switched into test mode, and the mode is visible in `Debug` output for review.

use crate::error::CloudError;
use crate::region::{self, Region};
use crate::signing::HttpMethod;
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

/// One HTTP request as the transport receives it.
///
/// `Debug` is hand-written: the request carries the account cookie
/// (`userId`/`passToken`/`serviceToken`) and the signed form body, so a derived `Debug`
/// would print credentials into any log that formats a request (C06-R03).
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// Method (`POST` for signed form calls, `GET` for SSO and signed query calls).
    pub method: HttpMethod,
    /// Absolute URL, already validated by [`EndpointSet`].
    pub url: String,
    /// Header pairs in insertion order. Header names are lowercase ASCII here.
    pub headers: Vec<(String, String)>,
    /// Request body (`POST` form encoding); empty for `GET`.
    pub body: Vec<u8>,
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &redacted_url(&self.url))
            .field("headers", &redacted_headers(&self.headers))
            .field("body_len", &self.body.len())
            .finish()
    }
}

impl HttpRequest {
    /// Builds a request with no headers.
    pub fn new(method: HttpMethod, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// Appends one header (names are stored lowercase for case-insensitive lookup).
    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_ascii_lowercase(), value.into()));
        self
    }

    /// Sets the body and the form content type if missing.
    pub fn with_form_body(mut self, body: String) -> Self {
        self.body = body.into_bytes();
        self
    }

    /// Looks up a header value case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        let lowered = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == lowered)
            .map(|(_, value)| value.as_str())
    }
}

/// One HTTP response as the transport returns it.
///
/// `Debug` is hand-written: `Set-Cookie` carries `serviceToken`/`cUserId`, so a derived
/// `Debug` would print credentials into any log that formats a response (C06-R03).
#[derive(Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Header pairs, names lowercase. Repeated headers (notably `Set-Cookie`) stay as
    /// separate entries.
    pub headers: Vec<(String, String)>,
    /// Raw response body.
    pub body: Vec<u8>,
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &redacted_headers(&self.headers))
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// Whether a header value must never be formatted into a log line.
///
/// Covers the request cookie (account id + `passToken`/`serviceToken`), the SSO
/// `Set-Cookie` response and the standard authorization headers.
pub(crate) fn is_sensitive_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "cookie" | "set-cookie" | "authorization" | "proxy-authorization"
    )
}

/// Header list with sensitive values replaced by `<redacted>`.
pub(crate) fn redacted_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            if is_sensitive_header(name) {
                (name.clone(), "<redacted>".to_string())
            } else {
                (name.clone(), value.clone())
            }
        })
        .collect()
}

/// URL with the query string and fragment removed (they can carry the account id, as in
/// the SSO `location`/`serviceLogin` hops) and the path bounded.
///
/// The bound is applied on a **UTF-8 character boundary**: device ids and models can be
/// non-ASCII (a `CameraId` allows up to 256 bytes), and `Debug` must never panic
/// (workspace release profile is `panic = "abort"`) — see C06-R05.
pub(crate) fn redacted_url(url: &str) -> String {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let path = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    const MAX: usize = 160;
    let mut base = truncate_on_char_boundary(path, MAX).to_string();
    if path.len() > MAX {
        base.push('…');
    }
    if without_fragment.contains('?') {
        base.push_str("?<redacted>");
    }
    base
}

/// Truncates `text` to at most `max` bytes without splitting a UTF-8 character.
///
/// Equivalent to `str::floor_char_boundary` (stabilized after this workspace's pinned
/// MSRV), written out so the behaviour does not depend on the toolchain.
pub(crate) fn truncate_on_char_boundary(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl HttpResponse {
    /// Creates a response (used by the transport implementations and the test mock).
    pub fn new(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Self {
        Self {
            status,
            headers,
            body,
        }
    }

    /// Case-insensitive single-header lookup (first match).
    pub fn header(&self, name: &str) -> Option<&str> {
        let lowered = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| *key == lowered)
            .map(|(_, value)| value.as_str())
    }

    /// All values of a repeated header, in order.
    pub fn header_all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        let lowered = name.to_ascii_lowercase();
        self.headers
            .iter()
            .filter(move |(key, _)| *key == lowered)
            .map(|(_, value)| value.as_str())
    }

    /// Value of one `Set-Cookie` cookie by name (first match).
    pub fn set_cookie_value(&self, cookie_name: &str) -> Option<String> {
        for header in self.header_all("set-cookie") {
            for (name, value) in parse_cookie_header(header) {
                if name == cookie_name && !value.is_empty() {
                    return Some(value);
                }
            }
        }
        None
    }

    /// `Retry-After` parsed as a delay in seconds (the only form the cloud uses).
    pub fn retry_after(&self) -> Option<Duration> {
        let raw = self.header("retry-after")?.trim();
        raw.parse::<u64>().ok().map(Duration::from_secs)
    }
}

/// Parses the `name=value` pairs of one `Set-Cookie` (or `Cookie`) header value.
///
/// Only the leading pair of a `Set-Cookie` line is a cookie; the rest are attributes.
/// For a `Cookie` header every `;`-separated pair is a cookie, so callers that read a
/// request cookie use [`parse_cookie_pairs`] instead.
pub fn parse_cookie_header(header: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for segment in header.split(';') {
        let segment = segment.trim();
        if let Some((name, value)) = segment.split_once('=') {
            pairs.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    pairs
}

/// Parses every `name=value` pair of a request `Cookie` header.
pub fn parse_cookie_pairs(header: &str) -> Vec<(String, String)> {
    header
        .split(';')
        .filter_map(|segment| {
            let segment = segment.trim();
            let (name, value) = segment.split_once('=')?;
            Some((name.trim().to_string(), value.trim().to_string()))
        })
        .collect()
}

/// A minimal cookie jar for the SSO redirect chain.
///
/// Upstream uses Python's `http.cookiejar` and then scrapes the `serviceToken` cookie out
/// of it (`micloud.py:197-199`, `:283-286`). Xiaomi's SSO sets cookies on the
/// `location` response, so the client needs to keep them across two requests. Only
/// name/value pairs are kept: no domains, no paths, no expiry — the jar never leaves the
/// login session and is never serialized.
#[derive(Debug, Default, Clone)]
pub struct CookieJar {
    cookies: BTreeMap<String, String>,
}

impl CookieJar {
    /// Empty jar.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores the first `name=value` of every `Set-Cookie` header in `response`.
    ///
    /// Later responses overwrite earlier values for the same name, like a browser.
    pub fn store_from(&mut self, response: &HttpResponse) {
        for header in response.header_all("set-cookie") {
            if let Some((name, value)) = parse_cookie_header(header).into_iter().next()
                && !name.is_empty()
                && !value.is_empty()
            {
                self.cookies.insert(name, value);
            }
        }
    }

    /// Reads one cookie value.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.cookies.get(name).map(String::as_str)
    }

    /// Renders a `Cookie` header value in insertion order.
    pub fn to_header_value(&self) -> String {
        self.cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// Whether the jar is empty.
    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }
}

/// Why a transport call failed. Maps 1:1 onto [`CloudError`] classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportErrorKind {
    /// DNS, connect, reset or a malformed exchange without a TLS verdict.
    Network,
    /// A deadline elapsed.
    Timeout,
    /// TLS handshake or certificate validation failed.
    Tls,
}

/// A transport failure with a bounded, secret-free detail string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError {
    /// Coarse reason.
    pub kind: TransportErrorKind,
    /// Sanitized diagnostic; carries no URL and no secret.
    pub detail: String,
}

impl TransportError {
    /// Builds a transport error.
    pub fn new(kind: TransportErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    /// Converts to the cloud error surface.
    pub fn into_cloud_error(self) -> CloudError {
        let class = match self.kind {
            TransportErrorKind::Network => crate::error::ErrorClass::Network,
            TransportErrorKind::Timeout => crate::error::ErrorClass::Timeout,
            TransportErrorKind::Tls => crate::error::ErrorClass::Tls,
        };
        CloudError::Transport {
            class,
            detail: sanitize_transport_detail(&self.detail),
        }
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.detail)
    }
}

impl std::error::Error for TransportError {}

/// Bounds a diagnostic string and strips anything URL-shaped.
///
/// Transport errors can embed the request URL. Our cloud URLs carry no credentials, but
/// they do carry the account's region and path; the policy is "no URL in any log line",
/// so the fragment up to the first whitespace-delimited `http` token is removed.
pub fn sanitize_transport_detail(detail: &str) -> String {
    let mut cleaned = String::with_capacity(detail.len().min(200));
    for token in detail.split_whitespace() {
        // Drop any token that carries a URL, including parenthesized forms such as
        // `url (https://host/path?query)`.
        if token.contains("http://") || token.contains("https://") {
            continue;
        }
        if !cleaned.is_empty() {
            cleaned.push(' ');
        }
        cleaned.push_str(token);
        if cleaned.len() > 200 {
            break;
        }
    }
    if cleaned.is_empty() {
        cleaned.push_str("transport error");
    }
    // Bound on a character boundary as well: a transport message can contain a non-ASCII
    // path, and panicking inside a log sanitizer would abort the process (C06-R05 class).
    let end = truncate_on_char_boundary(&cleaned, 200).len();
    cleaned.truncate(end);
    cleaned
}

/// The HTTP seam.
///
/// Implementations must be `Send + Sync` (shared across refresh tasks) and must not
/// retry: retry policy lives in [`crate::client`] so it is observable and testable.
#[async_trait]
pub trait HttpTransport: Send + Sync + fmt::Debug {
    /// Executes one request, mapping transport failures onto [`TransportError`].
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, TransportError>;
}

/// Timeouts applied to every request (connect and overall).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// TCP/TLS connect deadline.
    pub connect: Duration,
    /// Overall request deadline (upstream used 15 s, `micloud.py:149`, `:340`).
    pub request: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            request: Duration::from_secs(15),
        }
    }
}

/// Bounded retry policy for the retryable error classes only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Total attempts including the first one (must be ≥ 1).
    pub max_attempts: u32,
    /// Base delay for exponential backoff.
    pub base_delay: Duration,
    /// Cap for the backoff delay (also caps a server `Retry-After`).
    pub max_delay: Duration,
    /// Whether to add up to +25 % random jitter to each delay.
    pub jitter: bool,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(10),
            jitter: true,
        }
    }
}

impl RetryPolicy {
    /// Policy with retries effectively disabled (one attempt), for tests that must not
    /// wait or for callers that prefer to drive retries themselves.
    pub fn single_attempt() -> Self {
        Self {
            max_attempts: 1,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            jitter: false,
        }
    }

    /// Delay before `attempt` (1-based) for a plain retryable failure.
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let exponent = attempt.saturating_sub(1).min(10);
        let multiplier = 1u32 << exponent;
        let base = self.base_delay.saturating_mul(multiplier);
        let capped = base.min(self.max_delay);
        if self.jitter {
            apply_jitter(capped)
        } else {
            capped
        }
    }

    /// Delay before `attempt` honouring a server `Retry-After`, capped at `max_delay`.
    pub fn delay_with_retry_after(&self, attempt: u32, retry_after: Option<Duration>) -> Duration {
        match retry_after {
            Some(after) => after.min(self.max_delay),
            None => self.delay_for_attempt(attempt),
        }
    }
}

/// Adds up to +25 % jitter, drawn from the OS CSPRNG.
///
/// Falls back to the unjittered delay if the CSPRNG fails: a jitter failure must not turn
/// into a retry failure.
fn apply_jitter(delay: Duration) -> Duration {
    let quarter_ms = (delay.as_millis() as u64 / 4).max(1);
    let random = camdeck_security::secret::random_bytes(8).ok();
    let extra = random
        .map(|bytes| {
            let mut value = [0u8; 8];
            value.copy_from_slice(bytes.as_slice());
            u64::from_be_bytes(value) % quarter_ms
        })
        .unwrap_or(0);
    delay.saturating_add(Duration::from_millis(extra))
}

/// Which endpoints the client talks to. Constructed, never toggled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointSet {
    mode: EndpointMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EndpointMode {
    /// Pinned production hosts.
    Production,
    /// One loopback test origin that impersonates every host.
    Loopback { base: String },
}

impl Default for EndpointSet {
    fn default() -> Self {
        Self::production()
    }
}

impl EndpointSet {
    /// Production endpoints: the region table in [`crate::region`] plus global SSO hosts.
    pub fn production() -> Self {
        Self {
            mode: EndpointMode::Production,
        }
    }

    /// Test endpoints: every host is `base` (a `http://127.0.0.1:<port>` origin).
    ///
    /// Returns [`CloudError::NotConfigured`] for anything that is not a loopback
    /// `http`/`https` origin, so a test-mode client can never be pointed at the internet.
    pub fn loopback_test(base: impl Into<String>) -> Result<Self, CloudError> {
        let base = base.into();
        let parsed = url::Url::parse(&base)
            .map_err(|_| CloudError::NotConfigured("test endpoint base is not a URL"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(CloudError::NotConfigured(
                "test endpoint base must be http(s)",
            ));
        }
        let host = parsed
            .host_str()
            .ok_or(CloudError::NotConfigured("test endpoint base has no host"))?;
        if !is_loopback_host(host) {
            return Err(CloudError::NotConfigured(
                "test endpoints must be a loopback origin",
            ));
        }
        if parsed.path() != "/" && !parsed.path().is_empty() {
            return Err(CloudError::NotConfigured(
                "test endpoint base must not have a path",
            ));
        }
        Ok(Self {
            mode: EndpointMode::Loopback {
                base: base.trim_end_matches('/').to_string(),
            },
        })
    }

    /// Whether this set is the loopback test double (diagnostics only).
    pub fn is_test(&self) -> bool {
        matches!(self.mode, EndpointMode::Loopback { .. })
    }

    /// Absolute URL for a signed `POST` API path in `region`.
    ///
    /// The signature is computed over `path` only; `api_base` contributes the `/app`
    /// prefix and the host (`micloud.py:311-312`).
    pub fn api_url(&self, region: Region, path: &str) -> String {
        let path = normalize_path(path);
        match &self.mode {
            EndpointMode::Production => format!("{}{path}", region.hosts().api_base),
            EndpointMode::Loopback { base } => {
                format!("{base}/{}/app{path}", region.code())
            }
        }
    }

    /// Absolute URL for a signed `GET` SmartCamera business path (`micloud.py:462-480`).
    pub fn smartcamera_business_url(&self, region: Region, path: &str) -> String {
        let path = normalize_path(path);
        match &self.mode {
            EndpointMode::Production => {
                format!("{}{path}", region.hosts().smartcamera_business)
            }
            EndpointMode::Loopback { base } => {
                format!("{base}/{}/business{path}", region.code())
            }
        }
    }

    /// Absolute URL for a SmartCamera processor path (`engine_patch` `events.go` C12).
    pub fn smartcamera_processor_url(&self, region: Region, path: &str) -> String {
        let path = normalize_path(path);
        match &self.mode {
            EndpointMode::Production => {
                format!("{}{path}", region.hosts().smartcamera_processor)
            }
            EndpointMode::Loopback { base } => {
                format!("{base}/{}/processor{path}", region.code())
            }
        }
    }

    /// Base URL for the global SSO endpoints (no trailing slash).
    pub fn sso_base(&self) -> String {
        match &self.mode {
            EndpointMode::Production => format!("https://{}", region::SSO_HOST),
            EndpointMode::Loopback { base } => format!("{base}/sso"),
        }
    }

    /// `GET .../longPolling/loginUrl` (C1, `micloud.py:141`).
    pub fn qr_start_url(&self) -> String {
        format!("{}/longPolling/loginUrl", self.sso_base())
    }

    /// `GET .../pass/serviceLogin` used to refresh the service token (C4,
    /// `micloud.py:266`).
    pub fn service_login_url(&self) -> String {
        format!("{}/pass/serviceLogin", self.sso_base())
    }

    /// `POST .../pass/serviceLoginAuth2`, the password-login step.
    ///
    /// The request/response shape is ported from the SSO contract documented in the C06
    /// brief and the engine's `apiAuth` hunk; it is exercised against the mock only and
    /// is **not** verified against a live account (see `docs/adr/0005-micloud-port.md`).
    pub fn service_login_auth2_url(&self) -> String {
        format!("{}/pass/serviceLoginAuth2", self.sso_base())
    }

    /// Validates a URL that a cloud response asked us to follow.
    ///
    /// Production: [`crate::region::is_allowed_sso_url`] (HTTPS, 443, no userinfo,
    /// allowlisted host). Test: loopback `http`/`https` only.
    pub fn validate_server_url(&self, url: &str) -> Result<(), CloudError> {
        match &self.mode {
            EndpointMode::Production => {
                if region::is_allowed_sso_url(url) {
                    Ok(())
                } else {
                    Err(CloudError::Protocol(
                        "SSO returned a URL outside the cloud allowlist".into(),
                    ))
                }
            }
            EndpointMode::Loopback { .. } => {
                let parsed = url::Url::parse(url)
                    .map_err(|_| CloudError::Protocol("SSO returned a malformed URL".into()))?;
                let loopback = matches!(parsed.scheme(), "http" | "https")
                    && parsed.host_str().is_some_and(is_loopback_host);
                if loopback {
                    Ok(())
                } else {
                    Err(CloudError::Protocol(
                        "SSO returned a non-loopback URL in test mode".into(),
                    ))
                }
            }
        }
    }
}

fn normalize_path(path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

/// Whether `host` is a literal loopback address (no DNS names, no suffixes).
pub fn is_loopback_host(host: &str) -> bool {
    host == "127.0.0.1"
        || host == "::1"
        || host == "[::1]"
        || host
            .parse::<std::net::Ipv4Addr>()
            .map(|address| address.is_loopback())
            .unwrap_or(false)
}

/// Production transport: reqwest + rustls with the platform trust store.
///
/// Deliberately configured with:
/// - TLS verification **on** (the default; the crate exposes no way to turn it off),
/// - no automatic redirects (the SSO chain is followed explicitly so `Set-Cookie` on
///   intermediate hops is captured and every hop is allowlist-checked),
/// - no decompression features (upstream sends `Accept-Encoding: identity`,
///   `micloud.py:328`), so the wire body is exactly the RC4 ciphertext,
/// - no system proxy (reqwest's `system-proxy` feature is off): ambient proxy settings
///   must not silently re-route cloud traffic.
#[cfg(feature = "net-reqwest")]
pub struct ReqwestTransport {
    client: reqwest::Client,
}

#[cfg(feature = "net-reqwest")]
impl fmt::Debug for ReqwestTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ReqwestTransport(rustls-platform-verifier, redirects=manual)")
    }
}

#[cfg(feature = "net-reqwest")]
impl ReqwestTransport {
    /// Builds the client with the given timeouts.
    pub fn new(timeouts: Timeouts) -> Result<Self, CloudError> {
        let client = reqwest::Client::builder()
            .connect_timeout(timeouts.connect)
            .timeout(timeouts.request)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                CloudError::Protocol(format!(
                    "could not build the HTTP client: {}",
                    sanitize_transport_detail(&error.to_string())
                ))
            })?;
        Ok(Self { client })
    }
}

#[cfg(feature = "net-reqwest")]
#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let method = match request.method {
            HttpMethod::Post => reqwest::Method::POST,
            HttpMethod::Get => reqwest::Method::GET,
        };
        let mut builder = self
            .client
            .request(method, &request.url)
            .body(request.body.clone());
        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let response = builder.send().await.map_err(classify_reqwest_error)?;
        let status = response.status().as_u16();
        let mut headers = Vec::with_capacity(response.headers().len());
        for (name, value) in response.headers() {
            if let Ok(text) = value.to_str() {
                headers.push((name.as_str().to_ascii_lowercase(), text.to_string()));
            }
        }
        let body = response
            .bytes()
            .await
            .map_err(classify_reqwest_error)?
            .to_vec();
        Ok(HttpResponse::new(status, headers, body))
    }
}

/// Maps a reqwest failure onto the transport error surface.
///
/// TLS detection walks the error source chain: `rustls` appears there as a distinct type
/// (its display text alone is not stable), and hyper-rustls also propagates rustls
/// messages as I/O errors, so both the type name and a small set of stable phrases are
/// checked. A TLS failure is terminal, so a wrong verdict here only changes the class
/// reported to the user, never a retry decision (TLS is non-retryable either way, and
/// `Network` is retryable — which is why the heuristic prefers `Tls` when in doubt).
#[cfg(feature = "net-reqwest")]
fn classify_reqwest_error(error: reqwest::Error) -> TransportError {
    let mut chain_types = String::new();
    let mut chain_text = String::new();
    let mut source = std::error::Error::source(&error);
    while let Some(current) = source {
        chain_types.push_str(std::any::type_name_of_val(current));
        chain_types.push('|');
        chain_text.push_str(&current.to_string());
        chain_text.push('|');
        source = current.source();
    }
    let types = chain_types.to_ascii_lowercase();
    let text = chain_text.to_ascii_lowercase();
    let looks_like_tls = types.contains("rustls")
        || types.contains("native_tls")
        || types.contains("tls")
        || text.contains("certificate")
        || text.contains("invalid peer certificate")
        || text.contains("handshake")
        || text.contains("corrupt message")
        || text.contains("unknown issuer");

    let detail = sanitize_transport_detail(&error.to_string());
    if error.is_timeout() {
        TransportError::new(TransportErrorKind::Timeout, detail)
    } else if looks_like_tls {
        TransportError::new(TransportErrorKind::Tls, detail)
    } else {
        TransportError::new(TransportErrorKind::Network, detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_urls_are_region_specific() {
        let endpoints = EndpointSet::production();
        assert_eq!(
            endpoints.api_url(Region::Cn, "/v2/home/device_list_page"),
            "https://api.io.mi.com/app/v2/home/device_list_page"
        );
        assert_eq!(
            endpoints.api_url(Region::De, "home/rpc/123"),
            "https://de.api.io.mi.com/app/home/rpc/123"
        );
        assert_eq!(
            endpoints.smartcamera_business_url(Region::Us, "/common/app/m3u8"),
            "https://us.business.smartcamera.api.io.mi.com/common/app/m3u8"
        );
        assert_eq!(
            endpoints.sso_base(),
            "https://account.xiaomi.com".to_string()
        );
        assert_eq!(
            endpoints.qr_start_url(),
            "https://account.xiaomi.com/longPolling/loginUrl"
        );
        assert_eq!(
            endpoints.service_login_url(),
            "https://account.xiaomi.com/pass/serviceLogin"
        );
    }

    #[test]
    fn loopback_test_endpoints_stay_on_loopback() {
        let endpoints = EndpointSet::loopback_test("http://127.0.0.1:8080").expect("test set");
        assert!(endpoints.is_test());
        assert_eq!(
            endpoints.api_url(Region::Cn, "/v2/home/device_list_page"),
            "http://127.0.0.1:8080/cn/app/v2/home/device_list_page"
        );
        assert_eq!(
            endpoints.sso_base(),
            "http://127.0.0.1:8080/sso".to_string()
        );
        assert!(EndpointSet::loopback_test("http://10.0.0.1:8080").is_err());
        assert!(EndpointSet::loopback_test("http://evil.test").is_err());
        assert!(EndpointSet::loopback_test("ftp://127.0.0.1").is_err());
        assert!(EndpointSet::loopback_test("http://127.0.0.1:8080/sub").is_err());
    }

    #[test]
    fn server_url_policy_depends_on_mode() {
        let production = EndpointSet::production();
        assert!(
            production
                .validate_server_url("https://account.xiaomi.com/pass/x")
                .is_ok()
        );
        assert!(
            production
                .validate_server_url("http://account.xiaomi.com/pass/x")
                .is_err()
        );
        assert!(
            production
                .validate_server_url("https://192.168.1.10/pass/x")
                .is_err()
        );

        let test = EndpointSet::loopback_test("http://127.0.0.1:9000").expect("test set");
        assert!(
            test.validate_server_url("http://127.0.0.1:9000/sso/lp")
                .is_ok()
        );
        assert!(
            test.validate_server_url("https://127.0.0.1:9000/sso/lp")
                .is_ok()
        );
        assert!(
            test.validate_server_url("https://account.xiaomi.com/x")
                .is_err()
        );
        assert!(test.validate_server_url("not a url").is_err());
    }

    #[test]
    fn cookie_jar_keeps_last_value_and_renders_header() {
        let mut jar = CookieJar::new();
        let response = HttpResponse::new(
            200,
            vec![
                (
                    "set-cookie".into(),
                    "serviceToken=abc; Path=/; HttpOnly".into(),
                ),
                ("set-cookie".into(), "cUserId=42; Domain=.xiaomi.com".into()),
            ],
            Vec::new(),
        );
        jar.store_from(&response);
        assert_eq!(jar.get("serviceToken"), Some("abc"));
        assert_eq!(jar.get("cUserId"), Some("42"));
        let header = jar.to_header_value();
        assert!(header.contains("cUserId=42"), "{header}");
        assert!(header.contains("serviceToken=abc"), "{header}");

        let replacement = HttpResponse::new(
            200,
            vec![("set-cookie".into(), "serviceToken=def".into())],
            Vec::new(),
        );
        jar.store_from(&replacement);
        assert_eq!(jar.get("serviceToken"), Some("def"));
        assert_eq!(
            HttpResponse::new(
                200,
                vec![("set-cookie".into(), "serviceToken=; Max-Age=0".into())],
                Vec::new()
            )
            .set_cookie_value("serviceToken"),
            None,
            "empty cookie values are ignored, so a cleared cookie never becomes a token"
        );
    }

    #[test]
    fn retry_policy_backs_off_and_caps() {
        let policy = RetryPolicy {
            max_attempts: 4,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_millis(250),
            jitter: false,
        };
        assert_eq!(policy.delay_for_attempt(1), Duration::from_millis(100));
        assert_eq!(policy.delay_for_attempt(2), Duration::from_millis(200));
        assert_eq!(policy.delay_for_attempt(3), Duration::from_millis(250));
        assert_eq!(
            policy.delay_with_retry_after(1, Some(Duration::from_secs(5))),
            Duration::from_millis(250),
            "Retry-After is capped by max_delay"
        );
        assert_eq!(
            policy.delay_with_retry_after(2, Some(Duration::from_millis(50))),
            Duration::from_millis(50)
        );
        let jittered = RetryPolicy {
            jitter: true,
            ..policy
        };
        let delay = jittered.delay_for_attempt(1);
        assert!(delay >= Duration::from_millis(100));
        assert!(delay <= Duration::from_millis(125));
    }

    #[test]
    fn transport_detail_sanitization_strips_urls() {
        let detail = "error sending request for url (https://api.io.mi.com/app/x?data=secret): connection reset";
        let cleaned = sanitize_transport_detail(detail);
        assert!(!cleaned.contains("https://"), "{cleaned}");
        assert!(!cleaned.contains("secret"), "{cleaned}");
        assert!(cleaned.contains("connection reset"), "{cleaned}");
        assert_eq!(sanitize_transport_detail(""), "transport error");
        let long = "x".repeat(500);
        assert!(sanitize_transport_detail(&long).len() <= 200);

        // C06-R05 class: a multi-byte transport message must be bounded without panicking.
        let unicode = "你".repeat(500);
        let cleaned = sanitize_transport_detail(&unicode);
        assert!(cleaned.len() <= 200, "{}", cleaned.len());
        assert!(cleaned.chars().all(|character| character == '你'));
        let mixed = sanitize_transport_detail(&format!("错误 {}", "你".repeat(300)));
        assert!(mixed.len() <= 200, "{}", mixed.len());
    }

    #[test]
    fn transport_error_maps_to_classes() {
        assert_eq!(
            TransportError::new(TransportErrorKind::Tls, "bad cert")
                .into_cloud_error()
                .class(),
            crate::error::ErrorClass::Tls
        );
        assert_eq!(
            TransportError::new(TransportErrorKind::Timeout, "slow")
                .into_cloud_error()
                .class(),
            crate::error::ErrorClass::Timeout
        );
        assert_eq!(
            TransportError::new(TransportErrorKind::Network, "reset")
                .into_cloud_error()
                .class(),
            crate::error::ErrorClass::Network
        );
    }

    #[test]
    fn response_helpers_expose_status_and_retry_after() {
        let response = HttpResponse::new(429, vec![("retry-after".into(), "7".into())], Vec::new());
        assert_eq!(response.retry_after(), Some(Duration::from_secs(7)));
        assert_eq!(
            HttpResponse::new(429, Vec::new(), Vec::new()).retry_after(),
            None
        );
        assert!(
            parse_cookie_pairs("a=1; b=2")
                .iter()
                .any(|(name, value)| name == "b" && value == "2")
        );
    }

    #[test]
    fn truncate_on_char_boundary_never_splits_a_character() {
        // 3-byte characters: 160 is not a boundary (53 * 3 = 159, 54 * 3 = 162).
        let text = "你".repeat(60);
        let truncated = truncate_on_char_boundary(&text, 160);
        assert_eq!(truncated.len(), 159, "walks back to the previous boundary");
        assert_eq!(truncated, "你".repeat(53));
        assert!(truncate_on_char_boundary(&text, usize::MAX) == text);
        assert_eq!(truncate_on_char_boundary("abc", 3), "abc");
        assert_eq!(truncate_on_char_boundary("abc", 0), "");
    }

    #[test]
    fn request_debug_handles_multibyte_urls_without_panicking() {
        // C06-R05: `String::truncate` used to panic on a >160-byte multi-byte URL.
        let request = HttpRequest::new(
            HttpMethod::Get,
            format!(
                "https://api.io.mi.com/app/home/rpc/{}?data=secret-token",
                "你".repeat(200)
            ),
        )
        .with_header("cookie", "serviceToken=secret-token");
        let debug = format!("{request:?}");
        assert!(debug.contains('…'), "the cut must be marked: {debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(!debug.contains("secret-token"), "{debug}");
        assert!(
            !debug.contains("data=secret-token"),
            "query values are dropped: {debug}"
        );
        assert!(
            debug.contains("?<redacted>"),
            "the query is marked: {debug}"
        );
        // The cut is on a character boundary, so the debug string is valid UTF-8 and short.
        assert!(debug.len() < 400, "debug output must stay bounded: {debug}");

        // At the boundary with a multi-byte character queued next.
        let exact = format!("https://x/{}你", "a".repeat(159));
        let _ = format!("{:?}", HttpRequest::new(HttpMethod::Get, exact));
        // A short multi-byte URL is not truncated at all.
        let short = HttpRequest::new(HttpMethod::Get, "https://api.io.mi.com/app/摄像头");
        assert!(format!("{short:?}").contains("摄像头"));
    }
}
