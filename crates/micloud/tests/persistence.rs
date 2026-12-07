//! Credential persistence: `SecretStore` only, fail closed, no plaintext anywhere.

mod support;

use camdeck_micloud::{CloudClient, ErrorClass, MiCloudClient, TokenState};
use camdeck_security::store::MemorySecretStore;
use camdeck_security::{SecretStore, UnsupportedSecretStore};
use std::sync::Arc;
use std::time::Duration;
use support::{
    MockCloud, MockConfig, SYNTHETIC_PASS_TOKEN, SYNTHETIC_SERVICE_TOKEN, SYNTHETIC_USER_ID,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn credentials_round_trip_through_the_secret_store() {
    let mock = MockCloud::start(MockConfig::default()).await;
    let store = Arc::new(MemorySecretStore::default());
    let client = MiCloudClient::builder()
        .endpoints(mock.endpoints())
        .transport(support::test_transport(Duration::from_secs(2)))
        .secret_store(store.clone())
        .build()
        .expect("client");

    client
        .install_credentials(support::test_credentials())
        .await
        .expect("persist");
    assert_eq!(store.len(), 1, "one account namespace");

    let reloaded = MiCloudClient::builder()
        .endpoints(mock.endpoints())
        .transport(support::test_transport(Duration::from_secs(2)))
        .secret_store(store.clone())
        .build_with_stored_credentials(SYNTHETIC_USER_ID)
        .await
        .expect("load from store");
    let state: TokenState = reloaded.token_state();
    assert!(state.is_usable(), "the stored credential must be usable");
    assert!(state.has_pass_token);
    assert!(state.refresh_due_in_ms.is_some());

    // The reloaded client can talk to the mock with the stored credential.
    reloaded.device_list().await.expect("device list");
    mock.assert_no_violations();

    // Sign-out removes the stored secret and makes a reload fail.
    reloaded.sign_out().await.expect("sign out");
    assert_eq!(store.len(), 0, "sign-out deletes the namespace entry");
    let error = reloaded
        .load_credentials(SYNTHETIC_USER_ID)
        .await
        .expect_err("nothing stored");
    assert_eq!(error.class(), ErrorClass::NotConfigured);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secrets_never_appear_in_debug_output() {
    let mock = MockCloud::start(MockConfig::default()).await;
    let store = Arc::new(MemorySecretStore::default());
    let client = MiCloudClient::builder()
        .endpoints(mock.endpoints())
        .transport(support::test_transport(Duration::from_secs(2)))
        .secret_store(store)
        .build()
        .expect("client");
    let credentials = support::test_credentials();
    let credential_debug = format!("{credentials:?}");
    assert!(
        !credential_debug.contains(SYNTHETIC_PASS_TOKEN),
        "{credential_debug}"
    );
    assert!(
        !credential_debug.contains(SYNTHETIC_SERVICE_TOKEN),
        "{credential_debug}"
    );

    client
        .install_credentials(credentials)
        .await
        .expect("persist");
    let client_debug = format!("{client:?}");
    assert!(
        !client_debug.contains(SYNTHETIC_PASS_TOKEN),
        "{client_debug}"
    );
    assert!(
        !client_debug.contains(SYNTHETIC_SERVICE_TOKEN),
        "{client_debug}"
    );
    let state_debug = format!("{:?}", client.token_state());
    assert!(
        !state_debug.contains(SYNTHETIC_SERVICE_TOKEN),
        "{state_debug}"
    );

    // The account tag is a one-way digest, not the account id.
    let tag = client.account_tag().expect("tag");
    assert_eq!(tag.len(), 32);
    assert!(!tag.contains(SYNTHETIC_USER_ID));
    assert!(tag.chars().all(|character| character.is_ascii_hexdigit()));

    // C06-R03: transport and SSO types carry credentials; their Debug must redact them.
    let request = camdeck_micloud::HttpRequest::new(
        camdeck_micloud::HttpMethod::Get,
        format!(
            "https://account.xiaomi.com/pass/serviceLogin?sid=xiaomiio&userId={SYNTHETIC_USER_ID}"
        ),
    )
    .with_header(
        "cookie",
        format!("userId={SYNTHETIC_USER_ID}; passToken={SYNTHETIC_PASS_TOKEN}"),
    )
    .with_header("user-agent", camdeck_micloud::client::QR_USER_AGENT);
    let request_debug = format!("{request:?}");
    assert!(
        !request_debug.contains(SYNTHETIC_PASS_TOKEN),
        "{request_debug}"
    );
    assert!(
        !request_debug.contains(SYNTHETIC_USER_ID),
        "{request_debug}"
    );
    assert!(request_debug.contains("<redacted>"), "{request_debug}");
    assert!(
        request_debug.contains("pass/serviceLogin"),
        "the path stays visible for debugging: {request_debug}"
    );

    let response = camdeck_micloud::HttpResponse::new(
        200,
        vec![(
            "set-cookie".to_string(),
            format!("serviceToken={SYNTHETIC_SERVICE_TOKEN}; Path=/"),
        )],
        b"{}".to_vec(),
    );
    let response_debug = format!("{response:?}");
    assert!(
        !response_debug.contains(SYNTHETIC_SERVICE_TOKEN),
        "{response_debug}"
    );
    assert!(response_debug.contains("<redacted>"), "{response_debug}");

    let sso = camdeck_micloud::SsoJson {
        value: serde_json::json!({
            "code": 0,
            "userId": SYNTHETIC_USER_ID,
            "passToken": SYNTHETIC_PASS_TOKEN,
            "ssecurity": "synthetic-ssecurity-value",
            "desc": "ok"
        }),
        status: 200,
        headers: Vec::new(),
    };
    let sso_debug = format!("{sso:?}");
    assert!(!sso_debug.contains(SYNTHETIC_PASS_TOKEN), "{sso_debug}");
    assert!(!sso_debug.contains(SYNTHETIC_USER_ID), "{sso_debug}");
    assert!(
        !sso_debug.contains("synthetic-ssecurity-value"),
        "{sso_debug}"
    );
    assert!(sso_debug.contains("<redacted>"), "{sso_debug}");
    assert!(
        sso_debug.contains("\"desc\""),
        "non-secret fields stay visible"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unavailable_secret_store_fails_closed() {
    let mock = MockCloud::start(MockConfig::default()).await;
    let store = Arc::new(UnsupportedSecretStore::default());
    assert!(!store.is_available().await);
    let client = MiCloudClient::builder()
        .endpoints(mock.endpoints())
        .transport(support::test_transport(Duration::from_secs(2)))
        .secret_store(store.clone())
        .build()
        .expect("client");

    let error = client
        .install_credentials(support::test_credentials())
        .await
        .expect_err("must fail closed");
    assert_eq!(error.class(), ErrorClass::NotConfigured);
    assert!(matches!(
        error,
        camdeck_micloud::CloudError::Secret(camdeck_security::SecretError::Unsupported)
    ));
    // Nothing was persisted and no network call happened.
    assert!(mock.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_written_to_the_filesystem() {
    // The credential path accepts no path parameter at all; this asserts the invariant
    // from the outside: a directory that a plaintext fallback would have used stays empty.
    let directory = tempfile::tempdir().expect("tempdir");
    let store = UnsupportedSecretStore::new(Some(directory.path().join("would-be-fallback")));
    let credentials = support::test_credentials();
    let blob = credentials.to_blob().expect("blob");
    assert!(
        store
            .store(
                &camdeck_security::AccountId::new(SYNTHETIC_USER_ID).expect("account"),
                &blob
            )
            .await
            .is_err()
    );
    let entries = std::fs::read_dir(directory.path())
        .expect("read dir")
        .collect::<Result<Vec<_>, _>>()
        .expect("entries");
    assert!(entries.is_empty(), "a failed store must write nothing");
}
