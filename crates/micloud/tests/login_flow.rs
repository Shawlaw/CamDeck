#![allow(clippy::field_reassign_with_default)] // scenarios set one field at a time; struct-update syntax hurts readability
//! Username/credential login state machine (captcha + two-factor) against the mock.
//!
//! The mock implements the request/response *shape* only; see `docs/adr/0004-micloud-port.md`
//! for why live verification of this stack is BLOCKED.

mod support;

use camdeck_micloud::http::ReqwestTransport;
use camdeck_micloud::{
    CloudError, CredentialHasher, CredentialLogin, Credentials, LoginOutcome, LoginStep,
    SsoContext, SystemClock, Timeouts,
};
use camdeck_security::SecretBytes;
use std::sync::Arc;
use std::time::Duration;
use support::{
    LoginOutcomeScript, MockCloud, MockConfig, SYNTHETIC_PASS_TOKEN, SYNTHETIC_REFRESHED_TOKEN,
    SYNTHETIC_SSECURITY, SYNTHETIC_USER_ID,
};

/// Deterministic synthetic hasher: not a credential hash, just a marker for the mock.
#[derive(Debug)]
struct TestHasher;

impl CredentialHasher for TestHasher {
    fn hash(&self, credential: &SecretBytes) -> Result<String, CloudError> {
        let text = credential.expose_secret_utf8()?;
        Ok(format!("synthetic-hash-{}", text.len()))
    }
}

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

fn credential() -> SecretBytes {
    SecretBytes::from_utf8("synthetic-account-credential").expect("secret")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn credential_login_completes_and_collects_the_token() {
    let mock = MockCloud::start(MockConfig::default()).await;
    let mut login = CredentialLogin::new(sso_context(&mock));
    login.begin("synthetic-user").await.expect("begin");
    assert_eq!(login.step(), LoginStep::Credentials);

    let outcome = login
        .submit_credential(&TestHasher, &credential())
        .await
        .expect("submit");
    assert_eq!(outcome, LoginOutcome::Authenticated);
    assert_eq!(login.step(), LoginStep::Authenticated);
    let credentials: Credentials = login.take_credentials().expect("credentials");
    assert_eq!(credentials.user_id(), SYNTHETIC_USER_ID);
    assert_eq!(credentials.expose_pass_token(), Some(SYNTHETIC_PASS_TOKEN));
    assert_eq!(
        credentials.expose_service_token(),
        Some(SYNTHETIC_REFRESHED_TOKEN)
    );
    assert_eq!(
        credentials.expose_ssecurity_b64(),
        Some(SYNTHETIC_SSECURITY)
    );

    // The credential itself never reaches the mock: only its hash does.
    for request in mock.requests() {
        let body = String::from_utf8_lossy(&request.body);
        assert!(
            !body.contains("synthetic-account-credential"),
            "the raw credential must never be sent: {body}"
        );
    }
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn captcha_challenge_then_success() {
    let mut config = MockConfig::default();
    config.login = LoginOutcomeScript::CaptchaThenSuccess;
    let mock = MockCloud::start(config).await;
    let mut login = CredentialLogin::new(sso_context(&mock));
    login.begin("synthetic-user").await.expect("begin");

    let outcome = login
        .submit_credential(&TestHasher, &credential())
        .await
        .expect("submit");
    match outcome {
        LoginOutcome::Captcha(challenge) => {
            assert_eq!(
                challenge.image_url.as_deref(),
                Some("https://account.xiaomi.com/mock-captcha.png")
            );
        }
        other => panic!("expected captcha, got {other:?}"),
    }
    assert_eq!(login.step(), LoginStep::Captcha);

    let outcome = login.submit_captcha("42").await.expect("captcha answer");
    assert_eq!(outcome, LoginOutcome::Authenticated);
    assert!(login.take_credentials().is_some());
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_factor_challenge_then_success() {
    let mut config = MockConfig::default();
    config.login = LoginOutcomeScript::TwoFactorThenSuccess;
    let mock = MockCloud::start(config).await;
    let mut login = CredentialLogin::new(sso_context(&mock));
    login.begin("synthetic-user").await.expect("begin");

    let outcome = login
        .submit_credential(&TestHasher, &credential())
        .await
        .expect("submit");
    match outcome {
        LoginOutcome::TwoFactor(challenge) => {
            assert!(challenge.notification_url.is_some());
            assert_eq!(challenge.target.as_deref(), Some("138****0000"));
        }
        other => panic!("expected two-factor, got {other:?}"),
    }
    assert_eq!(login.step(), LoginStep::TwoFactor);
    let outcome = login.submit_two_factor("123456").await.expect("code");
    assert_eq!(outcome, LoginOutcome::Authenticated);
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_credential_is_terminal() {
    let mut config = MockConfig::default();
    config.login = LoginOutcomeScript::InvalidCredential;
    let mock = MockCloud::start(config).await;
    let mut login = CredentialLogin::new(sso_context(&mock));
    login.begin("synthetic-user").await.expect("begin");

    let error = login
        .submit_credential(&TestHasher, &credential())
        .await
        .expect_err("rejected");
    assert_eq!(
        error.class(),
        camdeck_micloud::ErrorClass::InvalidCredentials
    );
    assert_eq!(login.step(), LoginStep::Failed);
    assert!(login.take_credentials().is_none());
}
