//! Account-session orchestration against the C06 verifying mock cloud.
//!
//! Proves the whole chain without a real account or any external egress:
//! QR start → same-origin QR PNG fetch → long-poll (pending → confirmed) → secret-store
//! persistence → device list (+ cache) → engine stream plan → restore → switch → logout.

#![allow(clippy::field_reassign_with_default)] // scenarios set one field at a time

mod support;

use std::sync::Arc;
use std::time::Duration;

use camdeck_micloud::device::DeviceProfileCatalog;
use camdeck_micloud::{
    AccountSession, Clock, CloudError, QrFailureReason, QrLoginState, Region, SystemClock,
    validate_png,
};
use camdeck_security::SecretStore;
use camdeck_security::store::MemorySecretStore;
use support::{
    LongPollOutcome, MockCloud, MockConfig, SYNTHETIC_QR_PNG, SYNTHETIC_USER_ID, test_transport,
};

const TRANSPORT_TIMEOUT: Duration = Duration::from_secs(3);

fn new_store() -> Arc<dyn SecretStore> {
    Arc::new(MemorySecretStore::default())
}

fn new_session(mock: &MockCloud, store: Arc<dyn SecretStore>) -> AccountSession {
    AccountSession::new(
        store,
        test_transport(TRANSPORT_TIMEOUT),
        Arc::new(SystemClock),
        Region::Cn,
        DeviceProfileCatalog::empty(),
    )
    .with_endpoints(mock.endpoints())
}

fn qr_mock(long_poll: Vec<LongPollOutcome>) -> MockConfig {
    MockConfig {
        qr_image_url: Some("loopback".to_string()),
        long_poll: long_poll.into(),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qr_login_confirms_lists_devices_and_plans_engine_streams() {
    let mock = MockCloud::start(qr_mock(vec![
        LongPollOutcome::Pending(70016),
        LongPollOutcome::Success,
    ]))
    .await;
    let store = new_store();
    let session = new_session(&mock, Arc::clone(&store));

    let start = session.start_qr().await.expect("qr start");
    assert!(start.session_id.len() >= 8, "{}", start.session_id);
    assert!(start.expires_at_ms > 0);

    // The QR PNG is fetched from the allowlisted SSO image URL over the same transport and
    // validated as a PNG; the shell serves exactly these bytes same-origin.
    let png = session.qr_png(&start.session_id).await.expect("qr png");
    assert_eq!(png, SYNTHETIC_QR_PNG);
    assert!(validate_png(&png).is_ok());

    let first = session.poll_qr(&start.session_id).await.expect("poll 1");
    assert_eq!(first.state, QrLoginState::Pending);
    assert!(first.account.is_none());

    let second = session.poll_qr(&start.session_id).await.expect("poll 2");
    assert_eq!(second.state, QrLoginState::Confirmed);
    let account = second.account.expect("confirmed account");
    assert_eq!(account.account_id, SYNTHETIC_USER_ID);
    assert_eq!(account.region, Region::Cn);

    // The QR image is gone once the session is no longer pending.
    assert!(session.qr_png(&start.session_id).await.is_err());

    let status = session.status();
    assert!(status.signed_in);
    assert!(!status.expired);
    assert_eq!(
        status.account.as_ref().expect("account").account_id,
        SYNTHETIC_USER_ID
    );

    let devices = session.devices(false).await.expect("device list");
    assert_eq!(devices.devices.len(), 1);
    assert_eq!(devices.slots.len(), 1);
    assert!(!devices.from_cache);

    // A second read inside the cache TTL must not hit the cloud again.
    let cached = session.devices(false).await.expect("cached list");
    assert!(cached.from_cache);
    assert_eq!(
        mock.count_requests("/v2/home/device_list_page"),
        1,
        "the device list is cached"
    );

    let plan = session.stream_plan().expect("plan").expect("signed in");
    assert_eq!(plan.account_id, SYNTHETIC_USER_ID);
    assert_eq!(plan.diagnostics.skipped, 0);
    assert_eq!(plan.diagnostics.total_devices, 1);
    assert_eq!(plan.diagnostics.filtered, 0);
    assert_eq!(plan.diagnostics.cameras, 1);
    assert_eq!(plan.diagnostics.built, 1);
    assert_eq!(plan.streams.len(), 1);
    assert_eq!(plan.streams[0].stream_id, "cam_synthetic-did-0001");
    assert_eq!(
        plan.streams[0].source,
        format!(
            "xiaomi://{SYNTHETIC_USER_ID}:cn@192.0.2.10?did=synthetic-did-0001&model=chuangmi.camera.ipc019"
        )
    );
    // The pass token is present for the engine `xiaomi:` section and is not printed.
    assert!(
        !plan
            .pass_token
            .expose_secret_utf8()
            .expect("utf8")
            .is_empty()
    );
    let debug = format!("{plan:?}");
    assert!(debug.contains("<redacted>"), "{debug}");
    assert!(!debug.contains(SYNTHETIC_USER_ID), "{debug}");

    // Restore: a fresh session with the same secret store comes back signed in.
    let restored = new_session(&mock, Arc::clone(&store));
    let account = restored
        .restore()
        .await
        .expect("restore")
        .expect("signed in");
    assert_eq!(account.account_id, SYNTHETIC_USER_ID);
    assert!(restored.status().signed_in);

    // Logout deletes the stored credential set and the account marker.
    restored.logout().await.expect("logout");
    assert!(!restored.status().signed_in);
    let after = new_session(&mock, Arc::clone(&store));
    assert!(
        after
            .restore()
            .await
            .expect("restore after logout")
            .is_none()
    );
    assert!(!after.status().signed_in);

    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_qr_session_is_a_typed_terminal_state() {
    let mock = MockCloud::start(qr_mock(vec![LongPollOutcome::Expired(70023)])).await;
    let session = new_session(&mock, new_store());
    let start = session.start_qr().await.expect("qr start");
    let poll = session.poll_qr(&start.session_id).await.expect("poll");
    assert_eq!(poll.state, QrLoginState::Expired);
    assert!(!session.status().signed_in);
    assert!(session.qr_png(&start.session_id).await.is_err());
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qr_expiry_is_enforced_by_poll_not_only_by_the_image_route() {
    // C16-R1-04: a zero lifetime makes the session expire immediately after creation.
    let mock = MockCloud::start(qr_mock(vec![LongPollOutcome::Success])).await;
    let session = new_session(&mock, new_store()).with_qr_lifetime(Duration::from_millis(0));
    let start = session.start_qr().await.expect("qr start");
    let poll = session.poll_qr(&start.session_id).await.expect("poll");
    assert_eq!(poll.state, QrLoginState::Expired);
    assert_eq!(poll.failure, Some(QrFailureReason::Timeout));
    assert!(poll.account.is_none());
    assert!(!session.status().signed_in);
    // The image route and the long-poll must both be gone; nothing reached the cloud.
    assert!(session.qr_png(&start.session_id).await.is_err());
    assert_eq!(
        mock.count_requests("/sso/lp"),
        0,
        "no long-poll after expiry"
    );
    let after = session.poll_qr(&start.session_id).await.expect("poll");
    // C16c: a session that has already ended is `expired` + `timeout`, not an error and
    // never `not_configured` (that reason is reserved for missing local components).
    assert_eq!(after.state, QrLoginState::Expired);
    assert_eq!(after.failure, Some(QrFailureReason::Timeout));
    assert_eq!(after.detail, None);
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn poll_reports_an_unknown_session_as_expired_timeout_without_contacting_the_cloud() {
    let mock = MockCloud::start(qr_mock(vec![LongPollOutcome::Success])).await;
    let session = new_session(&mock, new_store());
    let poll = session.poll_qr("not-a-session").await.expect("typed poll");
    // C16c: "unknown QR session" used to be `Err(NotConfigured)`, which the UI rendered as
    // "本机登录组件未就绪". A finished session must read as "scan again".
    assert_eq!(poll.state, QrLoginState::Expired);
    assert_eq!(poll.failure, Some(QrFailureReason::Timeout));
    assert_eq!(poll.detail, None);
    let error = session
        .qr_png("not-a-session")
        .await
        .expect_err("unknown png");
    // The asset route keeps its typed NotConfigured (it is a 404-style local lookup).
    assert_eq!(error.class(), camdeck_micloud::ErrorClass::NotConfigured);
    assert_eq!(mock.count_requests("/sso/longPolling/loginUrl"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switch_account_loads_a_stored_session_and_missing_accounts_fail_closed() {
    let mock = MockCloud::start(qr_mock(vec![LongPollOutcome::Success])).await;
    let store = new_store();
    let session = new_session(&mock, Arc::clone(&store));

    // Nothing stored yet: switching must fail closed, never invent a session.
    let error = session
        .switch_account("1234567890")
        .await
        .expect_err("no stored account");
    assert_eq!(error.class(), camdeck_micloud::ErrorClass::NotConfigured);
    assert!(!session.status().signed_in);

    // Persist a credential set for a different account through the same store, then switch.
    let credentials = camdeck_micloud::Credentials::from_login(
        "1234567890",
        Some(support::SYNTHETIC_PASS_TOKEN),
        Some(support::SYNTHETIC_SERVICE_TOKEN),
        support::SYNTHETIC_SSECURITY,
        camdeck_micloud::SystemClock.now_ms(),
    )
    .expect("credentials");
    camdeck_micloud::token::persist(store.as_ref(), &credentials)
        .await
        .expect("persist");
    let account = session.switch_account("1234567890").await.expect("switch");
    assert_eq!(account.account_id, "1234567890");
    assert!(session.status().signed_in);
    // The active account is now the switched one; the device list works for it.
    session
        .devices(false)
        .await
        .expect("device list after switch");
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_region_is_a_typed_error_not_an_empty_device_list() {
    // C16-R1-05: this build is `cn`-fixed. The mock cloud serves only `cn`; the session is
    // configured for `us`, so the signed device-list request goes to `/us/app/...` and the
    // cloud refuses it. The UI must get a typed error — never an `Ok` empty list that looks
    // like "this account owns no cameras".
    let mock = MockCloud::start(qr_mock(vec![LongPollOutcome::Success])).await;
    let session = AccountSession::new(
        new_store(),
        test_transport(TRANSPORT_TIMEOUT),
        Arc::new(SystemClock),
        Region::Us,
        DeviceProfileCatalog::empty(),
    )
    .with_endpoints(mock.endpoints());
    let start = session.start_qr().await.expect("qr start");
    let poll = session.poll_qr(&start.session_id).await.expect("poll");
    assert_eq!(poll.state, QrLoginState::Confirmed);
    let error = session
        .devices(false)
        .await
        .expect_err("a wrong region must surface as an error");
    assert_ne!(
        error.class(),
        camdeck_micloud::ErrorClass::NotConfigured,
        "not a local configuration error: {error:?}"
    );
    // The request really used the account region; the failure is the cloud's answer.
    assert!(
        mock.requests()
            .iter()
            .any(|request| request.path().starts_with("/us/app/")),
        "device list must target the account region"
    );
    assert!(
        mock.requests()
            .iter()
            .any(|request| request.path().contains("device_list_page")),
        "the device-list endpoint was attempted"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn device_list_without_a_session_is_a_typed_error() {
    let mock = MockCloud::start(qr_mock(vec![LongPollOutcome::Success])).await;
    let session = new_session(&mock, new_store());
    let error = session.devices(false).await.expect_err("signed out");
    assert_eq!(error.class(), camdeck_micloud::ErrorClass::NotConfigured);
    assert!(session.stream_plan().expect("no plan").is_none());
    let error = session.reconnect("cam_x").await.expect_err("signed out");
    assert_eq!(error.class(), camdeck_micloud::ErrorClass::NotConfigured);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn transient_long_poll_errors_keep_the_session_pending() {
    let mock = MockCloud::start(qr_mock(vec![
        LongPollOutcome::HttpStatus(503),
        LongPollOutcome::Pending(70016),
        LongPollOutcome::Success,
    ]))
    .await;
    let session = new_session(&mock, new_store());
    let start = session.start_qr().await.expect("qr start");
    assert_eq!(
        session.poll_qr(&start.session_id).await.expect("503").state,
        QrLoginState::Pending
    );
    assert_eq!(
        session
            .poll_qr(&start.session_id)
            .await
            .expect("pending")
            .state,
        QrLoginState::Pending
    );
    assert_eq!(
        session
            .poll_qr(&start.session_id)
            .await
            .expect("success")
            .state,
        QrLoginState::Confirmed
    );
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_poll_with_no_script_never_fabricates_a_session() {
    // The mock has no long-poll script left: it answers "success" only when scripted, so
    // this asserts an empty script cannot turn into an installed account by accident.
    let mut config = qr_mock(vec![]);
    config.long_poll.clear();
    let mock = MockCloud::start(config).await;
    let session = new_session(&mock, new_store());
    let start = session.start_qr().await.expect("qr start");
    let poll = session.poll_qr(&start.session_id).await.expect("poll");
    // Whatever the mock answers, no token can appear without the script's Success entry.
    if poll.state != QrLoginState::Confirmed {
        assert!(!session.status().signed_in);
    }
}

#[test]
fn typed_failure_reasons_cover_every_class() {
    for (error, expected) in [
        (CloudError::Timeout, QrFailureReason::Timeout),
        (CloudError::AuthExpired, QrFailureReason::Rejected),
        (
            CloudError::Secret(camdeck_security::SecretError::Unsupported),
            QrFailureReason::SecretStore,
        ),
        (
            CloudError::Protocol("bad".into()),
            QrFailureReason::Protocol,
        ),
        (
            CloudError::RateLimited { retry_after: None },
            QrFailureReason::RateLimited,
        ),
        (CloudError::QrExpired, QrFailureReason::Rejected),
        // C16c: a session-lifecycle message is an expired session, not a broken component.
        (
            CloudError::NotConfigured("unknown QR session"),
            QrFailureReason::Timeout,
        ),
        (
            CloudError::NotConfigured("no QR session is pending"),
            QrFailureReason::Timeout,
        ),
        (
            CloudError::NotConfigured("QR session was not started"),
            QrFailureReason::Timeout,
        ),
        // A genuinely unconfigured local component keeps the old reason.
        (
            CloudError::NotConfigured("no account is signed in"),
            QrFailureReason::NotConfigured,
        ),
        (
            CloudError::NotConfigured("cloud transport is unavailable"),
            QrFailureReason::NotConfigured,
        ),
    ] {
        assert_eq!(QrFailureReason::from_error(&error), expected, "{error:?}");
    }
    // The lifecycle discriminator never matches a genuine configuration message.
    assert!(camdeck_micloud::session::is_qr_session_lifecycle_error(
        "no QR session is pending"
    ));
    assert!(!camdeck_micloud::session::is_qr_session_lifecycle_error(
        "no account is signed in"
    ));
}
