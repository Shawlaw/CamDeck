//! QR confirmation attempt binding: a confirmation may only install the login attempt that
//! produced it.
//!
//! Regression tests for the independent review finding. The split between
//! `AccountSession::poll_qr_begin` (network half) and `AccountSession::finish_qr_login`
//! (confirmation half) used to be bound to nothing, so a logout, an account switch or a new
//! QR session completed in between still let `finish_qr_login` install the scanned account.
//! The shipped UI serialises polls and cannot reach this, but the loopback control API is
//! reachable by other local processes.
//!
//! Synthetic account, loopback mock cloud, in-memory secret store only — no real account,
//! token, device or camera is touched.

#![allow(clippy::field_reassign_with_default)] // scenarios set one field at a time

mod support;

use std::sync::Arc;
use std::time::Duration;

use camdeck_micloud::device::DeviceProfileCatalog;
use camdeck_micloud::{
    AccountSession, Clock, Credentials, QrFailureReason, QrLoginPoll, QrLoginState, QrPollStep,
    Region, SystemClock,
};
use camdeck_security::SecretStore;
use camdeck_security::UnsupportedSecretStore;
use camdeck_security::store::MemorySecretStore;
use support::{
    LongPollOutcome, MockCloud, MockConfig, SYNTHETIC_PASS_TOKEN, SYNTHETIC_SERVICE_TOKEN,
    SYNTHETIC_SSECURITY, test_transport,
};

const TRANSPORT_TIMEOUT: Duration = Duration::from_secs(2);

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

fn mock_config(long_poll: Vec<LongPollOutcome>) -> MockConfig {
    MockConfig {
        qr_image_url: Some("loopback".to_string()),
        long_poll: long_poll.into(),
        ..Default::default()
    }
}

/// Asserts the typed "the login attempt ended" answer: `expired` + `timeout`, no account.
///
/// This is the existing wire vocabulary a poll already uses for an ended session; the
/// confirmation path reuses it instead of inventing a new command or a protocol error.
fn assert_attempt_ended(poll: &QrLoginPoll) {
    assert_eq!(poll.state, QrLoginState::Expired, "{poll:?}");
    assert_eq!(poll.failure, Some(QrFailureReason::Timeout), "{poll:?}");
    assert_eq!(poll.detail, None, "{poll:?}");
    assert!(poll.account.is_none(), "{poll:?}");
}

async fn begin_pending(session: &AccountSession, session_id: &str) {
    match session
        .poll_qr_begin(session_id)
        .await
        .expect("pending poll")
    {
        QrPollStep::Poll(poll) => assert_eq!(poll.state, QrLoginState::Pending),
        QrPollStep::Confirmed => panic!("the QR scan is not confirmed yet"),
    }
}

async fn begin_confirmed(session: &AccountSession, session_id: &str) {
    match session
        .poll_qr_begin(session_id)
        .await
        .expect("confirmed poll")
    {
        QrPollStep::Confirmed => {}
        QrPollStep::Poll(poll) => panic!("expected the cloud confirmation, got {poll:?}"),
    }
}

/// The normal path (ported from the review's mock-cloud behaviour matrix): the network half
/// never installs, the confirmation half installs exactly once, and a second finish is a
/// typed "already finished" answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qr_split_never_installs_on_a_poll_and_installs_exactly_once() {
    let mock = MockCloud::start(mock_config(vec![
        LongPollOutcome::Pending(70016),
        LongPollOutcome::Success,
    ]))
    .await;
    let store = new_store();
    let session = new_session(&mock, store);
    let start = session.start_qr().await.expect("qr start");

    begin_pending(&session, &start.session_id).await;
    assert!(!session.signed_in());

    begin_confirmed(&session, &start.session_id).await;
    assert!(
        !session.signed_in(),
        "poll_qr_begin must not install the login (the confirmation owns it)"
    );
    assert_eq!(
        mock.count_requests("/sso/longPolling/loginUrl"),
        1,
        "one QR create"
    );
    assert_eq!(mock.count_requests("/sso/lp/"), 2, "two long polls");
    assert_eq!(
        mock.count_requests("/sso/location/"),
        1,
        "the confirm hop ran exactly once"
    );

    let confirmed = session.finish_qr_login().await.expect("finish");
    assert_eq!(confirmed.state, QrLoginState::Confirmed);
    assert!(session.signed_in(), "finish installs the login");
    assert_eq!(
        mock.count_requests("/sso/location/"),
        2,
        "confirm hop + install-time token refresh hop"
    );
    assert_eq!(
        mock.count_requests("/sso/lp/"),
        2,
        "the confirmation itself performs no extra long poll"
    );

    // A second finish after a successful install is a typed "already finished" answer, not
    // `Protocol("QR success without credentials")`, and it installs nothing again.
    let again = session
        .finish_qr_login()
        .await
        .expect("typed already-finished answer");
    assert_attempt_ended(&again);
    assert_eq!(
        mock.count_requests("/sso/location/"),
        2,
        "no second confirmation or install"
    );
    assert_eq!(
        mock.count_requests("/sso/lp/"),
        2,
        "no extra long poll after finish"
    );
    assert!(session.signed_in());

    // A poll after the confirmation is a normal ended session, never a second install.
    match session
        .poll_qr_begin(&start.session_id)
        .await
        .expect("poll after finish")
    {
        QrPollStep::Poll(poll) => assert_attempt_ended(&poll),
        QrPollStep::Confirmed => panic!("a finished session must not confirm again"),
    }
    assert!(session.signed_in());
    mock.assert_no_violations();
}

/// A pending-only session cannot be installed by the confirmation half: only a confirmation
/// that `poll_qr_begin` observed is installable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finish_without_a_confirmation_installs_nothing() {
    let mock = MockCloud::start(mock_config(vec![
        LongPollOutcome::Pending(70016),
        LongPollOutcome::Success,
    ]))
    .await;
    let session = new_session(&mock, new_store());
    let start = session.start_qr().await.expect("qr start");
    begin_pending(&session, &start.session_id).await;

    let finished = session.finish_qr_login().await.expect("ended answer");
    assert_attempt_ended(&finished);
    assert!(!session.signed_in(), "a poll never installs by itself");
    assert_eq!(
        mock.count_requests("/sso/location/"),
        0,
        "nothing was confirmed, so nothing was installed or refreshed"
    );
    mock.assert_no_violations();
}

/// REGRESSION (review finding): a confirmation held across a completed logout must install
/// nothing — no account, no secret-store write, typed "attempt ended".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmation_held_across_logout_installs_nothing() {
    let mock = MockCloud::start(mock_config(vec![
        LongPollOutcome::Pending(70016),
        LongPollOutcome::Success,
    ]))
    .await;
    let store = new_store();
    let session = new_session(&mock, Arc::clone(&store));
    let start = session.start_qr().await.expect("qr start");
    begin_pending(&session, &start.session_id).await;
    begin_confirmed(&session, &start.session_id).await;

    // The shipped UI awaits one poll before the next, but another local control-API caller
    // can hold the confirmation across a logout.
    session.logout().await.expect("logout");
    assert!(!session.signed_in());

    let finished = session
        .finish_qr_login()
        .await
        .expect("the ended attempt is a typed answer, not a protocol error");
    assert!(
        !session.signed_in(),
        "OBSERVED DEFECT: a confirmation held across logout re-installed the login"
    );
    assert_attempt_ended(&finished);
    // Nothing was persisted: a fresh session over the same store restores nothing.
    let after = new_session(&mock, Arc::clone(&store));
    assert!(after.restore().await.expect("restore").is_none());
    assert_eq!(
        mock.count_requests("/sso/location/"),
        1,
        "no install-time confirm or token-refresh hop after the refusal"
    );
    mock.assert_no_violations();
}

/// REGRESSION (review finding): an account switch between the confirmation and the install
/// invalidates it, and the switched account is not replaced by the scanned one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmation_held_across_an_account_switch_installs_nothing() {
    let mock = MockCloud::start(mock_config(vec![
        LongPollOutcome::Pending(70016),
        LongPollOutcome::Success,
    ]))
    .await;
    let store = new_store();
    let session = new_session(&mock, Arc::clone(&store));
    let start = session.start_qr().await.expect("qr start");
    begin_pending(&session, &start.session_id).await;
    begin_confirmed(&session, &start.session_id).await;

    // Persist a different account, then switch to it while the confirmation is held.
    let credentials = Credentials::from_login(
        "synthetic-account-02",
        Some(SYNTHETIC_PASS_TOKEN),
        Some(SYNTHETIC_SERVICE_TOKEN),
        SYNTHETIC_SSECURITY,
        SystemClock.now_ms(),
    )
    .expect("synthetic credentials");
    camdeck_micloud::token::persist(store.as_ref(), &credentials)
        .await
        .expect("persist");
    let switched = session
        .switch_account("synthetic-account-02")
        .await
        .expect("switch");
    assert_eq!(switched.account_id, "synthetic-account-02");

    let finished = session
        .finish_qr_login()
        .await
        .expect("the ended attempt is a typed answer");
    let status = session.status();
    assert!(status.signed_in, "the switched account stays signed in");
    assert_eq!(
        status.account.as_ref().expect("account").account_id,
        "synthetic-account-02",
        "OBSERVED DEFECT: the held QR confirmation replaced the switched account"
    );
    assert_attempt_ended(&finished);
    assert_eq!(
        mock.count_requests("/sso/location/"),
        1,
        "no install-time confirm hop after the refusal"
    );
    mock.assert_no_violations();
}

/// REGRESSION (review finding): starting a new QR session invalidates a held confirmation,
/// while the new session's own login path still works exactly as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_qr_session_invalidates_the_held_confirmation() {
    let mock = MockCloud::start(mock_config(vec![
        LongPollOutcome::Pending(70016),
        LongPollOutcome::Success,
        LongPollOutcome::Success,
    ]))
    .await;
    let session = new_session(&mock, new_store());
    let first = session.start_qr().await.expect("first qr start");
    begin_pending(&session, &first.session_id).await;
    begin_confirmed(&session, &first.session_id).await;

    let second = session.start_qr().await.expect("second qr start");

    let finished = session
        .finish_qr_login()
        .await
        .expect("the ended attempt is a typed answer");
    assert_attempt_ended(&finished);
    assert!(!session.signed_in());
    // The old session id is gone too: its poll is a typed ended session, never a confirmation.
    match session
        .poll_qr_begin(&first.session_id)
        .await
        .expect("old session poll")
    {
        QrPollStep::Poll(poll) => assert_attempt_ended(&poll),
        QrPollStep::Confirmed => panic!("an ended attempt must not confirm again"),
    }

    // The new attempt installs normally: the fix binds attempts, it does not break login.
    let poll = session
        .poll_qr(&second.session_id)
        .await
        .expect("new session confirm");
    assert_eq!(poll.state, QrLoginState::Confirmed);
    assert!(session.signed_in());
    assert_eq!(
        mock.count_requests("/sso/location/"),
        3,
        "old confirm hop + new confirm hop + new install-time refresh hop"
    );
    mock.assert_no_violations();
}

/// The confirmation still fails closed when the secret store cannot persist it: no in-memory
/// session survives, and a second finish is the typed ended answer instead of a second
/// install attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_confirmation_that_cannot_persist_fails_closed() {
    let mock = MockCloud::start(mock_config(vec![
        LongPollOutcome::Pending(70016),
        LongPollOutcome::Success,
    ]))
    .await;
    let session = new_session(&mock, Arc::new(UnsupportedSecretStore::default()));
    let start = session.start_qr().await.expect("qr start");
    begin_pending(&session, &start.session_id).await;
    begin_confirmed(&session, &start.session_id).await;

    let error = session
        .finish_qr_login()
        .await
        .expect_err("a persistence failure must surface");
    assert_eq!(
        error.class(),
        camdeck_micloud::ErrorClass::NotConfigured,
        "a secret-store failure is a closed local failure: {error:?}"
    );
    assert!(
        !session.signed_in(),
        "no in-memory token may survive a failed confirmation"
    );
    let again = session
        .finish_qr_login()
        .await
        .expect("typed ended answer after the failed install");
    assert_attempt_ended(&again);
    mock.assert_no_violations();
}
