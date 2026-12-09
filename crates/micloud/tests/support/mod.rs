//! Loopback mock Xiaomi cloud server used by the `camdeck-micloud` integration tests.
//!
//! # Why this exists
//!
//! The port must be provable without a real account and without any cloud egress. This
//! server implements the endpoints the client uses (QR start/long-poll, token refresh,
//! device list, RPC/PTZ, signed GET) and **verifies the client's signature itself**: it
//! recomputes `s_nonce`, `rc4_hash__` and `signature` from the received bytes and rejects
//! the request with HTTP 401 plus a recorded violation when anything does not match. A
//! mock that accepted everything would prove nothing, so every successful scenario also
//! asserts `mock.violations()` is empty.
//!
//! The verifier is written from the documented server-side formula
//! (`docs/protocol/xiaomi-cloud.md` §Signing) and shares only the primitive RC4/hash
//! helpers with the crate — the parameter assembly logic is independent of the client.
//!
//! Everything here is synthetic: `test-ssecurity-…`, `test-service-token-…` and
//! `synthetic-did-…` values. No real account, token or device id appears.

#![allow(dead_code)]

use camdeck_micloud::signing::{base64_decode, base64_encode, rc4_drop1024};
use camdeck_micloud::{
    ClientConfig, Clock, Credentials, MiCloudClient, Region, RetryPolicy, Timeouts,
};
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// Synthetic `ssecurity` (base64 of `test-ssecurity-camdeck-cn0`).
pub const SYNTHETIC_SSECURITY: &str = "dGVzdC1zc2VjdXJpdHktY2FtZGVjay1jbjA=";
/// Synthetic `passToken`.
pub const SYNTHETIC_PASS_TOKEN: &str = "test-pass-token-c06";
/// Synthetic initial `serviceToken`.
pub const SYNTHETIC_SERVICE_TOKEN: &str = "test-service-token-initial";
/// Synthetic rotated `serviceToken` handed out by a refresh.
pub const SYNTHETIC_REFRESHED_TOKEN: &str = "test-service-token-refreshed";
/// Synthetic account id.
/// Synthetic numeric user id.
///
/// The engine's `xiaomi:` config section and the `xiaomi://` sources require the real Xiaomi
/// account id to be all ASCII digits, so the synthetic account uses a numeric id (it is not a
/// real account; values used here are clearly synthetic).
pub const SYNTHETIC_USER_ID: &str = "900000001";

/// Synthetic 1x1 PNG served as the QR image by the mock (`qr_image_url = "loopback"`).
///
/// It is only a valid PNG signature/IHDR/IDAT/IEND; the QR *content* is produced by the
/// desktop shell's mock account service, which encodes a real QR code and is decoded in
/// that crate's tests.
pub const SYNTHETIC_QR_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0xfc, 0xcf, 0xc0, 0x50,
    0x0f, 0x00, 0x04, 0x85, 0x01, 0x80, 0x84, 0xa9, 0x8c, 0x21, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// One device-list page.
#[derive(Debug, Clone)]
pub struct DevicePage {
    /// Raw device objects returned in `result.list`.
    pub devices: Vec<Value>,
    /// `result.has_more`.
    pub has_more: bool,
    /// `result.next_start_did`.
    pub next_start_did: Option<String>,
}

impl DevicePage {
    /// A page with one synthetic camera, and no next page.
    pub fn single(did: &str, name: &str, model: &str) -> Self {
        Self {
            devices: vec![json!({
                "did": did,
                "name": name,
                "model": model,
                "isOnline": true,
                "localip": "192.0.2.10",
            })],
            has_more: false,
            next_start_did: None,
        }
    }
}

/// Scripted RPC outcomes, consumed in request order for `/home/rpc`.
#[derive(Debug, Clone)]
pub enum RpcOutcome {
    /// `{"code":0,"result":{}}`.
    Ok,
    /// `{"code":0,"result":{"code":<n>,"message":"rejected"}}` (device-level rejection).
    DeviceRejected(i64),
}

/// Faults injected into signed API requests (SSO endpoints are not affected).
#[derive(Debug, Clone)]
pub enum Fault {
    /// Answer 401 once.
    Unauthorized,
    /// Answer 429 with `Retry-After` once.
    RateLimited(u64),
    /// Answer a 5xx once.
    ServerError(u16),
    /// Accept the request and never answer (the client must time out).
    Hang,
    /// Answer 200 with a body that is neither JSON nor base64.
    MalformedBody,
}

/// One long-poll script entry.
#[derive(Debug, Clone)]
pub enum LongPollOutcome {
    /// Still waiting with an SSO code (`70016`/`70022`/`87001`).
    Pending(i64),
    /// Non-zero code whose description contains "timeout".
    TimeoutDescription,
    /// Answer with a bare HTTP error status (no JSON), as a flaky SSO edge would.
    HttpStatus(u16),
    /// Login completed with the historical body-only payload (C16 regression).
    Success,
    /// Login completed with a scripted confirm payload (C16c extraction tests).
    Confirm(Box<ConfirmScript>),
    /// Session expired upstream (unknown code).
    Expired(i64),
}

/// A scripted QR confirm payload: where each field arrives from.
///
/// The live Xiaomi confirm response does not guarantee that every field is at the top level
/// of the JSON body, so the C16c tests drive each documented source separately:
/// body, `location` query parameter, or cookie (on the long-poll response and/or the
/// followed `location` hop).
#[derive(Debug, Clone)]
pub struct ConfirmScript {
    /// Extra top-level body fields (`code: 0` is always added).
    pub body: serde_json::Map<String, serde_json::Value>,
    /// Query pairs appended to the `location` URL.
    pub location_query: Vec<(String, String)>,
    /// Cookies set on the long-poll response that carries the confirm payload.
    pub lp_cookies: Vec<(String, String)>,
    /// Cookies set on the followed `location` hop.
    pub location_cookies: Vec<(String, String)>,
    /// Whether the body carries a `location` field at all.
    pub include_location: bool,
}

impl ConfirmScript {
    /// A body-only confirm with the historical payload (`include_location = true`).
    pub fn body_only() -> Self {
        Self {
            body: serde_json::Map::new(),
            location_query: Vec::new(),
            lp_cookies: Vec::new(),
            location_cookies: Vec::new(),
            include_location: true,
        }
    }

    /// A confirm whose body carries only `code: 0` (no location, no cookies).
    pub fn bare() -> Self {
        Self {
            body: serde_json::Map::new(),
            location_query: Vec::new(),
            lp_cookies: Vec::new(),
            location_cookies: Vec::new(),
            include_location: false,
        }
    }

    /// Adds one body field.
    pub fn with_body(mut self, key: &str, value: impl Into<serde_json::Value>) -> Self {
        self.body.insert(key.to_string(), value.into());
        self
    }

    /// Adds one `location` query pair.
    pub fn with_location_query(mut self, name: &str, value: &str) -> Self {
        self.location_query
            .push((name.to_string(), value.to_string()));
        self
    }

    /// Adds one cookie to the long-poll confirm response.
    pub fn with_lp_cookie(mut self, name: &str, value: &str) -> Self {
        self.lp_cookies.push((name.to_string(), value.to_string()));
        self
    }

    /// Adds one cookie to the followed `location` hop.
    pub fn with_location_cookie(mut self, name: &str, value: &str) -> Self {
        self.location_cookies
            .push((name.to_string(), value.to_string()));
        self
    }
}

/// Scripted username/credential login response.
#[derive(Debug, Clone)]
pub enum LoginOutcomeScript {
    /// Straight success.
    Success,
    /// Captcha challenge, then success once `captcha` is supplied.
    CaptchaThenSuccess,
    /// Two-factor challenge, then success once `verify` is supplied.
    TwoFactorThenSuccess,
    /// Wrong credential.
    InvalidCredential,
}

/// Everything a scenario can change.
#[derive(Debug, Clone)]
pub struct MockConfig {
    /// Region the server pretends to be.
    pub region: Region,
    /// Synthetic `ssecurity` (base64).
    pub ssecurity: String,
    /// `serviceToken` the client starts with.
    pub initial_service_token: String,
    /// `serviceToken` handed out by a refresh.
    pub refreshed_service_token: String,
    /// Whether signed requests fail with 401 until a refresh happened.
    pub require_refresh: bool,
    /// Device-list pages, selected by the `next_start_did` cursor.
    pub device_pages: Vec<DevicePage>,
    /// Scripted business rejection for `/v2/home/device_list_page` (C16d).
    ///
    /// When set, the mock answers HTTP 200 with `{"code":<n>,"message":"<text>"}`, which is
    /// the envelope shape Xiaomi uses for a refused operation. Used to prove that the real
    /// business code survives into the typed error and then into the IPC detail.
    pub device_list_rejection: Option<(i64, String)>,
    /// C16e: refuse the device list with a business rejection **until a refresh happens**.
    ///
    /// Models the *replay* variant of the live refusal (S1 in the C16e evidence): the pair the
    /// confirm payload supplied is answered with `{"code":70016}` at HTTP 200 (not a 401), and
    /// the token a refresh installs is accepted. The owner's own run was the *other* shape — a
    /// 401 whose refresh the cloud refused — so do not read this as that. This variant is what
    /// makes the bounded replay testable: the first attempt fails, the client refreshes, and
    /// the replay succeeds.
    pub device_list_rejection_until_refresh: Option<(i64, String)>,
    /// C16e: make the `pass/serviceLogin` refresh fail, so the install-time refresh falls back
    /// to the confirm payload's pair (upstream behaviour) instead of installing a new one.
    pub refresh_failure_code: Option<i64>,
    /// C16e repair R2: accept any `serviceToken` cookie instead of the most recently issued one.
    ///
    /// `check_token` normally answers **401** to a request signed with a stale token, which is
    /// what a real cloud does — but it means a `device_list` signed before a concurrent refresh
    /// and delivered after it takes the *401* path instead of the scripted business rejection.
    /// A test about the business-recovery path must not be contaminated by that second legal
    /// path, so it sets this flag: every request then reaches the scripted envelope.
    pub accept_any_service_token: bool,
    /// C16d repair R2-01: refuse the device list while **echoing the request body back** in
    /// the server message.
    ///
    /// This is the hostile case the redaction exists for: a server (or a middlebox) repeating
    /// the signed `data` payload in its error text. The mock only has the body it received, so
    /// a green test here proves the *per-request* values reach the redactor — a mechanism fed
    /// from a shared slot would be provably unable to see them.
    pub device_list_rejection_echoing_request: Option<i64>,
    /// RPC outcomes, consumed in order.
    pub rpc_outcomes: VecDeque<RpcOutcome>,
    /// Faults, consumed in order by signed API requests.
    pub faults: VecDeque<Fault>,
    /// Body returned by the signed `GET /common/app/m3u8`.
    pub m3u8_body: String,
    /// Long-poll script for the QR flow.
    pub long_poll: VecDeque<LongPollOutcome>,
    /// Credential-login script.
    pub login: LoginOutcomeScript,
    /// Whether request headers must match the upstream values.
    pub check_headers: bool,
    /// Artificial delay before answering `pass/serviceLogin` (sign-out race test).
    pub refresh_delay: Option<Duration>,
    /// QR image URL returned by the create step.
    ///
    /// `None` keeps the historical `https://qr.xiaomi.com/mock-qr.png` value. The sentinel
    /// `"loopback"` returns `http://<mock>/sso/qr.png`, which the mock serves as a synthetic
    /// PNG so the account-session tests can exercise the same-origin QR image fetch without
    /// any external host.
    pub qr_image_url: Option<String>,
}

impl Default for MockConfig {
    fn default() -> Self {
        Self {
            region: Region::Cn,
            ssecurity: SYNTHETIC_SSECURITY.to_string(),
            initial_service_token: SYNTHETIC_SERVICE_TOKEN.to_string(),
            refreshed_service_token: SYNTHETIC_REFRESHED_TOKEN.to_string(),
            require_refresh: false,
            device_pages: vec![DevicePage::single(
                "synthetic-did-0001",
                "Front door",
                "chuangmi.camera.ipc019",
            )],
            device_list_rejection: None,
            device_list_rejection_until_refresh: None,
            refresh_failure_code: None,
            accept_any_service_token: false,
            device_list_rejection_echoing_request: None,
            rpc_outcomes: VecDeque::new(),
            faults: VecDeque::new(),
            m3u8_body: "#EXTM3U\n#EXTINF:2,\nseg-0.mp4\n".to_string(),
            long_poll: VecDeque::new(),
            login: LoginOutcomeScript::Success,
            check_headers: true,
            refresh_delay: None,
            qr_image_url: None,
        }
    }
}

/// One request observed by the mock.
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    /// HTTP method.
    pub method: String,
    /// Request target (path + query).
    pub target: String,
    /// Lowercased header pairs.
    pub headers: Vec<(String, String)>,
    /// Raw body.
    pub body: Vec<u8>,
}

impl RecordedRequest {
    /// Path part of the target.
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }

    /// Query part of the target.
    pub fn query(&self) -> &str {
        self.target
            .split_once('?')
            .map(|(_, query)| query)
            .unwrap_or("")
    }

    /// Header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

struct Inner {
    config: MockConfig,
    requests: Vec<RecordedRequest>,
    violations: Vec<String>,
    refresh_count: usize,
    refreshed: bool,
    service_token: String,
    /// Cookies the next `/sso/location/*` answer must set (C16c confirm scripts); `None`
    /// keeps the historical `serviceToken` + `cUserId` behaviour.
    pending_location_cookies: Option<Vec<(String, String)>>,
}

/// Running mock server.
pub struct MockCloud {
    base_url: String,
    inner: Arc<Mutex<Inner>>,
    handle: JoinHandle<()>,
}

enum Action {
    Respond(MockResponse),
    Delay(Duration, MockResponse),
    Hang,
}

impl MockCloud {
    /// Starts the server on an ephemeral loopback port.
    pub async fn start(config: MockConfig) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("local addr");
        let base_url = format!("http://127.0.0.1:{}", address.port());
        let inner = Arc::new(Mutex::new(Inner {
            service_token: config.initial_service_token.clone(),
            config,
            requests: Vec::new(),
            violations: Vec::new(),
            refresh_count: 0,
            refreshed: false,
            pending_location_cookies: None,
        }));
        let task_inner = inner.clone();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _peer)) = listener.accept().await else {
                    break;
                };
                let connection_inner = task_inner.clone();
                tokio::spawn(async move {
                    let Some(request) = read_request(&mut stream).await else {
                        return;
                    };
                    let action = {
                        let mut guard = connection_inner.lock().expect("mock lock");
                        guard.requests.push(request.clone());
                        route(&mut guard, &request)
                    };
                    let response = match action {
                        Action::Respond(response) => response,
                        Action::Delay(delay, response) => {
                            tokio::time::sleep(delay).await;
                            response
                        }
                        Action::Hang => {
                            // Never answer; the client must hit its own timeout.
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            return;
                        }
                    };
                    let _ = write_response(&mut stream, response).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self {
            base_url,
            inner,
            handle,
        }
    }

    /// Base URL of the mock origin (`http://127.0.0.1:<port>`).
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Endpoint set pointing every host at this server.
    pub fn endpoints(&self) -> camdeck_micloud::http::EndpointSet {
        camdeck_micloud::http::EndpointSet::loopback_test(self.base_url())
            .expect("loopback endpoints")
    }

    /// Every request observed, in order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.inner.lock().expect("mock lock").requests.clone()
    }

    /// Signature/header violations. Any non-empty value must fail a "success" test.
    pub fn violations(&self) -> Vec<String> {
        self.inner.lock().expect("mock lock").violations.clone()
    }

    /// Number of `pass/serviceLogin` refreshes served.
    pub fn refresh_count(&self) -> usize {
        self.inner.lock().expect("mock lock").refresh_count
    }

    /// Number of requests whose target contains `path_substring`.
    pub fn count_requests(&self, path_substring: &str) -> usize {
        self.inner
            .lock()
            .expect("mock lock")
            .requests
            .iter()
            .filter(|request| request.target.contains(path_substring))
            .count()
    }

    /// Panics if the mock recorded any violation. Call this in every success test.
    pub fn assert_no_violations(&self) {
        let violations = self.violations();
        assert!(violations.is_empty(), "mock violations: {violations:#?}");
    }
}

impl Drop for MockCloud {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

struct MockResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl MockResponse {
    fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: value.to_string().into_bytes(),
        }
    }

    fn sso_json(value: &Value) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: format!("&&&START&&&{value}").into_bytes(),
        }
    }

    fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_string(), "text/plain".to_string())],
            body: body.into().into_bytes(),
        }
    }

    fn with_cookie(mut self, name: &str, value: &str) -> Self {
        self.headers.push((
            "set-cookie".to_string(),
            format!("{name}={value}; Path=/; HttpOnly"),
        ));
        self
    }
}

fn route(inner: &mut Inner, request: &RecordedRequest) -> Action {
    let path = request.path().to_string();
    if path == "/sso/longPolling/loginUrl" {
        return Action::Respond(qr_start(inner));
    }
    if path == "/sso/qr.png" {
        return Action::Respond(MockResponse {
            status: 200,
            headers: vec![("content-type".to_string(), "image/png".to_string())],
            body: SYNTHETIC_QR_PNG.to_vec(),
        });
    }
    if path.starts_with("/sso/lp/") {
        return Action::Respond(long_poll(inner));
    }
    if path.starts_with("/sso/location/") {
        return Action::Respond(location(inner));
    }
    if path == "/sso/pass/serviceLogin" {
        let response = service_login(inner);
        return match inner.config.refresh_delay {
            Some(delay) => Action::Delay(delay, response),
            None => Action::Respond(response),
        };
    }
    if path == "/sso/pass/serviceLoginAuth2" {
        return Action::Respond(service_login_auth2(inner));
    }
    if path.starts_with("/sso/") {
        inner.violations.push(format!("unexpected SSO path {path}"));
        return Action::Respond(MockResponse::json(404, &json!({"code": 404})));
    }

    let region_code = inner.config.region.code();
    let app_prefix = format!("/{region_code}/app");
    let business_prefix = format!("/{region_code}/business");
    if let Some(signed_path) = path.strip_prefix(&app_prefix) {
        let signed_path = signed_path.to_string();
        return signed_post(inner, &signed_path, request);
    }
    if let Some(signed_path) = path.strip_prefix(&business_prefix) {
        let signed_path = signed_path.to_string();
        return signed_get(inner, &signed_path, request);
    }
    inner.violations.push(format!(
        "request arrived for {path}, expected the {region_code} region prefix"
    ));
    Action::Respond(MockResponse::json(
        404,
        &json!({"code": 404, "message": "wrong region host"}),
    ))
}

fn host_of(inner: &Inner, request: &RecordedRequest) -> String {
    let _ = inner;
    request.header("host").unwrap_or("127.0.0.1:0").to_string()
}

fn qr_start(inner: &mut Inner) -> MockResponse {
    let request = inner.requests.last().expect("request recorded").clone();
    let base = format!("http://{}", host_of(inner, &request));
    let qr_url = match inner.config.qr_image_url.clone() {
        None => "https://qr.xiaomi.com/mock-qr.png".to_string(),
        Some(value) if value == "loopback" => format!("{base}/sso/qr.png"),
        Some(value) => value,
    };
    MockResponse::sso_json(&json!({
        "code": 0,
        "qr": qr_url,
        "loginUrl": format!("{base}/sso/login"),
        "lp": format!("{base}/sso/lp/1"),
    }))
}

fn long_poll(inner: &mut Inner) -> MockResponse {
    let request = inner.requests.last().expect("request recorded").clone();
    let outcome = inner
        .config
        .long_poll
        .pop_front()
        .unwrap_or(LongPollOutcome::Success);
    match outcome {
        LongPollOutcome::Pending(code) => MockResponse::sso_json(&json!({"code": code})),
        LongPollOutcome::TimeoutDescription => {
            MockResponse::sso_json(&json!({"code": 70021, "desc": "login timeout"}))
        }
        LongPollOutcome::Expired(code) => {
            MockResponse::sso_json(&json!({"code": code, "desc": "qr expired"}))
        }
        LongPollOutcome::HttpStatus(status) => {
            MockResponse::json(status, &json!({"code": status, "desc": "transient edge"}))
        }
        LongPollOutcome::Success => {
            let base = format!("http://{}", host_of(inner, &request));
            let ssecurity = inner.config.ssecurity.clone();
            MockResponse::sso_json(&json!({
                "code": 0,
                "userId": SYNTHETIC_USER_ID,
                "passToken": SYNTHETIC_PASS_TOKEN,
                "ssecurity": ssecurity,
                "location": format!("{base}/sso/location/qr"),
            }))
        }
        LongPollOutcome::Confirm(script) => confirm_payload(inner, &request, *script),
    }
}

/// Serves one C16c confirm payload script (body fields, location query, cookies).
fn confirm_payload(
    inner: &mut Inner,
    request: &RecordedRequest,
    script: ConfirmScript,
) -> MockResponse {
    let base = format!("http://{}", host_of(inner, request));
    let mut body = serde_json::Map::new();
    body.insert("code".to_string(), serde_json::Value::from(0));
    for (key, value) in script.body {
        body.insert(key, value);
    }
    let location = if script.include_location {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in &script.location_query {
            serializer.append_pair(name, value);
        }
        let query = serializer.finish();
        let mut url = format!("{base}/sso/location/qr");
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query);
        }
        body.insert("location".to_string(), serde_json::Value::from(url));
        true
    } else {
        false
    };
    // The followed `location` hop sets exactly the scripted cookies (empty by default so a
    // test can prove a field did *not* come from there).
    inner.pending_location_cookies = if location {
        Some(script.location_cookies.clone())
    } else {
        None
    };
    let mut response = MockResponse::sso_json(&serde_json::Value::Object(body));
    for (name, value) in &script.lp_cookies {
        response = response.with_cookie(name, value);
    }
    response
}

fn location(inner: &mut Inner) -> MockResponse {
    if let Some(cookies) = inner.pending_location_cookies.take() {
        let mut response = MockResponse::text(200, "{}");
        for (name, value) in &cookies {
            response = response.with_cookie(name, value);
        }
        return response;
    }
    let token = inner.service_token.clone();
    MockResponse::text(200, "{}")
        .with_cookie("serviceToken", &token)
        .with_cookie("cUserId", "synthetic-cuserid")
}

fn service_login(inner: &mut Inner) -> MockResponse {
    let request = inner.requests.last().expect("request recorded").clone();
    let is_refresh = request.query().contains("passive=true");
    if !is_refresh {
        // Step 1 of the credential login: hand out `_sign`/`qs` plus a session cookie.
        return MockResponse::sso_json(&json!({
            "code": 0,
            "_sign": "synthetic-sign",
            "qs": "?sid=xiaomiio&_json=true",
        }))
        .with_cookie("pass_ua", "synthetic-pass-ua");
    }
    let cookie = request.header("cookie").unwrap_or_default();
    if !cookie.contains("passToken=") {
        inner
            .violations
            .push("refresh request did not carry the passToken cookie".to_string());
        return MockResponse::sso_json(&json!({"code": 70016, "desc": "no passToken cookie"}));
    }
    // C16e: a scripted refresh failure. The SSO refuses the pass token, which is what the
    // install-time refresh must survive by falling back to the confirm payload's pair.
    if let Some(code) = inner.config.refresh_failure_code {
        inner.refresh_count += 1;
        return MockResponse::sso_json(&json!({"code": code, "desc": "refresh refused"}));
    }
    let base = format!("http://{}", host_of(inner, &request));
    inner.refresh_count += 1;
    inner.refreshed = true;
    inner.service_token = inner.config.refreshed_service_token.clone();
    let ssecurity = inner.config.ssecurity.clone();
    MockResponse::sso_json(&json!({
        "code": 0,
        "ssecurity": ssecurity,
        "location": format!("{base}/sso/location/refresh"),
    }))
}

fn service_login_auth2(inner: &mut Inner) -> MockResponse {
    let request = inner.requests.last().expect("request recorded").clone();
    let form = percent_decode_form(&String::from_utf8_lossy(&request.body));
    let has = |name: &str| form.iter().any(|(key, _)| key == name);
    if !has("user") || !has("hash") {
        inner
            .violations
            .push("login step 2 without user/hash fields".to_string());
        return MockResponse::sso_json(&json!({"code": 1, "desc": "missing fields"}));
    }
    let host = request.header("host").unwrap_or("127.0.0.1:0").to_string();
    let base = format!("http://{host}");
    match inner.config.login {
        LoginOutcomeScript::Success => login_success(inner, &base),
        LoginOutcomeScript::InvalidCredential => {
            MockResponse::sso_json(&json!({"code": 70016, "desc": "wrong credential"}))
        }
        LoginOutcomeScript::CaptchaThenSuccess => {
            if has("captcha") {
                login_success(inner, &base)
            } else {
                MockResponse::sso_json(&json!({
                    "code": 87001,
                    "captchaUrl": "https://account.xiaomi.com/mock-captcha.png",
                    "desc": "captcha required",
                }))
            }
        }
        LoginOutcomeScript::TwoFactorThenSuccess => {
            if has("verify") {
                login_success(inner, &base)
            } else {
                MockResponse::sso_json(&json!({
                    "code": 70022,
                    "notificationUrl": "https://account.xiaomi.com/mock-verify",
                    "maskedPhone": "138****0000",
                    "desc": "verification required",
                }))
            }
        }
    }
}

fn login_success(inner: &mut Inner, base: &str) -> MockResponse {
    inner.service_token = inner.config.refreshed_service_token.clone();
    let ssecurity = inner.config.ssecurity.clone();
    MockResponse::sso_json(&json!({
        "code": 0,
        "userId": SYNTHETIC_USER_ID,
        "passToken": SYNTHETIC_PASS_TOKEN,
        "ssecurity": ssecurity,
        "cUserId": "synthetic-cuserid",
        "location": format!("{base}/sso/location/refresh"),
    }))
}

fn take_fault(inner: &mut Inner) -> Option<Fault> {
    inner.config.faults.pop_front()
}

fn fault_action(fault: Fault) -> Action {
    match fault {
        Fault::Unauthorized => Action::Respond(MockResponse::json(401, &json!({"code": 401}))),
        Fault::RateLimited(seconds) => {
            let mut response = MockResponse::json(429, &json!({"code": 429}));
            response
                .headers
                .push(("retry-after".to_string(), seconds.to_string()));
            Action::Respond(response)
        }
        Fault::ServerError(status) => {
            Action::Respond(MockResponse::json(status, &json!({"code": status})))
        }
        Fault::Hang => Action::Hang,
        Fault::MalformedBody => {
            Action::Respond(MockResponse::text(200, "this-is-not-json-or-base64$$$"))
        }
    }
}

fn signed_post(inner: &mut Inner, signed_path: &str, request: &RecordedRequest) -> Action {
    if let Some(fault) = take_fault(inner) {
        return fault_action(fault);
    }
    let verified = match verify_signed(inner, request, "POST", signed_path) {
        Ok(verified) => verified,
        Err(violation) => {
            inner.violations.push(violation);
            return Action::Respond(MockResponse::json(
                401,
                &json!({"code": 401, "desc": "bad signature"}),
            ));
        }
    };
    if let Some(response) = check_token(inner, request) {
        return Action::Respond(response);
    }
    Action::Respond(match signed_path {
        "/v2/home/device_list_page" => device_list(inner, &verified.data),
        path if path.starts_with("/home/rpc/") => rpc(inner, &verified.data),
        "/miotspec/action" => MockResponse::json(
            200,
            &json!({"code": 0, "result": {"code": 0, "did": value_of(&verified.data, "params.did")}}),
        ),
        other => {
            inner
                .violations
                .push(format!("unexpected signed POST path {other}"));
            MockResponse::json(404, &json!({"code": 404}))
        }
    })
}

fn signed_get(inner: &mut Inner, signed_path: &str, request: &RecordedRequest) -> Action {
    if let Some(fault) = take_fault(inner) {
        return fault_action(fault);
    }
    if let Err(violation) = verify_signed(inner, request, "GET", signed_path) {
        inner.violations.push(violation);
        return Action::Respond(MockResponse::json(
            401,
            &json!({"code": 401, "desc": "bad signature"}),
        ));
    }
    if let Some(response) = check_token(inner, request) {
        return Action::Respond(response);
    }
    Action::Respond(match signed_path {
        "/common/app/m3u8" => MockResponse::text(200, inner.config.m3u8_body.clone()),
        other => {
            inner
                .violations
                .push(format!("unexpected signed GET path {other}"));
            MockResponse::json(404, &json!({"code": 404}))
        }
    })
}

fn check_token(inner: &Inner, request: &RecordedRequest) -> Option<MockResponse> {
    if inner.config.require_refresh && !inner.refreshed {
        return Some(MockResponse::json(
            401,
            &json!({"code": 401, "desc": "service token expired"}),
        ));
    }
    let cookie = request.header("cookie").unwrap_or_default();
    // The mock accepts the token it most recently handed out — `initial_service_token` until a
    // refresh happened, `refreshed_service_token` afterwards. That is what a real SSO does, and
    // it is what makes the C16e install-time refresh observable: a client that keeps signing
    // with the confirm payload's token is rejected, exactly like the live cloud.
    //
    // C16e repair R2: a scenario that wants *only* the scripted business envelope can turn the
    // stale-token 401 off, so the two legal retry paths (401 reuse vs business recovery) can be
    // tested independently.
    if inner.config.accept_any_service_token {
        return None;
    }
    let expected = inner.service_token.as_str();
    if !cookie.contains(&format!("serviceToken={expected}")) {
        return Some(MockResponse::json(
            401,
            &json!({"code": 401, "desc": "stale service token cookie"}),
        ));
    }
    None
}

fn device_list(inner: &mut Inner, data: &str) -> MockResponse {
    // C16d: a scripted business rejection answers with the real cloud envelope shape
    // (`{"code": <n>, "message": "..."}`, HTTP 200) so refusal mapping is tested against the
    // exact wire form Xiaomi uses, not against a synthetic error type.
    if let Some((code, message)) = inner.config.device_list_rejection.clone() {
        return MockResponse::json(200, &json!({"code": code, "message": message}));
    }
    // C16e: the *replay* variant — the confirm-payload token is refused with a
    // business code *and* HTTP 200, and the token a refresh installs is accepted.
    if let Some((code, message)) = inner.config.device_list_rejection_until_refresh.clone()
        && !inner.refreshed
    {
        return MockResponse::json(200, &json!({"code": code, "message": message}));
    }
    // C16d repair R2-01: a refusal that echoes the decoded `data` field the mock received.
    // A server (or middlebox) repeating the signed payload is the case redaction exists for.
    // `data` here is already the decoded form field (the caller passes `verified.data`), so it
    // is the same JSON text the client built and redacts. Whatever survives this message
    // reached the UI and the diagnostics log.
    if let Some(code) = inner.config.device_list_rejection_echoing_request {
        return MockResponse::json(
            200,
            &json!({"code": code, "message": format!("refused: request data was {data}")}),
        );
    }
    let value: Value = match serde_json::from_str(data) {
        Ok(value) => value,
        Err(error) => {
            inner
                .violations
                .push(format!("device list payload was not JSON: {error}"));
            return MockResponse::json(400, &json!({"code": 400}));
        }
    };
    let cursor = value
        .get("next_start_did")
        .and_then(Value::as_str)
        .map(str::to_string);
    let page_index = match &cursor {
        None => 0,
        Some(cursor) => cursor
            .strip_prefix("cursor-")
            .and_then(|index| index.parse::<usize>().ok())
            .unwrap_or(usize::MAX),
    };
    let Some(page) = inner.config.device_pages.get(page_index).cloned() else {
        inner.violations.push(format!(
            "device-list request with unknown cursor {cursor:?}"
        ));
        return MockResponse::json(400, &json!({"code": 400}));
    };
    MockResponse::json(
        200,
        &json!({
            "code": 0,
            "message": "ok",
            "result": {
                "list": page.devices,
                "has_more": page.has_more,
                "next_start_did": page.next_start_did,
            },
        }),
    )
}

fn rpc(inner: &mut Inner, data: &str) -> MockResponse {
    let value: Value = match serde_json::from_str(data) {
        Ok(value) => value,
        Err(error) => {
            inner
                .violations
                .push(format!("rpc payload was not JSON: {error}"));
            return MockResponse::json(400, &json!({"code": 400}));
        }
    };
    let method = value.get("method").and_then(Value::as_str).unwrap_or("");
    let outcome = inner
        .config
        .rpc_outcomes
        .pop_front()
        .unwrap_or(RpcOutcome::Ok);
    match outcome {
        RpcOutcome::Ok => MockResponse::json(
            200,
            &json!({"code": 0, "id": value.get("id").cloned().unwrap_or(Value::Null), "result": {}}),
        ),
        RpcOutcome::DeviceRejected(code) => MockResponse::json(
            200,
            &json!({"code": 0, "result": {"code": code, "message": format!("{method} rejected")}}),
        ),
    }
}

fn value_of(data: &str, path: &str) -> Value {
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return Value::Null;
    };
    let mut current = &value;
    for segment in path.split('.') {
        current = match current.get(segment) {
            Some(next) => next,
            None => return Value::Null,
        };
    }
    current.clone()
}

struct Verified {
    data: String,
}

/// Recomputes the client signature from the received request.
///
/// Formula (`docs/protocol/xiaomi-cloud.md` §Signing):
/// - `s_nonce = b64(sha256(b64d(ssecurity) ‖ b64d(nonce)))`
/// - `rc4_hash__ = b64(sha1("METHOD&path&data=<plaintext data>&s_nonce"))`
/// - `signature = b64(sha1("METHOD&path&data=<enc data>&rc4_hash__=<enc hash>&s_nonce"))`
fn verify_signed(
    inner: &Inner,
    request: &RecordedRequest,
    method: &str,
    signed_path: &str,
) -> Result<Verified, String> {
    let form = match method {
        "POST" => percent_decode_form(&String::from_utf8_lossy(&request.body)),
        _ => percent_decode_form(request.query()),
    };
    let get = |name: &str| {
        form.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };

    if inner.config.check_headers {
        let user_agent = request.header("user-agent").unwrap_or_default();
        if !user_agent.contains("xiaomi.smarthome") {
            return Err(format!("unexpected user agent: {user_agent}"));
        }
        if request.header("x-xiaomi-protocal-flag-cli") != Some("PROTOCAL-HTTP2") {
            return Err("missing/broken x-xiaomi-protocal-flag-cli header".to_string());
        }
        if request.header("miot-encrypt-algorithm") != Some("ENCRYPT-RC4") {
            return Err("missing/broken MIOT-ENCRYPT-ALGORITHM header".to_string());
        }
        if request.header("accept-encoding") != Some("identity") {
            return Err("accept-encoding must be identity".to_string());
        }
    }

    let data = get("data").ok_or("missing data parameter")?;
    let rc4_hash = get("rc4_hash__").ok_or("missing rc4_hash__ parameter")?;
    let signature = get("signature").ok_or("missing signature parameter")?;
    let nonce = get("_nonce").ok_or("missing _nonce parameter")?;
    let ssecurity = match method {
        "POST" => get("ssecurity").ok_or("missing ssecurity parameter")?,
        _ => inner.config.ssecurity.clone(),
    };
    if ssecurity != inner.config.ssecurity {
        return Err("ssecurity does not match the mock account".to_string());
    }

    let ssecret = base64_decode(&ssecurity).map_err(|error| format!("ssecurity: {error}"))?;
    let nonce_bytes = base64_decode(&nonce).map_err(|error| format!("nonce: {error}"))?;
    let mut hasher = Sha256::new();
    hasher.update(&ssecret);
    hasher.update(&nonce_bytes);
    let s_nonce = base64_encode(hasher.finalize().as_slice());

    let key = base64_decode(&s_nonce).map_err(|error| format!("s_nonce: {error}"))?;
    let data_plain = rc4_drop1024(
        &key,
        &base64_decode(&data).map_err(|error| format!("data: {error}"))?,
    )
    .map_err(|error| format!("data rc4: {error}"))?;
    let data_plain = String::from_utf8(data_plain).map_err(|_| "data is not UTF-8")?;

    let expected_hash = base64_encode(
        Sha1::digest(format!("{method}&{signed_path}&data={data_plain}&{s_nonce}").as_bytes())
            .as_slice(),
    );
    let received_hash = String::from_utf8(
        rc4_drop1024(
            &key,
            &base64_decode(&rc4_hash).map_err(|error| format!("rc4_hash__: {error}"))?,
        )
        .map_err(|error| format!("rc4_hash__ rc4: {error}"))?,
    )
    .map_err(|_| "rc4_hash__ is not UTF-8")?;
    if received_hash != expected_hash {
        return Err(format!(
            "rc4_hash__ mismatch: got {received_hash}, expected {expected_hash}"
        ));
    }

    let mut pairs = [("data", data.as_str()), ("rc4_hash__", rc4_hash.as_str())];
    pairs.sort_by(|left, right| left.0.cmp(right.0));
    let mut raw = format!("{method}&{signed_path}");
    for (key_name, value) in pairs {
        raw.push('&');
        raw.push_str(key_name);
        raw.push('=');
        raw.push_str(value);
    }
    raw.push('&');
    raw.push_str(&s_nonce);
    let expected_signature = base64_encode(Sha1::digest(raw.as_bytes()).as_slice());
    if signature != expected_signature {
        return Err(format!(
            "signature mismatch: got {signature}, expected {expected_signature}"
        ));
    }

    Ok(Verified {
        data: data_plain.to_string(),
    })
}

/// Percent-decodes `application/x-www-form-urlencoded` data (`+` = space).
pub fn percent_decode_form(input: &str) -> Vec<(String, String)> {
    input
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    Err(_) => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_header_end(&buffer) {
            let header_text = String::from_utf8_lossy(&buffer[..position]).to_string();
            let mut lines = header_text.split("\r\n");
            let request_line = lines.next()?;
            let mut parts = request_line.split_whitespace();
            let method = parts.next()?.to_string();
            let target = parts.next()?.to_string();
            let mut headers = Vec::new();
            for line in lines {
                if let Some((name, value)) = line.split_once(':') {
                    headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
                }
            }
            let content_length = headers
                .iter()
                .find(|(name, _)| name == "content-length")
                .and_then(|(_, value)| value.parse::<usize>().ok())
                .unwrap_or(0);
            let mut body = buffer[position + 4..].to_vec();
            while body.len() < content_length {
                let read = stream.read(&mut chunk).await.ok()?;
                if read == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..read]);
            }
            body.truncate(content_length);
            return Some(RecordedRequest {
                method,
                target,
                headers,
                body,
            });
        }
        if buffer.len() > 1 << 20 {
            return None;
        }
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

async fn write_response(
    stream: &mut tokio::net::TcpStream,
    response: MockResponse,
) -> std::io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    };
    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        response.status,
        response.body.len()
    );
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&response.body).await?;
    stream.flush().await
}

/// Sends a raw HTTP/1.1 request and returns `(status, body)`.///
/// Used by the tampering test: it must be able to send a signature the client would never
/// produce, to prove the mock really verifies signatures.
pub async fn send_raw_request(
    base_url: &str,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let address = base_url
        .trim_start_matches("http://")
        .parse::<std::net::SocketAddr>()
        .expect("loopback address");
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect mock");
    let mut request = format!("{method} {target} HTTP/1.1\r\nHost: {address}\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    request.push_str("Connection: close\r\n\r\n");
    request.push_str(body);
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write raw request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("read response");
    let text = String::from_utf8_lossy(&response).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, body.to_string())
}

// --- client helpers ---------------------------------------------------------------

/// Synthetic credential set for the mock account, fresh as of "now".
///
/// The issue time is the real clock because the client refreshes proactively once its
/// schedule elapses; a hard-coded 2023 timestamp would make every scenario start with a
/// refresh.
pub fn test_credentials() -> Credentials {
    Credentials::from_login(
        SYNTHETIC_USER_ID,
        Some(SYNTHETIC_PASS_TOKEN),
        Some(SYNTHETIC_SERVICE_TOKEN),
        SYNTHETIC_SSECURITY,
        camdeck_micloud::SystemClock.now_ms(),
    )
    .expect("synthetic credentials")
}

/// Credential set whose proactive refresh horizon has already elapsed.
pub fn stale_test_credentials() -> Credentials {
    Credentials::from_login(
        SYNTHETIC_USER_ID,
        Some(SYNTHETIC_PASS_TOKEN),
        Some(SYNTHETIC_SERVICE_TOKEN),
        SYNTHETIC_SSECURITY,
        camdeck_micloud::SystemClock.now_ms() - 86_400_000,
    )
    .expect("synthetic credentials")
}

/// Fast, deterministic retry policy for tests.
pub fn test_retry_policy() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 3,
        base_delay: Duration::from_millis(10),
        max_delay: Duration::from_millis(50),
        jitter: false,
    }
}

/// Real reqwest transport pointed at a loopback mock (no TLS is involved; the transport
/// is the production one, only the endpoint set is a test double).
pub fn test_transport(
    request_timeout: Duration,
) -> std::sync::Arc<dyn camdeck_micloud::HttpTransport> {
    std::sync::Arc::new(
        camdeck_micloud::http::ReqwestTransport::new(Timeouts {
            connect: Duration::from_secs(2),
            request: request_timeout,
        })
        .expect("reqwest transport"),
    )
}

/// Builds a client against `mock` with synthetic credentials.
pub fn test_client(mock: &MockCloud, region: Region, request_timeout: Duration) -> MiCloudClient {
    test_client_with(
        mock,
        region,
        test_credentials(),
        request_timeout,
        test_retry_policy(),
    )
}

/// Builds a client with explicit credentials, timeouts and retry policy.
pub fn test_client_with(
    mock: &MockCloud,
    region: Region,
    credentials: Credentials,
    request_timeout: Duration,
    retry: RetryPolicy,
) -> MiCloudClient {
    MiCloudClient::builder()
        .endpoints(mock.endpoints())
        .transport(test_transport(request_timeout))
        .region(region)
        .retry(retry)
        .credentials(credentials)
        .build()
        .expect("client")
}

/// Region used by the successful scenarios.
pub fn client_config() -> ClientConfig {
    ClientConfig::default()
}

/// Convenience: the auth cookie a signed request must carry.
pub fn expected_cookie(service_token: &str) -> String {
    format!("serviceToken={service_token}")
}

/// The device-list page-1 payload JSON exactly as the client signs it.
pub fn device_list_payload_json() -> String {
    camdeck_micloud::client::DeviceListPageRequest::new(None)
        .to_json()
        .expect("device list payload")
}
