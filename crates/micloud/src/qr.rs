//! QR login state machine (`micloud.py:104-240`).
//!
//! Upstream runs the flow on a daemon thread: `start()` creates the QR session, then a
//! poll loop long-polls the `lp` URL for up to 240 s. The Rust port keeps the same state
//! machine but makes it explicit and cancellable: [`QrLoginSession::start`] performs the
//! create step, [`QrLoginSession::poll_once`] performs exactly one long-poll, and
//! [`QrLoginSession::wait_for_result`] loops until success, expiry, cancellation or the
//! caller's deadline. No thread is spawned, so dropping the future stops the flow.
//!
//! | Step | Upstream | Here |
//! |---|---|---|
//! | create session | `micloud.py:121-164` | [`QrLoginSession::start`] |
//! | long-poll (`65 s` timeout) | `micloud.py:169-178` | [`QrLoginSession::poll_once`] |
//! | transient codes `70016/70022/87001` | `micloud.py:208-211` | [`crate::sso::QR_TRANSIENT_CODES`] |
//! | `desc` contains `timeout` → keep waiting | `micloud.py:213-214` | [`is_transient_description`] |
//! | success: `userId/passToken/ssecurity`, follow `location`, read `serviceToken` cookie | `micloud.py:181-205` | `QrLoginSession::complete` |
//! | 240 s deadline → `expired` | `micloud.py:170`, `:229-230` | [`QrLoginSession::wait_for_result`] |
//!
//! The session id and `deviceId` are random, exactly like upstream (`micloud.py:108-119`);
//! neither is a credential, so they are exposed in [`QrSessionInfo`] for UI correlation.

use crate::diagnostics::{
    LoginDiagnostics, NoLoginDiagnostics, PayloadShape, format_login_failure_line,
};
use crate::error::CloudError;
use crate::http::CookieJar;
use crate::signing::quote_plus;
use crate::sso::{SsoContext, SsoJson, is_transient_qr_code};
use crate::token::Credentials;
use camdeck_security::SecretBytes;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// Default lifetime of one QR login session (`micloud.py:170`: `time.time() + 240`).
pub const QR_SESSION_LIFETIME: Duration = Duration::from_secs(240);

/// Default long-poll timeout for one `lp` request (`micloud.py:177`: `timeout=65`).
pub const QR_POLL_TIMEOUT: Duration = Duration::from_secs(65);

/// Delay between two long-polls when the server reports "still waiting".
///
/// Upstream sleeps 1 s (`micloud.py:210`); 2 s is used after a transport error
/// (`micloud.py:221`).
pub const QR_POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Backoff after a transport error during long-polling (`micloud.py:221`).
pub const QR_POLL_ERROR_BACKOFF: Duration = Duration::from_secs(2);

/// Observable status of a QR session (`micloud.py:109`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QrStatus {
    /// Created, not started.
    Init,
    /// Waiting for the user to scan/confirm.
    Waiting,
    /// Login completed; credentials are available once.
    Success,
    /// The 240 s deadline elapsed.
    Expired,
    /// The server rejected the session or the flow failed.
    Error,
}

/// Public projection of a QR session, safe to hand to the UI.
///
/// Mirrors `to_dict()` (`micloud.py:232-240`): it exposes the session id, status, error
/// text, QR/login URLs and the account id once known — never a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrSessionInfo {
    /// Random session id (`md5(os.urandom(16))[:12]` upstream, CSPRNG hex here).
    pub id: String,
    /// Current status.
    pub status: QrStatus,
    /// Error text when `status == Error` (already bounded and token-free).
    pub error: Option<String>,
    /// QR image URL returned by the SSO server (validated before display/use).
    pub qr_url: Option<String>,
    /// Login URL returned by the SSO server.
    pub login_url: Option<String>,
    /// Account id once the login completed.
    pub user_id: Option<String>,
}

/// Result of the create step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrStart {
    /// Session id for polling.
    pub id: String,
    /// QR image URL to render.
    pub qr_url: String,
    /// Login URL returned by the server (informational).
    pub login_url: String,
}

/// Result of one poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrPollOutcome {
    /// Still waiting (or a transient transport error occurred; see the session info).
    Waiting,
    /// Login completed; call [`QrLoginSession::take_credentials`].
    Success,
    /// The session expired upstream or was cancelled locally.
    Expired,
}

/// Where one login field was extracted from, in the documented precedence order.
///
/// The C16c repair makes the confirm step tolerant: the live Xiaomi confirm response does
/// not guarantee that every credential field arrives at the top level of the JSON body
/// (the owner's live scan showed `not_configured`, i.e. an empty `ssecurity`). The order
/// below is fixed and observable so a diagnostic can record which source won:
///
/// | Field | Precedence |
/// |---|---|
/// | `ssecurity` | body → `location` query → cookie jar |
/// | `passToken` | body → cookie jar |
/// | `userId` | body `userId` → cookie `userId` (**never** `cUserId`, see below) |
/// | `serviceToken` | cookie jar (after following `location`) → body |
///
/// Upstream reads these with `str()` (`micloud.py:262-264`), so a JSON **number** counts as a
/// value; `SsoJson::scalar_field` reproduces that (C16e repair R1). `cUserId` is a different
/// identifier and is never accepted as the authentication identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PayloadSource {
    /// A top-level field of the JSON body.
    Body,
    /// A query parameter of the `location` URL returned by the confirm payload.
    LocationQuery,
    /// A cookie set on the long-poll response or on the followed `location` hop.
    Cookie,
}

impl PayloadSource {
    /// Stable lowercase identifier for diagnostics and tests.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Body => "body",
            Self::LocationQuery => "location_query",
            Self::Cookie => "cookie",
        }
    }
}

/// One extracted login value: the value stays inside a zeroizing [`Secret`] and only the
/// source it came from is recorded alongside it.
struct ExtractedField {
    value: SecretBytes,
    source: PayloadSource,
}

/// Result of the tolerant confirm-payload extraction (C16c).
///
/// Every value is held as a [`Secret`] (zeroized on drop, `<redacted>` in `Debug`); this
/// type never copies a token into a plain `String`.
pub struct LoginPayload {
    user_id: Option<ExtractedField>,
    pass_token: Option<ExtractedField>,
    ssecurity: Option<ExtractedField>,
    service_token: Option<ExtractedField>,
    shape: PayloadShape,
}

impl fmt::Debug for LoginPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginPayload")
            .field("user_id", &self.user_id.as_ref().map(|field| field.source))
            .field(
                "pass_token",
                &self.pass_token.as_ref().map(|field| field.source),
            )
            .field(
                "ssecurity",
                &self.ssecurity.as_ref().map(|field| field.source),
            )
            .field(
                "service_token",
                &self.service_token.as_ref().map(|field| field.source),
            )
            .finish()
    }
}

impl LoginPayload {
    /// Extracts every field using the documented precedence.
    ///
    /// `location` is the raw `location` field from the body (empty when absent) and `shape`
    /// is the redacted report already built for this payload. Values are wrapped into
    /// [`Secret`] immediately; a value that cannot be stored (over 32 KiB) fails closed as
    /// [`CloudError::Protocol`] instead of being truncated.
    pub fn extract(
        json: &SsoJson,
        location: &str,
        jar: &CookieJar,
        shape: PayloadShape,
    ) -> Result<Self, CloudError> {
        let query = location_query(location);
        // C16e repair R1: `scalar_field`, not `str_field`. Upstream reads these with `str()`
        // (`micloud.py:262-264`), which coerces a JSON **number** to its decimal text; `as_str()`
        // silently dropped it. A dropped `userId` used to fall through to `cUserId` (a different
        // identifier) and make the refresh fail with an un-diagnosable `70016`.
        let body = |key: &str| json.scalar_field(key);
        // Location-query values are already text: a URL query parameter has no JSON type, so
        // there is nothing to coerce there.
        let query_text = |name: &str| query_get(&query, name).map(str::to_string);

        let ssecurity = first_field(
            "ssecurity",
            [
                (body("ssecurity"), PayloadSource::Body),
                (query_text("ssecurity"), PayloadSource::LocationQuery),
                (
                    jar.get("ssecurity").map(str::to_string),
                    PayloadSource::Cookie,
                ),
            ],
        )?;
        let pass_token = first_field(
            "passToken",
            [
                (body("passToken"), PayloadSource::Body),
                (
                    jar.get("passToken").map(str::to_string),
                    PayloadSource::Cookie,
                ),
            ],
        )?;
        // # The authentication identity is `userId` and nothing else
        //
        // Upstream reads `str(data.get("userId", ""))` and never consults `cUserId`
        // (`micloud.py:262`). `cUserId` is a *different* identifier, so using it as the account
        // id makes the refresh send `userId=<cUserId>`, which SSO refuses with `70016` — and,
        // because the substitution is silent, the failure looks like "the token is stale".
        //
        // C16c had `body("cUserId")`/`jar.get("cUserId")` in this precedence chain. They are
        // removed deliberately (C16e repair R1): a payload that carries only `cUserId` now
        // reports `missing=userId` with `body_keys=[…cUserId…]` in the redacted diagnostics, so
        // the next scan says exactly what was wrong instead of bouncing the user to login.
        let user_id = first_field(
            "userId",
            [
                (body("userId"), PayloadSource::Body),
                (jar.get("userId").map(str::to_string), PayloadSource::Cookie),
            ],
        )?;
        let service_token = first_field(
            "serviceToken",
            [
                (
                    jar.get("serviceToken").map(str::to_string),
                    PayloadSource::Cookie,
                ),
                (body("serviceToken"), PayloadSource::Body),
            ],
        )?;
        Ok(Self {
            user_id,
            pass_token,
            ssecurity,
            service_token,
            shape,
        })
    }

    /// Required fields that are absent, as fixed protocol names (never values).
    ///
    /// All four are required: a login missing any of them would install a session that can
    /// neither sign cloud requests (`ssecurity`/`serviceToken`) nor drive the engine's
    /// `xiaomi:` source (`passToken`), so it is reported as an incomplete payload instead.
    pub fn missing_required(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.user_id.is_none() {
            missing.push("userId");
        }
        if self.pass_token.is_none() {
            missing.push("passToken");
        }
        if self.ssecurity.is_none() {
            missing.push("ssecurity");
        }
        if self.service_token.is_none() {
            missing.push("serviceToken");
        }
        missing
    }

    /// Redacted, names-only shape report of the payload.
    pub fn shape(&self) -> &PayloadShape {
        &self.shape
    }

    /// Source the `userId` value came from (tests/diagnostics only).
    pub fn user_id_source(&self) -> Option<PayloadSource> {
        self.user_id.as_ref().map(|field| field.source)
    }

    /// Which exact field supplied the authentication identity, as a stable name (C16e R1).
    ///
    /// One of `body-userId` / `cookie-userId` (the only accepted identities), or
    /// `location-query-userId` should that candidate ever be added. This is the value the
    /// install-refresh diagnostics line records, so the next live scan says where the identity
    /// that `serviceLogin` received came from — names only, never the id itself.
    pub fn identity_source(&self) -> Option<&'static str> {
        let field = self.user_id.as_ref()?;
        Some(match field.source {
            PayloadSource::Body => "body-userId",
            PayloadSource::Cookie => "cookie-userId",
            PayloadSource::LocationQuery => "location-query-userId",
        })
    }

    /// Source the `passToken` value came from (tests/diagnostics only).
    pub fn pass_token_source(&self) -> Option<PayloadSource> {
        self.pass_token.as_ref().map(|field| field.source)
    }

    /// Source the `ssecurity` value came from (tests/diagnostics only).
    pub fn ssecurity_source(&self) -> Option<PayloadSource> {
        self.ssecurity.as_ref().map(|field| field.source)
    }

    /// Source the `serviceToken` value came from (tests/diagnostics only).
    pub fn service_token_source(&self) -> Option<PayloadSource> {
        self.service_token.as_ref().map(|field| field.source)
    }

    /// Moves the extracted secrets into a [`Credentials`] set.
    ///
    /// The token buffers move into the [`Credentials`] set (no extra plaintext copy); only
    /// the account id becomes an ordinary `String`, as the existing token model requires.
    fn into_credentials(self, now_ms: i64) -> Result<Credentials, CloudError> {
        let Some(user_id) = self.user_id else {
            return Err(CloudError::Protocol(
                "incomplete QR login payload: missing userId".into(),
            ));
        };
        let Some(ssecurity) = self.ssecurity else {
            return Err(CloudError::Protocol(
                "incomplete QR login payload: missing ssecurity".into(),
            ));
        };
        Credentials::from_login_secrets(
            user_id.value,
            self.pass_token.map(|field| field.value),
            self.service_token.map(|field| field.value),
            ssecurity.value,
            now_ms,
        )
    }
}

/// Parses the query of an SSO `location` URL, keeping only allowlisted parameter names.
fn location_query(location: &str) -> Vec<(&'static str, String)> {
    let Ok(url) = url::Url::parse(location) else {
        return Vec::new();
    };
    let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    crate::diagnostics::LOCATION_PARAM_NAMES
        .iter()
        .copied()
        .filter_map(|name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| (name, value.clone()))
        })
        .collect()
}

/// Reads one allowlisted parameter from a parsed query, treating empty as absent.
fn query_get<'a>(query: &'a [(&'static str, String)], name: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.is_empty())
}

/// Returns the first non-empty candidate, wrapping it into a [`Secret`].
fn first_field<const N: usize>(
    field: &'static str,
    candidates: [(Option<String>, PayloadSource); N],
) -> Result<Option<ExtractedField>, CloudError> {
    for (value, source) in candidates {
        let Some(value) = value.filter(|value| !value.is_empty()) else {
            continue;
        };
        let secret = SecretBytes::from_utf8(&value).map_err(|_| {
            CloudError::Protocol(format!("login payload field {field} is not storable"))
        })?;
        return Ok(Some(ExtractedField {
            value: secret,
            source,
        }));
    }
    Ok(None)
}

/// QR login state machine.
pub struct QrLoginSession {
    sso: SsoContext,
    id: String,
    device_id: String,
    status: QrStatus,
    error: Option<String>,
    qr_url: Option<String>,
    login_url: Option<String>,
    lp_url: Option<String>,
    created_at_ms: i64,
    credentials: Option<Credentials>,
    /// Which field supplied the authentication identity of the completed login (C16e R1).
    identity_source: Option<&'static str>,
    jar: CookieJar,
    cancelled: bool,
    diagnostics: Arc<dyn LoginDiagnostics>,
    failure_detail: Option<String>,
}

impl fmt::Debug for QrLoginSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QrLoginSession")
            .field("id", &self.id)
            .field("status", &self.status)
            .field("has_credentials", &self.credentials.is_some())
            .field("has_failure_detail", &self.failure_detail.is_some())
            .finish_non_exhaustive()
    }
}

impl QrLoginSession {
    /// Creates a session: random `deviceId` (16 chars) and session id, like
    /// `micloud.py:108-119`.
    pub fn new(sso: SsoContext) -> Result<Self, CloudError> {
        let device_bytes = camdeck_security::secret::random_bytes(16)?;
        let device_id: String = device_bytes
            .iter()
            .map(|byte| {
                const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
                char::from(ALPHABET[usize::from(*byte) % ALPHABET.len()])
            })
            .collect();
        let id_bytes = camdeck_security::secret::random_bytes(6)?;
        let id: String = id_bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Self {
            created_at_ms: sso.clock().now_ms(),
            sso,
            id,
            device_id,
            status: QrStatus::Init,
            error: None,
            qr_url: None,
            login_url: None,
            lp_url: None,
            credentials: None,
            identity_source: None,
            jar: CookieJar::new(),
            cancelled: false,
            diagnostics: Arc::new(NoLoginDiagnostics),
            failure_detail: None,
        })
    }

    /// Installs the redacted-diagnostic sink used for confirm failures (C16c).
    ///
    /// The default is [`NoLoginDiagnostics`], so a bare session never writes anywhere: the
    /// desktop shell supplies its bounded `%APPDATA%` file sink, tests supply a capture.
    pub fn with_diagnostics(mut self, diagnostics: Arc<dyn LoginDiagnostics>) -> Self {
        self.diagnostics = diagnostics;
        self
    }

    /// Redacted, names-only shape summary of the last terminal confirm failure.
    ///
    /// `None` before a failure and after a success. Safe to hand to the UI: it holds only
    /// allowlisted field names (see [`crate::diagnostics::PayloadShape`]).
    pub fn failure_detail(&self) -> Option<&str> {
        self.failure_detail.as_deref()
    }

    /// Session id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Current status.
    pub fn status(&self) -> QrStatus {
        self.status
    }

    /// Creation time (Unix ms).
    pub fn created_at_ms(&self) -> i64 {
        self.created_at_ms
    }

    /// Current public projection.
    pub fn info(&self) -> QrSessionInfo {
        QrSessionInfo {
            id: self.id.clone(),
            status: self.status,
            error: self.error.clone(),
            qr_url: self.qr_url.clone(),
            login_url: self.login_url.clone(),
            user_id: self
                .credentials
                .as_ref()
                .map(|credentials| credentials.user_id().to_string()),
        }
    }

    /// Takes the credential produced by a successful login (exactly once).
    pub fn take_credentials(&mut self) -> Option<Credentials> {
        self.credentials.take()
    }

    /// Which field supplied the authentication identity of the completed login (C16e R1).
    ///
    /// Always `Some` once [`Self::take_credentials`] has produced a value, because the identity
    /// is one of the four required fields.
    pub fn identity_source(&self) -> Option<&'static str> {
        self.identity_source
    }

    /// Marks the session cancelled; the next poll/wait returns `Expired`.
    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    /// Whether the session is cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    /// Builds the create URL with the exact upstream parameter set and order
    /// (`micloud.py:122-141`).
    fn start_url(&self) -> String {
        let dc = self.sso.clock().now_ms().to_string();
        let params: [(&str, &str); 14] = [
            ("_group", "DEFAULT"),
            ("_qrsize", "240"),
            ("qs", "?sid=xiaomiio&_json=true"),
            ("bizDeviceType", ""),
            ("callback", "https://sts.api.io.mi.com/sts"),
            ("_hasLogo", "false"),
            ("theme", ""),
            ("sid", "xiaomiio"),
            ("needTheme", "false"),
            ("showActiveX", "false"),
            (
                "serviceParam",
                r#"{"checkSafePhone":false,"checkSafeAddress":false,"lsrp_score":0.0}"#,
            ),
            ("_locale", "zh_CN"),
            ("_sign", ""),
            ("_dc", dc.as_str()),
        ];
        let query = params
            .iter()
            .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
            .collect::<Vec<_>>()
            .join("&");
        format!("{}?{query}", self.sso.sso_url("/longPolling/loginUrl"))
    }

    /// Creates the QR session (`GET longPolling/loginUrl`).
    ///
    /// On success the session is `Waiting` and the create-URL helper's `lp` URL is stored
    /// for [`Self::poll_once`].
    pub async fn start(&mut self) -> Result<QrStart, CloudError> {
        if self.cancelled {
            self.status = QrStatus::Expired;
            return Err(CloudError::QrExpired);
        }
        let url = self.start_url();
        let cookie = format!("deviceId={}; sdkVersion=3.9", self.device_id);
        let (json, response) = self
            .sso
            .get_json(&url, crate::client::QR_USER_AGENT, Some(&cookie))
            .await?;
        self.jar.store_from(&response);
        if json.code() != 0 {
            let error = crate::sso::classify_sso_failure(&json);
            self.status = QrStatus::Error;
            self.error = Some(error.to_string());
            return Err(error);
        }
        let qr_url = json
            .str_field("qr")
            .ok_or_else(|| CloudError::Protocol("QR response has no qr URL".into()))?
            .to_string();
        // The QR image URL is attacker-influenced; validate it before the UI fetches it
        // (upstream added the same allowlist at `server.py:413-424`).
        if !crate::region::is_allowed_qr_image_url(&qr_url) && !self.sso.endpoints().is_test() {
            self.status = QrStatus::Error;
            self.error = Some("QR image URL is outside the allowlist".to_string());
            return Err(CloudError::Protocol(
                "QR image URL is outside the cloud allowlist".into(),
            ));
        }
        let login_url = json.str_or_empty("loginUrl");
        let lp_url = json
            .str_field("lp")
            .ok_or_else(|| CloudError::Protocol("QR response has no lp URL".into()))?
            .to_string();
        self.sso.endpoints().validate_server_url(&lp_url)?;
        self.qr_url = Some(qr_url.clone());
        self.login_url = Some(login_url.clone());
        self.lp_url = Some(lp_url);
        self.status = QrStatus::Waiting;
        Ok(QrStart {
            id: self.id.clone(),
            qr_url,
            login_url,
        })
    }

    /// Performs exactly one long-poll step.
    ///
    /// Returns [`QrPollOutcome::Waiting`] for the upstream transient codes and for
    /// transport errors (upstream sleeps and retries, `micloud.py:218-221`), `Success` once
    /// credentials are available, and `Expired` when the server reports the code expired.
    pub async fn poll_once(&mut self) -> Result<QrPollOutcome, CloudError> {
        if self.cancelled {
            self.status = QrStatus::Expired;
            return Ok(QrPollOutcome::Expired);
        }
        let Some(lp_url) = self.lp_url.clone() else {
            return Err(CloudError::NotConfigured("QR session was not started"));
        };
        let cookie = if self.jar.is_empty() {
            None
        } else {
            Some(self.jar.to_header_value())
        };
        let result = self
            .sso
            .get_json(&lp_url, crate::client::QR_USER_AGENT, cookie.as_deref())
            .await;
        let (json, response) = match result {
            Ok(value) => value,
            Err(error) => {
                // Upstream keeps polling on transport failures *and* on HTTP error
                // statuses: `urllib.request` raises `HTTPError` (a `URLError` subclass)
                // for 4xx/5xx, so the `except URLError: sleep(2); continue` branch at
                // `micloud.py:218-227` swallows them all. Only a malformed payload or a
                // local configuration error is terminal (`except Exception: status=error`).
                if is_transient_qr_poll_error(&error) {
                    self.error = Some(error.to_string());
                    return Ok(QrPollOutcome::Waiting);
                }
                self.status = QrStatus::Error;
                self.error = Some(error.to_string());
                return Err(error);
            }
        };
        self.jar.store_from(&response);
        self.complete(json, response).await
    }

    async fn complete(
        &mut self,
        json: SsoJson,
        _response: crate::http::HttpResponse,
    ) -> Result<QrPollOutcome, CloudError> {
        self.failure_detail = None;
        if json.code() != 0 {
            if is_transient_qr_code(json.code()) || is_transient_description(&json.description()) {
                return Ok(QrPollOutcome::Waiting);
            }
            let error = crate::sso::classify_sso_failure(&json);
            let shape = PayloadShape::inspect(&json.value, json.str_field("location"), &self.jar);
            self.record_failure("confirm_status", &error, &shape, &[]);
            // A rejected/expired QR session is a normal terminal state, not a transport error.
            if matches!(error.class(), crate::error::ErrorClass::Rejected) {
                self.status = QrStatus::Expired;
                self.error = Some(error.to_string());
                return Ok(QrPollOutcome::Expired);
            }
            self.status = QrStatus::Error;
            self.error = Some(error.to_string());
            return Err(error);
        }

        // Follow `location` before reading cookies: the SSO hands out `serviceToken` (and,
        // on the live flow, possibly `ssecurity`/`cUserId`) on that hop
        // (`micloud.py:187-196`). An HTTP error there is tolerated, exactly like upstream;
        // if the missing-field report still fails, the line names the cookies that *were*
        // present and the error carries the tolerated hop's class.
        let location = json.str_or_empty("location");
        let mut location_error: Option<CloudError> = None;
        if !location.is_empty() {
            match self
                .sso
                .get_following(&location, crate::client::QR_USER_AGENT, &mut self.jar)
                .await
            {
                Ok(_) => {}
                Err(error) => {
                    self.error = Some(error.to_string());
                    location_error = Some(error);
                }
            }
        }

        let shape = PayloadShape::inspect(
            &json.value,
            (!location.is_empty()).then_some(location.as_str()),
            &self.jar,
        );
        let payload = match LoginPayload::extract(&json, &location, &self.jar, shape.clone()) {
            Ok(payload) => payload,
            Err(error) => {
                self.record_failure("confirm_payload", &error, &shape, &[]);
                self.status = QrStatus::Error;
                self.error = Some(error.to_string());
                return Err(error);
            }
        };
        let missing = payload.missing_required();
        if !missing.is_empty() {
            let detail = shape.missing_detail(&missing);
            let mut message = format!("incomplete QR login payload: missing {}", missing.join(","));
            if let Some(cause) = location_error.as_ref() {
                message.push_str(&format!(
                    " (location hop failed: {}; no token was read from it)",
                    cause.class().as_str()
                ));
            }
            let error = CloudError::Protocol(message);
            self.record_failure("confirm_payload", &error, &shape, &missing);
            self.failure_detail = Some(detail);
            self.status = QrStatus::Error;
            self.error = Some(error.to_string());
            return Err(error);
        }
        let now_ms = self.sso.clock().now_ms();
        // C16e R1: remember where the authentication identity came from before the payload is
        // consumed, so the install-refresh line can name it.
        let identity_source = payload.identity_source();
        let credentials = match payload.into_credentials(now_ms) {
            Ok(credentials) => credentials,
            Err(error) => {
                self.record_failure("credentials", &error, &shape, &[]);
                self.status = QrStatus::Error;
                self.error = Some(error.to_string());
                return Err(error);
            }
        };
        self.error = None;
        self.failure_detail = None;
        self.identity_source = identity_source;
        self.credentials = Some(credentials);
        self.status = QrStatus::Success;
        Ok(QrPollOutcome::Success)
    }

    /// Writes one redacted diagnostic line for a terminal confirm failure.
    ///
    /// The sink is supplied by the shell ([`Self::with_diagnostics`]); the library default
    /// discards it. The line is already bounded and contains only allowlisted field names.
    fn record_failure(
        &self,
        stage: &str,
        error: &CloudError,
        shape: &PayloadShape,
        missing: &[&'static str],
    ) {
        let line =
            format_login_failure_line(self.sso.clock().now_ms(), stage, error, shape, missing);
        self.diagnostics.record(&line);
    }

    /// Polls until success, expiry, cancellation or `deadline`.
    ///
    /// `deadline` is the total budget for the flow (upstream uses 240 s,
    /// `micloud.py:170`).
    pub async fn wait_for_result(&mut self, deadline: Duration) -> Result<Credentials, CloudError> {
        if self.status == QrStatus::Init {
            self.start().await?;
        }
        let started = tokio::time::Instant::now();
        loop {
            if self.cancelled {
                self.status = QrStatus::Expired;
                return Err(CloudError::QrExpired);
            }
            if started.elapsed() >= deadline {
                self.status = QrStatus::Expired;
                return Err(CloudError::QrExpired);
            }
            let outcome = self.poll_once().await?;
            match outcome {
                QrPollOutcome::Success => {
                    return self.credentials.take().ok_or_else(|| {
                        CloudError::Protocol("QR success without credentials".into())
                    });
                }
                QrPollOutcome::Expired => return Err(CloudError::QrExpired),
                QrPollOutcome::Waiting => {
                    let backoff = if self.error.is_some() {
                        QR_POLL_ERROR_BACKOFF
                    } else {
                        QR_POLL_INTERVAL
                    };
                    tokio::time::sleep(backoff).await;
                }
            }
        }
    }
}

/// Whether a QR `desc` means "keep waiting" (`micloud.py:213-214`).
pub fn is_transient_description(description: &str) -> bool {
    description.to_ascii_lowercase().contains("timeout")
}

/// Whether a failed long-poll request is transient (keep polling) or terminal.
///
/// Upstream's long-poll loop treats **every** `urllib` `URLError` as transient — that
/// includes HTTP 4xx/5xx because `HTTPError` subclasses `URLError` — and only gives up on
/// a non-URL exception such as a JSON decode error (`micloud.py:218-227`). This helper
/// mirrors that split so a transient SSO hiccup does not kill the QR session.
pub fn is_transient_qr_poll_error(error: &CloudError) -> bool {
    matches!(
        error.class(),
        crate::error::ErrorClass::Network
            | crate::error::ErrorClass::Timeout
            | crate::error::ErrorClass::RateLimited
            | crate::error::ErrorClass::Server
            | crate::error::ErrorClass::Client
            | crate::error::ErrorClass::PermissionDenied
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{
        HttpRequest, HttpResponse, HttpTransport, Timeouts, TransportError, TransportErrorKind,
    };
    use crate::sso::SsoContext;
    use crate::test_support::ManualClock;
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};

    /// Transport that replays a fixed list of bodies and records requests.
    #[derive(Debug, Default)]
    struct ReplayTransport {
        bodies: Mutex<Vec<HttpResponse>>,
        requests: Mutex<Vec<HttpRequest>>,
    }

    impl ReplayTransport {
        fn new(bodies: Vec<HttpResponse>) -> Arc<Self> {
            Arc::new(Self {
                bodies: Mutex::new(bodies),
                requests: Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait]
    impl HttpTransport for ReplayTransport {
        async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            self.requests.lock().expect("lock").push(request);
            let mut bodies = self.bodies.lock().expect("lock");
            if bodies.is_empty() {
                return Err(TransportError::new(
                    TransportErrorKind::Network,
                    "no scripted response",
                ));
            }
            Ok(bodies.remove(0))
        }
    }

    fn json_response(body: &str) -> HttpResponse {
        HttpResponse::new(200, Vec::new(), body.as_bytes().to_vec())
    }

    fn context(transport: Arc<dyn HttpTransport>, clock: Arc<ManualClock>) -> SsoContext {
        SsoContext::new(
            transport,
            crate::http::EndpointSet::loopback_test("http://127.0.0.1:9").expect("test endpoints"),
            Timeouts::default(),
            clock,
        )
    }

    #[tokio::test]
    async fn start_creates_a_waiting_session() {
        let transport = ReplayTransport::new(vec![json_response(
            "&&&START&&&{\"code\":0,\"qr\":\"https://qr.xiaomi.com/a.png\",\"loginUrl\":\"https://l\",\"lp\":\"http://127.0.0.1:9/sso/lp\"}",
        )]);
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let mut session = QrLoginSession::new(context(transport.clone(), clock)).expect("session");
        let start = session.start().await.expect("start");
        assert_eq!(session.status(), QrStatus::Waiting);
        assert_eq!(start.qr_url, "https://qr.xiaomi.com/a.png");
        let requests = transport.requests.lock().expect("lock");
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].url.contains("/longPolling/loginUrl?"),
            "{}",
            requests[0].url
        );
        assert!(
            requests[0].url.contains("sid=xiaomiio"),
            "{}",
            requests[0].url
        );
        assert!(
            requests[0]
                .url
                .contains("callback=https%3A%2F%2Fsts.api.io.mi.com%2Fsts"),
            "{}",
            requests[0].url
        );
        assert!(
            requests[0].url.contains("_qrsize=240"),
            "{}",
            requests[0].url
        );
        let cookie = requests[0].header("cookie").unwrap_or_default();
        assert!(cookie.starts_with("deviceId="), "{cookie}");
        assert!(cookie.ends_with("; sdkVersion=3.9"), "{cookie}");
    }

    #[tokio::test]
    async fn poll_reports_waiting_transient_success_and_expired() {
        let transport = ReplayTransport::new(vec![
            json_response("&&&START&&&{\"code\":70016}"),
            json_response("&&&START&&&{\"code\":70021,\"desc\":\"login timeout\"}"),
            json_response(
                "&&&START&&&{\"code\":0,\"userId\":\"42\",\"passToken\":\"pt\",\"ssecurity\":\"c3NlYw==\",\"location\":\"http://127.0.0.1:9/sso/loc\"}",
            ),
            HttpResponse::new(
                200,
                vec![("set-cookie".into(), "serviceToken=st; Path=/".into())],
                b"{}".to_vec(),
            ),
        ]);
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let mut session = QrLoginSession::new(context(transport, clock)).expect("session");
        session.lp_url = Some("http://127.0.0.1:9/sso/lp".to_string());
        assert_eq!(
            session.poll_once().await.expect("waiting"),
            QrPollOutcome::Waiting
        );
        assert_eq!(
            session.poll_once().await.expect("transient description"),
            QrPollOutcome::Waiting
        );
        assert_eq!(
            session.poll_once().await.expect("success"),
            QrPollOutcome::Success
        );
        let credentials = session.take_credentials().expect("credentials");
        assert_eq!(credentials.user_id(), "42");
        assert_eq!(credentials.expose_service_token(), Some("st"));
        assert!(
            session.take_credentials().is_none(),
            "credentials are handed out once"
        );
    }

    #[tokio::test]
    async fn poll_network_error_keeps_waiting_but_a_server_rejection_expires() {
        let transport = ReplayTransport::new(vec![json_response("&&&START&&&{\"code\":9}")]);
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let mut session = QrLoginSession::new(context(transport, clock)).expect("session");
        session.lp_url = Some("http://127.0.0.1:9/sso/lp".to_string());
        assert_eq!(
            session.poll_once().await.expect("rejected session"),
            QrPollOutcome::Expired
        );

        // No scripted response → transport error → still waiting (upstream sleeps).
        let transport = ReplayTransport::new(Vec::new());
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let mut session = QrLoginSession::new(context(transport, clock)).expect("session");
        session.lp_url = Some("http://127.0.0.1:9/sso/lp".to_string());
        assert_eq!(
            session.poll_once().await.expect("transient transport"),
            QrPollOutcome::Waiting
        );
    }

    #[tokio::test]
    async fn cancelled_session_returns_qr_expired() {
        let transport = ReplayTransport::new(vec![json_response(
            "&&&START&&&{\"code\":0,\"qr\":\"https://qr.xiaomi.com/a.png\",\"loginUrl\":\"https://l\",\"lp\":\"http://127.0.0.1:9/sso/lp\"}",
        )]);
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let mut session = QrLoginSession::new(context(transport, clock)).expect("session");
        session.start().await.expect("start");
        session.cancel();
        let error = session
            .wait_for_result(Duration::from_secs(5))
            .await
            .expect_err("cancelled");
        assert_eq!(error.class(), crate::error::ErrorClass::QrExpired);
        assert_eq!(session.status(), QrStatus::Expired);
    }

    #[tokio::test]
    async fn transient_description_detection_matches_upstream() {
        assert!(is_transient_description("Login timeout"));
        assert!(is_transient_description("TIMEOUT"));
        assert!(!is_transient_description("qr expired"));
    }

    #[tokio::test]
    async fn long_poll_keeps_waiting_on_http_error_statuses() {
        // Upstream swallows every `HTTPError` (a `URLError`) in the long-poll loop, so a
        // 5xx/429/403 must not kill the QR session (micloud.py:218-227).
        let transport = ReplayTransport::new(vec![
            json_response(
                "&&&START&&&{\"code\":0,\"qr\":\"https://qr.xiaomi.com/a.png\",\"loginUrl\":\"https://l\",\"lp\":\"http://127.0.0.1:9/sso/lp\"}",
            ),
            HttpResponse::new(503, Vec::new(), Vec::new()),
            HttpResponse::new(429, vec![("retry-after".into(), "1".into())], Vec::new()),
            HttpResponse::new(403, Vec::new(), Vec::new()),
            json_response("&&&START&&&{\"code\":70016}"),
        ]);
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let mut session = QrLoginSession::new(context(transport, clock)).expect("session");
        session.start().await.expect("start");
        assert_eq!(session.status(), QrStatus::Waiting);
        for _ in 0..3 {
            assert_eq!(
                session
                    .poll_once()
                    .await
                    .expect("HTTP errors are transient"),
                QrPollOutcome::Waiting
            );
            assert_eq!(session.status(), QrStatus::Waiting);
        }
        assert_eq!(
            session.poll_once().await.expect("waiting code"),
            QrPollOutcome::Waiting
        );
        assert_eq!(session.status(), QrStatus::Waiting);
    }

    #[tokio::test]
    async fn malformed_long_poll_body_is_terminal() {
        // A JSON decode failure is the one class upstream does *not* retry.
        let transport = ReplayTransport::new(vec![HttpResponse::new(
            200,
            Vec::new(),
            b"this is not json".to_vec(),
        )]);
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let mut session = QrLoginSession::new(context(transport, clock)).expect("session");
        session.lp_url = Some("http://127.0.0.1:9/sso/lp".to_string());
        let error = session
            .poll_once()
            .await
            .expect_err("malformed body is terminal");
        assert_eq!(error.class(), crate::error::ErrorClass::Protocol);
        assert_eq!(session.status(), QrStatus::Error);
    }

    /// In-memory diagnostics sink for the extraction/diagnostic unit tests.
    #[derive(Debug, Default)]
    struct Capture(std::sync::Mutex<Vec<String>>);

    impl Capture {
        fn lines(&self) -> Vec<String> {
            self.0.lock().expect("capture lock").clone()
        }
    }

    impl LoginDiagnostics for Capture {
        fn record(&self, line: &str) {
            self.0.lock().expect("capture lock").push(line.to_string());
        }
    }

    fn sso_body(value: serde_json::Value) -> SsoJson {
        SsoJson {
            value,
            status: 200,
            headers: Vec::new(),
        }
    }

    fn cookie_jar(cookies: &[(&str, &str)]) -> CookieJar {
        let mut jar = CookieJar::new();
        let headers = cookies
            .iter()
            .map(|(name, value)| {
                (
                    "set-cookie".to_string(),
                    format!("{name}={value}; Path=/; HttpOnly"),
                )
            })
            .collect();
        jar.store_from(&HttpResponse::new(200, headers, Vec::new()));
        jar
    }

    #[test]
    fn extraction_precedence_is_documented_and_source_recorded() {
        // All sources populated: body wins for every field it carries.
        let json = sso_body(serde_json::json!({
            "code": 0,
            "userId": "body-uid",
            "passToken": "body-pass",
            "ssecurity": "body-ssec",
            "serviceToken": "body-service",
        }));
        let mut jar = cookie_jar(&[
            ("userId", "cookie-uid"),
            ("cUserId", "cookie-cuid"),
            ("passToken", "cookie-pass"),
            ("ssecurity", "cookie-ssec"),
            ("serviceToken", "cookie-service"),
        ]);
        let location = "http://127.0.0.1:9/sso/loc?ssecurity=loc-ssec&userId=loc-uid&cUserId=loc-cuid&passToken=loc-pass&serviceToken=loc-service";
        let shape = PayloadShape::inspect(&json.value, Some(location), &jar);
        let payload = LoginPayload::extract(&json, location, &jar, shape).expect("extract");
        assert_eq!(payload.user_id_source(), Some(PayloadSource::Body));
        assert_eq!(payload.pass_token_source(), Some(PayloadSource::Body));
        assert_eq!(payload.ssecurity_source(), Some(PayloadSource::Body));
        // serviceToken prefers the cookie jar even when the body also carries it.
        assert_eq!(payload.service_token_source(), Some(PayloadSource::Cookie));
        assert!(payload.missing_required().is_empty());
        assert_eq!(
            payload
                .into_credentials(1_700_000_000_000)
                .expect("credentials")
                .user_id(),
            "body-uid"
        );

        // Without a body value: location query, then cookie.
        let json = sso_body(serde_json::json!({
            "code": 0,
            "userId": "body-uid",
            "passToken": "body-pass",
        }));
        let shape = PayloadShape::inspect(&json.value, Some(location), &jar);
        let payload = LoginPayload::extract(&json, location, &jar, shape).expect("extract");
        assert_eq!(
            payload.ssecurity_source(),
            Some(PayloadSource::LocationQuery)
        );
        // `ssecurity` as a cookie is the last resort.
        jar = cookie_jar(&[
            ("userId", "cookie-uid"),
            ("passToken", "cookie-pass"),
            ("ssecurity", "cookie-ssec"),
            ("serviceToken", "cookie-service"),
        ]);
        let json = sso_body(serde_json::json!({"code": 0}));
        let shape = PayloadShape::inspect(&json.value, None, &jar);
        let payload = LoginPayload::extract(&json, "", &jar, shape).expect("extract");
        assert_eq!(payload.ssecurity_source(), Some(PayloadSource::Cookie));
        assert_eq!(payload.pass_token_source(), Some(PayloadSource::Cookie));
        assert_eq!(payload.user_id_source(), Some(PayloadSource::Cookie));
        assert_eq!(payload.service_token_source(), Some(PayloadSource::Cookie));

        // C16e repair R1: `cUserId` is NOT an authentication identity.
        //
        // Upstream reads only `str(data.get("userId", ""))`, and `cUserId` is a different
        // identifier: sending it as `userId` makes `serviceLogin` answer `70016`, which is
        // indistinguishable from "stale token". So a payload carrying only `cUserId` must
        // report `userId` as missing instead of quietly substituting.
        let json = sso_body(serde_json::json!({"code": 0, "cUserId": "body-cuid"}));
        // No user-id cookie in play: only the body `cUserId` is on offer.
        let jar = cookie_jar(&[]);
        let shape = PayloadShape::inspect(&json.value, None, &jar);
        let payload = LoginPayload::extract(&json, "", &jar, shape).expect("extract");
        assert_eq!(payload.user_id_source(), None);
        assert_eq!(payload.identity_source(), None);
        assert!(
            payload.missing_required().contains(&"userId"),
            "a cUserId-only payload must name userId as missing, never substitute: {:?}",
            payload.missing_required()
        );
        // A `cUserId` cookie is equally not an identity.
        let json = sso_body(serde_json::json!({"code": 0}));
        let jar = cookie_jar(&[
            ("cUserId", "cookie-cuid"),
            ("passToken", "cookie-pass"),
            ("ssecurity", "cookie-ssec"),
            ("serviceToken", "cookie-service"),
        ]);
        let shape = PayloadShape::inspect(&json.value, None, &jar);
        let payload = LoginPayload::extract(&json, "", &jar, shape.clone()).expect("extract");
        assert_eq!(payload.identity_source(), None);
        assert_eq!(payload.missing_required(), vec!["userId"]);
        // ...and the diagnostics detail still names it, so the log says what was there.
        let detail = shape.missing_detail(&["userId"]);
        assert!(
            detail.contains("cUserId"),
            "the payload shape must report the cUserId key name: {detail}"
        );
        // A serviceToken fallback in the body is still accepted when no cookie carries one.
        let json = sso_body(serde_json::json!({
            "code": 0,
            "userId": "body-uid",
            "passToken": "body-pass",
            "ssecurity": "body-ssec",
            "serviceToken": "body-service",
        }));
        let jar = cookie_jar(&[]);
        let shape = PayloadShape::inspect(&json.value, None, &jar);
        let payload = LoginPayload::extract(&json, "", &jar, shape).expect("extract");
        assert_eq!(payload.service_token_source(), Some(PayloadSource::Body));
    }

    /// C16e repair R1: a confirm payload whose fields are JSON **numbers** must work exactly as
    /// upstream works, because upstream reads them with `str()` (`micloud.py:262-264`).
    ///
    /// Before this, `as_str()` saw nothing, `userId` fell through to `cUserId`, and the stored
    /// account id was the wrong identifier — the refresh then sent it to `serviceLogin`, which
    /// answered `70016`. With the old accessor this test fails at `identity_source`.
    #[test]
    fn a_numeric_confirm_payload_is_coerced_like_pythons_str() {
        let jar = cookie_jar(&[]);
        let json = sso_body(serde_json::json!({
            "code": 0,
            // Above 2^53: an `f64` round-trip would corrupt the low digits.
            "userId": 9007199254740993_u64,
            "passToken": 1234567890123_u64,
            "ssecurity": "synthetic-numeric-ssecurity",
            "serviceToken": 99887766_u64,
        }));
        let shape = PayloadShape::inspect(&json.value, None, &jar);
        let payload = LoginPayload::extract(&json, "", &jar, shape).expect("extract");
        assert_eq!(
            payload.identity_source(),
            Some("body-userId"),
            "a numeric userId must still be the identity"
        );
        assert_eq!(payload.missing_required(), Vec::<&'static str>::new());
        let credentials = payload
            .into_credentials(1_700_000_000_000)
            .expect("credentials");
        assert_eq!(credentials.user_id(), "9007199254740993");
        assert_eq!(credentials.expose_service_token(), Some("99887766"));
        assert_eq!(
            credentials.expose_pass_token(),
            Some("1234567890123"),
            "a numeric passToken must be usable as text"
        );
    }

    #[tokio::test]
    async fn a_location_transport_error_is_tolerated_when_the_confirm_response_had_tokens() {
        // Upstream tolerates a failing `location` hop. The confirm response itself set the
        // `serviceToken` cookie, so the login must still succeed (and write no diagnostic).
        let transport = ReplayTransport::new(vec![HttpResponse::new(
            200,
            vec![(
                "set-cookie".to_string(),
                "serviceToken=st-from-confirm; Path=/".to_string(),
            )],
            b"&&&START&&&{\"code\":0,\"userId\":\"42\",\"passToken\":\"pt-from-body\",\"ssecurity\":\"c3NlY3VyaXR5\",\"location\":\"http://127.0.0.1:9/sso/loc\"}".to_vec(),
        )]);
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let capture = Arc::new(Capture::default());
        let mut session = QrLoginSession::new(context(transport, clock))
            .expect("session")
            .with_diagnostics(capture.clone());
        session.lp_url = Some("http://127.0.0.1:9/sso/lp".to_string());
        assert_eq!(
            session.poll_once().await.expect("confirm"),
            QrPollOutcome::Success
        );
        let credentials = session.take_credentials().expect("credentials");
        assert_eq!(credentials.user_id(), "42");
        assert_eq!(credentials.expose_service_token(), Some("st-from-confirm"));
        assert!(capture.lines().is_empty(), "no diagnostic on success");
    }

    #[tokio::test]
    async fn an_incomplete_payload_is_protocol_with_one_names_only_line() {
        // code == 0 but no token fields anywhere: a protocol-shape failure (never
        // `NotConfigured`, which used to render as "本机登录组件未就绪").
        let transport = ReplayTransport::new(vec![json_response(
            "&&&START&&&{\"code\":0,\"userId\":\"synthetic-user-id\",\"cUserId\":\"synthetic-user-id\"}",
        )]);
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let capture = Arc::new(Capture::default());
        let mut session = QrLoginSession::new(context(transport, clock))
            .expect("session")
            .with_diagnostics(capture.clone());
        session.lp_url = Some("http://127.0.0.1:9/sso/lp".to_string());
        let error = session.poll_once().await.expect_err("incomplete");
        assert_eq!(error.class(), crate::error::ErrorClass::Protocol);
        assert_ne!(error.class(), crate::error::ErrorClass::NotConfigured);
        assert_eq!(session.status(), QrStatus::Error);
        let detail = session.failure_detail().expect("detail");
        assert!(
            detail.contains("missing=passToken,ssecurity,serviceToken"),
            "{detail}"
        );
        assert!(
            detail.contains("body_keys=[code,userId,cUserId]"),
            "{detail}"
        );
        let lines = capture.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("stage=confirm_payload"), "{}", lines[0]);
        assert!(lines[0].contains("class=protocol"), "{}", lines[0]);
        // The account id was present in the body; only its *name* may be reported.
        assert!(!lines[0].contains("synthetic-user-id"), "{}", lines[0]);
    }
}
