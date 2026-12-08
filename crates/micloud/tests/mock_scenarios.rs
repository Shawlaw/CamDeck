#![allow(clippy::field_reassign_with_default)] // scenarios set one field at a time; struct-update syntax hurts readability
//! End-to-end scenarios against the loopback mock cloud server.
//!
//! Every test here runs the **production** reqwest transport against the mock and asserts
//! client-observed behaviour (retry counts, refresh counts, classification) plus the
//! mock's own verdict that the signature and headers were correct.

mod support;

use camdeck_micloud::signing::{HttpMethod, base64_decode, nonce_from, sign_request};
use camdeck_micloud::{CloudClient, ErrorClass, PtzDirection, Region};
use std::time::{Duration, Instant};
use support::{
    DevicePage, Fault, MockCloud, MockConfig, RpcOutcome, SYNTHETIC_SERVICE_TOKEN,
    SYNTHETIC_SSECURITY, SYNTHETIC_USER_ID, percent_decode_form, send_raw_request,
};

/// C16d: the complete device-list wire request matches upstream v0.4.4 field by field.
///
/// The real refusal the owner hit (`cloud/rejected`) could be caused by a subtle wire
/// difference (header name, cookie layout, form order, content type). This test pins the
/// **whole** request the production transport emits — every header upstream sets, the exact
/// cookie layout from `micloud.py:331-337`, the form field order from `:313-324` and the
/// body content type — so a drift is caught here instead of in a live account run.
///
/// The byte-exact signature/RC4 values are pinned separately by the golden vectors
/// (`tests/golden_vectors.rs`); this test covers what those vectors cannot: the transport's
/// header set as it actually arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn device_list_wire_request_matches_upstream_field_by_field() {
    let mock = MockCloud::start(MockConfig::default()).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    client.device_list().await.expect("device list");
    mock.assert_no_violations();
    let requests = mock.requests();
    assert_eq!(requests.len(), 1, "one page, one request");
    let request = &requests[0];

    // 1. Method + target. The mock origin is `/<region>/app`, and the signature covers the
    //    path *without* that prefix (`micloud.py:311`), so this is the production shape.
    assert_eq!(request.method, "POST");
    assert_eq!(request.target, "/cn/app/v2/home/device_list_page");
    assert!(request.query().is_empty(), "POST carries no query string");

    // 2. Every header upstream sets (`micloud.py:325-337`), compared by name and value.
    //    `Content-Length`/`Host`/`Connection` are transport-level and not part of the
    //    protocol contract; `upstream` never sets them either.
    assert_eq!(
        request.header("user-agent"),
        Some(camdeck_micloud::client::USER_AGENT),
        "the Android Mi Home UA is part of the protocol (`micloud.py:26`)"
    );
    assert_eq!(
        request.header("content-type"),
        Some("application/x-www-form-urlencoded"),
        "signed POST body is form-encoded (`micloud.py:327`)"
    );
    assert_eq!(
        request.header("accept-encoding"),
        Some("identity"),
        "identity encoding is required so the RC4 ciphertext is not re-encoded (`micloud.py:328`)"
    );
    assert_eq!(
        request.header("x-xiaomi-protocal-flag-cli"),
        Some("PROTOCAL-HTTP2"),
        "the upstream header name is misspelled on purpose (`micloud.py:329`)"
    );
    assert_eq!(
        request.header("miot-encrypt-algorithm"),
        Some("ENCRYPT-RC4"),
        "`micloud.py:330`"
    );

    // 3. The full cookie layout, in upstream order: `userId`, `yetAnotherServiceToken`,
    //    `serviceToken`, then the five locale/clock/app-store fields (`micloud.py:331-336`).
    let cookie = request.header("cookie").expect("cookie header");
    assert_eq!(
        cookie,
        format!(
            "userId={SYNTHETIC_USER_ID}; yetAnotherServiceToken={SYNTHETIC_SERVICE_TOKEN}; \
             serviceToken={SYNTHETIC_SERVICE_TOKEN}; locale=zh_CN; timezone=GMT+08:00; \
             is_daylight=0; dst_offset=0; channel=MI_APP_STORE"
        ),
        "the cookie must be exactly the upstream field set, in order"
    );
    assert!(
        cookie.starts_with(&format!("userId={SYNTHETIC_USER_ID}; ")),
        "userId is the first cookie field ({cookie})"
    );

    // 4. Form field order is load-bearing: the signature covers the *encrypted* values in
    //    this order, and the server compares the decoded set (`micloud.py:313-324`).
    let form = percent_decode_form(&String::from_utf8_lossy(&request.body));
    let names: Vec<&str> = form.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(
        names,
        ["data", "rc4_hash__", "signature", "ssecurity", "_nonce"],
        "wire order: data, rc4_hash__, signature, ssecurity, _nonce (`micloud.py:315-321`)"
    );
    // No field may be empty, and no extra parameter may sneak in.
    assert!(
        form.iter().all(|(_, value)| !value.is_empty()),
        "every signed parameter carries a value"
    );

    // 5. The payload the cloud actually receives is the upstream device-list body.
    let data = form
        .iter()
        .find(|(key, _)| key == "data")
        .map(|(_, value)| value.clone())
        .expect("data");
    let decrypted = camdeck_micloud::signing::decode_post_response(
        &camdeck_micloud::signing::signed_nonce(
            &form
                .iter()
                .find(|(key, _)| key == "ssecurity")
                .map(|(_, value)| value.clone())
                .expect("ssecurity"),
            &form
                .iter()
                .find(|(key, _)| key == "_nonce")
                .map(|(_, value)| value.clone())
                .expect("_nonce"),
        )
        .expect("s_nonce"),
        data.as_bytes(),
    )
    .expect("data decrypts");
    assert_eq!(
        decrypted,
        r#"{"getVirtualModel":false,"getHuamiDevices":0,"get_split_device":false,"support_smart_home":true,"limit":200}"#,
        "the signed payload is the upstream device-list body, in upstream field order"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn device_list_succeeds_and_the_mock_accepts_the_signature() {
    let mock = MockCloud::start(MockConfig::default()).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    let devices = client.device_list().await.expect("device list");
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].did, "synthetic-did-0001");
    assert_eq!(devices[0].name, "Front door");
    assert_eq!(devices[0].model, "chuangmi.camera.ipc019");
    assert!(devices[0].is_online());

    mock.assert_no_violations();
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].target, "/cn/app/v2/home/device_list_page");
    assert_eq!(requests[0].method, "POST");
    // The mock verified headers itself, but assert the two load-bearing ones again so a
    // regression message is actionable.
    assert_eq!(
        requests[0].header("x-xiaomi-protocal-flag-cli"),
        Some("PROTOCAL-HTTP2")
    );
    assert_eq!(
        requests[0].header("miot-encrypt-algorithm"),
        Some("ENCRYPT-RC4")
    );
    assert!(
        requests[0]
            .header("cookie")
            .unwrap_or_default()
            .contains(&format!("serviceToken={SYNTHETIC_SERVICE_TOKEN}"))
    );
    // The signed payload decodes to the upstream device-list JSON.
    let form = percent_decode_form(&String::from_utf8_lossy(&requests[0].body));
    let data = form
        .iter()
        .find(|(key, _)| key == "data")
        .map(|(_, value)| value.clone())
        .expect("data parameter");
    assert!(!data.is_empty());
    assert!(form.iter().any(|(key, _)| key == "signature"));
    assert!(form.iter().any(|(key, _)| key == "rc4_hash__"));
    assert!(form.iter().any(|(key, _)| key == "_nonce"));
    assert!(form.iter().any(|(key, _)| key == "ssecurity"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paginated_device_list_fetches_every_page() {
    let mut config = MockConfig::default();
    config.device_pages = vec![
        DevicePage {
            devices: vec![serde_json::json!({
                "did": "synthetic-did-0001", "name": "Front door",
                "model": "chuangmi.camera.ipc019", "isOnline": true
            })],
            has_more: true,
            next_start_did: Some("cursor-1".to_string()),
        },
        DevicePage {
            devices: vec![serde_json::json!({
                "did": "synthetic-did-0002", "name": "Gate",
                "model": "mijia.camera.v1", "isOnline": false
            })],
            has_more: false,
            next_start_did: None,
        },
    ];
    let mock = MockCloud::start(config).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    let devices = client.device_list().await.expect("two pages");
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[1].did, "synthetic-did-0002");
    assert!(!devices[1].is_online());
    assert_eq!(mock.requests().len(), 2);
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn devices_derive_camera_slots_including_the_dual_lens_channel() {
    let mut config = MockConfig::default();
    config.device_pages = vec![DevicePage {
        devices: vec![serde_json::json!({
            "did": "synthetic-did-dual", "name": "Yard",
            "model": "xiaomi.camera.cw701", "isOnline": true
        })],
        has_more: false,
        next_start_did: None,
    }];
    let mock = MockCloud::start(config).await;
    let catalog = camdeck_micloud::DeviceProfileCatalog::from_json(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../device_profiles.json"),
        )
        .expect("profiles"),
    )
    .expect("catalog");
    let client = camdeck_micloud::MiCloudClient::builder()
        .endpoints(mock.endpoints())
        .transport(support::test_transport(Duration::from_secs(2)))
        .credentials(support::test_credentials())
        .device_profiles(catalog)
        .build()
        .expect("client");

    let slots = client.devices().await.expect("slots");
    assert_eq!(slots.len(), 2, "dual-lens camera yields two slots");
    assert_eq!(slots[0].stream_id, "cam_synthetic-did-dual");
    assert!(slots[0].camera.capabilities.dual_lens);
    assert!(slots[0].camera.capabilities.ptz);
    assert_eq!(slots[1].stream_id, "cam_synthetic-did-dual_ch2");
    assert_eq!(slots[1].channel, Some(2));
    assert!(!slots[1].camera.capabilities.ptz);
    assert_eq!(slots[1].camera.lens_count, 2);
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_token_triggers_one_refresh_and_one_replay() {
    let mut config = MockConfig::default();
    config.require_refresh = true;
    let mock = MockCloud::start(config).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    let devices = client.device_list().await.expect("recovered by refresh");
    assert_eq!(devices.len(), 1);
    assert_eq!(mock.refresh_count(), 1, "exactly one refresh");
    assert_eq!(mock.count_requests("/sso/pass/serviceLogin"), 1);
    assert_eq!(mock.count_requests("/sso/location/refresh"), 1);
    let stats = client.stats();
    assert_eq!(stats.refreshes, 1);
    assert_eq!(stats.refresh_failures, 0);
    assert!(client.token_state().has_service_token);
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rate_limit_is_retried_and_retry_after_is_honoured() {
    let mut config = MockConfig::default();
    config.faults.push_back(Fault::RateLimited(1));
    let mock = MockCloud::start(config).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    let started = Instant::now();
    let devices = client.device_list().await.expect("second attempt succeeds");
    assert_eq!(devices.len(), 1);
    let elapsed = started.elapsed();
    assert_eq!(client.stats().retries, 1);
    assert_eq!(mock.requests().len(), 2);
    // `Retry-After: 1` is capped by the test retry policy's max_delay (50 ms), so the wait
    // must be observable but bounded.
    assert!(
        elapsed >= Duration::from_millis(40),
        "expected a bounded wait, took {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "Retry-After must be capped by max_delay, took {elapsed:?}"
    );
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_errors_are_retried_up_to_the_cap_then_reported() {
    let mut config = MockConfig::default();
    for _ in 0..3 {
        config.faults.push_back(Fault::ServerError(503));
    }
    let mock = MockCloud::start(config).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    let error = client.device_list().await.expect_err("three 503s");
    assert_eq!(error.class(), ErrorClass::Server);
    assert!(error.is_retryable());
    assert_eq!(mock.requests().len(), 3, "max_attempts = 3");
    assert_eq!(client.stats().retries, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hanging_server_times_out_and_leaves_no_inflight_request() {
    let mut config = MockConfig::default();
    // Every attempt hangs, so the retry policy cannot mask the timeout.
    for _ in 0..3 {
        config.faults.push_back(Fault::Hang);
    }
    let mock = MockCloud::start(config).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_millis(150));

    let error = client.device_list().await.expect_err("hang must time out");
    assert_eq!(error.class(), ErrorClass::Timeout);
    assert!(error.is_retryable());
    assert_eq!(client.stats().retries, 2, "timeouts are retried");
    // Wait for the drop guards of the aborted attempts to run.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(client.stats().inflight, 0, "no leaked in-flight accounting");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_response_body_is_a_protocol_error() {
    let mut config = MockConfig::default();
    config.faults.push_back(Fault::MalformedBody);
    let mock = MockCloud::start(config).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    let error = client.device_list().await.expect_err("garbage body");
    assert_eq!(error.class(), ErrorClass::Protocol);
    assert!(!error.is_retryable(), "protocol errors are terminal");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_region_host_is_a_terminal_client_error() {
    // The mock pretends to be `cn`; a client configured for `us` signs the same path but
    // sends it to the wrong region prefix, which a real cloud would answer with 404.
    let mock = MockCloud::start(MockConfig::default()).await;
    let client = support::test_client(&mock, Region::Us, Duration::from_secs(2));

    let error = client.device_list().await.expect_err("wrong region");
    assert_eq!(error.class(), ErrorClass::Client);
    assert!(!error.is_retryable());
    let violations = mock.violations();
    assert!(
        violations.iter().any(|entry| entry.contains("/us/app")),
        "{violations:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ptz_falls_back_to_motor_control_on_a_structured_device_rejection() {
    let mut config = MockConfig::default();
    config.rpc_outcomes.push_back(RpcOutcome::DeviceRejected(5));
    config.rpc_outcomes.push_back(RpcOutcome::Ok);
    let mock = MockCloud::start(config).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    client
        .ptz_move("synthetic-did-0001", PtzDirection::Left)
        .await
        .expect("fallback succeeds");
    let rpc_requests = mock.count_requests("/home/rpc/synthetic-did-0001");
    assert_eq!(rpc_requests, 2, "set_motor then motor_control");
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ptz_reports_a_device_rejection_when_both_methods_fail() {
    let mut config = MockConfig::default();
    config.rpc_outcomes.push_back(RpcOutcome::DeviceRejected(5));
    config.rpc_outcomes.push_back(RpcOutcome::DeviceRejected(6));
    let mock = MockCloud::start(config).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    let error = client
        .ptz_move("synthetic-did-0001", PtzDirection::Up)
        .await
        .expect_err("both rejected");
    assert_eq!(error.class(), ErrorClass::Rejected);
    assert_eq!(mock.count_requests("/home/rpc/synthetic-did-0001"), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signed_get_m3u8_returns_the_playlist() {
    let config = MockConfig::default();
    let playlist = config.m3u8_body.clone();
    let mock = MockCloud::start(config).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    let text = client
        .cloud_m3u8(
            "synthetic-did-0001",
            "chuangmi.camera.ipc019",
            "synthetic-file-0001",
            true,
        )
        .await
        .expect("playlist");
    assert_eq!(text, playlist.trim_end());
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert!(
        requests[0]
            .target
            .starts_with("/cn/business/common/app/m3u8?"),
        "{}",
        requests[0].target
    );
    // The GET variant signs the query string and sends no body.
    assert!(requests[0].body.is_empty());
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mock_rejects_a_tampered_signature() {
    let mut config = MockConfig::default();
    // Isolate the signature check from the header checks so the violation is precise.
    config.check_headers = false;
    let mock = MockCloud::start(config).await;

    let data_json = support::device_list_payload_json();
    let nonce = nonce_from(1_700_000_000_000, &[7u8; 8]).expect("nonce");
    let signed = sign_request(
        HttpMethod::Post,
        "/v2/home/device_list_page",
        SYNTHETIC_SSECURITY,
        &nonce,
        &data_json,
    )
    .expect("signed request");
    let headers: Vec<(String, String)> = vec![
        (
            "x-xiaomi-protocal-flag-cli".to_string(),
            "PROTOCAL-HTTP2".to_string(),
        ),
        (
            "miot-encrypt-algorithm".to_string(),
            "ENCRYPT-RC4".to_string(),
        ),
        ("accept-encoding".to_string(), "identity".to_string()),
        (
            "user-agent".to_string(),
            camdeck_micloud::client::USER_AGENT.to_string(),
        ),
        (
            "cookie".to_string(),
            format!("serviceToken={SYNTHETIC_SERVICE_TOKEN}"),
        ),
    ];
    let header_refs: Vec<(&str, &str)> = headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();

    // Control: the untampered request is accepted (proves the server would say 200).
    let (status, _body) = send_raw_request(
        mock.base_url(),
        "POST",
        "/cn/app/v2/home/device_list_page",
        &header_refs,
        &signed.body,
    )
    .await;
    assert_eq!(status, 200, "valid signature must be accepted");
    assert!(mock.violations().is_empty(), "{:?}", mock.violations());

    // Tamper one character of the signature value, keeping the body valid form data.
    let tampered = tamper_form_value(&signed.body, "signature");
    let (status, body) = send_raw_request(
        mock.base_url(),
        "POST",
        "/cn/app/v2/home/device_list_page",
        &header_refs,
        &tampered,
    )
    .await;
    assert_eq!(status, 401, "tampered signature must be rejected: {body}");
    let violations = mock.violations();
    assert!(
        violations
            .iter()
            .any(|entry| entry.contains("signature mismatch")),
        "{violations:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mock_rejects_a_tampered_payload() {
    let mut config = MockConfig::default();
    config.check_headers = false;
    let mock = MockCloud::start(config).await;
    let nonce = nonce_from(1_700_000_000_000, &[9u8; 8]).expect("nonce");
    let signed = sign_request(
        HttpMethod::Post,
        "/v2/home/device_list_page",
        SYNTHETIC_SSECURITY,
        &nonce,
        &support::device_list_payload_json(),
    )
    .expect("signed request");
    // Flip a character inside the encrypted `data` value: the decrypted JSON becomes
    // invalid, so rc4_hash__/signature must not match.
    let tampered = tamper_form_value(&signed.body, "data");
    let headers = [
        ("user-agent", camdeck_micloud::client::USER_AGENT),
        ("x-xiaomi-protocal-flag-cli", "PROTOCAL-HTTP2"),
        ("miot-encrypt-algorithm", "ENCRYPT-RC4"),
        ("accept-encoding", "identity"),
    ];
    let (status, _body) = send_raw_request(
        mock.base_url(),
        "POST",
        "/cn/app/v2/home/device_list_page",
        &headers,
        &tampered,
    )
    .await;
    assert_eq!(status, 401);
    assert!(!mock.violations().is_empty());
}

/// Replaces the first character of a form value, keeping the encoding valid.
fn tamper_form_value(body: &str, name: &str) -> String {
    let needle = format!("{name}=");
    let start = body.find(&needle).expect("parameter present") + needle.len();
    let mut bytes: Vec<char> = body.chars().collect();
    // The first character after `name=` is a base64/percent-encoded character.
    let original = bytes[start];
    bytes[start] = if original == 'A' { 'B' } else { 'A' };
    bytes.into_iter().collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signed_nonce_derivation_is_reproducible_from_the_wire() {
    // Extra guard: the `ssecurity` parameter the client sends must decode to the synthetic
    // secret, and `_nonce` must be a 12-byte nonce. The mock verifies the chain already;
    // this asserts the parts a reviewer can read off the wire.
    let mock = MockCloud::start(MockConfig::default()).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));
    client.device_list().await.expect("device list");
    let request = mock.requests().remove(0);
    let form = percent_decode_form(&String::from_utf8_lossy(&request.body));
    let get = |name: &str| {
        form.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    };
    assert_eq!(get("ssecurity"), SYNTHETIC_SSECURITY);
    let nonce = base64_decode(&get("_nonce")).expect("nonce base64");
    assert_eq!(nonce.len(), 12, "8 random bytes + 4 minute bytes");
    let minutes = u32::from_be_bytes([nonce[8], nonce[9], nonce[10], nonce[11]]);
    assert!(minutes > 0);
    assert!(i64::from(minutes) * 60_000 > 1_700_000_000_000);
}
