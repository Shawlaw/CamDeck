//! Small hashing helpers shared by the secret store, the pipe protocol and tokens.
//!
//! SHA-256 is used here for three distinct, non-interchangeable purposes:
//! 1. **Namespace tags** — a one-way tag for an account id so that Windows
//!    Credential Manager target names do not reveal the account identifier.
//! 2. **Integrity digests** — detect corrupt or truncated pipe/config payloads.
//! 3. **MAC message digests** (see [`crate::token`]), never as a substitute for the
//!    secret itself.
//!
//! These helpers return owned `String`/arrays and never take or return a secret
//! type, so they cannot accidentally log secret material.

use sha2::{Digest, Sha256};

/// SHA-256 digest of `bytes`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

/// Lowercase hex SHA-256 digest of `bytes` (64 characters).
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&sha256(bytes))
}

/// Lowercase hex SHA-256 digest of `bytes`, truncated to `hex_chars` characters.
///
/// Used only for non-secret correlation identifiers (for example a session-key
/// fingerprint in logs). Truncation is safe here because the value is a one-way
/// digest of a 256-bit random key, not a password.
pub fn sha256_hex_prefix(bytes: &[u8], hex_chars: usize) -> String {
    let mut hex = sha256_hex(bytes);
    hex.truncate(hex_chars.min(hex.len()));
    hex
}

/// Lowercase hex encoding without pulling in an extra dependency.
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Decodes a lowercase or uppercase hex string of even length.
///
/// Returns `None` on any invalid input; callers map that to a protocol error.
pub fn hex_decode(encoded: &str) -> Option<Vec<u8>> {
    if !encoded.len().is_multiple_of(2) {
        return None;
    }
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(encoded.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip() {
        let raw = [0x00u8, 0x0f, 0xa5, 0xff];
        let hex = hex_encode(&raw);
        assert_eq!(hex, "000fa5ff");
        assert_eq!(hex_decode(&hex).expect("valid hex"), raw);
        assert_eq!(hex_decode("0F"), Some(vec![0x0f]));
        assert_eq!(hex_decode("0"), None);
        assert_eq!(hex_decode("zz"), None);
    }

    #[test]
    fn sha256_matches_known_vector() {
        // NIST test vector for the empty input.
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(sha256_hex_prefix(b"", 8).len(), 8);
    }
}
