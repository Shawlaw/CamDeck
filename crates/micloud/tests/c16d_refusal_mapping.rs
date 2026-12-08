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

use camdeck_micloud::{CloudClient, ErrorClass, Region};
use std::time::Duration;
use support::{MockCloud, MockConfig};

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
