#![allow(clippy::field_reassign_with_default)] // scenarios set one field at a time; struct-update syntax hurts readability
//! QR login state machine against the mock SSO endpoints.

mod support;

use camdeck_micloud::http::ReqwestTransport;
use camdeck_micloud::{
    CloudError, QrLoginSession, QrPollOutcome, QrStatus, SsoContext, SystemClock, Timeouts,
};
use std::sync::Arc;
use std::time::Duration;
use support::{
    LongPollOutcome, MockCloud, MockConfig, SYNTHETIC_PASS_TOKEN, SYNTHETIC_SERVICE_TOKEN,
    SYNTHETIC_SSECURITY, SYNTHETIC_USER_ID,
};

fn sso_context(mock: &MockCloud) -> SsoContext {
    SsoContext::new(
        Arc::new(
            ReqwestTransport::new(Timeouts {
                connect: Duration::from_secs(2),
                request: Duration::from_secs(3),
            })
            .expect("transport"),
        ),
        mock.endpoints(),
        Timeouts {
            connect: Duration::from_secs(2),
            request: Duration::from_secs(3),
        },
        Arc::new(SystemClock),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qr_login_completes_after_transient_codes_and_a_timeout_description() {
    let mut config = MockConfig::default();
    config.long_poll = vec![
        LongPollOutcome::Pending(70016),
        LongPollOutcome::Pending(87001),
        LongPollOutcome::TimeoutDescription,
        LongPollOutcome::Success,
    ]
    .into();
    let mock = MockCloud::start(config).await;
    let mut session = QrLoginSession::new(sso_context(&mock)).expect("session");

    let start = session.start().await.expect("qr start");
    assert_eq!(start.qr_url, "https://qr.xiaomi.com/mock-qr.png");
    assert_eq!(session.status(), QrStatus::Waiting);
    // The public projection never carries a token.
    let info = session.info();
    let debug = format!("{info:?}");
    assert!(!debug.contains(SYNTHETIC_PASS_TOKEN), "{debug}");
    assert!(!debug.contains(SYNTHETIC_SERVICE_TOKEN), "{debug}");

    let credentials = session
        .wait_for_result(Duration::from_secs(20))
        .await
        .expect("login completes");
    assert_eq!(credentials.user_id(), SYNTHETIC_USER_ID);
    assert_eq!(credentials.expose_pass_token(), Some(SYNTHETIC_PASS_TOKEN));
    assert_eq!(
        credentials.expose_service_token(),
        Some(SYNTHETIC_SERVICE_TOKEN),
        "serviceToken is scraped from the location Set-Cookie"
    );
    assert_eq!(
        credentials.expose_ssecurity_b64(),
        Some(SYNTHETIC_SSECURITY)
    );
    assert_eq!(session.status(), QrStatus::Success);
    assert_eq!(mock.count_requests("/sso/location/qr"), 1);
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qr_login_reports_expired_when_the_server_expires_the_session() {
    let mut config = MockConfig::default();
    config.long_poll = vec![LongPollOutcome::Expired(70023)].into();
    let mock = MockCloud::start(config).await;
    let mut session = QrLoginSession::new(sso_context(&mock)).expect("session");
    session.start().await.expect("qr start");

    let error = session
        .wait_for_result(Duration::from_secs(5))
        .await
        .expect_err("expired");
    assert_eq!(error.class(), camdeck_micloud::ErrorClass::QrExpired);
    assert_eq!(session.status(), QrStatus::Expired);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_single_poll_step_reports_waiting_then_success() {
    let mut config = MockConfig::default();
    config.long_poll = vec![LongPollOutcome::Success].into();
    let mock = MockCloud::start(config).await;
    let mut session = QrLoginSession::new(sso_context(&mock)).expect("session");
    session.start().await.expect("qr start");
    let outcome = session.poll_once().await.expect("poll");
    assert_eq!(outcome, QrPollOutcome::Success);
    assert!(session.take_credentials().is_some());
    assert!(session.take_credentials().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_poll_survives_http_error_statuses() {
    // C06-R06: a real HTTP-status long-poll failure (5xx, 429) must keep the session
    // polling, matching upstream's `except URLError: sleep; continue`
    // (`micloud.py:218-227`). This runs over the real transport + loopback mock.
    let mut config = MockConfig::default();
    config.long_poll = vec![
        LongPollOutcome::HttpStatus(503),
        LongPollOutcome::HttpStatus(429),
        LongPollOutcome::Success,
    ]
    .into();
    let mock = MockCloud::start(config).await;
    let mut session = QrLoginSession::new(sso_context(&mock)).expect("session");
    session.start().await.expect("qr start");

    assert_eq!(
        session.poll_once().await.expect("503 is transient"),
        QrPollOutcome::Waiting
    );
    assert_eq!(session.status(), QrStatus::Waiting);
    assert_eq!(
        session.poll_once().await.expect("429 is transient"),
        QrPollOutcome::Waiting
    );
    assert_eq!(
        session.poll_once().await.expect("then success"),
        QrPollOutcome::Success
    );
    let credentials = session.take_credentials().expect("credentials");
    assert_eq!(credentials.user_id(), SYNTHETIC_USER_ID);
    assert_eq!(
        mock.count_requests("/sso/lp/"),
        3,
        "three long-polls: two HTTP errors and the success"
    );
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_qr_session_is_reported_as_expired() {
    let mock = MockCloud::start(MockConfig::default()).await;
    let mut session = QrLoginSession::new(sso_context(&mock)).expect("session");
    session.start().await.expect("qr start");
    session.cancel();
    let error = session
        .wait_for_result(Duration::from_secs(5))
        .await
        .expect_err("cancelled");
    assert!(matches!(error, CloudError::QrExpired));
}
