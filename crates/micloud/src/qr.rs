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

use crate::error::CloudError;
use crate::http::CookieJar;
use crate::signing::quote_plus;
use crate::sso::{SsoContext, SsoJson, is_transient_qr_code};
use crate::token::Credentials;
use std::fmt;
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
    jar: CookieJar,
    cancelled: bool,
}

impl fmt::Debug for QrLoginSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QrLoginSession")
            .field("id", &self.id)
            .field("status", &self.status)
            .field("has_credentials", &self.credentials.is_some())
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
            jar: CookieJar::new(),
            cancelled: false,
        })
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
        if json.code() == 0 {
            let user_id = json.str_or_empty("userId");
            let pass_token = json.str_or_empty("passToken");
            let ssecurity = json.str_or_empty("ssecurity");
            let location = json.str_or_empty("location");
            let mut service_token = String::new();
            if !location.is_empty() {
                // Upstream follows `location` to collect the serviceToken cookie and
                // tolerates an HTTP error there (`micloud.py:187-196`).
                match self
                    .sso
                    .get_following(&location, crate::client::QR_USER_AGENT, &mut self.jar)
                    .await
                {
                    Ok(_) => {}
                    Err(error) => {
                        self.error = Some(error.to_string());
                    }
                }
                if let Some(value) = self.jar.get("serviceToken") {
                    service_token = value.to_string();
                }
            }
            let credentials = Credentials::from_login(
                user_id,
                Some(pass_token.as_str()).filter(|value| !value.is_empty()),
                Some(service_token.as_str()).filter(|value| !value.is_empty()),
                &ssecurity,
                self.sso.clock().now_ms(),
            )?;
            self.error = None;
            self.credentials = Some(credentials);
            self.status = QrStatus::Success;
            return Ok(QrPollOutcome::Success);
        }
        if is_transient_qr_code(json.code()) || is_transient_description(&json.description()) {
            return Ok(QrPollOutcome::Waiting);
        }
        let error = crate::sso::classify_sso_failure(&json);
        // A rejected/expired QR session is a normal terminal state, not a transport error.
        if matches!(error.class(), crate::error::ErrorClass::Rejected) {
            self.status = QrStatus::Expired;
            self.error = Some(error.to_string());
            return Ok(QrPollOutcome::Expired);
        }
        self.status = QrStatus::Error;
        self.error = Some(error.to_string());
        Err(error)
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
}
