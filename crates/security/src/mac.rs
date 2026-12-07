//! HMAC-SHA-256 helpers shared by the capability tokens and the control API.
//!
//! # Why signing instead of sending a bearer key
//!
//! The engine control API runs on loopback, but the supervisor chooses the port before
//! the child binds it. A same-user process could win that race and impersonate the
//! engine. If the session key were sent as a bearer header, such a process would learn
//! the key from the very first health-check request. Instead, **the key is never put on
//! the wire**: the client sends an HMAC proof over a per-request nonce and the server
//! answers with its own proof, so both sides prove possession without revealing the
//! key. See `crates/engine/src/client.rs` and the protocol section of
//! `docs/adr/0002-secret-store-and-sidecar-ipc.md`.
//!
//! # Constant time
//!
//! Verification compares the tags with [`subtle::ConstantTimeEq`]. MAC tags are not
//! secret *per se* (they are transmitted), but a timing-observable comparison would
//! leak how many leading bytes matched, which weakens forgery attempts.

use crate::hashing;
use crate::secret::SessionKey;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

/// Domain separator for a control-API request signature.
pub const CONTROL_REQUEST_DOMAIN: &[u8] = b"camdeck-fork/control-request/v1\0";
/// Domain separator for a control-API response proof.
pub const CONTROL_RESPONSE_DOMAIN: &[u8] = b"camdeck-fork/control-response/v1\0";
/// Domain separator for a capability token.
pub const CAPABILITY_TOKEN_DOMAIN: &[u8] = b"camdeck-fork/capability-token/v1\0";

/// Computes HMAC-SHA-256 over `domain` followed by every part in `parts`.
///
/// The zero separator between parts makes the encoding unambiguous: a caller cannot
/// shift bytes from one field into the next.
pub fn sign(session_key: &SessionKey, domain: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    // HMAC accepts arbitrary key lengths, so this cannot fail for a 32-byte key.
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(session_key.expose_secret())
        .expect("HMAC accepts arbitrary key lengths");
    mac.update(domain);
    for part in parts {
        mac.update(part);
        mac.update(&[0]);
    }
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&tag);
    out
}

/// Computes the lowercase hex encoding of [`sign`].
pub fn sign_hex(session_key: &SessionKey, domain: &[u8], parts: &[&[u8]]) -> String {
    hashing::hex_encode(&sign(session_key, domain, parts))
}

/// Verifies a binary HMAC tag in constant time.
pub fn verify(session_key: &SessionKey, domain: &[u8], parts: &[&[u8]], tag: &[u8]) -> bool {
    let expected = sign(session_key, domain, parts);
    expected.len() == tag.len() && bool::from(expected.ct_eq(tag))
}

/// Verifies a lowercase/uppercase hex HMAC tag in constant time.
pub fn verify_hex(session_key: &SessionKey, domain: &[u8], parts: &[&[u8]], tag_hex: &str) -> bool {
    match hashing::hex_decode(tag_hex) {
        Some(tag) if tag.len() == 32 => verify(session_key, domain, parts, &tag),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_roundtrip_and_tamper_rejection() {
        let key = SessionKey::generate().expect("csprng");
        let parts: [&[u8]; 3] = [b"GET", b"/control/health", b"1700000000"];
        let tag = sign(&key, CONTROL_REQUEST_DOMAIN, &parts);
        assert!(verify(&key, CONTROL_REQUEST_DOMAIN, &parts, &tag));
        assert!(verify_hex(
            &key,
            CONTROL_REQUEST_DOMAIN,
            &parts,
            &hashing::hex_encode(&tag)
        ));

        // Wrong domain, wrong parts, wrong key and truncated tag all fail.
        assert!(!verify(&key, CONTROL_RESPONSE_DOMAIN, &parts, &tag));
        let other: [&[u8]; 3] = [b"GET", b"/control/other", b"1700000000"];
        assert!(!verify(&key, CONTROL_REQUEST_DOMAIN, &other, &tag));
        let other_key = SessionKey::generate().expect("csprng");
        assert!(!verify(&other_key, CONTROL_REQUEST_DOMAIN, &parts, &tag));
        assert!(!verify(&key, CONTROL_REQUEST_DOMAIN, &parts, &tag[..16]));
        assert!(!verify_hex(&key, CONTROL_REQUEST_DOMAIN, &parts, "zz"));
    }

    #[test]
    fn fields_are_separated_unambiguously() {
        let key = SessionKey::generate().expect("csprng");
        // "ab"+"c" must not equal "a"+"bc".
        let a = sign(&key, CONTROL_REQUEST_DOMAIN, &[b"ab", b"c"]);
        let b = sign(&key, CONTROL_REQUEST_DOMAIN, &[b"a", b"bc"]);
        assert_ne!(a, b);
    }
}
