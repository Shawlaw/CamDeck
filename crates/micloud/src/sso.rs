//! Shared plumbing for the SSO endpoints (QR start/poll, service-token refresh,
//! username/credential login and its challenge steps).
//!
//! Upstream implements these with `urllib` + a `CookieJar` (`micloud.py:107-118`,
//! `:260-296`) and the Go engine implements its own variant (`pkg/xiaomi/cloud.go`
//! `finishAuth`, see the `engine_patch` hunk `@@ -400,6 +416,7 @@`). Three behaviours are
//! common to all of them and are centralised here:
//!
//! 1. responses are prefixed with `&&&START&&&` before the JSON (`micloud.py:39-43`),
//! 2. the SSO server sets cookies on the `location` hop and the caller must scrape
//!    `serviceToken` out of them (`micloud.py:186-199`, `:280-286`), and
//! 3. every server-supplied URL is followed only after the allowlist check
//!    ([`crate::http::EndpointSet::validate_server_url`]).
//!
//! SSO responses are parsed into [`SsoJson`], a thin wrapper that keeps the raw
//! [`serde_json::Value`] plus the status code, because the QR flow cares about
//! `code`/`desc` while the login flow cares about `location`/`ssecurity`/`passToken`/
//! `userId`/`cUserId`/`captchaUrl`/`notificationUrl`.

use crate::error::CloudError;
use crate::http::{CookieJar, EndpointSet, HttpRequest, HttpResponse, HttpTransport, Timeouts};
use crate::region::Region;
use crate::signing::{HttpMethod, parse_json, strip_xiaomi_prefix};
use crate::token::Clock;
use serde_json::Value;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// Maximum number of redirect hops followed for an SSO `location` URL.
///
/// Upstream let `urllib` follow its default (10) redirects; 5 is enough for the observed
/// two-hop SSO chain and bounds a hostile `location` chain.
pub const MAX_SSO_REDIRECTS: usize = 5;

/// SSO business codes that mean "the QR code has not been scanned/confirmed yet".
///
/// Verbatim from `micloud.py:208-211`.
pub const QR_TRANSIENT_CODES: [i64; 3] = [70016, 70022, 87001];

/// SSO business code meaning "captcha required" (provisional, see [`crate::sso_login`]).
pub const SSO_CODE_CAPTCHA: i64 = 87001;

/// SSO business code meaning "wrong credential" (provisional, see [`crate::sso_login`]).
pub const SSO_CODE_INVALID_CREDENTIAL: i64 = 70016;

/// SSO business code meaning "two-factor verification required" (provisional, see
/// [`crate::sso_login`]).
pub const SSO_CODE_TWO_FACTOR: i64 = 70022;

/// A parsed SSO JSON response.
///
/// `Debug` is hand-written: SSO payloads carry `passToken`, `ssecurity`, `serviceToken`
/// and the account id, so a derived `Debug` would print credentials (C06-R03).
#[derive(Clone, PartialEq)]
pub struct SsoJson {
    /// Parsed JSON document (after stripping the `&&&START&&&` prefix).
    pub value: Value,
    /// HTTP status of the final response in the chain.
    pub status: u16,
    /// Response headers of the final response (cookies are scraped from the jar instead).
    pub headers: Vec<(String, String)>,
}

impl fmt::Debug for SsoJson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SsoJson")
            .field("status", &self.status)
            .field("code", &self.code())
            .field("value", &redact_sso_value(&self.value))
            .field("headers", &crate::http::redacted_headers(&self.headers))
            .finish()
    }
}

/// SSO JSON keys whose values are credentials or personal data.
const SSO_SENSITIVE_KEYS: [&str; 8] = [
    "passToken",
    "ssecurity",
    "serviceToken",
    "yetAnotherServiceToken",
    "cookie",
    "userId",
    "cUserId",
    "user",
];

/// Recursively replaces sensitive SSO fields with `<redacted>` for diagnostics.
fn redact_sso_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, field) in map {
                if SSO_SENSITIVE_KEYS.contains(&key.as_str()) {
                    out.insert(key.clone(), Value::String("<redacted>".to_string()));
                } else {
                    out.insert(key.clone(), redact_sso_value(field));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_sso_value).collect()),
        other => other.clone(),
    }
}

impl SsoJson {
    /// Business `code` field (`micloud.py:152`, `:180`, `:277`).
    pub fn code(&self) -> i64 {
        self.value.get("code").and_then(Value::as_i64).unwrap_or(0)
    }

    /// Whether the response is a success (`code == 0`).
    pub fn is_ok(&self) -> bool {
        self.code() == 0
    }

    /// Human description: `desc`, else `description`, else `message` (`micloud.py:154`).
    pub fn description(&self) -> String {
        for key in ["desc", "description", "message"] {
            if let Some(text) = self.value.get(key).and_then(Value::as_str)
                && !text.is_empty()
            {
                return text.to_string();
            }
        }
        String::new()
    }

    /// String field accessor.
    pub fn str_field(&self, key: &str) -> Option<&str> {
        self.value
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    }

    /// String field, defaulting to empty (upstream coerces with `str(...)`).
    pub fn str_or_empty(&self, key: &str) -> String {
        self.str_field(key).unwrap_or_default().to_string()
    }

    /// Scalar field as text, mirroring Python's `str(data.get(key, ""))`.
    ///
    /// # Why this exists (C16e repair R1)
    ///
    /// Upstream reads the QR confirm payload with `str()` (`micloud.py:262-264`), which coerces
    /// a **JSON number** to its decimal text. [`Self::str_field`] is `as_str()` only, so a
    /// numeric `userId` was invisible: the C16c precedence then fell back to `cUserId` — a
    /// *different identifier* — stored it as the account id, and sent it as
    /// `serviceLogin?...&userId=<cUserId>`, which SSO rejects with `70016`. That is the most
    /// plausible remaining explanation for the owner's fresh-scan bounce, and it is
    /// undiagnosable precisely because the fallback was silent.
    ///
    /// Semantics, matching `str()` for the shapes a JSON payload can carry:
    ///
    /// * string → itself;
    /// * number → its decimal text (integers **never** routed through `f64`, so a value above
    ///   2^53 survives exactly; floats render as `1.5`, `1.0` like Python);
    /// * bool → `True`/`False` (Python's `str(True)`);
    /// * `null`, arrays and objects are **not** scalars and are treated as absent (Python would
    ///   render `None`/a repr, neither of which is ever a usable identifier or token).
    ///
    /// Empty text is treated as absent, as before.
    pub fn scalar_field(&self, key: &str) -> Option<String> {
        let text = match self.value.get(key)? {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Bool(flag) => {
                if *flag {
                    "True".to_string()
                } else {
                    "False".to_string()
                }
            }
            _ => return None,
        };
        if text.is_empty() { None } else { Some(text) }
    }
}

/// Shared SSO request context: transport + endpoint policy + timeouts + clock.
#[derive(Debug, Clone)]
pub struct SsoContext {
    transport: Arc<dyn HttpTransport>,
    endpoints: EndpointSet,
    timeouts: Timeouts,
    clock: Arc<dyn Clock>,
}

impl SsoContext {
    /// Builds the context.
    pub fn new(
        transport: Arc<dyn HttpTransport>,
        endpoints: EndpointSet,
        timeouts: Timeouts,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            transport,
            endpoints,
            timeouts,
            clock,
        }
    }

    /// Endpoint policy in use.
    pub fn endpoints(&self) -> &EndpointSet {
        &self.endpoints
    }

    /// Clock in use.
    pub fn clock(&self) -> &dyn Clock {
        self.clock.as_ref()
    }

    /// `GET` returning JSON (QR start, QR long-poll, refresh and `serviceLogin`).
    ///
    /// `cookie_header` is the raw `Cookie:` header value, built by the caller from its jar.
    pub async fn get_json(
        &self,
        url: &str,
        user_agent: &str,
        cookie_header: Option<&str>,
    ) -> Result<(SsoJson, HttpResponse), CloudError> {
        let mut request = HttpRequest::new(HttpMethod::Get, url)
            .with_header("user-agent", user_agent)
            .with_header("accept-encoding", "identity");
        if let Some(cookie) = cookie_header {
            request = request.with_header("cookie", cookie);
        }
        let response = self.execute(request).await?;
        self.parse_response(response)
    }

    /// `GET` following the SSO redirect chain and storing every `Set-Cookie` in `jar`.
    ///
    /// Used for the `location` URL that hands out `serviceToken` (`micloud.py:186-199`,
    /// `:280-286`). Each hop is allowlist-checked before it is requested.
    pub async fn get_following(
        &self,
        url: &str,
        user_agent: &str,
        jar: &mut CookieJar,
    ) -> Result<HttpResponse, CloudError> {
        let mut current = url.to_string();
        for _ in 0..=MAX_SSO_REDIRECTS {
            self.endpoints.validate_server_url(&current)?;
            let mut request = HttpRequest::new(HttpMethod::Get, &current)
                .with_header("user-agent", user_agent)
                .with_header("accept-encoding", "identity");
            if !jar.is_empty() {
                request = request.with_header("cookie", jar.to_header_value());
            }
            let response = self.execute(request).await?;
            jar.store_from(&response);
            if !(300..400).contains(&response.status) {
                return Ok(response);
            }
            let location = response.header("location").ok_or_else(|| {
                CloudError::Protocol("SSO redirect without a Location header".into())
            })?;
            current = resolve_location(&current, location)?;
        }
        Err(CloudError::Protocol("too many SSO redirects".into()))
    }

    /// `POST` a form body and parse a JSON response (the credential-login step).
    pub async fn post_form_json(
        &self,
        url: &str,
        user_agent: &str,
        cookie_header: Option<&str>,
        body: String,
    ) -> Result<(SsoJson, HttpResponse), CloudError> {
        let mut request = HttpRequest::new(HttpMethod::Post, url)
            .with_header("user-agent", user_agent)
            .with_header("accept-encoding", "identity")
            .with_header("content-type", "application/x-www-form-urlencoded")
            .with_form_body(body);
        if let Some(cookie) = cookie_header {
            request = request.with_header("cookie", cookie);
        }
        let response = self.execute(request).await?;
        self.parse_response(response)
    }

    fn parse_response(
        &self,
        response: HttpResponse,
    ) -> Result<(SsoJson, HttpResponse), CloudError> {
        match response.status {
            200..=299 => {}
            429 => {
                return Err(CloudError::RateLimited {
                    retry_after: response.retry_after(),
                });
            }
            500..=599 => {
                return Err(CloudError::Server {
                    status: response.status,
                });
            }
            401 | 403 => return Err(CloudError::PermissionDenied),
            status => return Err(CloudError::Client { status }),
        }
        let text = std::str::from_utf8(&response.body)
            .map_err(|_| CloudError::Protocol("SSO response is not UTF-8".into()))?;
        let value = parse_json(strip_xiaomi_prefix(text.trim()))?;
        Ok((
            SsoJson {
                value,
                status: response.status,
                headers: response.headers.clone(),
            },
            response,
        ))
    }

    /// Executes one SSO request with the request deadline applied.
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, CloudError> {
        let deadline = self
            .timeouts
            .request
            .saturating_add(Duration::from_millis(250));
        match tokio::time::timeout(deadline, self.transport.execute(request)).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(error)) => Err(error.into_cloud_error()),
            Err(_) => Err(CloudError::Timeout),
        }
    }

    /// Region-independent SSO URL for a path, honouring the endpoint policy.
    pub fn sso_url(&self, path: &str) -> String {
        format!(
            "{}{}",
            self.endpoints.sso_base(),
            if path.starts_with('/') {
                path.to_string()
            } else {
                format!("/{path}")
            }
        )
    }

    /// `GET .../pass/serviceLogin` (C4, `micloud.py:266`).
    pub fn service_login_url(&self) -> String {
        self.endpoints.service_login_url()
    }

    /// `POST .../pass/serviceLoginAuth2` (credential-login step 2).
    pub fn service_login_auth2_url(&self) -> String {
        self.endpoints.service_login_auth2_url()
    }

    /// API URL for callers that only need the region-aware URL builder.
    pub fn region_api_url(&self, region: Region, path: &str) -> String {
        self.endpoints.api_url(region, path)
    }
}

/// Resolves an SSO `Location` header against the request URL.
fn resolve_location(base: &str, location: &str) -> Result<String, CloudError> {
    let base = url::Url::parse(base)
        .map_err(|_| CloudError::Protocol("SSO redirect base URL is malformed".into()))?;
    let joined = base
        .join(location)
        .map_err(|_| CloudError::Protocol("SSO redirect target is malformed".into()))?;
    Ok(joined.to_string())
}

/// Whether a QR long-poll code means "still waiting" (`micloud.py:208-211`).
pub fn is_transient_qr_code(code: i64) -> bool {
    QR_TRANSIENT_CODES.contains(&code)
}

/// Classifies an SSO error response for the QR/login flows.
///
/// The mapping is deliberately data-driven: a `captchaUrl` or `notificationUrl` field is a
/// stronger signal than a bare code, and the code-only fallbacks are documented as
/// provisional in [`crate::sso_login`].
pub fn classify_sso_failure(json: &SsoJson) -> CloudError {
    let code = json.code();
    if let Some(captcha_url) = json.str_field("captchaUrl") {
        return CloudError::CaptchaRequired {
            image_url: Some(captcha_url.to_string()),
        };
    }
    if json.str_field("notificationUrl").is_some() || json.str_field("verifyUrl").is_some() {
        return CloudError::TwoFactorRequired {
            target: json.str_field("maskedPhone").map(str::to_string),
        };
    }
    match code {
        SSO_CODE_CAPTCHA => CloudError::CaptchaRequired { image_url: None },
        SSO_CODE_TWO_FACTOR => CloudError::TwoFactorRequired { target: None },
        SSO_CODE_INVALID_CREDENTIAL => CloudError::InvalidCredentials { code: Some(code) },
        _ => CloudError::Rejected {
            code,
            message: bound_message(&json.description()),
        },
    }
}

/// Bounds a server-supplied message so a hostile/verbose cloud cannot bloat a log line.
pub fn bound_message(message: &str) -> String {
    let filtered: String = message
        .chars()
        .filter(|character| !character.is_control())
        .take(200)
        .collect();
    filtered.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sso(value: serde_json::Value) -> SsoJson {
        SsoJson {
            value,
            status: 200,
            headers: Vec::new(),
        }
    }

    /// C16e repair R1: `scalar_field` must reproduce Python's `str()` coercion, because that is
    /// what upstream uses to read the confirm payload.
    #[test]
    fn scalar_field_coerces_like_pythons_str() {
        // A string is passed through unchanged.
        assert_eq!(
            sso(serde_json::json!({"userId": "42"})).scalar_field("userId"),
            Some("42".to_string())
        );
        // An integer becomes its decimal text (this is the case the old `as_str()` missed).
        assert_eq!(
            sso(serde_json::json!({"userId": 42})).scalar_field("userId"),
            Some("42".to_string())
        );
        // Negative and zero.
        assert_eq!(
            sso(serde_json::json!({"userId": -7})).scalar_field("userId"),
            Some("-7".to_string())
        );
        assert_eq!(
            sso(serde_json::json!({"userId": 0})).scalar_field("userId"),
            Some("0".to_string())
        );
        // Above 2^53: must not route through f64, or the low digits would be corrupted.
        assert_eq!(
            sso(serde_json::json!({"userId": 9007199254740993i64})).scalar_field("userId"),
            Some("9007199254740993".to_string())
        );
        assert_eq!(
            sso(serde_json::json!({"userId": 18446744073709551615u64})).scalar_field("userId"),
            Some("18446744073709551615".to_string())
        );
        // Floats render like Python: `1.5` and `1.0`.
        assert_eq!(
            sso(serde_json::json!({"v": 1.5})).scalar_field("v"),
            Some("1.5".to_string())
        );
        assert_eq!(
            sso(serde_json::json!({"v": 1.0})).scalar_field("v"),
            Some("1.0".to_string())
        );
        // Bools follow `str(True)`/`str(False)`.
        assert_eq!(
            sso(serde_json::json!({"v": true})).scalar_field("v"),
            Some("True".to_string())
        );
        assert_eq!(
            sso(serde_json::json!({"v": false})).scalar_field("v"),
            Some("False".to_string())
        );
    }

    /// C16e repair R1: absent, empty, null and non-scalar values are all "no value" — never a
    /// synthesised `"None"` or a JSON repr.
    #[test]
    fn scalar_field_treats_non_scalars_and_empty_as_absent() {
        let json = sso(serde_json::json!({
            "missing": serde_json::Value::Null,
            "empty": "",
            "null": serde_json::Value::Null,
            "array": [1, 2],
            "object": {"a": 1},
        }));
        for key in ["absent", "empty", "null", "array", "object"] {
            assert_eq!(json.scalar_field(key), None, "{key} must be absent");
        }
        // The strict accessor is unchanged, so existing callers keep their behaviour.
        assert_eq!(sso(serde_json::json!({"n": 42})).str_field("n"), None);
    }

    #[test]
    fn sso_json_parses_prefixed_payloads() {
        let text = "&&&START&&&{\"code\":0,\"desc\":\"ok\",\"userId\":\"42\"}";
        let value = parse_json(strip_xiaomi_prefix(text)).expect("json");
        let json = SsoJson {
            value,
            status: 200,
            headers: Vec::new(),
        };
        assert!(json.is_ok());
        assert_eq!(json.description(), "ok");
        assert_eq!(json.str_or_empty("userId"), "42");
        assert_eq!(json.str_or_empty("missing"), "");
    }

    #[test]
    fn sso_failure_classification_prefers_fields_over_codes() {
        let captcha = SsoJson {
            value: serde_json::json!({
                "code": 87001,
                "captchaUrl": "https://account.xiaomi.com/captcha.png"
            }),
            status: 200,
            headers: Vec::new(),
        };
        assert!(matches!(
            classify_sso_failure(&captcha),
            CloudError::CaptchaRequired { image_url: Some(_) }
        ));
        let two_factor = SsoJson {
            value: serde_json::json!({
                "code": 70022,
                "notificationUrl": "https://account.xiaomi.com/verify",
                "maskedPhone": "138****0000"
            }),
            status: 200,
            headers: Vec::new(),
        };
        assert!(matches!(
            classify_sso_failure(&two_factor),
            CloudError::TwoFactorRequired { target: Some(_) }
        ));
        let wrong_credential = SsoJson {
            value: serde_json::json!({"code": 70016, "desc": "login failed"}),
            status: 200,
            headers: Vec::new(),
        };
        assert!(matches!(
            classify_sso_failure(&wrong_credential),
            CloudError::InvalidCredentials { code: Some(70016) }
        ));
        let other = SsoJson {
            value: serde_json::json!({"code": 9999, "desc": "nope"}),
            status: 200,
            headers: Vec::new(),
        };
        assert!(matches!(
            classify_sso_failure(&other),
            CloudError::Rejected { code: 9999, .. }
        ));
    }

    #[test]
    fn redirect_resolution_handles_relative_and_absolute_locations() {
        let base = "https://account.xiaomi.com/pass/serviceLogin?sid=xiaomiio";
        assert_eq!(
            resolve_location(base, "/sts/redirect").expect("relative"),
            "https://account.xiaomi.com/sts/redirect"
        );
        assert_eq!(
            resolve_location(base, "https://sts.api.io.mi.com/sts?x=1").expect("absolute"),
            "https://sts.api.io.mi.com/sts?x=1"
        );
        assert!(resolve_location(base, "http://[").is_err());
    }

    #[test]
    fn sso_url_honours_endpoint_mode() {
        use crate::test_support::NullTransport;

        let context = SsoContext::new(
            Arc::new(NullTransport),
            EndpointSet::production(),
            Timeouts::default(),
            Arc::new(crate::token::SystemClock),
        );
        assert_eq!(
            context.sso_url("/longPolling/loginUrl"),
            "https://account.xiaomi.com/longPolling/loginUrl"
        );
        assert_eq!(
            context.region_api_url(Region::Us, "/v2/home/device_list_page"),
            "https://us.api.io.mi.com/app/v2/home/device_list_page"
        );
    }

    #[test]
    fn messages_are_bounded() {
        let message = "x".repeat(500);
        assert_eq!(bound_message(&message).len(), 200);
        assert_eq!(bound_message("a\u{0}b"), "ab");
    }
}
