//! Per-stream capability tokens: short-lived, least-privilege bearer credentials.
//!
//! # Why
//!
//! The web UI (and any future native player) must be able to open one media stream
//! without ever holding the session key that controls the engine. A capability token
//! is minted by the Rust supervisor for exactly one stream, with an expiry and an
//! explicit set of allowed operations, and is verified by the engine (or by the mock
//! sidecar in tests) without any shared state.
//!
//! # Format
//!
//! ```text
//! c1.<claims-b64url>.<mac-b64url>
//! ```
//!
//! - `c1` is the token version.
//! - `claims` is compact JSON, base64url without padding:
//!   `{"v":1,"s":"<stream id>","e":<unix expiry>,"o":<op bitmask>,"n":"<16 hex nonce>"}`.
//! - `mac` is HMAC-SHA-256 over `b"camdeck-fork/capability-token/v1\0" || claims-b64`
//!   keyed with the 32-byte session key, base64url without padding (43 characters).
//!
//! The token is a bearer credential, so [`CapabilityToken`] redacts its `Debug` and
//! zeroizes its buffer. Verification is constant time for the MAC and for the stream
//! comparison, checks the expiry against a caller-supplied clock and enforces the
//! required operation, so a token for stream A can never be replayed for stream B and
//! a `read` token can never be used for PTZ.
//!
//! # Limits
//!
//! Tokens are deliberately short-lived: issuing rejects any TTL above
//! [`MAX_TOKEN_TTL_SECS`] (5 minutes); the default is [`DEFAULT_TOKEN_TTL_SECS`]
//! (60 s). There is no revocation list — that is why the TTL is short and why the
//! scope is minimal. Revocation on logout is handled by rotating the session key,
//! which invalidates every outstanding token at once (the verifier no longer holds
//! the key that signed them).

use crate::hashing;
use crate::mac::{self, CAPABILITY_TOKEN_DOMAIN};
use crate::secret::{SecretBytes, SessionKey, ct_eq_str};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Token version prefix.
pub const TOKEN_VERSION: &str = "c1";
/// Default capability lifetime.
pub const DEFAULT_TOKEN_TTL_SECS: u64 = 60;
/// Hard upper bound for any capability lifetime.
pub const MAX_TOKEN_TTL_SECS: u64 = 300;
/// Maximum encoded token length accepted by the verifier.
pub const MAX_TOKEN_LEN: usize = 1024;
/// Maximum length of the claims JSON accepted by the verifier.
pub const MAX_CLAIMS_JSON_LEN: usize = 512;
/// Maximum stream-id length.
pub const MAX_STREAM_ID_LEN: usize = 128;

/// A failure while issuing or verifying a capability token.
///
/// No variant contains the token, the MAC or the session key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum TokenError {
    /// The encoded token is empty or longer than [`MAX_TOKEN_LEN`].
    #[error("capability token is too long")]
    TooLong,
    /// The token is not `c1.<claims>.<mac>`.
    #[error("capability token is malformed")]
    Malformed,
    /// The token version is not supported.
    #[error("unsupported capability token version")]
    UnsupportedVersion,
    /// The MAC does not match (forged, tampered or minted with another key).
    #[error("capability token MAC mismatch")]
    InvalidMac,
    /// The claims are structurally invalid or contain unknown fields.
    #[error("capability token claims are invalid")]
    InvalidClaims,
    /// The token has expired.
    #[error("capability token expired")]
    Expired,
    /// The token is valid but does not cover the requested stream or operation.
    #[error("capability token scope violation")]
    ScopeMismatch,
    /// The requested stream id is invalid.
    #[error("invalid stream id")]
    InvalidStream,
    /// The requested TTL is zero or above [`MAX_TOKEN_TTL_SECS`].
    #[error("invalid capability token lifetime")]
    InvalidTtl,
    /// The OS CSPRNG failed while creating the nonce.
    #[error("random number generation failed")]
    Random,
    /// The system clock is before the Unix epoch.
    #[error("system clock is invalid")]
    Clock,
}

/// The set of operations a capability token may grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapabilityOps(u8);

impl CapabilityOps {
    /// Read the media stream.
    pub const READ: Self = Self(0b001);
    /// Take a still snapshot.
    pub const SNAPSHOT: Self = Self(0b010);
    /// Move the camera (PTZ).
    pub const PTZ: Self = Self(0b100);
    const KNOWN_BITS: u8 = 0b111;

    /// Raw bitmask (as encoded in the claims).
    pub fn bits(self) -> u8 {
        self.0
    }

    /// Builds a set from a bitmask, rejecting unknown or empty sets.
    pub fn from_bits(bits: u8) -> Result<Self, TokenError> {
        if bits == 0 || bits & !Self::KNOWN_BITS != 0 {
            return Err(TokenError::InvalidClaims);
        }
        Ok(Self(bits))
    }

    /// Combines two sets.
    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether this set covers `op`.
    pub fn allows(self, op: CapabilityOp) -> bool {
        self.0 & op.bits() != 0
    }
}

/// One single operation that a token can grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityOp {
    /// Read the media stream.
    Read,
    /// Take a still snapshot.
    Snapshot,
    /// Move the camera.
    Ptz,
}

impl CapabilityOp {
    /// Bit of this operation inside [`CapabilityOps`].
    pub const fn bits(self) -> u8 {
        match self {
            CapabilityOp::Read => 0b001,
            CapabilityOp::Snapshot => 0b010,
            CapabilityOp::Ptz => 0b100,
        }
    }
}

/// Claim set of a capability token (wire format; unknown fields are rejected).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claims {
    v: u8,
    s: String,
    e: u64,
    o: u8,
    n: String,
}

/// A minted, opaque capability token (a bearer credential).
pub struct CapabilityToken {
    encoded: SecretBytes,
}

impl CapabilityToken {
    /// Explicitly exposes the token string, for the one place that must put it into
    /// an HTTP header. Never log the result.
    pub fn expose_token(&self) -> Result<&str, TokenError> {
        self.encoded
            .expose_secret_utf8()
            .map_err(|_| TokenError::Malformed)
    }
}

impl fmt::Debug for CapabilityToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CapabilityToken {{ value: \"<redacted>\" }}")
    }
}

/// A verified capability token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedCapability {
    /// Stream the token is bound to.
    pub stream: String,
    /// Granted operations.
    pub ops: CapabilityOps,
    /// Expiry as a Unix timestamp in seconds.
    pub expires_at: u64,
}

impl VerifiedCapability {
    /// Whether the token covers `op` (the required op was already checked).
    pub fn allows(&self, op: CapabilityOp) -> bool {
        self.ops.allows(op)
    }
}

/// Validates a stream id (`1..=128` printable ASCII characters, no space/control).
pub fn validate_stream_id(stream: &str) -> Result<(), TokenError> {
    if stream.is_empty() || stream.len() > MAX_STREAM_ID_LEN {
        return Err(TokenError::InvalidStream);
    }
    if !stream.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
        return Err(TokenError::InvalidStream);
    }
    Ok(())
}

/// Current Unix time in seconds.
pub fn now_unix() -> Result<u64, TokenError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .map_err(|_| TokenError::Clock)
}

fn compute_mac(session_key: &SessionKey, claims_b64: &str) -> [u8; 32] {
    mac::sign(
        session_key,
        CAPABILITY_TOKEN_DOMAIN,
        &[claims_b64.as_bytes()],
    )
}

/// Issues a capability token bound to one stream, operation set and expiry.
///
/// `now_unix` is an explicit clock so token expiry can be tested deterministically.
pub fn issue(
    session_key: &SessionKey,
    stream: &str,
    ops: CapabilityOps,
    ttl: Duration,
    now_unix: u64,
) -> Result<CapabilityToken, TokenError> {
    validate_stream_id(stream)?;
    if ops.bits() == 0 || ops.bits() & !0b111 != 0 {
        return Err(TokenError::InvalidClaims);
    }
    let ttl_secs = ttl.as_secs();
    if ttl_secs == 0 || ttl_secs > MAX_TOKEN_TTL_SECS {
        return Err(TokenError::InvalidTtl);
    }
    let expires_at = now_unix
        .checked_add(ttl_secs)
        .ok_or(TokenError::InvalidTtl)?;

    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|_| TokenError::Random)?;
    let claims = Claims {
        v: 1,
        s: stream.to_string(),
        e: expires_at,
        o: ops.bits(),
        n: hashing::hex_encode(&nonce),
    };
    let claims_json = serde_json::to_vec(&claims).map_err(|_| TokenError::InvalidClaims)?;
    if claims_json.len() > MAX_CLAIMS_JSON_LEN {
        return Err(TokenError::InvalidClaims);
    }
    let claims_b64 = URL_SAFE_NO_PAD.encode(&claims_json);
    let mac = compute_mac(session_key, &claims_b64);
    let token = format!(
        "{TOKEN_VERSION}.{claims_b64}.{}",
        URL_SAFE_NO_PAD.encode(mac)
    );
    let encoded = SecretBytes::from_string(token).map_err(|_| TokenError::Malformed)?;
    Ok(CapabilityToken { encoded })
}

/// Verifies a token against the session key, the required stream and operation.
///
/// Verification order is: length → structure → version → MAC (constant time) →
/// claims → expiry → scope. The MAC is checked before any claim is trusted, so a
/// forged token cannot influence the decision with attacker-chosen claims.
pub fn verify(
    session_key: &SessionKey,
    token: &str,
    required_stream: &str,
    required_op: CapabilityOp,
    now_unix: u64,
) -> Result<VerifiedCapability, TokenError> {
    if token.is_empty() || token.len() > MAX_TOKEN_LEN {
        return Err(TokenError::TooLong);
    }
    validate_stream_id(required_stream)?;

    let mut parts = token.split('.');
    let (Some(version), Some(claims_b64), Some(mac_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(TokenError::Malformed);
    };
    if version != TOKEN_VERSION {
        return Err(TokenError::UnsupportedVersion);
    }
    if claims_b64.is_empty() || claims_b64.len() > MAX_CLAIMS_JSON_LEN || mac_b64.is_empty() {
        return Err(TokenError::Malformed);
    }

    let presented_mac = URL_SAFE_NO_PAD
        .decode(mac_b64)
        .map_err(|_| TokenError::Malformed)?;
    if presented_mac.len() != 32 {
        return Err(TokenError::Malformed);
    }
    if !mac::verify(
        session_key,
        CAPABILITY_TOKEN_DOMAIN,
        &[claims_b64.as_bytes()],
        presented_mac.as_slice(),
    ) {
        return Err(TokenError::InvalidMac);
    }

    let claims_json = URL_SAFE_NO_PAD
        .decode(claims_b64)
        .map_err(|_| TokenError::InvalidClaims)?;
    if claims_json.len() > MAX_CLAIMS_JSON_LEN {
        return Err(TokenError::InvalidClaims);
    }
    let claims: Claims =
        serde_json::from_slice(&claims_json).map_err(|_| TokenError::InvalidClaims)?;
    if claims.v != 1 {
        return Err(TokenError::UnsupportedVersion);
    }
    validate_stream_id(&claims.s).map_err(|_| TokenError::InvalidClaims)?;
    if claims.n.len() != 16 || !claims.n.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(TokenError::InvalidClaims);
    }
    let ops = CapabilityOps::from_bits(claims.o)?;

    if now_unix >= claims.e {
        return Err(TokenError::Expired);
    }
    if !ct_eq_str(&claims.s, required_stream) {
        return Err(TokenError::ScopeMismatch);
    }
    if !ops.allows(required_op) {
        return Err(TokenError::ScopeMismatch);
    }

    Ok(VerifiedCapability {
        stream: claims.s,
        ops,
        expires_at: claims.e,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SessionKey {
        SessionKey::generate().expect("csprng")
    }

    fn token_for(
        key: &SessionKey,
        stream: &str,
        ops: CapabilityOps,
        ttl: u64,
        now: u64,
    ) -> CapabilityToken {
        issue(key, stream, ops, Duration::from_secs(ttl), now).expect("issue")
    }

    fn verify_ok(
        key: &SessionKey,
        token: &CapabilityToken,
        stream: &str,
        op: CapabilityOp,
        now: u64,
    ) -> VerifiedCapability {
        verify(key, token.expose_token().expect("token"), stream, op, now).expect("verify")
    }

    #[test]
    fn valid_token_verifies_and_exposes_scope() {
        let key = key();
        let now = 1_700_000_000u64;
        let token = token_for(&key, "stream-1", CapabilityOps::READ, 60, now);
        let verified = verify_ok(&key, &token, "stream-1", CapabilityOp::Read, now + 1);
        assert_eq!(verified.stream, "stream-1");
        assert_eq!(verified.ops, CapabilityOps::READ);
        assert_eq!(verified.expires_at, now + 60);
        assert!(verified.allows(CapabilityOp::Read));
        assert!(!verified.allows(CapabilityOp::Ptz));
    }

    #[test]
    fn token_debug_is_redacted() {
        let key = key();
        let token = token_for(&key, "stream-1", CapabilityOps::READ, 60, 1);
        let debug = format!("{token:?}");
        let encoded = token.expose_token().expect("token");
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(!debug.contains(encoded), "{debug}");
    }

    #[test]
    fn expiry_is_enforced_including_the_boundary() {
        let key = key();
        let now = 1_000u64;
        let token = token_for(&key, "stream-1", CapabilityOps::READ, 30, now);
        tokio_free_verify(&key, &token, now + 29);
        assert_eq!(
            verify(
                &key,
                token.expose_token().unwrap(),
                "stream-1",
                CapabilityOp::Read,
                now + 30
            )
            .unwrap_err(),
            TokenError::Expired
        );
    }

    fn tokio_free_verify(key: &SessionKey, token: &CapabilityToken, now: u64) {
        verify_ok(key, token, "stream-1", CapabilityOp::Read, now);
    }

    #[test]
    fn scope_violations_are_rejected() {
        let key = key();
        let token = token_for(&key, "stream-1", CapabilityOps::READ, 60, 10);
        assert_eq!(
            verify(
                &key,
                token.expose_token().unwrap(),
                "stream-2",
                CapabilityOp::Read,
                11
            )
            .unwrap_err(),
            TokenError::ScopeMismatch
        );
        assert_eq!(
            verify(
                &key,
                token.expose_token().unwrap(),
                "stream-1",
                CapabilityOp::Ptz,
                11
            )
            .unwrap_err(),
            TokenError::ScopeMismatch
        );
    }

    #[test]
    fn tampering_is_rejected() {
        let key = key();
        let token = token_for(&key, "stream-1", CapabilityOps::READ, 60, 10);
        let encoded = token.expose_token().unwrap().to_string();

        // Flip a character in the middle of the MAC. Flipping the *last* character is
        // unsafe as a test: a 32-byte MAC encodes to 43 base64url characters, so the
        // final character carries non-canonical trailing bits and a flip can be rejected
        // by the strict decoder as `Malformed` instead of failing the MAC comparison.
        let mac_start = encoded.rfind('.').expect("mac separator") + 1;
        let mut tampered = encoded.clone().into_bytes();
        let middle = mac_start + (tampered.len() - mac_start) / 2;
        tampered[middle] = if tampered[middle] == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(tampered).expect("ascii");
        assert_eq!(
            verify(&key, &tampered, "stream-1", CapabilityOp::Read, 11).unwrap_err(),
            TokenError::InvalidMac
        );

        // A non-canonical trailing character (only unused low bits changed) must still be
        // rejected, but through the strict decoder rather than the MAC comparison.
        let mut non_canonical = encoded.clone().into_bytes();
        let last = non_canonical.len() - 1;
        // 'B', 'C' and 'D' all carry non-zero padding bits in the final 6-bit group, so at
        // least one of them differs from the current character while staying non-canonical.
        let replacement = [b'B', b'C', b'D']
            .into_iter()
            .find(|candidate| *candidate != non_canonical[last])
            .expect("a non-canonical replacement exists");
        non_canonical[last] = replacement;
        let non_canonical = String::from_utf8(non_canonical).expect("ascii");
        let err = verify(&key, &non_canonical, "stream-1", CapabilityOp::Read, 11).unwrap_err();
        assert!(
            matches!(err, TokenError::Malformed | TokenError::InvalidMac),
            "non-canonical trailing MAC must be rejected, got {err:?}"
        );

        // Splice claims from another token: the MAC no longer matches.
        let other = token_for(&key, "stream-2", CapabilityOps::READ, 60, 10);
        let encoded_parts: Vec<&str> = encoded.split('.').collect();
        let other_parts: Vec<&str> = other.expose_token().unwrap().split('.').collect();
        let spliced = format!(
            "{}.{}.{}",
            encoded_parts[0], other_parts[1], encoded_parts[2]
        );
        assert_eq!(
            verify(&key, &spliced, "stream-1", CapabilityOp::Read, 11).unwrap_err(),
            TokenError::InvalidMac
        );

        assert_eq!(
            verify(&key, "c1.abc", "stream-1", CapabilityOp::Read, 11).unwrap_err(),
            TokenError::Malformed
        );
        assert_eq!(
            verify(&key, "", "stream-1", CapabilityOp::Read, 11).unwrap_err(),
            TokenError::TooLong
        );
        assert_eq!(
            verify(
                &key,
                &"A".repeat(MAX_TOKEN_LEN + 1),
                "s",
                CapabilityOp::Read,
                11
            )
            .unwrap_err(),
            TokenError::TooLong
        );
    }

    #[test]
    fn tokens_are_bound_to_the_session_key() {
        let session = key();
        let other_session = key();
        let token = token_for(&session, "stream-1", CapabilityOps::READ, 60, 10);
        assert_eq!(
            verify(
                &other_session,
                token.expose_token().unwrap(),
                "stream-1",
                CapabilityOp::Read,
                11
            )
            .unwrap_err(),
            TokenError::InvalidMac
        );
    }

    #[test]
    fn unsupported_version_is_rejected() {
        let key = key();
        let token = token_for(&key, "stream-1", CapabilityOps::READ, 60, 10);
        let encoded = token.expose_token().unwrap();
        let replaced = encoded.replacen(TOKEN_VERSION, "c2", 1);
        assert_eq!(
            verify(&key, &replaced, "stream-1", CapabilityOp::Read, 11).unwrap_err(),
            TokenError::UnsupportedVersion
        );
    }

    #[test]
    fn issue_rejects_bad_ttl_and_stream_ids() {
        let key = key();
        assert_eq!(
            issue(&key, "stream-1", CapabilityOps::READ, Duration::ZERO, 1).unwrap_err(),
            TokenError::InvalidTtl
        );
        assert_eq!(
            issue(
                &key,
                "stream-1",
                CapabilityOps::READ,
                Duration::from_secs(MAX_TOKEN_TTL_SECS + 1),
                1
            )
            .unwrap_err(),
            TokenError::InvalidTtl
        );
        assert_eq!(
            issue(&key, "", CapabilityOps::READ, Duration::from_secs(1), 1).unwrap_err(),
            TokenError::InvalidStream
        );
        assert_eq!(
            issue(
                &key,
                "bad stream id",
                CapabilityOps::READ,
                Duration::from_secs(1),
                1
            )
            .unwrap_err(),
            TokenError::InvalidStream
        );
        assert_eq!(
            issue(&key, "s", CapabilityOps(0), Duration::from_secs(1), 1).unwrap_err(),
            TokenError::InvalidClaims
        );
    }

    #[test]
    fn default_ttl_is_short() {
        const _: () = assert!(DEFAULT_TOKEN_TTL_SECS <= MAX_TOKEN_TTL_SECS);
        const _: () = assert!(MAX_TOKEN_TTL_SECS <= 300);
    }

    #[test]
    fn ops_bitmask_roundtrip() {
        assert!(CapabilityOps::from_bits(0).is_err());
        assert!(CapabilityOps::from_bits(0b1000).is_err());
        assert_eq!(
            CapabilityOps::from_bits(0b001).unwrap(),
            CapabilityOps::READ
        );
        let both = CapabilityOps::READ.union(CapabilityOps::PTZ);
        assert!(both.allows(CapabilityOp::Read));
        assert!(both.allows(CapabilityOp::Ptz));
        assert!(!both.allows(CapabilityOp::Snapshot));
        assert_eq!(both.bits(), 0b101);
    }

    #[test]
    fn clock_helper_returns_a_plausible_timestamp() {
        let now = now_unix().expect("clock");
        assert!(now > 1_704_067_200, "clock looks broken: {now}");
    }
}
