//! C16d: a cloud refusal keeps its business code, end to end.
//!
//! The live defect: `device_list {refresh:true}` → `{"code":"cloud","detail":{"reason":
//! "rejected"}}`, with the Xiaomi business code discarded between `crates/micloud` and the
//! desktop IPC layer. Without the number nobody — not the owner, not support — could see
//! *why* Xiaomi refused.
//!
//! These tests run the production transport against the loopback mock cloud and assert the
//! refusal's number and message survive into the typed error that the desktop layer maps to
//! the IPC detail. They also prove that distinct refusals stay distinguishable, which is
//! what makes the UI actionable.
//!
//! No real account, token or cloud host is involved: the mock is loopback and every value
//! below is synthetic.

mod support;

use camdeck_micloud::{CloudClient, ErrorClass, REDACTED, Region, SecretValues};
use std::time::Duration;
use support::{MockCloud, MockConfig, SYNTHETIC_SERVICE_TOKEN, SYNTHETIC_SSECURITY};

/// Config with one scripted device-list refusal.
fn refusal_config(code: i64, message: &str) -> MockConfig {
    MockConfig {
        device_list_rejection: Some((code, message.to_string())),
        ..MockConfig::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cloud_refusal_reports_its_business_code_and_message() {
    let mock = MockCloud::start(refusal_config(70016, "rejected by risk control")).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    let error = client.device_list().await.expect_err("refused");
    assert_eq!(error.class(), ErrorClass::Rejected);

    let rejection = error
        .rejection()
        .expect("a refused device list must carry its business code");
    assert_eq!(rejection.code, 70016, "the Xiaomi code must not be dropped");
    assert_eq!(rejection.message, "rejected by risk control");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn distinct_codes_stay_distinguishable() {
    // Three refusals that would look identical in a code-less `rejected`: the number is the
    // only thing that tells the owner which one happened.
    for code in [70016_i64, 70022, 87001] {
        let mock = MockCloud::start(refusal_config(code, "denied")).await;
        let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));
        let error = client.device_list().await.expect_err("refused");
        let rejection = error.rejection().expect("rejection");
        assert_eq!(
            rejection.code, code,
            "each refusal keeps its own code, so the UI can act on it"
        );
        mock.assert_no_violations();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_without_a_message_reports_the_code_and_an_empty_text() {
    let mock = MockCloud::start(refusal_config(999_001, "")).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));
    let error = client.device_list().await.expect_err("refused");
    let rejection = error.rejection().expect("rejection");
    assert_eq!(rejection.code, 999_001);
    assert_eq!(rejection.message, "", "no server text stays empty");
}

/// C16d repair R2-01: the **per-request** `data` payload is redacted from *that* call's error.
///
/// The round-1 mechanism kept the in-flight payload in a `MiCloudClient` field and cleared it
/// before returning, so every redaction site ran with an empty slot: the claim was unreachable
/// and deleting the whole mechanism left the crate green (the reviewer proved it three ways).
///
/// This test is the one that fails if the mechanism is removed. The mock refuses the device
/// list while echoing the request body **it actually received**, so the payload can only be
/// redacted if the redactor is handed this call's own `data` JSON. Asserting on the absence of
/// a key that the client itself sent (`getHuamiDevices`) is what makes it unfakeable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_request_payload_of_this_call_is_redacted_from_its_own_error() {
    let mock = MockCloud::start(MockConfig {
        device_list_rejection_echoing_request: Some(70016),
        ..MockConfig::default()
    })
    .await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    let error = client.device_list().await.expect_err("refused");
    let rejection = error.rejection().expect("a refusal keeps its code");
    let message = &rejection.message;

    // The server echoed the decoded payload it received (the wire `data` field is RC4, so the
    // echo is the only place the plaintext appears). If this fails, the test lost its teeth.
    assert!(
        message.contains("refused: request data was"),
        "the mock must echo the request payload, got {message:?}"
    );

    // …and it must not survive into the user-visible message. This is the assertion that fails
    // when the per-request redaction is removed: the raw body comes straight back.
    assert!(
        !message.contains("getHuamiDevices"),
        "this call's payload must be redacted, got {message:?}"
    );
    assert!(
        !message.contains("support_smart_home"),
        "this call's payload must be redacted, got {message:?}"
    );
    assert!(
        message.contains(REDACTED),
        "the redaction must be visible, got {message:?}"
    );
    // The business code still survives — redaction must not cost the diagnosis.
    assert_eq!(rejection.code, 70016);
}

/// C16d repair R2-01: redaction is **per request**, so two concurrent calls whose payloads
/// differ cannot scrub each other's values or share one slot.
///
/// The round-1 field would have been racy here; the per-call value cannot be.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_do_not_share_a_redaction_slot() {
    let mock = MockCloud::start(MockConfig {
        device_list_rejection_echoing_request: Some(70016),
        ..MockConfig::default()
    })
    .await;

    // Two clients with different accounts would be the realistic case; here the same client is
    // shared (it is `Arc`-wrapped in production) and the calls run concurrently.
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));
    let first = client.device_list();
    let second = client.device_list();
    let (first, second) = tokio::join!(first, second);

    for (name, result) in [("first", first), ("second", second)] {
        let error = result.expect_err("both refused");
        let message = &error.rejection().expect("code").message;
        assert!(
            !message.contains("getHuamiDevices"),
            "the {name} call's payload must be redacted, got {message:?}"
        );
        assert!(message.contains(REDACTED), "{name}: {message:?}");
    }
}

/// C16d R3: a server message that echoes a real session secret is redacted before it can
/// reach the IPC detail or the diagnostics log.
///
/// `ssecurity` is a **form field of the very request being answered**, so a server (or a
/// middlebox) can echo it back. The old `# Safety` note argued from server behaviour; this
/// test enforces the guarantee instead: the refusal the client returns must contain neither
/// the `ssecurity` nor the `serviceToken` value, only the redaction marker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_echoed_secret_is_redacted_from_the_refusal_message() {
    // The mock session uses these synthetic values; echoing them back is exactly the attack.
    let echo = format!(
        "denied: ssecurity={SYNTHETIC_SSECURITY} serviceToken={SYNTHETIC_SERVICE_TOKEN} reason=risk"
    );
    let mock = MockCloud::start(refusal_config(70016, &echo)).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));

    let error = client.device_list().await.expect_err("refused");
    let rejection = error.rejection().expect("rejection");
    let message = &rejection.message;

    assert!(
        !message.contains(SYNTHETIC_SSECURITY),
        "the echoed ssecurity must be redacted, got {message:?}"
    );
    assert!(
        !message.contains(SYNTHETIC_SERVICE_TOKEN),
        "the echoed serviceToken must be redacted, got {message:?}"
    );
    assert!(
        message.contains(REDACTED),
        "the redaction must be visible, got {message:?}"
    );
    // The useful part of the message survives.
    assert!(message.contains("denied"), "{message:?}");
    assert!(message.contains("risk"), "{message:?}");
    // And so does the code.
    assert_eq!(rejection.code, 70016);

    // The same guarantee on the `Display` surface (the diagnostics line includes it).
    let displayed = error.to_string();
    assert!(!displayed.contains(SYNTHETIC_SSECURITY), "{displayed}");
    assert!(!displayed.contains(SYNTHETIC_SERVICE_TOKEN), "{displayed}");
}

/// C16d R3: redaction happens **before** the length bound, so a truncated message cannot
/// leave a secret prefix behind.
#[test]
fn redaction_precedes_the_bound_and_covers_the_signed_payload() {
    let ssecurity = "c3ludGhldGljLXNzZWN1cml0eS12YWx1ZS0wMDAx";
    let data_json = r#"{"getVirtualModel":false,"limit":200}"#;
    let secrets = SecretValues::new([Some(ssecurity), Some(data_json)]);

    // A long prefix pushes the secret past the bound: if bounding ran first the prefix would
    // survive, so this asserts the ordering.
    let hostile = format!("{}{ssecurity}", "x".repeat(150));
    let out = camdeck_micloud::sanitize_cloud_message_with_secrets(&hostile, &secrets);
    assert!(!out.contains(ssecurity), "secret prefix survived: {out:?}");
    // Redaction runs first and shortens the text, so the bound is an upper limit, never a
    // guarantee of exact length.
    assert!(
        out.chars().count() <= camdeck_micloud::MAX_CLOUD_MESSAGE_CHARS,
        "must stay within the bound, got {}",
        out.chars().count()
    );
    assert!(
        out.contains(REDACTED),
        "the secret position is marked: {out:?}"
    );

    // The signed payload is a request field too, so it is redacted as well.
    let payload_echo = format!("bad request: data={data_json}");
    let out = camdeck_micloud::sanitize_cloud_message_with_secrets(&payload_echo, &secrets);
    assert!(!out.contains("getVirtualModel"), "{out:?}");
    assert!(out.contains(REDACTED), "{out:?}");
}

/// C16d R3: a short value is not redacted, so ordinary words are not mangled.
#[test]
fn short_values_are_not_treated_as_redactable_secrets() {
    let secrets = SecretValues::new([Some("abc"), Some("12345")]);
    assert!(
        secrets.is_empty(),
        "values below MIN_REDACTABLE_SECRET_LEN must be dropped"
    );
    let out = camdeck_micloud::sanitize_cloud_message_with_secrets("abc 12345 denied", &secrets);
    assert_eq!(out, "abc 12345 denied");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hostile_server_message_is_bounded_and_cannot_forge_a_log_line() {
    // A compromised/misbehaving endpoint returns a message with newlines (log injection) and
    // an enormous length. The typed error must carry a one-line, bounded value.
    let hostile = format!("line1\nline2\r\nSTAGE=fake\t{}", "x".repeat(5_000));
    let mock = MockCloud::start(refusal_config(70016, &hostile)).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));
    let error = client.device_list().await.expect_err("refused");
    let rejection = error.rejection().expect("rejection");
    assert!(
        rejection.message.chars().count() <= camdeck_micloud::MAX_CLOUD_MESSAGE_CHARS,
        "message must be bounded, got {} chars",
        rejection.message.chars().count()
    );
    assert!(
        !rejection.message.chars().any(char::is_control),
        "control characters must be stripped: {:?}",
        rejection.message
    );
    assert!(
        !rejection.message.contains('\n'),
        "a message must never carry a line break"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_device_list_is_success_not_a_refusal() {
    // The other half of the owner's broken-looking home screen: an account with no cameras
    // is a *successful* empty list, never an error. The UI shows the styled empty state for
    // this, and the styled error state only for a real refusal.
    let config = MockConfig {
        device_pages: vec![support::DevicePage {
            devices: Vec::new(),
            has_more: false,
            next_start_did: None,
        }],
        ..MockConfig::default()
    };
    let mock = MockCloud::start(config).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(2));
    let devices = client.device_list().await.expect("an empty list is Ok");
    assert!(devices.is_empty());
    assert!(
        client.device_list().await.expect("still Ok").is_empty(),
        "no error class for an account with zero cameras"
    );
}
