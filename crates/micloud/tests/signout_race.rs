#![allow(clippy::field_reassign_with_default)] // scenarios set one field at a time; struct-update syntax hurts readability
//! C06-R01 regression: sign-out during an in-flight refresh must win.
//!
//! The reviewer reproduced the original bug with a public-API probe: a refresh that was
//! already on the wire persisted and installed a fresh credential *after* `sign_out()` had
//! deleted it, so `store_len` went 1 → 0 → 1 and `has_service_token` came back. The fix
//! publishes the sign-out intent first and re-checks it (and the generation counter) after
//! the SSO round-trip while still holding the refresh lock.

mod support;

use camdeck_micloud::{CloudClient, MiCloudClient, Region};
use camdeck_security::store::MemorySecretStore;
use std::sync::Arc;
use std::time::Duration;
use support::{MockCloud, MockConfig};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sign_out_during_delayed_refresh_is_not_undone() {
    let mut config = MockConfig::default();
    // The client's token is stale, so the first API call 401s and starts a refresh.
    config.require_refresh = true;
    // Delay the SSO refresh long enough for sign-out to land in the middle of it.
    config.refresh_delay = Some(Duration::from_millis(400));
    let mock = MockCloud::start(config).await;

    let store = Arc::new(MemorySecretStore::default());
    let client = Arc::new(
        MiCloudClient::builder()
            .endpoints(mock.endpoints())
            .transport(support::test_transport(Duration::from_secs(5)))
            .region(Region::Cn)
            .secret_store(store.clone())
            .build()
            .expect("client"),
    );
    client
        .install_credentials(support::test_credentials())
        .await
        .expect("install");
    assert_eq!(store.len(), 1, "precondition: credential persisted");
    assert!(client.token_state().has_service_token);

    // Start the API call that will trigger the (delayed) refresh.
    let call = {
        let client = client.clone();
        tokio::spawn(async move { client.device_list().await })
    };
    // Let the 401 arrive and the refresh enter its delayed SSO round-trip.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(mock.refresh_count(), 1, "refresh must already be in flight");

    client.sign_out().await.expect("sign out");
    let result = call.await.expect("task did not panic");
    assert!(
        result.is_err(),
        "an in-flight call must not succeed after sign-out: {result:?}"
    );

    assert_eq!(
        store.len(),
        0,
        "the in-flight refresh must not re-persist after sign-out"
    );
    let state = client.token_state();
    assert!(
        !state.has_service_token,
        "no credential may be installed after sign-out"
    );
    assert!(state.refresh_due_in_ms.is_none());
    assert_eq!(
        client.stats().refreshes,
        0,
        "the aborted refresh is not a successful refresh"
    );

    // A signed-out client must fail locally, without touching the network.
    let requests_before = mock.requests().len();
    let error = client.device_list().await.expect_err("signed out");
    assert_eq!(error.class(), camdeck_micloud::ErrorClass::NotConfigured);
    assert_eq!(
        mock.requests().len(),
        requests_before,
        "no cloud request may be issued after sign-out"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sign_out_then_login_clears_the_signed_out_state() {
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
        .expect("install");
    client.sign_out().await.expect("sign out");
    assert!(!client.token_state().has_service_token);

    // A new login (install) must make the client usable again and clear the flag.
    client
        .install_credentials(support::test_credentials())
        .await
        .expect("re-login");
    assert!(client.token_state().has_service_token);
    assert_eq!(store.len(), 1);
    client.device_list().await.expect("works after re-login");
    mock.assert_no_violations();
}
