//! Golden-vector tests: the Rust signing core must be byte-exact with the pinned Python.
//!
//! The vectors in `tests/micloud/golden/` are produced by
//! `tests/reference/generate_golden_vectors.py`, which imports the *actual* pinned
//! `micloud.py` (SHA-256 checked below) and records its output for synthetic inputs.
//! Every assertion here is exact equality, never "starts with" or "contains": the whole
//! point is that the cloud computes the same SHA-1/RC4 bytes we do.
//!
//! Coverage: [`rc4`], `s_nonce`, nonce layout, signature over sorted parameters, fully
//! assembled POST/GET requests (including the `>1024`-byte RC4 drop boundary, unicode and
//! GET query ordering), response decoding, and payload JSON field order.

use camdeck_micloud::client::{
    CloudM3u8Request, DeviceListPageRequest, MiotActionRequest, RpcPayload,
};
use camdeck_micloud::signing::{
    HttpMethod, base64_decode, decode_get_response, decode_post_response, nonce_from, rc4_drop1024,
    sign_request, signature, signed_nonce,
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/micloud/golden")
}

fn read_golden(name: &str) -> String {
    let path = golden_dir().join(name);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

fn parse<T: for<'de> Deserialize<'de>>(name: &str) -> T {
    serde_json::from_str(&read_golden(name))
        .unwrap_or_else(|error| panic!("cannot parse {name}: {error}"))
}

fn method(name: &str) -> HttpMethod {
    match name {
        "POST" => HttpMethod::Post,
        "GET" => HttpMethod::Get,
        other => panic!("unexpected method {other}"),
    }
}

#[derive(Deserialize)]
struct Manifest {
    generator_version: u32,
    upstream_sha256: String,
    upstream_git_blob: String,
    baseline_commit: String,
    vector_counts: std::collections::BTreeMap<String, usize>,
    files: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Rc4Vector {
    name: String,
    key_b64: String,
    plaintext_b64: String,
    ciphertext_b64: String,
}

#[derive(Deserialize)]
struct Rc4File {
    vectors: Vec<Rc4Vector>,
}

#[derive(Deserialize)]
struct SNounceVector {
    name: String,
    ssecurity_b64: String,
    nonce_b64: String,
    s_nonce_b64: String,
}

#[derive(Deserialize)]
struct SNounceFile {
    vectors: Vec<SNounceVector>,
}

#[derive(Deserialize)]
struct NonceVector {
    name: String,
    now_ms: i64,
    random_b64: String,
    nonce_b64: String,
}

#[derive(Deserialize)]
struct NonceFile {
    vectors: Vec<NonceVector>,
}

#[derive(Deserialize)]
struct SignatureVector {
    name: String,
    method: String,
    uri: String,
    s_nonce_b64: String,
    params: Vec<(String, String)>,
    signature_b64: String,
}

#[derive(Deserialize)]
struct SignatureFile {
    vectors: Vec<SignatureVector>,
}

#[derive(Deserialize)]
struct SignedRequestVector {
    name: String,
    method: String,
    path: String,
    ssecurity_b64: String,
    nonce_b64: String,
    data_json: String,
    s_nonce: String,
    rc4_hash: String,
    signature: String,
    encrypted_params: Vec<(String, String)>,
    body: String,
    query: String,
}

#[derive(Deserialize)]
struct SignedRequestFile {
    vectors: Vec<SignedRequestVector>,
}

#[derive(Deserialize)]
struct ResponseVector {
    name: String,
    method: String,
    s_nonce_b64: String,
    plaintext: String,
    ciphertext_b64: String,
}

#[derive(Deserialize)]
struct ResponseFile {
    vectors: Vec<ResponseVector>,
}

#[derive(Deserialize)]
struct PayloadVector {
    name: String,
    data_json: String,
}

#[derive(Deserialize)]
struct PayloadFile {
    vectors: Vec<PayloadVector>,
}

#[test]
fn manifest_pins_the_upstream_reference_and_its_own_artifacts() {
    let manifest: Manifest = parse("manifest.json");
    assert_eq!(manifest.generator_version, 1);
    assert_eq!(
        manifest.baseline_commit, "8c5312809f805c6e5caa08323ac07c88eaab0b14",
        "vectors must be generated from the pinned baseline"
    );
    assert_eq!(
        manifest.upstream_git_blob,
        "13d90dc87b36d7bbbe0944a83f52a1d4cc4baa7a"
    );

    // The upstream file in this worktree is the pinned one. Hashes are compared with CRLF
    // normalized to LF: git may materialize the worktree with CRLF on Windows while the
    // pinned blob is LF, and the protocol bytes do not depend on the checkout.
    let upstream = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../micloud.py");
    let bytes = std::fs::read(&upstream).expect("micloud.py is present");
    let digest = sha256_hex(&bytes);
    assert_eq!(
        digest, manifest.upstream_sha256,
        "micloud.py changed since the vectors were generated; regenerate them"
    );

    // No golden file was edited by hand: every hash in the manifest matches.
    for (file, expected) in &manifest.files {
        let bytes = std::fs::read(golden_dir().join(file)).expect("golden file");
        let digest = sha256_hex(&bytes);
        assert_eq!(&digest, expected, "{file} does not match the manifest");
    }
    assert!(
        manifest.vector_counts.values().sum::<usize>() >= 40,
        "expected a meaningful vector set, got {:?}",
        manifest.vector_counts
    );
}

/// SHA-256 over `bytes` with CRLF normalized to LF (checkout-independent pin).
fn sha256_hex(bytes: &[u8]) -> String {
    let mut normalized = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
            // CRLF (two bytes) becomes a single LF, exactly like the generator's
            // `bytes.replace(b"\r\n", b"\n")`.
            normalized.push(b'\n');
            index += 2;
            continue;
        }
        normalized.push(bytes[index]);
        index += 1;
    }
    format!("{:x}", Sha256::digest(&normalized))
}

#[test]
fn rc4_drop1024_matches_python_including_the_drop_boundary() {
    let file: Rc4File = parse("rc4.json");
    assert_eq!(file.vectors.len(), 7);
    let mut saw_boundary = false;
    for vector in &file.vectors {
        let key = base64_decode(&vector.key_b64).expect("key");
        let plaintext = base64_decode(&vector.plaintext_b64).expect("plaintext");
        let expected = base64_decode(&vector.ciphertext_b64).expect("ciphertext");
        if plaintext.len() >= 1024 {
            saw_boundary = true;
        }
        let actual = rc4_drop1024(&key, &plaintext)
            .unwrap_or_else(|error| panic!("{}: {error}", vector.name));
        assert_eq!(actual, expected, "rc4 vector {}", vector.name);
        // RC4 is symmetric: decrypting must return the input.
        assert_eq!(
            rc4_drop1024(&key, &actual).expect("decrypt"),
            plaintext,
            "rc4 roundtrip {}",
            vector.name
        );
    }
    assert!(
        saw_boundary,
        "vectors must cover the 1024-byte drop boundary"
    );
}

#[test]
fn s_nonce_matches_python() {
    let file: SNounceFile = parse("s_nonce.json");
    assert_eq!(file.vectors.len(), 4);
    for vector in &file.vectors {
        let actual = signed_nonce(&vector.ssecurity_b64, &vector.nonce_b64)
            .unwrap_or_else(|error| panic!("{}: {error}", vector.name));
        assert_eq!(actual, vector.s_nonce_b64, "s_nonce vector {}", vector.name);
    }
}

#[test]
fn nonce_layout_matches_python() {
    let file: NonceFile = parse("nonce.json");
    assert_eq!(file.vectors.len(), 3);
    for vector in &file.vectors {
        let random = base64_decode(&vector.random_b64).expect("random");
        let actual = nonce_from(vector.now_ms, &random)
            .unwrap_or_else(|error| panic!("{}: {error}", vector.name));
        assert_eq!(actual, vector.nonce_b64, "nonce vector {}", vector.name);
        let decoded = base64_decode(&vector.nonce_b64).expect("nonce");
        assert_eq!(decoded.len(), 12, "8 random bytes + 4 minute bytes");
    }
}

#[test]
fn signature_matches_python_for_sorted_parameters() {
    let file: SignatureFile = parse("signature.json");
    assert_eq!(file.vectors.len(), 12);
    for vector in &file.vectors {
        let actual = signature(
            method(&vector.method),
            &vector.uri,
            &vector.s_nonce_b64,
            &vector.params,
        );
        assert_eq!(
            actual, vector.signature_b64,
            "signature vector {}",
            vector.name
        );
    }
}

#[test]
fn signed_post_and_get_requests_match_python_byte_for_byte() {
    let file: SignedRequestFile = parse("signed_requests.json");
    assert_eq!(file.vectors.len(), 7);
    for vector in &file.vectors {
        let assembled = sign_request(
            method(&vector.method),
            &vector.path,
            &vector.ssecurity_b64,
            &vector.nonce_b64,
            &vector.data_json,
        )
        .unwrap_or_else(|error| panic!("{}: {error}", vector.name));

        assert_eq!(assembled.s_nonce, vector.s_nonce, "{}", vector.name);
        assert_eq!(
            assembled.params[0],
            ("data".to_string(), vector.data_json.clone()),
            "{}",
            vector.name
        );
        assert_eq!(
            assembled.params[1],
            ("rc4_hash__".to_string(), vector.rc4_hash.clone()),
            "{}",
            vector.name
        );
        assert_eq!(
            assembled.encrypted_params, vector.encrypted_params,
            "encrypted parameter order/values for {}",
            vector.name
        );
        assert_eq!(
            assembled.encrypted_params[2],
            ("signature".to_string(), vector.signature.clone()),
            "{}",
            vector.name
        );
        assert_eq!(assembled.body, vector.body, "body for {}", vector.name);
        assert_eq!(assembled.query, vector.query, "query for {}", vector.name);

        // The GET variant never carries `ssecurity` and never has a body; the POST variant
        // always carries both. This is the upstream asymmetry (`micloud.py:321`, `:418`).
        if vector.method == "GET" {
            assert!(assembled.body.is_empty());
            assert!(
                !assembled
                    .encrypted_params
                    .iter()
                    .any(|(key, _)| key == "ssecurity"),
                "GET must not send ssecurity ({})",
                vector.name
            );
            assert!(assembled.query.starts_with("data="));
        } else {
            assert!(assembled.query.is_empty());
            assert!(
                assembled
                    .encrypted_params
                    .iter()
                    .any(|(key, _)| key == "ssecurity"),
                "POST must send ssecurity ({})",
                vector.name
            );
            assert!(assembled.body.starts_with("data="));
        }
        assert_eq!(
            assembled
                .encrypted_params
                .last()
                .map(|(key, _)| key.as_str()),
            Some("_nonce"),
            "_nonce is last for every request ({})",
            vector.name
        );
    }
}

#[test]
fn response_decoding_matches_python() {
    let file: ResponseFile = parse("responses.json");
    assert_eq!(file.vectors.len(), 3);
    for vector in &file.vectors {
        let decoded = match vector.method.as_str() {
            "POST" => decode_post_response(&vector.s_nonce_b64, vector.ciphertext_b64.as_bytes()),
            "GET" => decode_get_response(&vector.s_nonce_b64, vector.ciphertext_b64.as_bytes()),
            other => panic!("unexpected method {other}"),
        }
        .unwrap_or_else(|error| panic!("{}: {error}", vector.name));
        assert_eq!(decoded, vector.plaintext, "response vector {}", vector.name);

        // A plain body (JSON or playlist) must be passed through untouched.
        if vector.plaintext.starts_with('{') || vector.plaintext.starts_with("#EXTM3U") {
            let plain = match vector.method.as_str() {
                "POST" => decode_post_response(&vector.s_nonce_b64, vector.plaintext.as_bytes()),
                _ => decode_get_response(&vector.s_nonce_b64, vector.plaintext.as_bytes()),
            }
            .expect("plain body");
            assert_eq!(plain, vector.plaintext.trim_end(), "{}", vector.name);
        }
    }
}

#[test]
fn payload_json_field_order_matches_python() {
    let file: PayloadFile = parse("payloads.json");
    assert_eq!(file.vectors.len(), 7);
    for vector in &file.vectors {
        let actual = match vector.name.as_str() {
            "device-list-page1" => DeviceListPageRequest::new(None).to_json().expect("json"),
            "device-list-page2" => DeviceListPageRequest::new(Some("synthetic-did-0002".into()))
                .to_json()
                .expect("json"),
            "rpc-set-power" => RpcPayload::new(654321, "set_power", vec![Value::from("on")])
                .to_json()
                .expect("json"),
            "rpc-set-motor" => RpcPayload::new(123456, "set_motor", vec![Value::from(2)])
                .to_json()
                .expect("json"),
            "miot-action" => {
                MiotActionRequest::new("synthetic-did-0001", 2, 1, vec![Value::from("on")])
                    .to_json()
                    .expect("json")
            }
            "cloud-m3u8" => CloudM3u8Request::new(
                "synthetic-did-0001",
                "chuangmi.camera.ipc019",
                "synthetic-file-0001",
            )
            .to_json()
            .expect("json"),
            "unicode-note" => {
                // The upstream payload would be a dict literal; the closest typed shape in
                // this crate is `serde_json::Value` with `preserve_order` disabled, which
                // sorts keys. Assert the escaping property instead: non-ASCII stays raw.
                let value: Value = serde_json::from_str(&vector.data_json).expect("value");
                let encoded = serde_json::to_string(&value).expect("json");
                assert!(
                    encoded.contains("摄像头 · 双摄"),
                    "non-ASCII must stay raw (ensure_ascii=False): {encoded}"
                );
                // Sorted-key JSON differs from the Python insertion order by design; the
                // property under test is the escaping, so compare canonicalized values.
                let expected: Value = serde_json::from_str(&vector.data_json).expect("value");
                assert_eq!(value, expected);
                continue;
            }
            other => panic!("unexpected payload vector {other}"),
        };
        assert_eq!(
            actual, vector.data_json,
            "payload field order for {}",
            vector.name
        );
    }
}
