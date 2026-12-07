//! Username/credential login state machine with captcha and two-factor steps.
//!
//! # Where this comes from, and what is *not* proven
//!
//! Upstream has a **second auth stack**: the Go engine's `apiAuth`
//! (`engine_patch/go2rtc_camdeck.patch`, `internal/xiaomi/xiaomi.go` hunks
//! `@@ -307,6 +349,26 @@` and `@@ -353,6 +416,201 @@`) accepts form fields `username`,
//! the account credential, `captcha` and `verify`, performs the SSO login through
//! `pkg/xiaomi/cloud.go`, and returns the captcha/2FA challenge to the UI
//! (`docs/upstream/credential-flow.md` §3). The Python `micloud.py` does **not** implement
//! this path, so there is no Python golden reference for it.
//!
//! What is ported with evidence:
//!
//! - the *state machine*: credentials → (captcha | two-factor) → authenticated, with the
//!   challenge carried as a typed error, and the token collected from the SSO `location`
//!   cookies exactly like the QR/refresh path (the `finishAuth` hunk shows
//!   `cookies = "userId=…; cUserId=…; serviceToken=…"` and `cUserId` is read there);
//! - the *request shape*: a `serviceLogin` GET to obtain `_sign`/`qs`, then a
//!   `serviceLoginAuth2` form POST carrying `user`, `hash`, `_sign`, `qs`, `sid`,
//!   `_json`, `_locale` — the same pair of steps the upstream Go client performs.
//!
//! What is deliberately **not** invented:
//!
//! - the credential hash function is **injected** ([`CredentialHasher`]). The crate never
//!   contains a "hash the account credential" implementation, because no pinned upstream
//!   file shows one and getting it wrong silently breaks a login. Production wiring is
//!   therefore BLOCKED until the Go reader is implemented and verified against a real
//!   account (see `docs/adr/0005-micloud-port.md`);
//! - the account credential is never stored, logged or persisted: it exists only inside
//!   the caller's [`camdeck_security::SecretBytes`] and is exposed exactly once, when the
//!   hash is computed.
//!
//! The whole flow is exercised against the loopback mock only (`tests/mock_login.rs`).

use crate::error::CloudError;
use crate::http::CookieJar;
use crate::signing::quote_plus;
use crate::sso::{SsoContext, SsoJson, bound_message, classify_sso_failure};
use crate::token::Credentials;
use camdeck_security::SecretBytes;
use std::fmt;

/// Computes the SSO `hash` form field from the account credential.
///
/// # Why a trait
///
/// The SSO password hash is a protocol detail with no pinned upstream Rust/Python
/// implementation to port from. Rather than guess it, the state machine takes it from the
/// caller. A production implementation is part of the deferred work (BLOCKED, see the
/// module docs); the mock-server test uses a synthetic hasher whose output is not a
/// credential hash at all.
pub trait CredentialHasher: Send + Sync + fmt::Debug {
    /// Hashes the credential into the value sent as the `hash` form field.
    ///
    /// Implementations must not log or persist the input.
    fn hash(&self, credential: &SecretBytes) -> Result<String, CloudError>;
}

/// Where the login flow currently stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LoginStep {
    /// Nothing attempted yet.
    Idle,
    /// `serviceLogin` was performed; credential submission is next.
    Credentials,
    /// The server wants a captcha answer.
    Captcha,
    /// The server wants a two-factor verification code.
    TwoFactor,
    /// Login completed; credentials are available once.
    Authenticated,
    /// The flow failed terminally.
    Failed,
}

/// Captcha challenge returned by SSO.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptchaChallenge {
    /// Captcha image URL (validated by the caller before fetching; not a credential).
    pub image_url: Option<String>,
    /// Server description, bounded.
    pub description: String,
}

/// Two-factor challenge returned by SSO.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TwoFactorChallenge {
    /// Notification URL the user must open, if the server supplied one.
    pub notification_url: Option<String>,
    /// Masked phone/e-mail hint, if any.
    pub target: Option<String>,
    /// Server description, bounded.
    pub description: String,
}

/// Outcome of one login step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginOutcome {
    /// Login completed; call [`CredentialLogin::take_credentials`].
    Authenticated,
    /// A captcha answer is required.
    Captcha(CaptchaChallenge),
    /// A two-factor code is required.
    TwoFactor(TwoFactorChallenge),
}

/// Username/credential login state machine.
pub struct CredentialLogin {
    sso: SsoContext,
    step: LoginStep,
    pending: Option<PendingLogin>,
    credentials: Option<Credentials>,
    error: Option<CloudError>,
}

#[derive(Debug, Clone)]
struct PendingLogin {
    user: String,
    cookie: String,
    sign: Option<String>,
    qs: Option<String>,
    ssecurity: Option<String>,
    /// The SSO `hash` value produced in step 2. Retained (it is a one-way hash, not the
    /// credential) so a captcha or two-factor retry replays the same login attempt, which
    /// is what the SSO server expects.
    hash: Option<String>,
}

impl fmt::Debug for CredentialLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialLogin")
            .field("step", &self.step)
            .field("has_credentials", &self.credentials.is_some())
            .field("has_error", &self.error.is_some())
            .finish_non_exhaustive()
    }
}

impl CredentialLogin {
    /// Creates the state machine in [`LoginStep::Idle`].
    pub fn new(sso: SsoContext) -> Self {
        Self {
            sso,
            step: LoginStep::Idle,
            pending: None,
            credentials: None,
            error: None,
        }
    }

    /// Current step.
    pub fn step(&self) -> LoginStep {
        self.step
    }

    /// Last terminal error, if any.
    pub fn error(&self) -> Option<&CloudError> {
        self.error.as_ref()
    }

    /// Takes the credential produced by a successful login (exactly once).
    pub fn take_credentials(&mut self) -> Option<Credentials> {
        self.credentials.take()
    }

    /// Resets the machine for a new attempt (the previous credential is dropped and wiped).
    pub fn reset(&mut self) {
        self.step = LoginStep::Idle;
        self.pending = None;
        self.credentials = None;
        self.error = None;
    }

    /// Step 1: `GET pass/serviceLogin` to obtain `_sign` and `qs`.
    ///
    /// The `_sign`/`qs` pair is bound to the subsequent `serviceLoginAuth2` POST; the
    /// account name is not secret but it is still only used in the form body and the
    /// cookie, never in a URL or a log line.
    pub async fn begin(&mut self, user: &str) -> Result<(), CloudError> {
        if user.is_empty() {
            return Err(CloudError::NotConfigured("empty account name"));
        }
        let url = format!(
            "{}?sid=xiaomiio&_json=true&_locale=zh_CN",
            self.sso.service_login_url()
        );
        let (json, response) = self
            .sso
            .get_json(&url, crate::client::QR_USER_AGENT, None)
            .await?;
        if json.code() != 0 {
            let error = classify_sso_failure(&json);
            self.fail(error.clone())?;
            return Err(error);
        }
        let mut jar = CookieJar::new();
        jar.store_from(&response);
        let cookie = jar.to_header_value();
        self.pending = Some(PendingLogin {
            user: user.to_string(),
            cookie,
            sign: json.str_field("_sign").map(str::to_string),
            qs: json.str_field("qs").map(str::to_string),
            ssecurity: json.str_field("ssecurity").map(str::to_string),
            hash: None,
        });
        self.step = LoginStep::Credentials;
        Ok(())
    }

    /// Step 2: submit the credential hash (`POST pass/serviceLoginAuth2`).
    pub async fn submit_credential(
        &mut self,
        hasher: &dyn CredentialHasher,
        credential: &SecretBytes,
    ) -> Result<LoginOutcome, CloudError> {
        if self.step != LoginStep::Credentials {
            return Err(CloudError::NotConfigured(
                "login step 2 requires a completed serviceLogin step",
            ));
        }
        let hash = hasher.hash(credential)?;
        if let Some(pending) = self.pending.as_mut() {
            pending.hash = Some(hash);
        }
        self.submit(&[]).await
    }

    /// Step 3a: answer the captcha (`captcha` form field, `apiAuth` hunk).
    pub async fn submit_captcha(&mut self, answer: &str) -> Result<LoginOutcome, CloudError> {
        if self.step != LoginStep::Captcha {
            return Err(CloudError::NotConfigured("no captcha challenge is pending"));
        }
        self.submit(&[("captcha", answer.to_string())]).await
    }

    /// Step 3b: submit the two-factor code (`verify` form field, `apiAuth` hunk).
    pub async fn submit_two_factor(&mut self, code: &str) -> Result<LoginOutcome, CloudError> {
        if self.step != LoginStep::TwoFactor {
            return Err(CloudError::NotConfigured(
                "no two-factor challenge is pending",
            ));
        }
        self.submit(&[("verify", code.to_string())]).await
    }

    async fn submit(&mut self, extra: &[(&str, String)]) -> Result<LoginOutcome, CloudError> {
        let Some(pending) = self.pending.clone() else {
            return Err(CloudError::NotConfigured("login has not been started"));
        };
        let mut fields: Vec<(String, String)> = vec![
            ("user".to_string(), pending.user.clone()),
            ("sid".to_string(), "xiaomiio".to_string()),
            ("_json".to_string(), "true".to_string()),
            ("_locale".to_string(), "zh_CN".to_string()),
            (
                "callback".to_string(),
                crate::region::STS_CALLBACK_URL.to_string(),
            ),
        ];
        if let Some(hash) = &pending.hash {
            fields.push(("hash".to_string(), hash.clone()));
        }
        if let Some(sign) = &pending.sign {
            fields.push(("_sign".to_string(), sign.clone()));
        }
        if let Some(qs) = &pending.qs {
            fields.push(("qs".to_string(), qs.clone()));
        }
        for (key, value) in extra {
            fields.push(((*key).to_string(), value.clone()));
        }
        let body = fields
            .iter()
            .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
            .collect::<Vec<_>>()
            .join("&");
        let cookie = if pending.cookie.is_empty() {
            None
        } else {
            Some(pending.cookie.as_str())
        };
        let url = format!(
            "{}?sid=xiaomiio&_json=true",
            self.sso.service_login_auth2_url()
        );
        let (json, response) = self
            .sso
            .post_form_json(&url, crate::client::QR_USER_AGENT, cookie, body)
            .await?;
        self.handle_response(json, response, &pending).await
    }

    async fn handle_response(
        &mut self,
        json: SsoJson,
        _response: crate::http::HttpResponse,
        pending: &PendingLogin,
    ) -> Result<LoginOutcome, CloudError> {
        if json.code() == 0 {
            let location = json.str_or_empty("location");
            if location.is_empty() {
                let error = CloudError::Protocol("login response has no location".into());
                self.fail(error.clone())?;
                return Err(error);
            }
            let mut jar = CookieJar::new();
            self.sso
                .get_following(&location, crate::client::QR_USER_AGENT, &mut jar)
                .await?;
            let service_token = jar.get("serviceToken").map(str::to_string);
            let user_id = {
                let from_body = json.str_or_empty("userId");
                if from_body.is_empty() {
                    jar.get("userId").unwrap_or_default().to_string()
                } else {
                    from_body
                }
            };
            let ssecurity = json
                .str_field("ssecurity")
                .map(str::to_string)
                .or_else(|| pending.ssecurity.clone())
                .ok_or_else(|| CloudError::Protocol("login response has no ssecurity".into()))?;
            let pass_token = json.str_field("passToken").map(str::to_string);
            let credentials = Credentials::from_login(
                user_id,
                pass_token.as_deref(),
                service_token.as_deref(),
                &ssecurity,
                self.sso.clock().now_ms(),
            )?;
            self.step = LoginStep::Authenticated;
            self.error = None;
            self.pending = None;
            self.credentials = Some(credentials);
            return Ok(LoginOutcome::Authenticated);
        }

        let description = bound_message(&json.description());
        if let Some(captcha_url) = json.str_field("captchaUrl") {
            self.step = LoginStep::Captcha;
            return Ok(LoginOutcome::Captcha(CaptchaChallenge {
                image_url: Some(captcha_url.to_string()),
                description,
            }));
        }
        if json.str_field("notificationUrl").is_some() || json.str_field("verifyUrl").is_some() {
            self.step = LoginStep::TwoFactor;
            return Ok(LoginOutcome::TwoFactor(TwoFactorChallenge {
                notification_url: json
                    .str_field("notificationUrl")
                    .or_else(|| json.str_field("verifyUrl"))
                    .map(str::to_string),
                target: json.str_field("maskedPhone").map(str::to_string),
                description,
            }));
        }
        let error = classify_sso_failure(&json);
        match error.class() {
            crate::error::ErrorClass::CaptchaRequired => {
                self.step = LoginStep::Captcha;
                Ok(LoginOutcome::Captcha(CaptchaChallenge {
                    image_url: None,
                    description,
                }))
            }
            crate::error::ErrorClass::TwoFactorRequired => {
                self.step = LoginStep::TwoFactor;
                Ok(LoginOutcome::TwoFactor(TwoFactorChallenge {
                    notification_url: None,
                    target: None,
                    description,
                }))
            }
            _ => {
                self.fail(error.clone())?;
                Err(error)
            }
        }
    }

    /// Records a terminal failure and clears the pending step (never the caller's secret).
    fn fail(&mut self, error: CloudError) -> Result<(), CloudError> {
        self.step = LoginStep::Failed;
        self.pending = None;
        self.error = Some(error);
        Ok(())
    }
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

    #[derive(Debug)]
    struct RecordingTransport {
        responses: Mutex<Vec<HttpResponse>>,
        requests: Mutex<Vec<HttpRequest>>,
    }

    impl RecordingTransport {
        fn new(responses: Vec<HttpResponse>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses),
                requests: Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait]
    impl HttpTransport for RecordingTransport {
        async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            self.requests.lock().expect("lock").push(request);
            let mut responses = self.responses.lock().expect("lock");
            if responses.is_empty() {
                return Err(TransportError::new(
                    TransportErrorKind::Network,
                    "no scripted response",
                ));
            }
            Ok(responses.remove(0))
        }
    }

    /// Synthetic hasher: not a credential hash, just a deterministic marker for the mock.
    #[derive(Debug)]
    struct SyntheticHasher;

    impl CredentialHasher for SyntheticHasher {
        fn hash(&self, credential: &SecretBytes) -> Result<String, CloudError> {
            let text = credential.expose_secret_utf8()?;
            Ok(format!("synthetic-hash-of-{}", text.len()))
        }
    }

    fn context(transport: Arc<dyn HttpTransport>) -> SsoContext {
        SsoContext::new(
            transport,
            crate::http::EndpointSet::loopback_test("http://127.0.0.1:9").expect("test endpoints"),
            Timeouts::default(),
            Arc::new(ManualClock::new(1_700_000_000_000)),
        )
    }

    #[tokio::test]
    async fn full_login_flow_reaches_authenticated() {
        let transport = RecordingTransport::new(vec![
            HttpResponse::new(
                200,
                vec![],
                b"&&&START&&&{\"code\":0,\"_sign\":\"sig\",\"qs\":\"?sid=xiaomiio\",\"ssecurity\":\"c3NlYw==\"}".to_vec(),
            ),
            HttpResponse::new(
                200,
                vec![],
                b"&&&START&&&{\"code\":0,\"location\":\"http://127.0.0.1:9/sso/loc\",\"userId\":\"42\",\"passToken\":\"pt\"}".to_vec(),
            ),
            HttpResponse::new(
                200,
                vec![("set-cookie".into(), "serviceToken=st; Path=/".into())],
                b"{}".to_vec(),
            ),
        ]);
        let mut login = CredentialLogin::new(context(transport.clone()));
        login.begin("user@example.test").await.expect("begin");
        assert_eq!(login.step(), LoginStep::Credentials);
        let credential = SecretBytes::from_utf8("synthetic-credential").expect("secret");
        let outcome = login
            .submit_credential(&SyntheticHasher, &credential)
            .await
            .expect("submit");
        assert_eq!(outcome, LoginOutcome::Authenticated);
        assert_eq!(login.step(), LoginStep::Authenticated);
        let credentials = login.take_credentials().expect("credentials");
        assert_eq!(credentials.user_id(), "42");
        assert_eq!(credentials.expose_service_token(), Some("st"));
        assert_eq!(credentials.expose_pass_token(), Some("pt"));

        let requests = transport.requests.lock().expect("lock");
        assert_eq!(requests.len(), 3);
        assert!(
            requests[0].url.contains("/pass/serviceLogin?"),
            "{}",
            requests[0].url
        );
        assert!(
            requests[1].url.contains("/pass/serviceLoginAuth2"),
            "{}",
            requests[1].url
        );
        let body = String::from_utf8(requests[1].body.clone()).expect("body");
        assert!(body.contains("user=user%40example.test"), "{body}");
        assert!(body.contains("hash=synthetic-hash-of-20"), "{body}");
        assert!(body.contains("sid=xiaomiio"), "{body}");
        assert!(!body.contains("synthetic-credential"), "{body}");
    }

    #[tokio::test]
    async fn captcha_challenge_is_a_typed_state_then_success() {
        let transport = RecordingTransport::new(vec![
            HttpResponse::new(200, vec![], b"&&&START&&&{\"code\":0,\"_sign\":\"s\",\"qs\":\"q\"}".to_vec()),
            HttpResponse::new(
                200,
                vec![],
                b"&&&START&&&{\"code\":87001,\"captchaUrl\":\"https://account.xiaomi.com/c.png\"}".to_vec(),
            ),
            HttpResponse::new(
                200,
                vec![],
                b"&&&START&&&{\"code\":0,\"location\":\"http://127.0.0.1:9/sso/loc\",\"userId\":\"42\",\"ssecurity\":\"c3NlYw==\"}".to_vec(),
            ),
            HttpResponse::new(
                200,
                vec![("set-cookie".into(), "serviceToken=st".into())],
                b"{}".to_vec(),
            ),
        ]);
        let mut login = CredentialLogin::new(context(transport));
        login.begin("user").await.expect("begin");
        let credential = SecretBytes::from_utf8("synthetic-credential").expect("secret");
        let outcome = login
            .submit_credential(&SyntheticHasher, &credential)
            .await
            .expect("challenge");
        match outcome {
            LoginOutcome::Captcha(challenge) => {
                assert!(challenge.image_url.is_some());
            }
            other => panic!("expected captcha, got {other:?}"),
        }
        assert_eq!(login.step(), LoginStep::Captcha);
        let outcome = login
            .submit_captcha("1234")
            .await
            .expect("captcha answered");
        assert_eq!(outcome, LoginOutcome::Authenticated);
        assert!(login.take_credentials().is_some());
    }

    #[tokio::test]
    async fn two_factor_challenge_is_a_typed_state() {
        let transport = RecordingTransport::new(vec![
            HttpResponse::new(200, vec![], b"&&&START&&&{\"code\":0}".to_vec()),
            HttpResponse::new(
                200,
                vec![],
                b"&&&START&&&{\"code\":70022,\"notificationUrl\":\"https://account.xiaomi.com/verify\",\"maskedPhone\":\"138****0000\"}".to_vec(),
            ),
        ]);
        let mut login = CredentialLogin::new(context(transport));
        login.begin("user").await.expect("begin");
        let credential = SecretBytes::from_utf8("synthetic-credential").expect("secret");
        let outcome = login
            .submit_credential(&SyntheticHasher, &credential)
            .await
            .expect("challenge");
        match outcome {
            LoginOutcome::TwoFactor(challenge) => {
                assert!(challenge.notification_url.is_some());
                assert_eq!(challenge.target.as_deref(), Some("138****0000"));
            }
            other => panic!("expected two-factor, got {other:?}"),
        }
        assert_eq!(login.step(), LoginStep::TwoFactor);
    }

    #[tokio::test]
    async fn wrong_credential_is_terminal_and_does_not_leak_the_secret() {
        let transport = RecordingTransport::new(vec![
            HttpResponse::new(200, vec![], b"&&&START&&&{\"code\":0}".to_vec()),
            HttpResponse::new(
                200,
                vec![],
                b"&&&START&&&{\"code\":70016,\"desc\":\"wrong password\"}".to_vec(),
            ),
        ]);
        let mut login = CredentialLogin::new(context(transport));
        login.begin("user").await.expect("begin");
        let credential = SecretBytes::from_utf8("super-secret-credential").expect("secret");
        let error = login
            .submit_credential(&SyntheticHasher, &credential)
            .await
            .expect_err("rejected");
        assert_eq!(error.class(), crate::error::ErrorClass::InvalidCredentials);
        assert_eq!(login.step(), LoginStep::Failed);
        let text = format!("{error:?} {error}");
        assert!(!text.contains("super-secret-credential"), "{text}");
    }

    #[tokio::test]
    async fn step_order_is_enforced() {
        let transport = RecordingTransport::new(Vec::new());
        let mut login = CredentialLogin::new(context(transport));
        let credential = SecretBytes::from_utf8("x").expect("secret");
        assert!(
            login
                .submit_credential(&SyntheticHasher, &credential)
                .await
                .is_err(),
            "cannot submit before begin"
        );
        assert!(login.submit_captcha("1").await.is_err());
        assert!(login.submit_two_factor("1").await.is_err());
    }
}
