//! Xiaomi cloud region table and host allowlist.
//!
//! Upstream keeps a six-entry allowlist (`micloud.py:29-36`) and rejects everything else
//! (`micloud.py:449-453`). The fork keeps the same table and adds `i3`/`tw`, which the
//! task pack lists as supported regions and which follow the identical host pattern; they
//! are marked [`Region::is_upstream_confirmed`] `== false` because no upstream line proves
//! them.
//!
//! | Region | API base | SmartCamera business host | Confirmed by |
//! |---|---|---|---|
//! | `cn` | `https://api.io.mi.com/app` | `https://business.smartcamera.api.io.mi.com` | `micloud.py:30`, `:458` |
//! | `de` | `https://de.api.io.mi.com/app` | `https://de.business.smartcamera.api.io.mi.com` | `micloud.py:31`, `:458` |
//! | `i2` | `https://i2.api.io.mi.com/app` | `https://i2.business.smartcamera.api.io.mi.com` | `micloud.py:32`, `:458` |
//! | `ru` | `https://ru.api.io.mi.com/app` | `https://ru.business.smartcamera.api.io.mi.com` | `micloud.py:33`, `:458` |
//! | `sg` | `https://sg.api.io.mi.com/app` | `https://sg.business.smartcamera.api.io.mi.com` | `micloud.py:34`, `:458` |
//! | `us` | `https://us.api.io.mi.com/app` | `https://us.business.smartcamera.api.io.mi.com` | `micloud.py:35`, `:458` |
//! | `i3` | `https://i3.api.io.mi.com/app` | `https://i3.business.smartcamera.api.io.mi.com` | pattern only (task pack) |
//! | `tw` | `https://tw.api.io.mi.com/app` | `https://tw.business.smartcamera.api.io.mi.com` | pattern only (task pack) |
//!
//! The SSO endpoints are global and not region-specific: `account.xiaomi.com` for login
//! and token refresh (`micloud.py:141`, `:266`), `sts.api.io.mi.com/sts` as the declared
//! callback (`micloud.py:127`).
//!
//! # Why an allowlist and not "whatever the server said"
//!
//! `AGENTS.md` requires cloud targets to be allowlisted and TLS verification to stay on.
//! Every URL that a cloud response hands back (the QR long-poll `lp` URL, the SSO
//! `location`, the QR image) is therefore validated against [`Region::hosts`] and the
//! global SSO hosts before the client will connect to it; see
//! [`crate::http::EndpointSet::validate_server_url`].

use crate::error::CloudError;
use serde::{Deserialize, Serialize};
use std::fmt;

/// The global Xiaomi account/SSO host used for QR login and token refresh.
pub const SSO_HOST: &str = "account.xiaomi.com";

/// The STS callback URL declared when a QR session is created (`micloud.py:127`).
pub const STS_CALLBACK_URL: &str = "https://sts.api.io.mi.com/sts";

/// The STS host. Only used as an allowlist entry; the client never calls it directly.
pub const STS_HOST: &str = "sts.api.io.mi.com";

/// One Xiaomi cloud region.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Region {
    /// Mainland China (`api.io.mi.com`).
    #[default]
    Cn,
    /// Germany.
    De,
    /// India (node 2).
    I2,
    /// India (node 3) — pattern-derived, not proven by upstream source.
    I3,
    /// Russia.
    Ru,
    /// Taiwan — pattern-derived, not proven by upstream source.
    Tw,
    /// Singapore.
    Sg,
    /// United States.
    Us,
}

impl Region {
    /// Every region the client accepts, in table order.
    pub const ALL: [Region; 8] = [
        Region::Cn,
        Region::De,
        Region::I2,
        Region::I3,
        Region::Ru,
        Region::Tw,
        Region::Sg,
        Region::Us,
    ];

    /// Regions pinned by `micloud.py:29-36`.
    pub const UPSTREAM_CONFIRMED: [Region; 6] = [
        Region::Cn,
        Region::De,
        Region::I2,
        Region::Ru,
        Region::Sg,
        Region::Us,
    ];

    /// Lowercase region code used in hosts, URLs and the `region` event field.
    pub fn code(self) -> &'static str {
        match self {
            Self::Cn => "cn",
            Self::De => "de",
            Self::I2 => "i2",
            Self::I3 => "i3",
            Self::Ru => "ru",
            Self::Tw => "tw",
            Self::Sg => "sg",
            Self::Us => "us",
        }
    }

    /// Uppercase region code used inside cloud-event payloads (`micloud.py:477`).
    pub fn upper_code(self) -> String {
        self.code().to_ascii_uppercase()
    }

    /// Whether `micloud.py` itself proves this region (see the table above).
    pub fn is_upstream_confirmed(self) -> bool {
        Self::UPSTREAM_CONFIRMED.contains(&self)
    }

    /// Parses a region code, applying upstream normalization (`micloud.py:449-453`):
    /// trim, lowercase, empty means `cn`, anything outside the allowlist is an error.
    pub fn parse(value: &str) -> Result<Self, CloudError> {
        let normalized = value.trim().to_ascii_lowercase();
        let normalized = if normalized.is_empty() {
            Self::Cn.code()
        } else {
            normalized.as_str()
        };
        Self::ALL
            .into_iter()
            .find(|region| region.code() == normalized)
            .ok_or_else(|| CloudError::InvalidRegion(value.to_string()))
    }

    /// Hosts for this region.
    pub fn hosts(self) -> RegionHosts {
        let code = self.code();
        if self == Self::Cn {
            RegionHosts {
                api_base: "https://api.io.mi.com/app".to_string(),
                smartcamera_business: "https://business.smartcamera.api.io.mi.com".to_string(),
                smartcamera_processor: "https://processor.smartcamera.api.io.mi.com".to_string(),
            }
        } else {
            RegionHosts {
                api_base: format!("https://{code}.api.io.mi.com/app"),
                smartcamera_business: format!("https://{code}.business.smartcamera.api.io.mi.com"),
                smartcamera_processor: format!(
                    "https://{code}.processor.smartcamera.api.io.mi.com"
                ),
            }
        }
    }

    /// Every hostname this region may legitimately contact (allowlist entries).
    pub fn allowed_hosts(self) -> Vec<String> {
        let code = self.code();
        let mut hosts = vec![
            SSO_HOST.to_string(),
            STS_HOST.to_string(),
            "api.io.mi.com".to_string(),
            "business.smartcamera.api.io.mi.com".to_string(),
            "processor.smartcamera.api.io.mi.com".to_string(),
            format!("{code}.api.io.mi.com"),
            format!("{code}.business.smartcamera.api.io.mi.com"),
            format!("{code}.processor.smartcamera.api.io.mi.com"),
        ];
        hosts.sort();
        hosts.dedup();
        hosts
    }
}

impl fmt::Display for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// Resolved hosts for one region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionHosts {
    /// Signed `POST` API base **including** the `/app` prefix (`micloud.py:29-36`).
    ///
    /// The signature covers the API path *without* this prefix (`micloud.py:311`,
    /// `:318`), so callers pass the bare path to
    /// [`crate::signing::sign_request`] and append it to this base.
    pub api_base: String,
    /// SmartCamera business host without a path prefix (`micloud.py:456-458`).
    pub smartcamera_business: String,
    /// SmartCamera processor host (`engine_patch/new_files/internal/xiaomi/events.go`
    /// `smartCameraHost()`, C15 in `docs/upstream/protocol-endpoints.md`).
    pub smartcamera_processor: String,
}

/// Whether `host` is in the production allowlist (exact match, no suffix matching).
///
/// Deliberately exact: `api.io.mi.com.evil.test` and `evil-api.io.mi.com` must fail, and
/// a suffix rule like `ends_with(".mi.com")` would accept any subdomain of a domain an
/// attacker cannot own — but also any *future* subdomain, which is not a decision this
/// crate gets to make.
pub fn is_allowed_cloud_host(host: &str) -> bool {
    Region::ALL
        .iter()
        .any(|region| region.allowed_hosts().iter().any(|allowed| allowed == host))
}

/// Whether `url` is an acceptable SSO-provided URL to follow (production policy).
///
/// Applies the same rules as upstream's QR-image allowlist (`server.py:413-424`): HTTPS
/// only, no userinfo, default port, and a host from the Xiaomi allowlist.
pub fn is_allowed_sso_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    if parsed.port_or_known_default() != Some(443) {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if is_allowed_cloud_host(host) {
        return true;
    }
    // C16 live finding: the QR long-poll host Xiaomi actually returns is a regional
    // subdomain of the already-allowlisted SSO apex (`c3.lp.account.xiaomi.com`,
    // `c3.account.xiaomi.com`). The apex itself is in the allowlist; its subdomains are the
    // same service behind a CDN, are TLS-verified like any other host, and are only ever
    // followed for the SSO redirect/long-poll chain. No other suffix is accepted.
    host.strip_suffix(".account.xiaomi.com")
        .is_some_and(|prefix| !prefix.is_empty())
}

/// Whether `url` is an acceptable QR *image* URL, mirroring `server.py:413-424`.
///
/// Upstream allows `xiaomi.com`/`mi.com` and their subdomains for the QR PNG; the port
/// keeps exactly that rule for the UI-facing helper even though the client never fetches
/// the image itself.
pub fn is_allowed_qr_image_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    if parsed.port_or_known_default() != Some(443) {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    host == "xiaomi.com"
        || host.ends_with(".xiaomi.com")
        || host == "mi.com"
        || host.ends_with(".mi.com")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_matches_upstream_region_hosts() {
        // Verbatim from micloud.py:29-36.
        assert_eq!(Region::Cn.hosts().api_base, "https://api.io.mi.com/app");
        assert_eq!(Region::De.hosts().api_base, "https://de.api.io.mi.com/app");
        assert_eq!(Region::I2.hosts().api_base, "https://i2.api.io.mi.com/app");
        assert_eq!(Region::Ru.hosts().api_base, "https://ru.api.io.mi.com/app");
        assert_eq!(Region::Sg.hosts().api_base, "https://sg.api.io.mi.com/app");
        assert_eq!(Region::Us.hosts().api_base, "https://us.api.io.mi.com/app");
        // micloud.py:456-458.
        assert_eq!(
            Region::Cn.hosts().smartcamera_business,
            "https://business.smartcamera.api.io.mi.com"
        );
        assert_eq!(
            Region::Us.hosts().smartcamera_business,
            "https://us.business.smartcamera.api.io.mi.com"
        );
    }

    #[test]
    fn confirmed_set_is_the_upstream_six() {
        let mut confirmed: Vec<&str> = Region::UPSTREAM_CONFIRMED
            .iter()
            .map(|region| region.code())
            .collect();
        confirmed.sort_unstable();
        assert_eq!(confirmed, ["cn", "de", "i2", "ru", "sg", "us"]);
        assert!(!Region::I3.is_upstream_confirmed());
        assert!(!Region::Tw.is_upstream_confirmed());
        assert_eq!(Region::ALL.len(), 8);
    }

    #[test]
    fn parse_normalizes_and_rejects() {
        assert_eq!(Region::parse("").expect("default"), Region::Cn);
        assert_eq!(Region::parse(" CN ").expect("trim"), Region::Cn);
        assert_eq!(Region::parse("Us").expect("lower"), Region::Us);
        assert_eq!(Region::parse("i3").expect("i3"), Region::I3);
        assert_eq!(Region::parse("tw").expect("tw"), Region::Tw);
        let error = Region::parse("xx").expect_err("rejected");
        assert_eq!(error.class(), crate::error::ErrorClass::NotConfigured);
    }

    #[test]
    fn host_allowlist_is_exact() {
        assert!(is_allowed_cloud_host("account.xiaomi.com"));
        assert!(is_allowed_cloud_host("api.io.mi.com"));
        assert!(is_allowed_cloud_host("us.api.io.mi.com"));
        assert!(is_allowed_cloud_host("business.smartcamera.api.io.mi.com"));
        assert!(is_allowed_cloud_host(
            "de.business.smartcamera.api.io.mi.com"
        ));
        assert!(!is_allowed_cloud_host("api.io.mi.com.evil.test"));
        assert!(!is_allowed_cloud_host("evil-api.io.mi.com"));
        assert!(!is_allowed_cloud_host(""));
        assert!(!is_allowed_cloud_host("127.0.0.1"));
    }

    #[test]
    fn sso_url_policy_rejects_cleartext_credentials_and_ports() {
        assert!(is_allowed_sso_url(
            "https://account.xiaomi.com/pass/serviceLogin?sid=xiaomiio"
        ));
        assert!(!is_allowed_sso_url("http://account.xiaomi.com/x"));
        assert!(!is_allowed_sso_url("https://user:pw@account.xiaomi.com/x"));
        assert!(!is_allowed_sso_url("https://account.xiaomi.com:8443/x"));
        // C16 live finding: regional SSO subdomains are returned by the real QR flow.
        assert!(is_allowed_sso_url(
            "https://c3.lp.account.xiaomi.com/lp/s?k=lp_x"
        ));
        assert!(is_allowed_sso_url(
            "https://c3.account.xiaomi.com/longPolling/login?ticket=x"
        ));
        assert!(!is_allowed_sso_url(
            "https://account.xiaomi.com.evil.test/x"
        ));
        assert!(!is_allowed_sso_url(
            "https://evil.account.xiaomi.com.evil.test/x"
        ));
        assert!(!is_allowed_sso_url("https://evil.test/x"));
        assert!(!is_allowed_sso_url("not a url"));
    }

    #[test]
    fn qr_image_policy_matches_upstream_allowlist() {
        assert!(is_allowed_qr_image_url("https://qr.xiaomi.com/a.png"));
        assert!(is_allowed_qr_image_url("https://mi.com/a.png"));
        assert!(is_allowed_qr_image_url("https://sts.api.io.mi.com/a.png"));
        assert!(!is_allowed_qr_image_url("http://qr.xiaomi.com/a.png"));
        assert!(!is_allowed_qr_image_url(
            "https://xiaomi.com.evil.test/a.png"
        ));
        assert!(!is_allowed_qr_image_url("https://evil.test/a.png"));
    }
}
