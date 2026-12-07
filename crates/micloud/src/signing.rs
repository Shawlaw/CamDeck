//! Byte-exact port of the Xiaomi cloud signing/encryption core.
//!
//! Source of truth: `micloud.py` at the pinned upstream baseline, which retains the
//! behaviour of the original Mi Home client:
//!
//! | Step | Upstream | Function here |
//! |---|---|---|
//! | RC4 with a 1024-byte keystream drop | `micloud.py:46-68` | [`rc4_drop1024`] |
//! | nonce = base64(8 random bytes ‖ BE minutes) | `micloud.py:71-76` | [`nonce_from`], [`generate_nonce`] |
//! | `s_nonce = b64(sha256(b64d(ssecurity) ‖ b64d(nonce)))` | `micloud.py:79-83` | [`signed_nonce`] |
//! | `signature = b64(sha1(METHOD&uri&sorted k=v…&s_nonce))` | `micloud.py:86-92` | [`signature`] |
//! | encrypt value with RC4(s_nonce) | `micloud.py:95-97` | [`encrypt_value`] |
//! | POST form assembly | `micloud.py:313-324` | [`sign_request`] |
//! | GET query assembly | `micloud.py:411-420` | [`sign_request`] |
//! | response: plain JSON or RC4 body | `micloud.py:348-351`, `:444-446` | [`decode_post_response`], [`decode_get_response`] |
//! | `&&&START&&&` prefix on SSO JSON | `micloud.py:39-43` | [`strip_xiaomi_prefix`] |
//!
//! Two properties are load-bearing and easy to break by "cleaning up":
//!
//! 1. the second signature is computed over the **already RC4-encrypted** parameters
//!    (the first one, `rc4_hash__`, is computed over the plaintext parameters), and
//! 2. the header name `x-xiaomi-protocal-flag-cli` is a typo in the official client. It
//!    is intentional (see [`crate::client::CLI_PROTOCOL_HEADER`]).
//!
//! Wire encoding uses Python `urllib.parse.urlencode` semantics (form encoding,
//! `quote_plus`, insertion order preserved), not RFC 3986 percent-encoding, because the
//! server compares the decoded values against the signature.

use crate::error::CloudError;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use camdeck_security::secret::random_bytes;
use sha1::Sha1;
use sha2::{Digest, Sha256};

/// Number of RC4 keystream bytes discarded before the first ciphertext byte.
///
/// Matches the Mi Home `RC4DropCoder` ("drop 1024") and `micloud.py:57-60`.
pub const RC4_DROP_BYTES: usize = 1024;

/// Size of the random part of a request nonce (`os.urandom(8)`, `micloud.py:74`).
pub const NONCE_RANDOM_BYTES: usize = 8;

/// Prefix the SSO endpoints put in front of their JSON (`micloud.py:39-43`).
pub const XIAOMI_JSON_PREFIX: &str = "&&&START&&&";

/// HTTP method of a signed request. Only `POST` and `GET` are used upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    /// Signed form `POST` against `api.io.mi.com/app` (`micloud.py:298-351`).
    Post,
    /// Signed query-string `GET` against `business.smartcamera.api.io.mi.com`
    /// (`micloud.py:405-446`).
    Get,
}

impl HttpMethod {
    /// Uppercase method token that participates in the signature string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Post => "POST",
            Self::Get => "GET",
        }
    }
}

/// Encodes bytes as standard base64 with padding (Python `base64.b64encode`).
pub fn base64_encode(bytes: &[u8]) -> String {
    BASE64.encode(bytes)
}

/// Decodes standard base64 with padding (Python `base64.b64decode`).
///
/// Python's decoder tolerates missing padding in the common cases while still rejecting
/// non-alphabet characters; this helper does the same: it strips ASCII whitespace,
/// restores missing `=` padding and then decodes strictly.
pub fn base64_decode(value: &str) -> Result<Vec<u8>, CloudError> {
    let cleaned: String = value.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let unpadded = cleaned.trim_end_matches('=');
    let mut padded = unpadded.to_string();
    let remainder = unpadded.len() % 4;
    if remainder == 1 {
        return Err(CloudError::Protocol(
            "base64 value has an impossible length".into(),
        ));
    }
    while !padded.len().is_multiple_of(4) {
        padded.push('=');
    }
    BASE64
        .decode(padded.as_bytes())
        .map_err(|_| CloudError::Protocol("invalid base64 value".into()))
}

/// RC4 with a 1024-byte keystream drop, byte-exact to `micloud.py:46-68`.
///
/// The key is the decoded `s_nonce` (32 bytes of SHA-256 output). An empty key is
/// rejected instead of panicking (Python would raise `ZeroDivisionError`).
pub fn rc4_drop1024(key: &[u8], data: &[u8]) -> Result<Vec<u8>, CloudError> {
    if key.is_empty() {
        return Err(CloudError::Protocol("empty RC4 key".into()));
    }
    let mut state: [u8; 256] = [0; 256];
    for (index, slot) in state.iter_mut().enumerate() {
        *slot = index as u8;
    }
    let mut j: u8 = 0;
    for i in 0..256usize {
        j = j.wrapping_add(state[i]).wrapping_add(key[i % key.len()]);
        state.swap(i, j as usize);
    }

    let mut i: u8 = 0;
    let mut j: u8 = 0;
    for _ in 0..RC4_DROP_BYTES {
        i = i.wrapping_add(1);
        j = j.wrapping_add(state[i as usize]);
        state.swap(i as usize, j as usize);
    }

    let mut out = Vec::with_capacity(data.len());
    for byte in data {
        i = i.wrapping_add(1);
        j = j.wrapping_add(state[i as usize]);
        state.swap(i as usize, j as usize);
        let index = state[i as usize].wrapping_add(state[j as usize]);
        out.push(byte ^ state[index as usize]);
    }
    Ok(out)
}

/// Builds a request nonce from a fixed random part and a fixed clock.
///
/// Layout is `base64(random[0..8] ‖ u32_be(now_ms / 60_000))`, exactly as
/// `micloud.py:71-76`. Exposed separately from [`generate_nonce`] so golden vectors can
/// pin the layout with a known random part.
pub fn nonce_from(now_ms: i64, random: &[u8]) -> Result<String, CloudError> {
    if random.len() != NONCE_RANDOM_BYTES {
        return Err(CloudError::Protocol(
            "nonce random part must be exactly 8 bytes".into(),
        ));
    }
    let minutes = now_ms.div_euclid(60_000);
    if !(0..=u32::MAX as i64).contains(&minutes) {
        return Err(CloudError::Protocol("nonce clock out of range".into()));
    }
    let mut raw = Vec::with_capacity(NONCE_RANDOM_BYTES + 4);
    raw.extend_from_slice(random);
    raw.extend_from_slice(&(minutes as u32).to_be_bytes());
    Ok(base64_encode(&raw))
}

/// Draws a fresh nonce from the OS CSPRNG for the given wall-clock milliseconds.
pub fn generate_nonce(now_ms: i64) -> Result<String, CloudError> {
    let random = random_bytes(NONCE_RANDOM_BYTES)?;
    nonce_from(now_ms, random.as_slice())
}

/// Computes `s_nonce = base64(sha256(base64_decode(ssecurity) ‖ base64_decode(nonce)))`.
///
/// This is the RC4 key **and** the last element of every signature string
/// (`micloud.py:79-83`).
pub fn signed_nonce(ssecurity_b64: &str, nonce_b64: &str) -> Result<String, CloudError> {
    let ssecurity = base64_decode(ssecurity_b64)?;
    let nonce = base64_decode(nonce_b64)?;
    let mut hasher = Sha256::new();
    hasher.update(&ssecurity);
    hasher.update(&nonce);
    Ok(base64_encode(hasher.finalize().as_slice()))
}

/// Builds the base64 SHA-1 signature over a sorted parameter set.
///
/// String layout (`micloud.py:86-92`): `METHOD & uri & k1=v1 & … & s_nonce`, where the
/// `k=v` pairs are sorted by key. Keys are ASCII, so Rust's byte ordering equals Python's
/// `sorted()`.
pub fn signature(
    method: HttpMethod,
    uri: &str,
    s_nonce: &str,
    params: &[(String, String)],
) -> String {
    let mut sorted: Vec<&(String, String)> = params.iter().collect();
    sorted.sort_by(|left, right| left.0.cmp(&right.0));

    let mut raw = String::with_capacity(64 + uri.len() + s_nonce.len() + params.len() * 24);
    raw.push_str(method.as_str());
    raw.push('&');
    raw.push_str(uri);
    for (key, value) in sorted {
        raw.push('&');
        raw.push_str(key);
        raw.push('=');
        raw.push_str(value);
    }
    raw.push('&');
    raw.push_str(s_nonce);

    let digest = Sha1::digest(raw.as_bytes());
    base64_encode(digest.as_slice())
}

/// Encrypts one UTF-8 value with RC4(s_nonce) and returns base64 ciphertext.
pub fn encrypt_value(s_nonce_b64: &str, plaintext: &str) -> Result<String, CloudError> {
    let key = base64_decode(s_nonce_b64)?;
    let ciphertext = rc4_drop1024(&key, plaintext.as_bytes())?;
    Ok(base64_encode(&ciphertext))
}

/// Decrypts one base64 ciphertext with RC4(s_nonce).
pub fn decrypt_value(s_nonce_b64: &str, ciphertext_b64: &str) -> Result<Vec<u8>, CloudError> {
    let key = base64_decode(s_nonce_b64)?;
    let ciphertext = base64_decode(ciphertext_b64)?;
    rc4_drop1024(&key, &ciphertext)
}

/// Percent-encodes one value with Python `urllib.parse.quote_plus` semantics.
///
/// Always-safe characters are `A-Z a-z 0-9 _ . - ~`; a space becomes `+`; every other
/// byte of the UTF-8 encoding becomes `%XX` with uppercase hex digits. This is what
/// `urllib.parse.urlencode` produces for both the body (`micloud.py:324`) and the query
/// string (`:420`).
pub fn quote_plus(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(*byte as char);
            }
            b' ' => out.push('+'),
            other => {
                out.push('%');
                out.push(
                    char::from_digit((other >> 4) as u32, 16)
                        .unwrap_or('0')
                        .to_ascii_uppercase(),
                );
                out.push(
                    char::from_digit((other & 0x0f) as u32, 16)
                        .unwrap_or('0')
                        .to_ascii_uppercase(),
                );
            }
        }
    }
    out
}

/// Form-encodes an ordered parameter list (`k=v&k=v…`, `quote_plus` on both sides).
pub fn encode_form(params: &[(String, String)]) -> String {
    let mut out = String::new();
    for (index, (key, value)) in params.iter().enumerate() {
        if index > 0 {
            out.push('&');
        }
        out.push_str(&quote_plus(key));
        out.push('=');
        out.push_str(&quote_plus(value));
    }
    out
}

/// A fully assembled signed request: plaintext parameters, encrypted parameters, and the
/// exact body/query string that must go on the wire.
#[derive(Debug, Clone)]
pub struct SignedRequest {
    /// HTTP method used for the signature.
    pub method: HttpMethod,
    /// Request path the signature covers (for example `/v2/home/device_list_page`).
    pub path: String,
    /// Raw `_nonce` value sent in plaintext.
    pub nonce: String,
    /// Derived RC4 key / signature salt.
    pub s_nonce: String,
    /// Plaintext request parameters, in wire order (`data`, `rc4_hash__`).
    pub params: Vec<(String, String)>,
    /// Encrypted parameters in wire order.
    ///
    /// `POST`: `data`, `rc4_hash__`, `signature`, `ssecurity`, `_nonce`.
    /// `GET`: `data`, `rc4_hash__`, `signature`, `_nonce` (no `ssecurity`;
    /// `micloud.py:411-420`).
    pub encrypted_params: Vec<(String, String)>,
    /// Form body for `POST`; empty for `GET`.
    pub body: String,
    /// Query string for `GET`; empty for `POST`.
    pub query: String,
}

/// Assembles a signed request byte-exactly like `micloud.py:313-324` (POST) and
/// `:411-420` (GET).
///
/// `data_json` must be the compact JSON of the payload (`separators=(",", ":")`,
/// `ensure_ascii=False` in Python). The crate builds payloads from structs whose field
/// order matches upstream so this string is deterministic.
pub fn sign_request(
    method: HttpMethod,
    path: &str,
    ssecurity_b64: &str,
    nonce: &str,
    data_json: &str,
) -> Result<SignedRequest, CloudError> {
    let s_nonce = signed_nonce(ssecurity_b64, nonce)?;

    let mut params: Vec<(String, String)> = vec![("data".to_string(), data_json.to_string())];
    let rc4_hash = signature(method, path, &s_nonce, &params);
    params.push(("rc4_hash__".to_string(), rc4_hash));

    let mut encrypted: Vec<(String, String)> = Vec::with_capacity(params.len() + 2);
    for (key, value) in &params {
        encrypted.push((key.clone(), encrypt_value(&s_nonce, value)?));
    }
    let sig = signature(method, path, &s_nonce, &encrypted);
    encrypted.push(("signature".to_string(), sig));
    if method == HttpMethod::Post {
        encrypted.push(("ssecurity".to_string(), ssecurity_b64.to_string()));
    }
    encrypted.push(("_nonce".to_string(), nonce.to_string()));

    let encoded = encode_form(&encrypted);
    let (body, query) = match method {
        HttpMethod::Post => (encoded, String::new()),
        HttpMethod::Get => (String::new(), encoded),
    };

    Ok(SignedRequest {
        method,
        path: path.to_string(),
        nonce: nonce.to_string(),
        s_nonce,
        params,
        encrypted_params: encrypted,
        body,
        query,
    })
}

/// Removes the `&&&START&&&` prefix SSO endpoints put in front of their JSON.
pub fn strip_xiaomi_prefix(text: &str) -> &str {
    text.strip_prefix(XIAOMI_JSON_PREFIX).unwrap_or(text)
}

/// Trims ASCII whitespace exactly like Python `str.strip()` does for transport bodies.
fn trimmed(body: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = body.len();
    while start < end && body[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && body[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    &body[start..end]
}

/// Decodes a signed `POST` response body (`micloud.py:348-351`).
///
/// A body that starts with `{` is already JSON; anything else is base64 RC4 ciphertext
/// keyed with `s_nonce` and is decrypted to UTF-8 (lossy, like `errors="replace"`).
pub fn decode_post_response(s_nonce: &str, body: &[u8]) -> Result<String, CloudError> {
    let body = trimmed(body);
    if body.starts_with(b"{") {
        return std::str::from_utf8(body)
            .map(str::to_owned)
            .map_err(|_| CloudError::Protocol("non-UTF-8 JSON response".into()));
    }
    let ciphertext = std::str::from_utf8(body)
        .map_err(|_| CloudError::Protocol("non-UTF-8 encrypted response".into()))?;
    let plain = decrypt_value(s_nonce, ciphertext)?;
    Ok(String::from_utf8_lossy(&plain).into_owned())
}

/// Decodes a signed `GET` response body (`micloud.py:444-446`).
///
/// Besides plain JSON, the business APIs also return a plain `#EXTM3U` playlist; both
/// are passed through unchanged, everything else is RC4 ciphertext.
pub fn decode_get_response(s_nonce: &str, body: &[u8]) -> Result<String, CloudError> {
    let body = trimmed(body);
    if body.starts_with(b"{") || body.starts_with(b"#EXTM3U") {
        return std::str::from_utf8(body)
            .map(str::to_owned)
            .map_err(|_| CloudError::Protocol("non-UTF-8 plain response".into()));
    }
    let ciphertext = std::str::from_utf8(body)
        .map_err(|_| CloudError::Protocol("non-UTF-8 encrypted response".into()))?;
    let plain = decrypt_value(s_nonce, ciphertext)?;
    Ok(String::from_utf8_lossy(&plain).into_owned())
}

/// Parses a JSON document from a decoded response.
pub fn parse_json(text: &str) -> Result<serde_json::Value, CloudError> {
    serde_json::from_str(text)
        .map_err(|error| CloudError::Protocol(format!("invalid JSON: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_plus_matches_python_urlencode() {
        // Expected values produced by Python 3 `urllib.parse.quote_plus`.
        assert_eq!(quote_plus("a b"), "a+b");
        assert_eq!(quote_plus("a+b"), "a%2Bb");
        assert_eq!(quote_plus("a/b="), "a%2Fb%3D");
        assert_eq!(quote_plus("~_.-"), "~_.-");
        assert_eq!(quote_plus("你好"), "%E4%BD%A0%E5%A5%BD");
        assert_eq!(quote_plus(""), "");
        assert_eq!(encode_form(&[("k".into(), "v v".into())]), "k=v+v");
    }

    #[test]
    fn rc4_rejects_empty_key_and_roundtrips() {
        assert!(rc4_drop1024(&[], b"x").is_err());
        let key = b"0123456789abcdef0123456789abcdef";
        let plaintext = b"the quick brown fox";
        let cipher = rc4_drop1024(key, plaintext).expect("cipher");
        assert_ne!(cipher.as_slice(), plaintext.as_slice());
        let back = rc4_drop1024(key, &cipher).expect("decipher");
        assert_eq!(back.as_slice(), plaintext.as_slice());
        // Empty payload stays empty.
        assert!(rc4_drop1024(key, b"").expect("empty").is_empty());
    }

    #[test]
    fn nonce_layout_is_eight_random_bytes_plus_minutes() {
        let now_ms = 1_766_000_000_000i64;
        let minutes = now_ms / 60_000;
        let nonce = nonce_from(now_ms, &[1, 2, 3, 4, 5, 6, 7, 8]).expect("nonce");
        let decoded = base64_decode(&nonce).expect("base64");
        assert_eq!(decoded.len(), 12);
        assert_eq!(&decoded[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            &decoded[8..],
            &(minutes as u32).to_be_bytes(),
            "minutes are big-endian"
        );
        assert_eq!(nonce.len(), 16, "12 bytes base64 with padding");
        assert!(nonce_from(now_ms, &[1, 2, 3]).is_err());
    }

    #[test]
    fn signed_nonce_is_sha256_over_decoded_inputs() {
        let ssecurity = base64_encode(b"test-ssecurity-value");
        let nonce = base64_encode(b"0123456789ab");
        let s_nonce = signed_nonce(&ssecurity, &nonce).expect("s_nonce");
        let mut hasher = Sha256::new();
        hasher.update(b"test-ssecurity-value");
        hasher.update(b"0123456789ab");
        assert_eq!(s_nonce, base64_encode(hasher.finalize().as_slice()));
        assert!(signed_nonce("!!!", &nonce).is_err());
        assert!(signed_nonce(&ssecurity, "!!!").is_err());
    }

    #[test]
    fn signature_sorts_parameters_and_appends_s_nonce() {
        let params = vec![
            ("b".to_string(), "2".to_string()),
            ("a".to_string(), "1".to_string()),
        ];
        let sig = signature(HttpMethod::Post, "/p", "SN", &params);
        let mut hasher = Sha1::new();
        hasher.update(b"POST&/p&a=1&b=2&SN");
        assert_eq!(sig, base64_encode(hasher.finalize().as_slice()));
    }

    #[test]
    fn post_and_get_assembly_follow_upstream_order() {
        let ssecurity = base64_encode(b"test-ssecurity-0001");
        let nonce = nonce_from(1_700_000_000_000, &[9; 8]).expect("nonce");
        let post = sign_request(
            HttpMethod::Post,
            "/v2/home/device_list_page",
            &ssecurity,
            &nonce,
            r#"{"limit":200}"#,
        )
        .expect("post");
        let keys: Vec<&str> = post
            .encrypted_params
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        assert_eq!(
            keys,
            ["data", "rc4_hash__", "signature", "ssecurity", "_nonce"]
        );
        assert!(post.query.is_empty());
        assert!(post.body.starts_with("data="));
        assert!(post.body.contains("&ssecurity="));
        // The signature must cover the encrypted values, so it changes with the nonce
        // and is never the SHA-1 of the plaintext parameters.
        let plain_sig = signature(
            HttpMethod::Post,
            "/v2/home/device_list_page",
            &post.s_nonce,
            &post.params,
        );
        let enc_sig = &post.encrypted_params[2].1;
        assert_ne!(&plain_sig, enc_sig);

        let get = sign_request(
            HttpMethod::Get,
            "/common/app/m3u8",
            &ssecurity,
            &nonce,
            r#"{"did":"x"}"#,
        )
        .expect("get");
        let get_keys: Vec<&str> = get
            .encrypted_params
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        assert_eq!(get_keys, ["data", "rc4_hash__", "signature", "_nonce"]);
        assert!(get.body.is_empty());
        assert!(get.query.starts_with("data="));
    }

    #[test]
    fn response_decoding_accepts_plain_and_encrypted_bodies() {
        let s_nonce = signed_nonce(&base64_encode(b"k"), &base64_encode(b"n")).expect("s_nonce");
        assert_eq!(
            decode_post_response(&s_nonce, b"  {\"code\":0} \n").expect("plain"),
            "{\"code\":0}"
        );
        let plaintext = "{\"result\":{\"list\":[]}}";
        let cipher = encrypt_value(&s_nonce, plaintext).expect("encrypt");
        assert_eq!(
            decode_post_response(&s_nonce, format!(" {cipher}\r\n").as_bytes()).expect("decrypt"),
            plaintext
        );
        let playlist = "#EXTM3U\n#EXTINF:1,\nseg.mp4";
        assert_eq!(
            decode_get_response(&s_nonce, playlist.as_bytes()).expect("playlist"),
            playlist
        );
        let encrypted = encrypt_value(&s_nonce, plaintext).expect("encrypt");
        assert_eq!(
            decode_get_response(&s_nonce, encrypted.as_bytes()).expect("get json"),
            plaintext
        );
        assert_eq!(strip_xiaomi_prefix("&&&START&&&{}"), "{}");
        assert_eq!(strip_xiaomi_prefix("{}"), "{}");
    }

    #[test]
    fn base64_decode_restores_missing_padding() {
        assert_eq!(base64_decode("YQ").expect("decode"), b"a");
        assert_eq!(base64_decode("YQ==").expect("decode"), b"a");
        assert!(base64_decode("!!!").is_err());
        assert!(base64_decode("A").is_err());
    }
}
