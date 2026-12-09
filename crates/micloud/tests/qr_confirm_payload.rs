//! C16c: tolerant QR confirm-payload extraction, redacted diagnostics and reason mapping.
//!
//! The owner's live scan of the try build hit "本机登录组件未就绪" (`not_configured`) because
//! the confirm payload did not carry every field at the top level of the JSON body, and the
//! old extractor read `userId`/`passToken`/`ssecurity`/`location` from the body only and
//! `serviceToken` from the cookie jar only. These tests drive the C06 verifying mock cloud
//! with a scripted confirm payload and prove:
//!
//! * each documented source works (body / `location` query / cookie jar),
//! * a missing required field becomes `failed` + `protocol` with a redacted detail and one
//!   bounded names-only diagnostic line — never `not_configured`,
//! * the diagnostic line contains no token or account-id value,
//! * the previous body-only payload still confirms (regression), and
//! * a finished session maps to `expired` + `timeout` (session reason, not a broken local
//!   component).
//!
//! No test contacts the network: everything goes through the loopback mock.

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use camdeck_micloud::device::DeviceProfileCatalog;
use camdeck_micloud::{
    AccountSession, LoginDiagnostics, QrFailureReason, QrLoginState, Region, SystemClock,
};
use camdeck_security::SecretStore;
use camdeck_security::store::MemorySecretStore;
use support::{
    ConfirmScript, LongPollOutcome, MockCloud, MockConfig, SYNTHETIC_PASS_TOKEN,
    SYNTHETIC_SERVICE_TOKEN, SYNTHETIC_SSECURITY, SYNTHETIC_USER_ID, test_transport,
};

const TRANSPORT_TIMEOUT: Duration = Duration::from_secs(3);

/// Captures the redacted diagnostic lines the session records.
#[derive(Debug, Default)]
struct CaptureDiagnostics {
    lines: Mutex<Vec<String>>,
    // Appended marker: proves a line contains no payload value.
    records: AtomicUsize,
}

impl CaptureDiagnostics {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().expect("diagnostics lock").clone()
    }
}

impl LoginDiagnostics for CaptureDiagnostics {
    fn record(&self, line: &str) {
        self.records.fetch_add(1, Ordering::SeqCst);
        self.lines
            .lock()
            .expect("diagnostics lock")
            .push(line.to_string());
    }
}

fn new_store() -> Arc<dyn SecretStore> {
    Arc::new(MemorySecretStore::default())
}

fn qr_mock(long_poll: Vec<LongPollOutcome>) -> MockConfig {
    MockConfig {
        qr_image_url: Some("loopback".to_string()),
        long_poll: long_poll.into(),
        ..Default::default()
    }
}

fn session_with(mock: &MockCloud, diagnostics: Arc<CaptureDiagnostics>) -> AccountSession {
    AccountSession::new(
        new_store(),
        test_transport(TRANSPORT_TIMEOUT),
        Arc::new(SystemClock),
        Region::Cn,
        DeviceProfileCatalog::empty(),
    )
    .with_endpoints(mock.endpoints())
    .with_login_diagnostics(diagnostics)
}

/// The exact payload shape the pre-C16c code expected: the three identity fields at the top
/// level of the body and `serviceToken` as a cookie on the followed `location` hop (which is
/// how the historical `LongPollOutcome::Success` mock answer behaved).
fn legacy_body_only_payload() -> ConfirmScript {
    ConfirmScript::body_only()
        .with_body("userId", SYNTHETIC_USER_ID)
        .with_body("passToken", SYNTHETIC_PASS_TOKEN)
        .with_body("ssecurity", SYNTHETIC_SSECURITY)
        .with_location_cookie("serviceToken", SYNTHETIC_SERVICE_TOKEN)
}

/// The live-shaped payload: no `ssecurity`/`passToken`/`userId`/`serviceToken` at the top
/// level; `ssecurity` arrives as a `location` query parameter, `passToken` as a cookie on
/// the confirm response, `serviceToken` as a cookie on the followed `location` hop, and the
/// account id as `cUserId`.
fn live_shaped_payload() -> ConfirmScript {
    // C16e repair R1: the identity is `userId`. This fixture used `cUserId` until the repair,
    // which was wrong twice over: upstream reads only `str(data.get("userId", ""))`, and a
    // `cUserId` sent as `userId` makes `serviceLogin` answer `70016`. The shape is synthetic
    // (no real payload was ever captured), so it now models a payload that upstream can use.
    ConfirmScript::body_only()
        .with_body("userId", SYNTHETIC_USER_ID)
        .with_location_query("ssecurity", SYNTHETIC_SSECURITY)
        .with_lp_cookie("passToken", SYNTHETIC_PASS_TOKEN)
        .with_location_cookie("serviceToken", SYNTHETIC_SERVICE_TOKEN)
}

/// One script that puts one field in the tested source and the rest in the body.
fn payload_with_ssecurity_in(source: &str) -> ConfirmScript {
    let body = ConfirmScript::body_only()
        .with_body("userId", SYNTHETIC_USER_ID)
        .with_body("passToken", SYNTHETIC_PASS_TOKEN)
        .with_body("serviceToken", SYNTHETIC_SERVICE_TOKEN);
    match source {
        "body" => body.with_body("ssecurity", SYNTHETIC_SSECURITY),
        "location" => body.with_location_query("ssecurity", SYNTHETIC_SSECURITY),
        "cookie" => body.with_lp_cookie("ssecurity", SYNTHETIC_SSECURITY),
        other => panic!("unknown source {other}"),
    }
}

async fn confirm_poll(
    diagnostics: Arc<CaptureDiagnostics>,
    script: ConfirmScript,
) -> (camdeck_micloud::QrLoginPoll, AccountSession, MockCloud) {
    let mock = MockCloud::start(qr_mock(vec![LongPollOutcome::Confirm(Box::new(script))])).await;
    let session = session_with(&mock, diagnostics);
    let start = session.start_qr().await.expect("qr start");
    let poll = session
        .poll_qr(&start.session_id)
        .await
        .expect("typed poll");
    (poll, session, mock)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn previous_body_only_confirm_payload_still_works() {
    // Regression: the payload the pre-C16c code was written for must keep confirming.
    let diagnostics = CaptureDiagnostics::new();
    let (poll, session, mock) = confirm_poll(diagnostics, legacy_body_only_payload()).await;
    assert_eq!(poll.state, QrLoginState::Confirmed);
    assert_eq!(poll.failure, None);
    assert_eq!(poll.detail, None);
    assert!(session.status().signed_in);
    assert_eq!(poll.account.expect("account").account_id, SYNTHETIC_USER_ID);
    assert!(mock.violations().is_empty(), "{:?}", mock.violations());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_shaped_confirm_payload_across_body_location_and_cookies_confirms() {
    // This is the shape the owner's live scan hit: the old extractor found an empty
    // `ssecurity`, returned `NotConfigured` and the UI said "本机登录组件未就绪".
    let diagnostics = CaptureDiagnostics::new();
    let (poll, session, mock) = confirm_poll(diagnostics, live_shaped_payload()).await;
    assert_eq!(
        poll.state,
        QrLoginState::Confirmed,
        "live-shaped payload must confirm: {poll:?}"
    );
    assert_eq!(poll.failure, None);
    assert!(
        session.status().signed_in,
        "the extracted token set must be usable"
    );
    assert_eq!(poll.account.expect("account").account_id, SYNTHETIC_USER_ID);
    // The device list is signed with the extracted `ssecurity`/`serviceToken`.
    session.devices(true).await.expect("device list");
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ssecurity_is_extracted_from_every_documented_source() {
    for source in ["body", "location", "cookie"] {
        let diagnostics = CaptureDiagnostics::new();
        let (poll, session, mock) =
            confirm_poll(diagnostics, payload_with_ssecurity_in(source)).await;
        assert_eq!(poll.state, QrLoginState::Confirmed, "source {source}");
        assert!(session.status().signed_in, "source {source}");
        session.devices(true).await.expect("signed device list");
        mock.assert_no_violations();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pass_token_is_extracted_from_body_or_cookie() {
    let body = ConfirmScript::body_only()
        .with_body("userId", SYNTHETIC_USER_ID)
        .with_body("ssecurity", SYNTHETIC_SSECURITY)
        .with_body("serviceToken", SYNTHETIC_SERVICE_TOKEN)
        .with_body("passToken", SYNTHETIC_PASS_TOKEN);
    let cookie = ConfirmScript::body_only()
        .with_body("userId", SYNTHETIC_USER_ID)
        .with_body("ssecurity", SYNTHETIC_SSECURITY)
        .with_body("serviceToken", SYNTHETIC_SERVICE_TOKEN)
        .with_lp_cookie("passToken", SYNTHETIC_PASS_TOKEN);
    for script in [body, cookie] {
        let diagnostics = CaptureDiagnostics::new();
        let (poll, session, mock) = confirm_poll(diagnostics, script).await;
        assert_eq!(poll.state, QrLoginState::Confirmed);
        assert!(session.status().signed_in);
        // The engine plan needs the pass token; it must be present (and never printed).
        session.devices(false).await.expect("device list");
        let plan = session.stream_plan().expect("plan");
        assert!(plan.is_some(), "a confirmed session has a stream plan");
        mock.assert_no_violations();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn user_id_is_extracted_from_the_user_id_field_only() {
    // C16e repair R1: `userId` (body or cookie) is the identity. Nothing else is.
    let base = || {
        ConfirmScript::body_only()
            .with_body("passToken", SYNTHETIC_PASS_TOKEN)
            .with_body("ssecurity", SYNTHETIC_SSECURITY)
            .with_body("serviceToken", SYNTHETIC_SERVICE_TOKEN)
    };
    let variants = [
        ("body userId", base().with_body("userId", SYNTHETIC_USER_ID)),
        (
            "cookie userId",
            base().with_lp_cookie("userId", SYNTHETIC_USER_ID),
        ),
    ];
    for (label, script) in variants {
        let diagnostics = CaptureDiagnostics::new();
        let (poll, session, mock) = confirm_poll(diagnostics, script).await;
        assert_eq!(poll.state, QrLoginState::Confirmed, "{label}");
        assert_eq!(
            poll.account.expect("account").account_id,
            SYNTHETIC_USER_ID,
            "{label}"
        );
        assert!(session.status().signed_in, "{label}");
        mock.assert_no_violations();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_c_user_id_is_never_substituted_for_the_user_id() {
    // C16e repair R1 (the leading hypothesis for the owner's fresh-scan bounce): the confirm
    // payload carries `userId` as a JSON number, the strict accessor misses it, and the C16c
    // precedence fell back to `cUserId` — a **different identifier**. That value became the
    // account id and was sent as `serviceLogin?...&userId=<cUserId>`, which SSO refuses with
    // `70016`; the failure then looked exactly like "the token is stale".
    //
    // A payload with only `cUserId` must therefore fail *legibly*: `missing=userId`, with the
    // present key names in the redacted detail, and no attempt to sign in with a wrong id.
    let base = || {
        ConfirmScript::body_only()
            .with_body("passToken", SYNTHETIC_PASS_TOKEN)
            .with_body("ssecurity", SYNTHETIC_SSECURITY)
            .with_body("serviceToken", SYNTHETIC_SERVICE_TOKEN)
    };
    let variants = [
        (
            "body cUserId",
            base().with_body("cUserId", SYNTHETIC_USER_ID),
        ),
        (
            "cookie cUserId",
            base().with_location_cookie("cUserId", SYNTHETIC_USER_ID),
        ),
    ];
    for (label, script) in variants {
        let diagnostics = CaptureDiagnostics::new();
        let (poll, session, mock) = confirm_poll(Arc::clone(&diagnostics), script).await;
        assert_eq!(poll.state, QrLoginState::Failed, "{label}");
        assert_eq!(poll.failure, Some(QrFailureReason::Protocol), "{label}");
        let detail = poll.detail.clone().unwrap_or_default();
        assert!(
            detail.contains("missing=userId"),
            "{label}: the detail must name userId, got {detail:?}"
        );
        assert!(
            detail.contains("cUserId"),
            "{label}: the detail must show that cUserId was what was present, got {detail:?}"
        );
        assert!(
            !session.status().signed_in,
            "{label}: no session may be installed"
        );
        // The login log carries the same names-only diagnosis.
        let lines = diagnostics.lines();
        assert!(
            lines.iter().any(|line| line.contains("missing=userId")),
            "{label}: expected a missing=userId line, got {lines:?}"
        );
        // And no refresh was ever attempted with the substituted id.
        assert_eq!(
            mock.count_requests("/sso/pass/serviceLogin"),
            0,
            "{label}: a wrong identity must never reach serviceLogin"
        );
        mock.assert_no_violations();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn service_token_is_extracted_from_cookie_or_body() {
    let common = || {
        ConfirmScript::body_only()
            .with_body("userId", SYNTHETIC_USER_ID)
            .with_body("passToken", SYNTHETIC_PASS_TOKEN)
            .with_body("ssecurity", SYNTHETIC_SSECURITY)
    };
    let cookie = common().with_location_cookie("serviceToken", SYNTHETIC_SERVICE_TOKEN);
    let body = common().with_body("serviceToken", SYNTHETIC_SERVICE_TOKEN);
    for script in [cookie, body] {
        let diagnostics = CaptureDiagnostics::new();
        let (poll, session, mock) = confirm_poll(diagnostics, script).await;
        assert_eq!(poll.state, QrLoginState::Confirmed);
        assert!(session.status().signed_in);
        session.devices(true).await.expect("signed device list");
        mock.assert_no_violations();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_missing_required_field_is_protocol_with_redacted_detail_and_one_line() {
    // One missing field at a time: the reason must be `protocol` (not `not_configured`),
    // the detail names the missing field, and exactly one bounded diagnostic line is
    // written — containing names only, no token or account-id value.
    let cases: [(&str, ConfirmScript); 4] = [
        (
            "userId",
            ConfirmScript::body_only()
                .with_body("passToken", SYNTHETIC_PASS_TOKEN)
                .with_body("ssecurity", SYNTHETIC_SSECURITY)
                .with_body("serviceToken", SYNTHETIC_SERVICE_TOKEN),
        ),
        (
            "passToken",
            ConfirmScript::body_only()
                .with_body("userId", SYNTHETIC_USER_ID)
                .with_body("ssecurity", SYNTHETIC_SSECURITY)
                .with_body("serviceToken", SYNTHETIC_SERVICE_TOKEN),
        ),
        (
            "ssecurity",
            ConfirmScript::body_only()
                .with_body("userId", SYNTHETIC_USER_ID)
                .with_body("passToken", SYNTHETIC_PASS_TOKEN)
                .with_body("serviceToken", SYNTHETIC_SERVICE_TOKEN),
        ),
        (
            "serviceToken",
            ConfirmScript::body_only()
                .with_body("userId", SYNTHETIC_USER_ID)
                .with_body("passToken", SYNTHETIC_PASS_TOKEN)
                .with_body("ssecurity", SYNTHETIC_SSECURITY),
        ),
    ];
    for (missing, script) in cases {
        let diagnostics = CaptureDiagnostics::new();
        let (poll, session, mock) = confirm_poll(Arc::clone(&diagnostics), script).await;
        assert_eq!(poll.state, QrLoginState::Failed, "{missing}");
        assert_eq!(
            poll.failure,
            Some(QrFailureReason::Protocol),
            "{missing}: the payload shape is a protocol failure, not local configuration"
        );
        let detail = poll.detail.expect("redacted detail");
        assert!(detail.contains(&format!("missing={missing}")), "{detail}");
        assert!(detail.contains("body_keys=["), "{detail}");
        assert!(detail.contains("cookies=["), "{detail}");
        assert!(!detail.contains(SYNTHETIC_PASS_TOKEN), "{detail}");
        assert!(!detail.contains(SYNTHETIC_SERVICE_TOKEN), "{detail}");
        assert!(!detail.contains(SYNTHETIC_SSECURITY), "{detail}");
        assert!(!detail.contains(SYNTHETIC_USER_ID), "{detail}");
        assert!(!session.status().signed_in);

        let lines = diagnostics.lines();
        assert_eq!(lines.len(), 1, "one line per failure: {lines:?}");
        let line = &lines[0];
        assert!(line.contains("stage=confirm_payload"), "{line}");
        assert!(line.contains("class=protocol"), "{line}");
        assert!(line.contains("stage=confirm_payload"), "{line}");
        assert!(line.contains(&format!("missing={missing}")), "{line}");
        assert!(line.len() <= 512 + 8, "bounded line, got {}", line.len());
        for value in [
            SYNTHETIC_PASS_TOKEN,
            SYNTHETIC_SERVICE_TOKEN,
            SYNTHETIC_SSECURITY,
            SYNTHETIC_USER_ID,
        ] {
            assert!(
                !line.contains(value),
                "diagnostic line leaked a value: {line}"
            );
        }
        mock.assert_no_violations();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finished_session_maps_to_expired_timeout_with_a_session_diagnostic() {
    let diagnostics = CaptureDiagnostics::new();
    let mock = MockCloud::start(qr_mock(vec![LongPollOutcome::Success])).await;
    let session = session_with(&mock, Arc::clone(&diagnostics));
    let start = session.start_qr().await.expect("qr start");

    // A session id that was never created: expired + timeout, never not_configured.
    let unknown = session.poll_qr("not-a-session").await.expect("typed poll");
    assert_eq!(unknown.state, QrLoginState::Expired);
    assert_eq!(unknown.failure, Some(QrFailureReason::Timeout));
    assert_eq!(unknown.detail, None);

    // Confirm once, then poll the same (now finished) session again.
    let confirmed = session.poll_qr(&start.session_id).await.expect("confirm");
    assert_eq!(confirmed.state, QrLoginState::Confirmed);
    let after = session
        .poll_qr(&start.session_id)
        .await
        .expect("typed poll");
    assert_eq!(after.state, QrLoginState::Expired);
    assert_eq!(after.failure, Some(QrFailureReason::Timeout));
    assert_eq!(after.detail, None);

    // C16e adds a second line *type* to this log: `stage=install_refresh` (which token source
    // the confirmed login installed). The assertion below is about the session-lifecycle lines,
    // so it counts those explicitly rather than assuming the file holds only one stage.
    let lines = diagnostics
        .lines()
        .into_iter()
        .filter(|line| line.contains("stage=session_lifecycle"))
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 2, "one line per ended-session poll: {lines:?}");
    for line in &lines {
        assert!(line.contains("stage=session_lifecycle"), "{line}");
        // The log carries the *mapped* reason (`timeout`: scan again), never
        // `not_configured`, so a finished session cannot read as a broken component.
        assert!(line.contains("class=timeout"), "{line}");
        assert!(!line.contains("class=not_configured"), "{line}");
    }
    for value in [SYNTHETIC_USER_ID, SYNTHETIC_PASS_TOKEN] {
        assert!(lines.iter().all(|line| !line.contains(value)), "{lines:?}");
    }
    mock.assert_no_violations();
}
