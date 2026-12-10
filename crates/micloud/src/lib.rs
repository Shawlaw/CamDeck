//! Xiaomi cloud protocol client: QR login, token lifecycle, regions, device list and PTZ.
//!
//! This crate is the Rust replacement for `micloud.py` (QR login, RC4-drop1024 signed
//! CoreApi/MiotApi calls, PTZ) plus the *shape* of the second auth stack that upstream
//! keeps inside the Go engine (`pkg/xiaomi/cloud.go` + `internal/xiaomi/xiaomi.go`
//! `apiAuth`). It is a protocol library: no UI, no engine, no I/O beyond HTTP through a
//! transport seam, and no persistence beyond [`camdeck_security::SecretStore`].
//!
//! # Scope (C06)
//!
//! | Area | Status | Evidence |
//! |---|---|---|
//! | signing/encryption (`s_nonce`, `rc4_hash__`, `signature`, RC4-drop1024, form/query encoding) | ported byte-exactly | golden vectors generated from the pinned `micloud.py` |
//! | QR login state machine | ported | `micloud.py:104-240`, mock SSO server |
//! | service-token refresh + single-flight | ported | `micloud.py:260-296`, `:343-346` |
//! | credential persistence | ported to `SecretStore` only | ADR-0002 / ADR-0005 |
//! | regions | ported (6 confirmed + `i3`/`tw` pattern-derived) | `micloud.py:29-36`, `:449-458` |
//! | device list + capability derivation | ported | `micloud.py:353-375`, `server.py:1301-1410` |
//! | PTZ encoding + dual-lens channel | ported | `micloud.py:535-553`, `server.py:225-270` |
//! | username/credential + captcha/2FA login | state machine + shape ported, live verification **BLOCKED** | `engine_patch` `apiAuth` hunks; no Python reference exists |
//! | shared/family accounts | **deferred** — upstream has no implementation; model hook only | `docs/upstream/inventory.md` §2.7, feature-matrix DEV-02 |
//!
//! # Non-negotiables (from `AGENTS.md` and the task pack)
//!
//! - TLS verification is never disabled and there is no custom root store; the production
//!   transport uses reqwest + rustls with the platform verifier.
//! - Cloud hosts come from a static region allowlist, and every URL a server hands back is
//!   validated before it is followed ([`http::EndpointSet::validate_server_url`]).
//! - Account tokens exist only as [`camdeck_security::SecretBytes`]-style values, are never
//!   `Debug`-printed and are persisted only through [`camdeck_security::SecretStore`].
//! - No real account, token or cloud call is used by tests: the test suite runs against a
//!   loopback mock server that verifies the client's signatures itself.
//!
//! # Layout
//!
//! - [`signing`] — the byte-exact crypto core (the part that must match Python).
//! - [`region`] — region table, host allowlist and URL policy helpers.
//! - [`http`] — transport trait, endpoint policy, cookies, retry/timeout configuration.
//! - [`token`] — credential set, expiry tracking, secret-store persistence.
//! - [`client`] — [`client::MiCloudClient`], the [`client::CloudClient`] trait, device
//!   list, RPC, PTZ, MIoT actions.
//! - [`device`] — device-list parsing, `device_profiles.json` catalog, capability
//!   derivation, dual-lens expansion.
//! - [`diagnostics`] — redacted, names-only login-failure diagnostics (C16c).
//! - [`qr`] — QR login state machine.
//! - [`sso_login`] — username/credential login with captcha/two-factor states.
//! - [`sso`] — shared SSO request plumbing.
//!
//! Documentation: `docs/protocol/xiaomi-cloud.md` (protocol as implemented) and
//! `docs/adr/0005-micloud-port.md` (decisions, deferred and BLOCKED items).

#![deny(missing_docs)]
#![deny(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod client;
pub mod device;
pub mod diagnostics;
pub mod error;
pub mod http;
pub mod qr;
pub mod region;
pub mod session;
pub mod signing;
pub mod sso;
pub mod sso_login;
pub mod token;

pub use client::{
    ClientConfig, ClientStatsSnapshot, CloudClient, CloudM3u8Request, DEVICE_LIST_PAGE_SIZE,
    MAX_DEVICE_LIST_PAGES, MiCloudClient, MiCloudClientBuilder, MiotActionRequest, PtzDirection,
    SignedGetHost,
};
pub use device::{
    CameraSlot, CloudDevice, CodecFamily, DeviceProfile, DeviceProfileCatalog,
    KNOWN_DUAL_LENS_MODELS, LensRole, expand_dual_lens, is_dual_lens_camera, ptz_slot,
};
pub use diagnostics::{LoginDiagnostics, NoLoginDiagnostics, PayloadShape};
pub use error::{
    AUTHENTICATION_BUSINESS_CODES, AuthRecovery, CloudError, CloudRejection, ErrorClass,
    MAX_CLOUD_MESSAGE_CHARS, MIN_REDACTABLE_SECRET_LEN, REDACTED, RefreshOutcome, SecretValues,
    is_business_authentication_rejection, sanitize_cloud_message,
    sanitize_cloud_message_with_secrets,
};
pub use http::{
    HttpRequest, HttpResponse, HttpTransport, RetryPolicy, Timeouts, TransportError,
    TransportErrorKind,
};
pub use qr::{
    QR_SESSION_LIFETIME, QrLoginSession, QrPollOutcome, QrSessionInfo, QrStart, QrStatus,
};
pub use region::{Region, RegionHosts, is_allowed_qr_image_url, is_allowed_sso_url};
pub use session::{
    AccountSession, CameraControlDenied, CameraControlTarget, DeviceSnapshot, EngineStream,
    EngineStreamPlan, QrFailureReason, QrLoginPoll, QrLoginStart, QrLoginState, QrPollStep,
    SessionAccount, SessionStatus, StreamPlanDiagnostics, StreamSkipReason, validate_png,
};
pub use signing::{HttpMethod, RC4_DROP_BYTES, SignedRequest};
pub use sso::{SsoContext, SsoJson};
pub use sso_login::{
    CaptchaChallenge, CredentialHasher, CredentialLogin, LoginOutcome, LoginStep,
    TwoFactorChallenge,
};
pub use token::{
    Clock, Credentials, DEFAULT_REFRESH_AFTER, RefreshSchedule, SystemClock, TokenSource,
    TokenState,
};

#[cfg(test)]
pub(crate) mod test_support {
    //! Test-only doubles used by the unit tests in this crate.
    //!
    //! Integration tests (`tests/`) do not use these: they run the real transport against
    //! the loopback mock cloud server, because the point of the integration suite is to
    //! exercise the wire format and the HTTP stack.

    use crate::http::{
        HttpRequest, HttpResponse, HttpTransport, TransportError, TransportErrorKind,
    };
    use crate::token::Clock;
    use async_trait::async_trait;
    use std::collections::VecDeque;
    use std::fmt;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::{Arc, Mutex};

    /// A transport that always fails: used where the test only needs a type.
    #[derive(Debug, Default)]
    pub struct NullTransport;

    #[async_trait]
    impl HttpTransport for NullTransport {
        async fn execute(&self, _request: HttpRequest) -> Result<HttpResponse, TransportError> {
            Err(TransportError::new(
                TransportErrorKind::Network,
                "null transport",
            ))
        }
    }

    /// A clock the test moves by hand.
    #[derive(Debug)]
    pub struct ManualClock {
        now_ms: AtomicI64,
    }

    impl ManualClock {
        /// Starts at `now_ms`.
        pub fn new(now_ms: i64) -> Self {
            Self {
                now_ms: AtomicI64::new(now_ms),
            }
        }

        /// Advances the clock by `delta_ms`.
        pub fn advance(&self, delta_ms: i64) {
            self.now_ms.fetch_add(delta_ms, Ordering::SeqCst);
        }
    }

    impl Clock for ManualClock {
        fn now_ms(&self) -> i64 {
            self.now_ms.load(Ordering::SeqCst)
        }
    }

    /// One scripted transport answer.
    #[derive(Debug)]
    pub enum ScriptedResponse {
        /// Return a response.
        Response(HttpResponse),
        /// Fail with a transport error.
        Error(TransportError),
        /// Never complete (for cancellation tests).
        Never,
    }

    /// Transport that replays a fixed answer list and records every request.
    #[derive(Debug)]
    pub struct ScriptedTransport {
        responses: Mutex<VecDeque<ScriptedResponse>>,
        requests: Mutex<Vec<HttpRequest>>,
    }

    impl ScriptedTransport {
        /// Builds the transport from a script.
        pub fn new(responses: Vec<ScriptedResponse>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
            })
        }

        /// Requests observed so far.
        pub fn requests(&self) -> Vec<HttpRequest> {
            self.requests
                .lock()
                .expect("scripted transport lock")
                .clone()
        }
    }

    #[async_trait]
    impl HttpTransport for ScriptedTransport {
        async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            self.requests
                .lock()
                .expect("scripted transport lock")
                .push(request);
            let next = self
                .responses
                .lock()
                .expect("scripted transport lock")
                .pop_front();
            match next {
                Some(ScriptedResponse::Response(response)) => Ok(response),
                Some(ScriptedResponse::Error(error)) => Err(error),
                Some(ScriptedResponse::Never) => std::future::pending().await,
                None => Err(TransportError::new(
                    TransportErrorKind::Network,
                    "scripted transport exhausted",
                )),
            }
        }
    }

    impl fmt::Display for ScriptedTransport {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("ScriptedTransport")
        }
    }
}
