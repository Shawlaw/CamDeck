#![allow(clippy::field_reassign_with_default)] // scenarios set one field at a time; struct-update syntax hurts readability
//! Concurrency: eight simultaneous calls must produce exactly one token refresh.
//!
//! This is the single-flight guarantee. Upstream has no equivalent (each request would
//! refresh independently, `micloud.py:343-346`), so this is a fork-only invariant proven
//! against the mock server's refresh counter.

mod support;

use camdeck_micloud::{CloudClient, Region};
use std::sync::Arc;
use std::time::Duration;
use support::{MockCloud, MockConfig};

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn eight_concurrent_calls_refresh_exactly_once() {
    let mut config = MockConfig::default();
    config.require_refresh = true;
    let mock = MockCloud::start(config).await;
    let client = Arc::new(support::test_client(
        &mock,
        Region::Cn,
        Duration::from_secs(5),
    ));

    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let client = client.clone();
        tasks.spawn(async move { client.device_list().await.map(|devices| devices.len()) });
    }
    let mut successes = 0;
    while let Some(result) = tasks.join_next().await {
        let count = result.expect("task did not panic").expect("call succeeds");
        assert_eq!(count, 1);
        successes += 1;
    }
    assert_eq!(successes, 8, "all eight callers must succeed");

    assert_eq!(
        mock.refresh_count(),
        1,
        "single-flight: only one refresh may reach the server"
    );
    assert_eq!(
        mock.count_requests("/sso/pass/serviceLogin"),
        1,
        "exactly one serviceLogin request"
    );
    assert_eq!(
        mock.count_requests("/sso/location/refresh"),
        1,
        "exactly one location hop"
    );
    let stats = client.stats();
    assert_eq!(stats.refreshes, 1);
    assert_eq!(stats.refresh_failures, 0);

    // Every caller must have issued its own device-list request at least once.
    let device_list_requests = mock.count_requests("/v2/home/device_list_page");
    assert!(
        (8..=16).contains(&device_list_requests),
        "expected 8..=16 device-list requests, saw {device_list_requests}"
    );
    mock.assert_no_violations();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_is_not_repeated_after_it_already_happened() {
    let mut config = MockConfig::default();
    config.require_refresh = true;
    let mock = MockCloud::start(config).await;
    let client = support::test_client(&mock, Region::Cn, Duration::from_secs(5));

    client.device_list().await.expect("first call refreshes");
    assert_eq!(mock.refresh_count(), 1);
    client
        .device_list()
        .await
        .expect("second call reuses the token");
    assert_eq!(mock.refresh_count(), 1, "no redundant refresh");
    assert_eq!(client.stats().refreshes, 1);
    mock.assert_no_violations();
}
