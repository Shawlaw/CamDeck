//! Build-pin metadata for the About page.
//!
//! Every value here is produced by `build.rs` from the repository's own pin files
//! (`tools.lock.toml`, `engine_patch/BASE_COMMIT`, the engine patch bytes and the
//! upstream feature matrix). Nothing is typed by hand, so a stale SHA in the UI is
//! impossible without a drift test failure first; the Rust ↔ TS contract fixture pins
//! the exact serialized shape.

use crate::ipc::types::{
    AboutInfo, DataSource, EnginePins, FeatureSummary, PlayerPolicy, UpstreamPins,
};

// Compile-time build pins emitted by build.rs (`cargo:rustc-env`).
const UPSTREAM_REPOSITORY: &str = env!("CAMDECK_UPSTREAM_REPOSITORY");
const UPSTREAM_TAG: &str = env!("CAMDECK_UPSTREAM_TAG");
const UPSTREAM_COMMIT: &str = env!("CAMDECK_UPSTREAM_COMMIT");
const PINS_RECORDED_AT: &str = env!("CAMDECK_PINS_RECORDED_AT");
const ENGINE_REPOSITORY: &str = env!("CAMDECK_ENGINE_REPOSITORY");
const ENGINE_BASE_COMMIT: &str = env!("CAMDECK_ENGINE_BASE_COMMIT");
const ENGINE_BASE_COMMIT_FILE: &str = env!("CAMDECK_ENGINE_BASE_COMMIT_FILE");
const ENGINE_LICENSE: &str = env!("CAMDECK_ENGINE_LICENSE");
const ENGINE_PATCH_PATH: &str = env!("CAMDECK_ENGINE_PATCH_PATH");
const ENGINE_PATCH_SHA256: &str = env!("CAMDECK_ENGINE_PATCH_SHA256");
const ENGINE_PATCH_LOCK_SHA256: &str = env!("CAMDECK_ENGINE_PATCH_LOCK_SHA256");
const FEATURE_TOTAL: &str = env!("CAMDECK_FEATURE_TOTAL");
const FEATURE_IMPLEMENTED: &str = env!("CAMDECK_FEATURE_IMPLEMENTED");
const FEATURE_ABSENT: &str = env!("CAMDECK_FEATURE_ABSENT");
const FEATURE_DEFERRED: &str = env!("CAMDECK_FEATURE_DEFERRED");
const FEATURE_REQUIRED: &str = env!("CAMDECK_FEATURE_REQUIRED");
const FEATURE_NOT_APPLICABLE: &str = env!("CAMDECK_FEATURE_NOT_APPLICABLE");

/// Product name shown in the window and About page.
pub const APP_NAME: &str = "CamDeck Fork";

/// Build channel implied by the compiled feature set.
pub const fn app_channel() -> &'static str {
    if cfg!(feature = "mock-backend") {
        "mock-preview"
    } else if cfg!(debug_assertions) {
        "development"
    } else {
        "release"
    }
}

fn count(raw: &str) -> u32 {
    raw.parse()
        .unwrap_or_else(|_| panic!("feature-matrix count `{raw}` is not a u32"))
}

/// Assembles the About payload for the given data source.
pub fn about_info(data_source: DataSource) -> AboutInfo {
    AboutInfo {
        app_name: APP_NAME.to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        app_channel: app_channel().to_string(),
        upstream: UpstreamPins {
            repository: UPSTREAM_REPOSITORY.to_string(),
            tag: UPSTREAM_TAG.to_string(),
            commit: UPSTREAM_COMMIT.to_string(),
            recorded_at: PINS_RECORDED_AT.to_string(),
        },
        engine: EnginePins {
            repository: ENGINE_REPOSITORY.to_string(),
            base_commit_matches_lock: ENGINE_BASE_COMMIT == ENGINE_BASE_COMMIT_FILE,
            base_commit: ENGINE_BASE_COMMIT.to_string(),
            base_commit_file: ENGINE_BASE_COMMIT_FILE.to_string(),
            patch_path: ENGINE_PATCH_PATH.to_string(),
            patch_hash_matches_lock: ENGINE_PATCH_SHA256 == ENGINE_PATCH_LOCK_SHA256,
            patch_sha256: ENGINE_PATCH_SHA256.to_string(),
            patch_lock_sha256: ENGINE_PATCH_LOCK_SHA256.to_string(),
            license: ENGINE_LICENSE.to_string(),
        },
        features: FeatureSummary {
            total: count(FEATURE_TOTAL),
            implemented: count(FEATURE_IMPLEMENTED),
            absent: count(FEATURE_ABSENT),
            deferred: count(FEATURE_DEFERRED),
            required: count(FEATURE_REQUIRED),
            not_applicable: count(FEATURE_NOT_APPLICABLE),
            grid_sixteen_fork_only: true,
        },
        player: PlayerPolicy {
            primary: "MSE H.264 (fMP4 fetch -> MediaSource)".to_string(),
            fallback: "WebRTC H.264 (bounded, once per open)".to_string(),
            audio: "WebRTC PCMA/PCMU audio-only consumer, muted by default".to_string(),
            native_backend: false,
            adr: "docs/adr/0004-player-decision.md".to_string(),
            integrated_by: "C08".to_string(),
        },
        data_source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn about_pins_are_derived_and_consistent() {
        let about = about_info(DataSource::Mock);
        assert_eq!(about.app_name, APP_NAME);
        assert_eq!(about.app_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(
            about.upstream.commit.len(),
            40,
            "upstream commit must be a full SHA"
        );
        assert_eq!(about.engine.base_commit.len(), 40);
        assert_eq!(about.engine.patch_sha256.len(), 64);
        assert!(
            about.engine.base_commit_matches_lock,
            "tools.lock.toml and engine_patch/BASE_COMMIT disagree"
        );
        assert!(
            about.engine.patch_hash_matches_lock,
            "engine patch bytes do not match the tools.lock.toml pin"
        );
        assert!(
            about.features.total > 30,
            "feature matrix should contain the full upstream inventory"
        );
        assert_eq!(
            about.features.implemented + about.features.absent,
            about.features.total,
            "upstream_state counts must add up"
        );
        assert_eq!(
            about.features.required + about.features.deferred + about.features.not_applicable,
            about.features.total,
            "port_target counts must add up"
        );
        assert!(about.features.grid_sixteen_fork_only);
        assert!(!about.player.native_backend);
        assert!(!about.player.integrated_by.is_empty());
    }

    #[test]
    fn mock_channel_is_labelled() {
        let about = about_info(DataSource::Mock);
        assert_eq!(about.data_source, DataSource::Mock);
        assert_eq!(about.app_channel, app_channel());
    }
}
