//! C16e: the login path refreshes the service token (a fork deviation), and a business
//! authentication rejection gets exactly one bounded refresh + replay.
//!
//! # The live failure these tests encode
//!
//! After a fresh QR scan the owner's build flashed the home screen and fell back to the login
//! page. Their `device-diagnostics.log` carried `stage=device_list
//! class=invalid_credentials cloud_code=70016` on every device-list failure of that session.
//!
//! **Upstream is faithful without an install-time refresh**: its QR flow stores the confirm
//! payload's token pair and signs business requests with it (`server.py:2091-2100`), exchanging
//! it only when the pair is *missing* (`server.py:1468-1479`, `micloud.py:306-308`) or on a 401
//! (`micloud.py:343-346`). The port reproduced exactly that — and the live cloud refused the
//! pair it installed.
//!
//! The `invalid_credentials` class is the decoder ring: it can only come from
//! `perform_refresh` (whose `serviceLogin` response carried a non-zero code) or the login-only
//! `classify_sso_failure`, never from a 200 `{"code":70016}` device-list envelope (that would be
//! `rejected`). So the 401 branch *was* running, refreshing, and being refused. Refreshing at
//! install time — a deliberate fork deviation, validated on the owner's real account (21 devices,
//! `token_source=refreshed`) — is what makes the first signed call use an accepted token.
//!
//! # What is proven here (no real account, no network: loopback mock only)
//!
//! 1. An install-time refresh rewrites the pair, so the **first** device call already uses the
//!    accepted token and needs no replay.
//! 2. A failed install-time refresh falls back to the confirm payload's pair (upstream's
//!    fallback) and reports the source honestly instead of pretending it has a fresh one.
//! 3. A business authentication rejection triggers **exactly one** refresh and **one** replay,
//!    then surfaces the error annotated with the names/codes-only evidence.
//! 4. A 401 still takes the pre-existing path (one refresh + one replay inside `signed_call`),
//!    and a *refused* 401 refresh carries its evidence — that is the owner's live shape.
//! 5. There is no infinite retry: a cloud that refuses forever is asked a bounded number of
//!    times and the error comes back with `replay=unchanged`.
//! 6. Concurrent calls share **one** refresh: two in-flight device lists do not multiply the
//!    `pass/serviceLogin` exchanges.
//! 7. Confirm-payload scalars are coerced like Python's `str()`, and `cUserId` is never used as
//!    the authentication identity (repair R1).

#![allow(clippy::field_reassign_with_default)] // scenarios set one field at a time

mod support;

use std::sync::Arc;
use std::time::Duration;

use camdeck_micloud::device::DeviceProfileCatalog;
use camdeck_micloud::{
    AccountSession, CloudClient, CloudError, QrLoginState, RefreshOutcome, Region, SystemClock,
    TokenSource,
};
use camdeck_security::SecretStore;
use camdeck_security::store::MemorySecretStore;
use support::{
    LongPollOutcome, MockCloud, MockConfig, SYNTHETIC_REFRESHED_TOKEN, SYNTHETIC_SERVICE_TOKEN,
    test_transport,
};

const TRANSPORT_TIMEOUT: Duration = Duration::from_secs(3);

/// Captures `login-diagnostics.log` lines so a test can assert what the owner will read.
#[derive(Debug, Default)]
struct CaptureDiagnostics {
    lines: std::sync::Mutex<Vec<String>>,
}

impl CaptureDiagnostics {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().expect("diagnostics lock").clone()
    }
}

impl camdeck_micloud::diagnostics::LoginDiagnostics for CaptureDiagnostics {
    fn record(&self, line: &str) {
        self.lines
            .lock()
            .expect("diagnostics lock")
            .push(line.to_string());
    }
}

fn qr_config(long_poll: Vec<LongPollOutcome>) -> MockConfig {
    MockConfig {
        qr_image_url: Some("loopback".to_string()),
        long_poll: long_poll.into(),
        ..Default::default()
    }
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

/// Drives a QR login to `confirmed` and returns the session plus the mock.
async fn login(mock: MockCloud, store: Arc<dyn SecretStore>) -> (AccountSession, MockCloud) {
    let (session, mock, _diagnostics) = login_capturing(mock, store).await;
    (session, mock)
}

/// Same, but keeps the captured `login-diagnostics.log` lines for assertions.
async fn login_capturing(
    mock: MockCloud,
    store: Arc<dyn SecretStore>,
) -> (AccountSession, MockCloud, Arc<CaptureDiagnostics>) {
    let diagnostics = CaptureDiagnostics::new();
    let sink: Arc<dyn camdeck_micloud::diagnostics::LoginDiagnostics> = diagnostics.clone();
    let session = new_session(&mock, store).with_login_diagnostics(sink);
    let start = session.start_qr().await.expect("qr start");
    let poll = session.poll_qr(&start.session_id).await.expect("qr poll");
    assert_eq!(
        poll.state,
        QrLoginState::Confirmed,
        "the login itself must confirm: {poll:?}"
    );
    (session, mock, diagnostics)
}

// ---------------------------------------------------------------------------------------
// 1. Install-time refresh: the first device call already uses the accepted token.
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_time_refresh_rewrites_the_token_and_the_first_device_call_uses_it() {
    // The mock refuses the confirm payload's pair with a live-shaped business envelope
    // (`200 + {"code":70016}`) and accepts the pair a refresh installs. This models the fork's
    // premise — that this account's cloud refuses what the payload hands over — without
    // claiming that is what upstream receives.
    let mut config = qr_config(vec![LongPollOutcome::Success]);
    config.device_list_rejection_until_refresh = Some((70016, String::new()));
    let mock = MockCloud::start(config).await;
    let store: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let (session, mock) = login(mock, Arc::clone(&store)).await;

    // The login itself ran the exchange: one `pass/serviceLogin` refresh, before any device
    // call. This is the assertion that fails without the fix — the old path installed the
    // confirm payload's pair and refreshed only on a 401 that never comes.
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        1,
        "the login path must run exactly one passToken -> serviceLogin refresh"
    );
    assert_eq!(mock.refresh_count(), 1);

    // The first signed call succeeds **without** a replay: the token it signed with was
    // already the accepted one.
    let devices = session.devices(true).await.expect("first device list");
    assert_eq!(devices.devices.len(), 1);
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        1,
        "a first-call success must not need another refresh"
    );
    assert_eq!(
        mock.count_requests("/v2/home/device_list_page"),
        1,
        "no replay is needed when install-time refresh already installed the accepted token"
    );
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn install_time_refresh_persists_the_refreshed_pair() {
    // The refreshed pair must survive a restart, so it is what the secret store holds.
    let mut config = qr_config(vec![LongPollOutcome::Success]);
    config.device_list_rejection_until_refresh = Some((70016, String::new()));
    let mock = MockCloud::start(config).await;
    let store: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let (session, mock) = login(mock, Arc::clone(&store)).await;

    let stored = camdeck_micloud::token::load(store.as_ref(), support::SYNTHETIC_USER_ID)
        .await
        .expect("store read")
        .expect("a persisted session");
    assert_eq!(
        stored.expose_service_token(),
        Some(SYNTHETIC_REFRESHED_TOKEN),
        "the refreshed service token is what must be persisted"
    );
    assert_ne!(
        stored.expose_service_token(),
        Some(SYNTHETIC_SERVICE_TOKEN),
        "the confirm-payload token must not be persisted as the winner"
    );

    // ...and a restored session therefore starts from the accepted pair.
    let restored = new_session(&mock, Arc::clone(&store));
    let account = restored.restore().await.expect("restore");
    assert!(account.is_some(), "the persisted session must restore");
    assert!(
        restored.status().signed_in,
        "the restored session must be usable"
    );
    restored.devices(false).await.expect("restored device list");
    mock.assert_no_violations();
    drop(session);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_without_a_pass_token_does_not_attempt_a_refresh() {
    // Defensive branch: a QR confirm always carries a pass token (C16c requires all four
    // fields), but the install entry point is also reachable from other login paths. With no
    // pass token the exchange cannot run — that is the `NotAttempted` case, not an error: the
    // supplied pair is installed as-is, which is upstream's `if not service_token` fallback.
    let mock = MockCloud::start(MockConfig::default()).await;
    let client = camdeck_micloud::MiCloudClient::builder()
        .endpoints(mock.endpoints())
        .transport(test_transport(TRANSPORT_TIMEOUT))
        .build()
        .expect("client");
    let credentials = camdeck_micloud::Credentials::from_login(
        support::SYNTHETIC_USER_ID,
        None,
        Some(SYNTHETIC_SERVICE_TOKEN),
        support::SYNTHETIC_SSECURITY,
        1_700_000_000_000,
    )
    .expect("credentials");

    let outcome = client
        .install_login_credentials(credentials, None)
        .await
        .expect("install succeeds without a pass token");
    assert_eq!(outcome.token_source, TokenSource::ConfirmPayload);
    assert_eq!(
        outcome.refresh,
        camdeck_micloud::RefreshOutcome::NotAttempted
    );
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        0,
        "without a pass token there is nothing to exchange"
    );
    mock.assert_no_violations();
}

// ---------------------------------------------------------------------------------------
// 2. Refresh failure: fall back to the confirm payload honestly.
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_login_log_records_which_token_source_won() {
    // The owner reads `login-diagnostics.log` next to `device-diagnostics.log`. The one fact
    // the old build could not record is *which* token source the session signed with — and
    // that is exactly what decides how to read a later `cloud_code=70016`.
    let mut config = qr_config(vec![LongPollOutcome::Success]);
    config.device_list_rejection_until_refresh = Some((70016, String::new()));
    let mock = MockCloud::start(config).await;
    let store: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let (_session, _mock, diagnostics) = login_capturing(mock, store).await;

    let lines = diagnostics.lines();
    let refresh_line = lines
        .iter()
        .find(|line| line.contains("stage=install_refresh"))
        .unwrap_or_else(|| panic!("expected an install_refresh line, got {lines:?}"));
    assert!(
        refresh_line.contains("token_source=refreshed"),
        "{refresh_line}"
    );
    assert!(refresh_line.contains("refresh=succeeded"), "{refresh_line}");
    // Names only: no value of any kind.
    for secret in [
        SYNTHETIC_SERVICE_TOKEN,
        SYNTHETIC_REFRESHED_TOKEN,
        support::SYNTHETIC_SSECURITY,
        support::SYNTHETIC_PASS_TOKEN,
        support::SYNTHETIC_USER_ID,
    ] {
        assert!(
            !refresh_line.contains(secret),
            "the install line must not carry a value, found {secret:?} in {refresh_line:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_numeric_user_id_from_the_confirm_payload_is_used_for_the_refresh() {
    // C16e repair R1 — the leading hypothesis for the owner's bounce.
    //
    // Upstream reads the confirm payload with Python's `str()` (`micloud.py:262-264`), which
    // coerces a JSON **number** to decimal text. The port's `as_str()`-only accessor saw
    // nothing, so C16c's precedence fell back to `cUserId` — a different identifier — and sent
    // it as `serviceLogin?...&userId=<cUserId>`, which SSO refuses with `70016`.
    //
    // This payload carries `userId` as a number above 2^53 (so an `f64` round-trip would also
    // be caught). The refresh must receive the exact decimal text.
    let user_id: u64 = 9007199254740993;
    let script = support::ConfirmScript::body_only()
        .with_body("userId", user_id)
        .with_body("passToken", support::SYNTHETIC_PASS_TOKEN)
        .with_body("ssecurity", support::SYNTHETIC_SSECURITY)
        .with_lp_cookie("serviceToken", SYNTHETIC_SERVICE_TOKEN);
    let mock = MockCloud::start(qr_config(vec![LongPollOutcome::Confirm(Box::new(script))])).await;
    let store: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let (session, mock, diagnostics) = login_capturing(mock, Arc::clone(&store)).await;

    // The login installed an account under the coerced id...
    assert!(session.status().signed_in);
    let stored = camdeck_micloud::token::load(store.as_ref(), "9007199254740993")
        .await
        .expect("store read")
        .expect("the session must be stored under the coerced userId");
    assert_eq!(stored.user_id(), "9007199254740993");
    assert_ne!(
        stored.user_id(),
        support::SYNTHETIC_USER_ID,
        "the cUserId must never become the account id"
    );

    // ...and `serviceLogin` received that exact value, in the query and the cookie.
    assert_eq!(mock.refresh_count(), 1, "the exchange must have run");
    let refresh = mock
        .requests()
        .into_iter()
        .find(|request| request.path() == "/sso/pass/serviceLogin")
        .expect("a serviceLogin request");
    assert!(
        refresh.query().contains("userId=9007199254740993"),
        "the refresh must send the coerced userId, query was {:?}",
        refresh.query()
    );
    assert!(
        refresh
            .header("cookie")
            .unwrap_or_default()
            .contains("userId=9007199254740993"),
        "the refresh cookie must carry the coerced userId"
    );

    // The log line names the identity source and the SSO outcome without any value.
    let line = diagnostics
        .lines()
        .into_iter()
        .find(|line| line.contains("stage=install_refresh"))
        .expect("an install_refresh line");
    assert!(line.contains("identity=body-userId"), "{line}");
    assert!(line.contains("sso_code=-"), "{line}");
    for secret in ["9007199254740993", support::SYNTHETIC_USER_ID] {
        assert!(!line.contains(secret), "the line must carry no id: {line}");
    }
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_numeric_pass_token_is_coerced_for_the_refresh() {
    // The same `str()` rule applies to every confirm field, not just `userId`: a numeric
    // `passToken` must still be usable as the refresh credential.
    let script = support::ConfirmScript::body_only()
        .with_body("userId", support::SYNTHETIC_USER_ID)
        .with_body("passToken", 1234567890123_u64)
        .with_body("ssecurity", support::SYNTHETIC_SSECURITY)
        .with_lp_cookie("serviceToken", SYNTHETIC_SERVICE_TOKEN);
    let mock = MockCloud::start(qr_config(vec![LongPollOutcome::Confirm(Box::new(script))])).await;
    let store: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let (session, mock) = login(mock, Arc::clone(&store)).await;

    assert_eq!(
        mock.refresh_count(),
        1,
        "a numeric passToken must be usable"
    );
    let stored = camdeck_micloud::token::load(store.as_ref(), support::SYNTHETIC_USER_ID)
        .await
        .expect("store read")
        .expect("a persisted session");
    assert_eq!(
        stored.expose_pass_token(),
        Some("1234567890123"),
        "the numeric passToken must be stored as its decimal text"
    );
    session.devices(true).await.expect("device list");
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_c_user_id_payload_never_reaches_the_refresh() {
    // The silent-substitution failure: a payload with only `cUserId` used to install that value
    // as the account id and hand it to `serviceLogin`. It must now fail at confirm time, naming
    // `userId` as the missing field, and never issue a refresh request.
    let script = support::ConfirmScript::body_only()
        .with_body("cUserId", support::SYNTHETIC_USER_ID)
        .with_body("passToken", support::SYNTHETIC_PASS_TOKEN)
        .with_body("ssecurity", support::SYNTHETIC_SSECURITY)
        .with_lp_cookie("serviceToken", SYNTHETIC_SERVICE_TOKEN);
    let mock = MockCloud::start(qr_config(vec![LongPollOutcome::Confirm(Box::new(script))])).await;
    let store: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let _diagnostics = CaptureDiagnostics::new();
    let session = new_session(&mock, store);
    let start = session.start_qr().await.expect("qr start");
    let poll = session
        .poll_qr(&start.session_id)
        .await
        .expect("typed poll");

    assert_eq!(poll.state, QrLoginState::Failed);
    assert_eq!(
        poll.failure,
        Some(camdeck_micloud::QrFailureReason::Protocol)
    );
    let detail = poll.detail.unwrap_or_default();
    assert!(detail.contains("missing=userId"), "{detail}");
    assert!(
        !session.status().signed_in,
        "a substituted identity must not sign a session in"
    );
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        0,
        "cUserId must never be sent to serviceLogin"
    );
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_login_log_records_a_failed_refresh_honestly() {
    // When the exchange fails, the log must say so — never present the confirm payload's pair
    // as a refreshed one.
    let mut config = qr_config(vec![LongPollOutcome::Success]);
    config.refresh_failure_code = Some(70016);
    let mock = MockCloud::start(config).await;
    let store: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let (_session, _mock, diagnostics) = login_capturing(mock, store).await;

    let lines = diagnostics.lines();
    let refresh_line = lines
        .iter()
        .find(|line| line.contains("stage=install_refresh"))
        .unwrap_or_else(|| panic!("expected an install_refresh line, got {lines:?}"));
    assert!(
        refresh_line.contains("token_source=confirm-payload"),
        "{refresh_line}"
    );
    assert!(refresh_line.contains("refresh=failed"), "{refresh_line}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_failure_at_install_falls_back_to_the_confirm_payload() {
    // SSO refuses the pass token. Upstream falls back to what it has and only raises when the
    // pair is entirely missing — so the login must still succeed, with the payload's pair.
    let mut config = qr_config(vec![LongPollOutcome::Success]);
    config.refresh_failure_code = Some(70016);
    let mock = MockCloud::start(config).await;
    let store: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::default());
    let (session, mock) = login(mock, Arc::clone(&store)).await;

    assert_eq!(mock.refresh_count(), 1, "the exchange was attempted once");
    let stored = camdeck_micloud::token::load(store.as_ref(), support::SYNTHETIC_USER_ID)
        .await
        .expect("store read")
        .expect("a persisted session");
    assert_eq!(
        stored.expose_service_token(),
        Some(SYNTHETIC_SERVICE_TOKEN),
        "a failed refresh keeps the confirm-payload pair (upstream fallback)"
    );
    assert!(
        session.status().signed_in,
        "a usable fallback pair still signs a session in"
    );
    // The device list works because this cloud accepts the installed pair.
    session
        .devices(true)
        .await
        .expect("device list with fallback");
    mock.assert_no_violations();
}

// ---------------------------------------------------------------------------------------
// 3. Business rejection: exactly one refresh + one replay, then the annotated error.
// ---------------------------------------------------------------------------------------

/// A client whose credentials are installed **without** a refresh, so the first signed call
/// is the one that meets the business rejection.
fn stale_client(mock: &MockCloud) -> camdeck_micloud::MiCloudClient {
    support::test_client(mock, Region::Cn, TRANSPORT_TIMEOUT)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_business_auth_rejection_triggers_exactly_one_refresh_and_one_replay() {
    // The cloud refuses the initial token until a refresh happens: attempt 1 fails with the
    // live envelope, the bounded recovery refreshes, and the replay succeeds.
    let mut config = MockConfig::default();
    config.device_list_rejection_until_refresh = Some((70016, String::new()));
    let mock = MockCloud::start(config).await;
    let client = stale_client(&mock);

    let devices = client.device_list().await.expect("replay succeeds");
    assert_eq!(devices.len(), 1);
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        1,
        "exactly one refresh"
    );
    assert_eq!(
        mock.count_requests("/v2/home/device_list_page"),
        2,
        "exactly two attempts: the original and one replay"
    );
    let stats = client.stats();
    assert_eq!(stats.auth_recoveries, 1);
    assert_eq!(
        stats.auth_recovery_successes, 1,
        "the replay changed the outcome"
    );
    assert_eq!(client.token_source(), TokenSource::Refreshed);
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recovered_rejection_is_invisible_to_the_caller() {
    // Whatever the evidence says, a successful replay must return data, not an error.
    let mut config = MockConfig::default();
    config.device_list_rejection_until_refresh = Some((70016, String::new()));
    let mock = MockCloud::start(config).await;
    let client = stale_client(&mock);
    let first = client.device_list().await.expect("first read recovers");
    let second = client
        .device_list()
        .await
        .expect("second read reuses the pair");
    assert_eq!(first.len(), second.len());
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        1,
        "the recovered pair is reused; no second refresh"
    );
    mock.assert_no_violations();
}

// ---------------------------------------------------------------------------------------
// 4. A cloud that refuses forever: bounded attempts, annotated error, no loop.
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_permanent_business_rejection_is_bounded_and_reports_the_recovery() {
    // This is the owner's case when the account itself is the problem: the cloud refuses every
    // attempt, so the client must stop after one refresh + one replay and say what it did.
    let mut config = MockConfig::default();
    config.device_list_rejection = Some((70016, String::new()));
    let mock = MockCloud::start(config).await;
    let client = stale_client(&mock);

    let error = client.device_list().await.expect_err("refused");
    assert_eq!(error.class(), camdeck_micloud::ErrorClass::Rejected);
    assert_eq!(error.business_code(), Some(70016));

    // The annotated evidence: this is what the log line and the IPC detail carry.
    let evidence = error.auth_recovery().expect("recovery evidence");
    assert_eq!(evidence.class, camdeck_micloud::ErrorClass::Rejected);
    assert_eq!(evidence.code, Some(70016));
    assert_eq!(evidence.refresh, RefreshOutcome::Succeeded);
    assert_eq!(evidence.token_source, TokenSource::Refreshed);
    assert!(evidence.replay_attempted);
    assert!(
        !evidence.replay_changed_outcome,
        "the same refusal came back: the replay changed nothing"
    );
    let summary = evidence.summary();
    assert!(summary.contains("class=rejected"), "{summary}");
    assert!(summary.contains("code=70016"), "{summary}");
    assert!(summary.contains("refresh=succeeded"), "{summary}");
    assert!(summary.contains("token_source=refreshed"), "{summary}");
    assert!(summary.contains("replay=unchanged"), "{summary}");

    // Bounded: one refresh, two attempts, and it stops.
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        1,
        "one refresh, not a loop"
    );
    assert_eq!(
        mock.count_requests("/v2/home/device_list_page"),
        2,
        "one original attempt + one replay, then stop"
    );
    let stats = client.stats();
    assert_eq!(stats.auth_recoveries, 1);
    assert_eq!(stats.auth_recovery_successes, 0);
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_read_gets_its_own_bounded_attempt_not_an_unbounded_loop() {
    // Two independent reads each get at most one refresh + one replay. The bound is
    // per call, never "keep trying until it works".
    let mut config = MockConfig::default();
    config.device_list_rejection = Some((70016, String::new()));
    let mock = MockCloud::start(config).await;
    let client = stale_client(&mock);

    for _ in 0..2 {
        client.device_list().await.expect_err("refused");
    }
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        2,
        "one refresh per call, never more"
    );
    assert_eq!(
        mock.count_requests("/v2/home/device_list_page"),
        4,
        "two attempts per call, never more"
    );
    mock.assert_no_violations();
}

// ---------------------------------------------------------------------------------------
// 5. A permission refusal is never replayed with a new token.
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_non_authentication_business_code_is_not_retried() {
    // A business code this repository has no evidence for must be surfaced immediately. Rescuing
    // it with a refresh would mask a genuine refusal as a token problem.
    let mut config = MockConfig::default();
    config.device_list_rejection = Some((1_000_003, "not allowed".to_string()));
    let mock = MockCloud::start(config).await;
    let client = stale_client(&mock);

    let error = client.device_list().await.expect_err("refused");
    assert_eq!(error.business_code(), Some(1_000_003));
    assert!(
        error.auth_recovery().is_none(),
        "no recovery evidence: nothing was attempted"
    );
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        0,
        "a genuine business refusal must not cost a refresh"
    );
    assert_eq!(
        mock.count_requests("/v2/home/device_list_page"),
        1,
        "and must not be replayed"
    );
    mock.assert_no_violations();
}

// ---------------------------------------------------------------------------------------
// 6. The 401 path is untouched.
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_401_still_takes_the_existing_refresh_and_replay_path() {
    // `require_refresh` makes the mock answer 401 until a refresh happened. That is the
    // original, upstream-mirrored path and must keep working exactly as before.
    let mut config = MockConfig::default();
    config.require_refresh = true;
    let mock = MockCloud::start(config).await;
    let client = stale_client(&mock);

    let devices = client.device_list().await.expect("401 path recovers");
    assert_eq!(devices.len(), 1);
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        1,
        "one refresh for the 401"
    );
    assert_eq!(
        mock.count_requests("/v2/home/device_list_page"),
        2,
        "the 401 is replayed once"
    );
    // The 401 recovery is NOT the business-rejection recovery: it must not double-count.
    let stats = client.stats();
    assert_eq!(stats.auth_expired, 0, "the 401 was recoverable");
    assert_eq!(stats.refreshes, 1);
    assert_eq!(
        stats.auth_recoveries, 0,
        "the 401 path must not be routed through the business-rejection recovery"
    );
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_refresh_after_a_401_carries_its_evidence() {
    // C16E-R1-04: this is the owner's **live** shape, and until repair R2 it had no test.
    //
    // `device_list` is answered with 401, the client refreshes, and SSO refuses the refresh
    // with 70016. `class=invalid_credentials` is what made the original diagnosis confusing;
    // the annotation is what makes it actionable. Deleting the wrapper in `signed_call`'s 401
    // branch leaves the rest of this suite green, so this test is the one that holds it.
    let mut config = MockConfig::default();
    config.require_refresh = true;
    config.refresh_failure_code = Some(70016);
    let mock = MockCloud::start(config).await;
    let client = stale_client(&mock);

    let error = client.device_list().await.expect_err("refused refresh");
    assert_eq!(
        error.class(),
        camdeck_micloud::ErrorClass::InvalidCredentials,
        "the class that made the live log ambiguous"
    );
    assert_eq!(error.business_code(), Some(70016));

    let evidence = error
        .auth_recovery()
        .expect("a refused 401 refresh must carry its evidence");
    assert_eq!(
        evidence.refresh,
        RefreshOutcome::Failed(camdeck_micloud::ErrorClass::InvalidCredentials)
    );
    assert!(
        !evidence.replay_attempted,
        "the annotation must not introduce a replay: the bound is unchanged"
    );
    let summary = evidence.summary();
    assert!(summary.contains("class=invalid_credentials"), "{summary}");
    assert!(summary.contains("code=70016"), "{summary}");
    assert!(summary.contains("refresh=failed"), "{summary}");
    assert!(
        summary.contains("refresh_class=invalid_credentials"),
        "{summary}"
    );
    assert!(summary.contains("replay=not-run"), "{summary}");
    assert!(summary.contains("identity=-"), "{summary}");

    // Bounded: one original request, one refresh attempt, and it stops.
    assert_eq!(
        mock.count_requests("/v2/home/device_list_page"),
        1,
        "a refused refresh is not retried"
    );
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        1,
        "exactly one refresh attempt"
    );
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_401_after_refresh_is_auth_expired_and_does_not_loop() {
    // Existing C06 behaviour, re-asserted here because C16e touches the same request loop.
    let mut config = MockConfig::default();
    config.faults = vec![support::Fault::Unauthorized, support::Fault::Unauthorized].into();
    let mock = MockCloud::start(config).await;
    let client = stale_client(&mock);

    let error: CloudError = client.device_list().await.expect_err("terminal 401");
    assert_eq!(error.class(), camdeck_micloud::ErrorClass::AuthExpired);
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        1,
        "exactly one refresh, then stop"
    );
    assert_eq!(
        mock.count_requests("/v2/home/device_list_page"),
        2,
        "the second 401 is terminal"
    );
    mock.assert_no_violations();
}

// ---------------------------------------------------------------------------------------
// 7. Concurrency: one refresh shared by two in-flight calls.
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn two_inflight_calls_share_one_refresh() {
    // Two concurrent callers meet the same business rejection. The invariant that matters is
    // that the `pass/serviceLogin` exchange happens **once**, and that neither caller replays
    // more than its own request.
    //
    // The exact interleaving is *not* asserted: a caller may start after the other already
    // refreshed, in which case its first attempt simply succeeds and it never enters the
    // recovery at all. An earlier version of this test required both to recover
    // (`auth_recoveries == 2`) and was flaky for exactly that reason (C16E-R1-03). These
    // assertions hold under every schedule:
    //
    //   * one shared exchange, always;
    //   * every signed device-list attempt is either an original (one per caller) or a single
    //     replay belonging to a caller that recovered, so
    //     `device_list requests == 2 + auth_recoveries`;
    //   * every recovery's replay succeeds, so `successes == recoveries`;
    //   * no caller can recover more than once, so `recoveries <= 2` and `requests <= 4`.
    //
    // C16E-R2-01: `attempts == 2 + recoveries` is only exact when the *other* legal retry path
    // cannot fire. A `device_list` signed before the shared refresh but delivered after it gets
    // a 401 (stale cookie) and is retried by the 401 branch, which `auth_recoveries` does not
    // count. Switching the mock's stale-token 401 off makes that interleaving impossible here,
    // so the equality is true in every remaining schedule; the mixed case is covered by
    // `a_stale_request_delivered_after_the_shared_refresh_stays_bounded`.
    let mut config = MockConfig::default();
    config.device_list_rejection_until_refresh = Some((70016, String::new()));
    config.accept_any_service_token = true;
    // Widen the window so the overlapping schedule is the common case; the assertions do not
    // depend on it.
    config.refresh_delay = Some(Duration::from_millis(150));
    let mock = MockCloud::start(config).await;
    let client = Arc::new(stale_client(&mock));

    let mut set = tokio::task::JoinSet::new();
    for _ in 0..2 {
        let client = Arc::clone(&client);
        set.spawn(async move { client.device_list().await.map(|devices| devices.len()) });
    }
    let mut ok = 0;
    while let Some(result) = set.join_next().await {
        let count = result.expect("task").expect("both callers recover");
        assert_eq!(count, 1);
        ok += 1;
    }
    assert_eq!(ok, 2, "both callers must succeed");

    let refreshes = mock.count_requests("/sso/pass/serviceLogin");
    let attempts = mock.count_requests("/v2/home/device_list_page");
    let stats = client.stats();

    assert_eq!(
        refreshes, 1,
        "single-flight: one shared exchange, never two (attempts={attempts}, \
         recoveries={})",
        stats.auth_recoveries
    );
    assert!(
        (1..=2).contains(&stats.auth_recoveries),
        "at least one caller must have recovered, and never more than one per caller: {}",
        stats.auth_recoveries
    );
    assert_eq!(
        stats.auth_recovery_successes, stats.auth_recoveries,
        "every replay in this scenario succeeds against the shared pair"
    );
    assert_eq!(
        attempts,
        2 + stats.auth_recoveries as usize,
        "each caller sends one original attempt plus at most one replay"
    );
    assert!(
        attempts <= 4,
        "no caller may replay more than once: {attempts}"
    );
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn two_callers_share_one_refresh_on_the_401_path() {
    // The other pure path: the mock answers 401 until a refresh happens, so every caller takes
    // `signed_call`'s 401 branch and no business rejection is ever scripted. One shared
    // exchange; each caller retries at most once; the business recovery never runs.
    let mut config = MockConfig::default();
    config.require_refresh = true;
    config.refresh_delay = Some(Duration::from_millis(150));
    let mock = MockCloud::start(config).await;
    let client = Arc::new(stale_client(&mock));

    let mut set = tokio::task::JoinSet::new();
    for _ in 0..2 {
        let client = Arc::clone(&client);
        set.spawn(async move { client.device_list().await.map(|devices| devices.len()) });
    }
    let mut ok = 0;
    while let Some(result) = set.join_next().await {
        assert_eq!(result.expect("task").expect("both callers recover"), 1);
        ok += 1;
    }
    assert_eq!(ok, 2, "both callers must succeed");

    let refreshes = mock.count_requests("/sso/pass/serviceLogin");
    let attempts = mock.count_requests("/v2/home/device_list_page");
    let stats = client.stats();

    assert_eq!(
        refreshes, 1,
        "the two 401s share one exchange (attempts={attempts})"
    );
    assert_eq!(
        stats.auth_recoveries, 0,
        "the 401 path must not be routed through the business recovery"
    );
    assert_eq!(stats.auth_recovery_successes, 0);
    // A caller that starts after the shared refresh already holds the accepted pair and needs
    // one attempt; one that starts before it needs two. Both are legal.
    assert!(
        (3..=4).contains(&attempts),
        "each caller sends at most two attempts, and at least one had to retry: {attempts}"
    );
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stale_request_delivered_after_the_shared_refresh_stays_bounded() {
    // C16E-R2-01, permanently. This is the mixed scenario the reviewer reproduced: a
    // `device_list` signed before the other caller's shared refresh can be delivered *after*
    // it, so the mock answers 401 for the stale cookie and that caller takes the 401
    // reuse-and-retry path — 2 attempts, 0 business recoveries — while the other may take the
    // business-recovery path. Both are legal, so the assertions are the ones that hold under
    // **every** schedule:
    //
    //   refreshes == 1                      one shared exchange, always;
    //   2 + recoveries <= attempts <= 4     each caller sends at most its own original plus one
    //                                       retry, and every counted recovery adds one attempt;
    //   successes == recoveries             a counted recovery's replay always succeeds here.
    //
    // The exact `attempts == 2 + recoveries` equality is deliberately **not** asserted: it is
    // the assertion the counterexample falsified (`refreshes=1 attempts=4 recoveries=1`).
    let mut config = MockConfig::default();
    config.device_list_rejection_until_refresh = Some((70016, String::new()));
    config.refresh_delay = Some(Duration::from_millis(150));
    let mock = MockCloud::start(config).await;
    let client = Arc::new(stale_client(&mock));

    let mut set = tokio::task::JoinSet::new();
    for _ in 0..2 {
        let client = Arc::clone(&client);
        set.spawn(async move { client.device_list().await.map(|devices| devices.len()) });
    }
    let mut ok = 0;
    while let Some(result) = set.join_next().await {
        assert_eq!(result.expect("task").expect("both callers recover"), 1);
        ok += 1;
    }
    assert_eq!(ok, 2, "both callers must succeed");

    let refreshes = mock.count_requests("/sso/pass/serviceLogin");
    let attempts = mock.count_requests("/v2/home/device_list_page");
    let stats = client.stats();
    let recoveries = stats.auth_recoveries as usize;

    assert_eq!(
        refreshes, 1,
        "one shared exchange regardless of which legal retry path each caller takes \
         (attempts={attempts}, recoveries={recoveries})"
    );
    assert_eq!(
        stats.auth_recovery_successes, stats.auth_recoveries,
        "a counted recovery's replay succeeds against the shared pair"
    );
    assert!(
        2 + recoveries <= attempts,
        "each recovery contributes its own replay attempt: attempts={attempts} \
         recoveries={recoveries}"
    );
    assert!(
        attempts <= 4,
        "no caller may replay more than its own request: attempts={attempts}"
    );
    assert!(
        recoveries <= 2,
        "at most one business recovery per caller: recoveries={recoveries}"
    );
    mock.assert_no_violations();
}

// ---------------------------------------------------------------------------------------
// 8. The evidence line never carries a secret (names/codes only).
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_recovery_summary_is_names_and_codes_only() {
    let mut config = MockConfig::default();
    config.device_list_rejection = Some((70016, String::new()));
    let mock = MockCloud::start(config).await;
    let client = stale_client(&mock);

    let error = client.device_list().await.expect_err("refused");
    let summary = error.auth_recovery().expect("evidence").summary();
    for secret in [
        SYNTHETIC_SERVICE_TOKEN,
        SYNTHETIC_REFRESHED_TOKEN,
        support::SYNTHETIC_SSECURITY,
        support::SYNTHETIC_PASS_TOKEN,
        support::SYNTHETIC_USER_ID,
    ] {
        assert!(
            !summary.contains(secret),
            "the summary must never carry a secret value, found {secret:?} in {summary:?}"
        );
    }
    // The `Display` surface (which the diagnostics line includes) is safe too.
    let displayed = error.to_string();
    assert!(
        !displayed.contains(SYNTHETIC_SERVICE_TOKEN),
        "display must not echo a token: {displayed}"
    );
    mock.assert_no_violations();
}
