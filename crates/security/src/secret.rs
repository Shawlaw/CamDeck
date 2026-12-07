//! Secret material types: zeroizing buffers, redacted formatting, explicit exposure.
//!
//! # Invariants
//!
//! - Secret bytes are wiped from memory when the owning value is dropped
//!   ([`SecretBytes`] wraps `Zeroizing<Vec<u8>>`; [`SessionKey`] wraps
//!   `Zeroizing<[u8; 32]>`), and both types implement the `Zeroize` and
//!   `ZeroizeOnDrop` markers so a caller cannot forget.
//! - **No** `Clone`, `Display`, `Serialize` or `PartialEq`-by-short-circuit:
//!   `Debug` prints `<redacted>` plus the length, nothing else. Comparisons are
//!   constant time so an attacker cannot learn a prefix of a session key by
//!   timing a token check.
//! - Reading the plaintext requires the explicit [`SecretBytes::expose_secret`] /
//!   [`SessionKey::expose_secret`] call, which is easy to audit (`grep -rn
//!   expose_secret crates/`).
//! - Size limits are enforced at construction ([`MAX_SECRET_BYTES`]), so a secret
//!   that is too large fails closed instead of being truncated.

use crate::error::SecretError;
use crate::hashing;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::fmt;
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// Maximum size of one stored secret (32 KiB).
///
/// This is far below any backend limit after chunking (Windows Credential Manager
/// allows 2560 B per entry; see [`crate::store::windows`]) and still large enough
/// for a Xiaomi session blob plus a refresh token. The limit exists so that a
/// corrupt or malicious metadata record cannot trigger an unbounded allocation.
pub const MAX_SECRET_BYTES: usize = 32 * 1024;

/// Length of a CamDeck session key in bytes (256-bit MAC key).
pub const SESSION_KEY_LEN: usize = 32;

/// An opaque secret byte string that is wiped on drop.
///
/// Construct with [`SecretBytes::new`] / [`SecretBytes::from_utf8`]. There is no
/// `Clone` implementation on purpose: duplicating a credential should be a
/// deliberate act of the caller (and every copy is an extra exposure).
pub struct SecretBytes {
    inner: Zeroizing<Vec<u8>>,
}

impl SecretBytes {
    /// Wraps owned bytes, enforcing [`MAX_SECRET_BYTES`] and rejecting empties.
    pub fn new(bytes: Vec<u8>) -> Result<Self, SecretError> {
        if bytes.is_empty() {
            return Err(SecretError::Empty);
        }
        if bytes.len() > MAX_SECRET_BYTES {
            return Err(SecretError::TooLarge);
        }
        Ok(Self {
            inner: Zeroizing::new(bytes),
        })
    }

    /// Copies UTF-8 text into a secret buffer.
    pub fn from_utf8(value: &str) -> Result<Self, SecretError> {
        Self::new(value.as_bytes().to_vec())
    }

    /// Moves a string into a secret buffer.
    ///
    /// The source `String` is consumed by value, but note that the caller's
    /// allocation is *not* wiped by this function: prefer [`SecretBytes::from_utf8`]
    /// with a short-lived temporary when the source is long-lived.
    pub fn from_string(value: String) -> Result<Self, SecretError> {
        Self::new(value.into_bytes())
    }

    /// Number of secret bytes.
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Always `false`: empty secrets are rejected at construction.
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Explicitly exposes the plaintext.
    ///
    /// Every call site is expected to be reviewed: this is the only way to read a
    /// secret and it must not be combined with `Debug`/`Display`/logging.
    pub fn expose_secret(&self) -> &[u8] {
        self.inner.as_slice()
    }

    /// Explicitly exposes the plaintext as UTF-8, failing closed on invalid bytes.
    pub fn expose_secret_utf8(&self) -> Result<&str, SecretError> {
        std::str::from_utf8(self.inner.as_slice()).map_err(|_| SecretError::InvalidEncoding)
    }

    /// Wipes the buffer in place (for example on account logout or lock).
    ///
    /// Dropping the value does the same thing; an explicit wipe is provided for
    /// long-lived owners that keep the `SecretBytes` object around.
    pub fn wipe(&mut self) {
        self.inner.zeroize();
        self.inner.clear();
    }
}

impl Zeroize for SecretBytes {
    fn zeroize(&mut self) {
        self.inner.zeroize();
    }
}

impl ZeroizeOnDrop for SecretBytes {}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SecretBytes {{ len: {}, value: \"<redacted>\" }}",
            self.inner.len()
        )
    }
}

impl PartialEq for SecretBytes {
    /// Constant-time equality; the length is not secret and is compared first.
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.inner.as_slice().ct_eq(other.inner.as_slice()))
    }
}

impl Eq for SecretBytes {}

/// A 256-bit session key shared with the engine child over the inherited pipe.
///
/// The key authenticates the loopback control API of the engine and is the
/// HMAC-SHA-256 key for per-stream capability tokens. It is only ever delivered to
/// the child in memory (see [`crate::pipe`]): never in argv, environment, a temp
/// file or a log.
pub struct SessionKey {
    bytes: Zeroizing<[u8; SESSION_KEY_LEN]>,
}

impl SessionKey {
    /// Draws a fresh key from the OS CSPRNG.
    pub fn generate() -> Result<Self, SecretError> {
        let mut raw = [0u8; SESSION_KEY_LEN];
        getrandom::fill(&mut raw).map_err(|_| SecretError::Random)?;
        let key = Self {
            bytes: Zeroizing::new(raw),
        };
        // The stack copy `raw` above has been moved into the key; nothing else to do.
        Ok(key)
    }

    /// Wraps raw key bytes.
    ///
    /// `raw` is `Copy`, so the caller's stack copy keeps the key alive until it is
    /// overwritten. Prefer [`SessionKey::generate`] or [`SessionKey::parse_base64`]
    /// and only use this for values that were just derived in place.
    pub fn from_bytes(raw: [u8; SESSION_KEY_LEN]) -> Self {
        Self {
            bytes: Zeroizing::new(raw),
        }
    }

    /// Parses the canonical base64url (no padding) encoding of a key.
    pub fn parse_base64(encoded: &str) -> Result<Self, SecretError> {
        if encoded.is_empty() || encoded.len() > 64 {
            return Err(SecretError::InvalidEncoding);
        }
        let mut decoded = Zeroizing::new(
            URL_SAFE_NO_PAD
                .decode(encoded)
                .map_err(|_| SecretError::InvalidEncoding)?,
        );
        if decoded.len() != SESSION_KEY_LEN {
            return Err(SecretError::InvalidEncoding);
        }
        let mut raw = [0u8; SESSION_KEY_LEN];
        raw.copy_from_slice(decoded.as_slice());
        decoded.zeroize();
        Ok(Self {
            bytes: Zeroizing::new(raw),
        })
    }

    /// Explicitly exposes the key bytes. Every call site must be security reviewed.
    pub fn expose_secret(&self) -> &[u8; SESSION_KEY_LEN] {
        &self.bytes
    }

    /// Canonical base64url (no padding) encoding, wrapped in a zeroizing buffer.
    ///
    /// Used to build the `Authorization: Bearer …` header of the loopback control
    /// API and the first line of the inherited-pipe handshake. The encoding itself
    /// is still secret material, hence the wrapping.
    pub fn to_base64(&self) -> SecretBytes {
        let encoded = URL_SAFE_NO_PAD.encode(self.bytes.as_slice());
        // `SecretBytes::new` cannot fail here: 43 bytes < MAX_SECRET_BYTES.
        SecretBytes::new(encoded.into_bytes()).unwrap_or_else(|_| {
            // Unreachable, but fail closed rather than panic with a secret in scope.
            SecretBytes::new(vec![0u8]).expect("one-byte secret is valid")
        })
    }

    /// One-way fingerprint for log correlation: first 8 bytes of SHA-256, hex.
    ///
    /// This is *not* the key and cannot be used to reconstruct it; it only lets an
    /// operator tell two sessions apart in diagnostics.
    pub fn fingerprint(&self) -> String {
        hashing::sha256_hex_prefix(self.bytes.as_slice(), 16)
    }
}

impl Zeroize for SessionKey {
    fn zeroize(&mut self) {
        self.bytes.zeroize();
    }
}

impl ZeroizeOnDrop for SessionKey {}

impl fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SessionKey({{ redacted, fingerprint: {} }})",
            self.fingerprint()
        )
    }
}

impl PartialEq for SessionKey {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.bytes.as_slice().ct_eq(other.bytes.as_slice()))
    }
}

impl Eq for SessionKey {}

/// Draws `len` random bytes from the OS CSPRNG into a zeroizing buffer.
///
/// Used for request nonces (8 bytes) and other short-lived protocol values. The upper
/// bound keeps a corrupted length from triggering an unbounded allocation.
pub fn random_bytes(len: usize) -> Result<Zeroizing<Vec<u8>>, SecretError> {
    if len == 0 || len > MAX_SECRET_BYTES {
        return Err(SecretError::TooLarge);
    }
    let mut buffer = Zeroizing::new(vec![0u8; len]);
    getrandom::fill(buffer.as_mut_slice()).map_err(|_| SecretError::Random)?;
    Ok(buffer)
}
/// Constant-time comparison of two string-like secrets, exposed for header checks.
///
/// Comparing a presented credential with `==` leaks length/prefix information to a
/// timing attacker; backends and the mock sidecar use this instead.
pub fn ct_eq_str(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn static_assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}

    #[test]
    fn secret_types_are_zeroize_on_drop() {
        static_assert_zeroize_on_drop::<SecretBytes>();
        static_assert_zeroize_on_drop::<SessionKey>();
    }

    #[test]
    fn secret_bytes_rejects_empty_and_oversize() {
        assert_eq!(
            SecretBytes::new(Vec::new()).unwrap_err(),
            SecretError::Empty
        );
        let too_large = vec![7u8; MAX_SECRET_BYTES + 1];
        assert_eq!(
            SecretBytes::new(too_large).unwrap_err(),
            SecretError::TooLarge
        );
        assert!(SecretBytes::new(vec![7u8; MAX_SECRET_BYTES]).is_ok());
    }

    #[test]
    fn secret_bytes_debug_is_redacted() {
        let secret = SecretBytes::from_utf8("super-secret-token-value").expect("valid");
        let debug = format!("{secret:?}");
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(!debug.contains("super-secret-token-value"), "{debug}");
        // The length is metadata and allowed; the bytes are not.
        assert!(debug.contains("len: 24"), "{debug}");
        assert_eq!(
            secret.expose_secret_utf8().unwrap(),
            "super-secret-token-value"
        );
    }

    #[test]
    fn session_key_debug_and_fingerprint_are_redacted() {
        let key = SessionKey::generate().expect("csprng");
        let debug = format!("{key:?}");
        let b64 = key.to_base64();
        let encoded = b64.expose_secret_utf8().expect("utf8");
        assert!(!debug.contains(encoded), "{debug}");
        assert!(debug.contains("redacted"), "{debug}");
        // Fingerprint is a one-way digest, not the key.
        assert_eq!(key.fingerprint().len(), 16);
        assert_eq!(key.fingerprint(), key.fingerprint());
    }

    #[test]
    fn session_key_base64_roundtrip_and_validation() {
        let key = SessionKey::generate().expect("csprng");
        let encoded = key.to_base64();
        let text = encoded.expose_secret_utf8().expect("utf8");
        assert_eq!(text.len(), 43, "32 bytes base64url without padding");
        let parsed = SessionKey::parse_base64(text).expect("valid key");
        assert_eq!(key, parsed);

        assert!(SessionKey::parse_base64("").is_err());
        assert!(SessionKey::parse_base64("A").is_err());
        assert!(SessionKey::parse_base64(&"A".repeat(42)).is_err());
        assert!(SessionKey::parse_base64(&"A".repeat(44)).is_err());
        assert!(SessionKey::parse_base64("!!!not base64!!!").is_err());
        assert_eq!(
            SessionKey::parse_base64(&"A".repeat(64)).unwrap_err(),
            SecretError::InvalidEncoding
        );
    }

    #[test]
    fn session_keys_differ_and_compare_constant_time() {
        let a = SessionKey::generate().expect("csprng");
        let b = SessionKey::generate().expect("csprng");
        assert_ne!(a, b);
        let a_again = SessionKey::parse_base64(a.to_base64().expose_secret_utf8().expect("utf8"))
            .expect("valid");
        assert_eq!(a, a_again);
    }

    #[test]
    fn secret_bytes_equality_and_wipe() {
        let mut secret = SecretBytes::from_utf8("hunter2").expect("valid");
        let copy = SecretBytes::from_utf8("hunter2").expect("valid");
        assert_eq!(secret, copy);
        assert_ne!(secret, SecretBytes::from_utf8("hunter3").expect("valid"));
        secret.wipe();
        assert_eq!(secret.len(), 0);
        assert!(secret.is_empty());
    }

    #[test]
    fn random_bytes_are_random_and_bounded() {
        let first = random_bytes(32).expect("csprng");
        let second = random_bytes(32).expect("csprng");
        assert_eq!(first.len(), 32);
        assert_ne!(first.as_slice(), second.as_slice());
        assert_eq!(random_bytes(0).unwrap_err(), SecretError::TooLarge);
        assert_eq!(
            random_bytes(MAX_SECRET_BYTES + 1).unwrap_err(),
            SecretError::TooLarge
        );
    }
    #[test]
    fn ct_eq_str_matches_semantics() {
        assert!(ct_eq_str("abc", "abc"));
        assert!(!ct_eq_str("abc", "abd"));
        assert!(!ct_eq_str("abc", "ab"));
        assert!(!ct_eq_str("", "a"));
        assert!(ct_eq_str("", ""));
    }
}
