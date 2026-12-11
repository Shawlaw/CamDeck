//! Rust ↔ TypeScript IPC contract test.
//!
//! The desktop app test builds a canonical fixture from the Rust wire types and compares
//! it with the committed fixture `apps/web/tests/fixtures/ipc_contract.json`. The vitest
//! suite reads the same file and validates it with the hand-maintained TS schemas, so a
//! field rename on either side fails a test instead of silently breaking the UI.
//!
//! Run with `UPDATE_IPC_FIXTURES=1 cargo test --test ipc_contract` after an intentional
//! wire change, then commit the fixture and update the TS schema in the same commit.

// The fixture is one large `json!` literal; the default macro recursion limit is too low
// once the C09b recording/SD types are included.
#![recursion_limit = "256"]

use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};

use camdeck_desktop::buildinfo;
use camdeck_desktop::ipc::types::{
    Account, AccountQrPoll, AccountQrStart, AccountSessionStatus, AppOrigin, AuthState,
    CameraState, Capabilities, CapabilityGrant, CapabilityScope, DataSource, Device, DeviceList,
    DualLensSwitched, EngineReason, EngineState, EngineStatus, GridSize, IpcError, Layout, Locale,
    OriginAllocation, PickKind, PickedDir, PlaybackTransport, PlayerAudioState, PlayerDiagnostics,
    PlayerStatsDto, PtzMoved, QrFailureReason, QrLoginState, RecordingActive, RecordingResult,
    RecordingStarted, RecordingStatus, RecordingStopReason, Region, SdLive, SdPlayback,
    SdPlaybackStatusDto, SdSegment, SdTimeline, Settings, ShutdownState, SnapshotTaken,
    StatsAccepted, StreamClosed, StreamCodecDto, StreamOpened, StreamReconnect, Theme, WindowState,
    COMMANDS,
};

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/tests/fixtures/ipc_contract.json")
}

/// The H.264 codec shape the core reports for an `avc1` stream (C16g).
fn sample_stream_codec_h264() -> StreamCodecDto {
    StreamCodecDto {
        family: "h264".to_string(),
        codec_string: Some("avc1.42E01E".to_string()),
        mse_mime: "video/mp4; codecs=\"avc1.42E01E\"".to_string(),
        probed: true,
    }
}

/// The H.265 codec shape the core reports for the owner's real camera (C16g).
fn sample_stream_codec_h265() -> StreamCodecDto {
    StreamCodecDto {
        family: "h265".to_string(),
        codec_string: Some("hvc1.1.6.L153.B0".to_string()),
        mse_mime: "video/mp4; codecs=\"hvc1.1.6.L153.B0\"".to_string(),
        probed: true,
    }
}

fn sample_device() -> Device {
    Device {
        id: "demo-cam-01".to_string(),
        // Camera-controls #36: an opaque, session-scoped target (a MAC over the device id,
        // never the device id itself). Present only for owned primary slots.
        control_id: Some(
            "9f6c1d7a3b4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8".to_string(),
        ),
        name: "Demo camera A".to_string(),
        model: "demo.camera.h264".to_string(),
        state: CameraState::Online,
        capabilities: Capabilities {
            ptz: true,
            dual_lens: false,
            sd_playback: true,
            audio: true,
            talk: false,
            h265: false,
            snapshot: true,
            recording: true,
        },
        lens_count: 1,
        shared: false,
    }
}

fn sample_account() -> Account {
    Account {
        account_id: "demo-account-01".to_string(),
        display_name: "Demo account".to_string(),
        region: Region::Cn,
        shared_device_count: 1,
        auth_state: AuthState::Valid,
    }
}

fn build_fixture() -> Value {
    let device_list = DeviceList {
        devices: vec![sample_device()],
        account: sample_account(),
        fetched_at_ms: 1_765_000_000_000,
        source: DataSource::Mock,
    };
    let layout = Layout {
        grid: GridSize::Nine,
        slots: {
            let mut slots = vec![None; 9];
            slots[0] = Some("demo-cam-01".to_string());
            slots[4] = Some("demo-cam-02".to_string());
            slots
        },
        fullscreen_slot: Some(0),
    };
    let settings = Settings {
        locale: Locale::ZhCn,
        theme: Theme::Dark,
        default_muted: true,
        remember_layout: true,
        auto_layout: true,
        zoom_percent: 100,
        snapshot_dir: None,
        recording_dir: Some("C:\\CamDeckDemo\\recordings".to_string()),
        // C25: the remembered camera order. Deliberately not the device-list order, so the
        // contract proves the field carries a user-visible order rather than a copy of the
        // cloud list.
        device_order: vec!["demo-cam-02".to_string(), "demo-cam-01".to_string()],
    };
    let engine = EngineStatus {
        state: EngineState::Unavailable,
        reason: Some(EngineReason::SupervisorNotIntegrated),
        port: None,
    };
    let mut about = buildinfo::about_info(DataSource::Mock);
    // C08-R03: the fixture is a wire contract, not a build-channel assertion. Normalize the
    // channel so plain `cargo test` (AppChannel = development) and the mock-backend run
    // (mock-preview) compare against the same committed file.
    about.app_channel = "mock-preview".to_string();
    let app_origin = AppOrigin {
        origin: "http://127.0.0.1:53100".to_string(),
        scheme: "http".to_string(),
        host: "127.0.0.1".to_string(),
        port: 53100,
        allocation: OriginAllocation::Ephemeral,
    };
    json!({
        "schemaVersion": 1,
        "generatedBy": "apps/desktop/src-tauri/tests/ipc_contract.rs",
        "commands": COMMANDS,
        "types": {
            "appOrigin": app_origin,
            "deviceList": device_list,
            "device": sample_device(),
            "account": sample_account(),
            "layout": layout,
            "settings": settings,
            "engineStatus": engine,
            "aboutInfo": about,
            "pickedDir": PickedDir {
                path: "C:\\CamDeckDemo\\snapshots".to_string(),
                kind: PickKind::Snapshot,
            },
            "windowState": WindowState { fullscreen: true },
            "shutdownState": ShutdownState { accepted: true },
            "capabilityGrant": CapabilityGrant {
                stream_id: "demo-cam-01".to_string(),
                scope: CapabilityScope::Playback,
                token: "fixture-mock-token".to_string(),
                expires_at_ms: 1_765_000_060_000,
            },
            "statsAccepted": StatsAccepted { accepted: true },
            "playerStatsWebRtc": PlayerStatsDto {
                tile: 0,
                phase: "ready".to_string(),
                error_code: None,
                reader_reopens: 0,
                stalled: false,
                stall_seconds: None,
                transport: Some(PlaybackTransport::WebRtc),
                first_frame_ms: Some(1_200),
                presented_frames: 58,
                decoded_frames: 60,
                dropped_frames: 0,
                width: 640,
                height: 360,
                video_width: 640,
                video_height: 360,
                audio_state: PlayerAudioState::Muted,
                audio_energy: 0.0,
                capability_expires_at_ms: Some(1_765_000_060_000),
                fallback_count: 1,
                // C21: a WebRTC-fallback tile never replaced its session.
                replacements: 0,
                replacement_seq: 0,
                replacement_result: None,
                replacement_reason: None,
            },
            "streamOpened": StreamOpened {
                stream_id: "demo-cam-01".to_string(),
                tile: 0,
                transport: PlaybackTransport::Mse,
                accepted: true,
                codec: sample_stream_codec_h264(),
            },
            "streamOpenedWebRtc": StreamOpened {
                stream_id: "demo-cam-01".to_string(),
                tile: 0,
                transport: PlaybackTransport::WebRtc,
                accepted: true,
                codec: sample_stream_codec_h264(),
            },
            // C16g: the codec an H.265 camera really carries, as measured from the engine's
            // `Content-Type` (the owner's exact announcement).
            "streamOpenedH265": StreamOpened {
                stream_id: "demo-cam-01".to_string(),
                tile: 0,
                transport: PlaybackTransport::Mse,
                accepted: true,
                codec: sample_stream_codec_h265(),
            },
            // C16g: a stream the core could not ask the engine about yet. `probed: false`
            // with the historical default MIME is the honest "not measured" shape.
            "streamOpenedUnprobed": StreamOpened {
                stream_id: "demo-cam-01".to_string(),
                tile: 0,
                transport: PlaybackTransport::Mse,
                accepted: true,
                codec: StreamCodecDto::default_mse(),
            },
            "streamClosed": StreamClosed { tile: 0, accepted: true },
            "streamReconnect": StreamReconnect {
                tile: 0,
                attempt: 1,
                delay_ms: 500,
                terminal: false,
                accepted: true,
            },
            "snapshotTaken": SnapshotTaken {
                stream_id: "demo-cam-01".to_string(),
                path: "C:\\\\CamDeckDemo\\\\snapshots\\\\camdeck-demo-cam-01-1.jpg".to_string(),
                bytes: 24_576,
                taken_at_ms: 1_765_000_000_000,
            },
            "recordingStarted": RecordingStarted {
                stream_id: "demo-cam-01".to_string(),
                tile: 0,
                started_at_ms: 1_765_000_000_000,
                max_concurrent: 2,
            },
            "recordingActive": RecordingActive {
                stream_id: "demo-cam-01".to_string(),
                tile: 0,
                started_at_ms: 1_765_000_000_000,
                bytes: 131_072,
            },
            "recordingResult": RecordingResult {
                stream_id: "demo-cam-01".to_string(),
                tile: 0,
                path: "C:\\\\CamDeckDemo\\\\recordings\\\\camdeck-demo-cam-01.mp4".to_string(),
                bytes: 262_144,
                duration_ms: 5_000,
                complete: true,
                reason: RecordingStopReason::CleanStop,
            },
            "recordingStatus": RecordingStatus {
                max_concurrent: 2,
                active: vec![RecordingActive {
                    stream_id: "demo-cam-01".to_string(),
                    tile: 0,
                    started_at_ms: 1_765_000_000_000,
                    bytes: 131_072,
                }],
                last: Some(RecordingResult {
                    stream_id: "demo-cam-01".to_string(),
                    tile: 0,
                    path: "C:\\\\CamDeckDemo\\\\recordings\\\\camdeck-demo-cam-01.mp4".to_string(),
                    bytes: 262_144,
                    duration_ms: 5_000,
                    complete: false,
                    reason: RecordingStopReason::EngineCrash,
                }),
            },
            "sdTimeline": SdTimeline {
                stream_id: "demo-cam-01".to_string(),
                days: vec!["2023-11-14".to_string()],
                segments: vec![
                    SdSegment {
                        start_ms: 1_700_000_000_000,
                        end_ms: 1_700_000_060_000,
                        duration_ms: 60_000,
                        kind: 1,
                    },
                    SdSegment {
                        start_ms: 1_700_000_120_000,
                        end_ms: 1_700_000_180_000,
                        duration_ms: 60_000,
                        kind: 1,
                    },
                ],
            },
            "sdPlayback": SdPlayback {
                stream_id: "demo-cam-01".to_string(),
                timestamp_ms: 1_700_000_005_000,
                speed: 4,
                file_start_ms: 1_700_000_000_000,
                offset_ms: 1_200,
                accepted: true,
            },
            "sdLive": SdLive {
                stream_id: "demo-cam-01".to_string(),
                accepted: true,
            },
            // C24: the read-only playback state the drawer consults after a failed picture swap.
            // `positionOffsetMs` is bounded time since the accepted seek target (not the file
            // start); absolute recording times never appear, and a numeric position is only
            // emitted while playback is confirmed.
            "sdPlaybackStatus": SdPlaybackStatusDto {
                stream_id: "demo-cam-01".to_string(),
                active: true,
                playback: true,
                seeking: false,
                speed: 1,
                position_offset_ms: Some(32_000),
            },
            "ptzMoved": PtzMoved { stream_id: "demo-cam-01".to_string(), accepted: true },
            // Camera controls #36: a power acknowledgement is not a power state.
            "cameraPowerSet": camdeck_desktop::ipc::types::CameraPowerSet { accepted: true },
            "dualLensSwitched": DualLensSwitched {
                stream_id: "demo-cam-01".to_string(),
                active_stream_id: "demo-cam-01-lens1".to_string(),
                lens: 1,
                accepted: true,
            },
            "eventsPoll": json!({
                "events": [
                    {"seq": 1, "kind": "engine-status", "payload": {"state": "ready"}},
                    {"seq": 2, "kind": "player-directive", "payload": {"tile": 0, "op": "set_muted", "muted": true}},
                    {"seq": 3, "kind": "session-revoked", "payload": {"reason": "logout"}}
                ],
                "nextSeq": 3,
                "resyncRequired": false,
                "oldestSeq": 1
            }),
            "playerStats": PlayerStatsDto {
                tile: 0,
                phase: "ready".to_string(),
                error_code: None,
                reader_reopens: 2,
                stalled: false,
                stall_seconds: None,
                transport: Some(PlaybackTransport::Mse),
                first_frame_ms: Some(420),
                presented_frames: 300,
                decoded_frames: 305,
                dropped_frames: 2,
                width: 1920,
                height: 1080,
                video_width: 1920,
                video_height: 1080,
                audio_state: PlayerAudioState::Muted,
                audio_energy: 0.0,
                capability_expires_at_ms: Some(1_765_000_060_000),
                fallback_count: 0,
                // C21: a seek swap that failed once and then succeeded.
                replacements: 1,
                replacement_seq: 2,
                replacement_result: Some("swapped".to_string()),
                replacement_reason: None,
            },
            // C17: the read side of the player telemetry. The latest sample per tile says
            // the tile is stalled (not "connecting" and not "error"), and the tail shows the
            // redacted diagnostics lines the owner can copy in-app.
            "playerStatsStalled": PlayerStatsDto {
                tile: 3,
                phase: "stalled".to_string(),
                error_code: None,
                reader_reopens: 0,
                stalled: true,
                stall_seconds: Some(13),
                transport: Some(PlaybackTransport::Mse),
                first_frame_ms: Some(900),
                presented_frames: 900,
                decoded_frames: 905,
                dropped_frames: 12,
                width: 640,
                height: 360,
                video_width: 640,
                video_height: 360,
                audio_state: PlayerAudioState::Muted,
                audio_energy: 0.0,
                capability_expires_at_ms: Some(1_765_000_060_000),
                fallback_count: 0,
                replacements: 0,
                replacement_seq: 1,
                replacement_result: Some("failed".to_string()),
                replacement_reason: Some("no_frame".to_string()),
            },
            "playerDiagnostics": PlayerDiagnostics {
                log_file: "player-diagnostics.log".to_string(),
                lines: vec![
                    "2025-12-06T05:46:40.123Z source=player event=stream_open tile=3 stream=deadbeef transport=mse codec=h265 probed=true codec_string=hvc1.1.6.L93.B0".to_string(),
                    "2025-12-06T05:46:55.123Z source=player event=stall tile=3 phase=stalled transport=mse stall_seconds=13 presented_frames=900 decoded_frames=905 dropped_frames=12 width=640 height=360 code=-".to_string(),
                ],
                stats: vec![PlayerStatsDto {
                    tile: 3,
                    phase: "stalled".to_string(),
                    error_code: None,
                    reader_reopens: 0,
                    stalled: true,
                    stall_seconds: Some(13),
                    transport: Some(PlaybackTransport::Mse),
                    first_frame_ms: Some(900),
                    presented_frames: 900,
                    decoded_frames: 905,
                    dropped_frames: 12,
                    width: 640,
                    height: 360,
                    video_width: 640,
                    video_height: 360,
                    audio_state: PlayerAudioState::Muted,
                    audio_energy: 0.0,
                    capability_expires_at_ms: Some(1_765_000_060_000),
                    fallback_count: 0,
                    replacements: 0,
                    replacement_seq: 1,
                    replacement_result: Some("failed".to_string()),
                    replacement_reason: Some("start_timeout".to_string()),
                }],
            },
            "accountQrStart": AccountQrStart {
                session_id: "mock-qr-session-0001".to_string(),
                qr_png_url: "/api/qr/mock-qr-session-0001.png".to_string(),
                expires_at_ms: 1_765_000_240_000,
            },
            "accountQrPollPending": AccountQrPoll {
                state: QrLoginState::Pending,
                failure: None,
                detail: None,
                account: None,
            },
            "accountQrPollConfirmed": AccountQrPoll {
                state: QrLoginState::Confirmed,
                failure: None,
                detail: None,
                account: Some(sample_account()),
            },
            "accountQrPollFailed": AccountQrPoll {
                state: QrLoginState::Failed,
                failure: Some(QrFailureReason::Protocol),
                detail: Some(
                    "missing=passToken,ssecurity; body_keys=[code,cUserId,location] location_query=[ssecurity] cookies=[serviceToken]"
                        .to_string(),
                ),
                account: None,
            },
            "accountSessionStatus": AccountSessionStatus {
                signed_in: true,
                account: Some(sample_account()),
                region: Some(Region::Cn),
            },
            "accountSessionStatusSignedOut": AccountSessionStatus {
                signed_in: false,
                account: None,
                region: Some(Region::Cn),
            },
            "errors": [
                IpcError::invalid("layout.slots", "capacity_mismatch"),
                IpcError::NotPicked { kind: PickKind::Snapshot },
                IpcError::Cancelled { kind: PickKind::Recording },
                IpcError::unavailable(
                    camdeck_desktop::ipc::types::Component::DeviceService,
                    camdeck_desktop::ipc::types::UnavailableReason::NotIntegrated,
                ),
                IpcError::Persistence {
                    operation: camdeck_desktop::ipc::types::PersistOperation::SaveSettings
                },
                // C16d: a cloud failure carries its typed class; a business rejection also
                // carries the Xiaomi code and a bounded message, so the renderer can explain
                // a refusal instead of showing a generic "rejected". Both shapes are in the
                // fixture because the additive fields must not appear on the plain one.
                IpcError::cloud(camdeck_desktop::ipc::types::CloudFailure::Timeout),
                IpcError::cloud_rejected(
                    camdeck_desktop::ipc::types::CloudFailure::Rejected,
                    70016,
                    "rejected by risk control".to_string(),
                ),
                // C16d live finding: a rejected stored token collapses into the coarse
                // `rejected`, so the fine-grained class is what tells the UI to ask for a
                // fresh sign-in instead of a pointless retry.
                IpcError::cloud_classified(
                    camdeck_desktop::ipc::types::CloudFailure::Rejected,
                    "invalid_credentials",
                ),
                // …and when SSO attached a code, the code is carried too (no message: SSO
                // refusals have no business text).
                IpcError::Cloud {
                    reason: camdeck_desktop::ipc::types::CloudFailure::Rejected,
                    cloud_class: Some("invalid_credentials".to_string()),
                    cloud_code: Some(70016),
                    message: None,
                    auth_recovery: None,
                },
                // C16e: a business authentication rejection that the bounded recovery did not
                // fix carries the names/codes-only recovery summary, so the renderer can show
                // whether a refresh was already attempted (`70016` alone cannot say that).
                camdeck_desktop::services::account::ipc_from_cloud(
                    camdeck_micloud::CloudError::Rejected {
                        code: 70016,
                        message: String::new(),
                    }
                    .with_auth_recovery(camdeck_micloud::AuthRecovery {
                        class: camdeck_micloud::ErrorClass::Rejected,
                        code: Some(70016),
                        refresh: camdeck_micloud::RefreshOutcome::Succeeded,
                        identity: Some("body-userId"),
                        token_source: camdeck_micloud::TokenSource::ConfirmPayload,
                        replay_attempted: true,
                        replay_changed_outcome: false,
                    }),
                ),
                IpcError::Internal { reason: "unexpected".to_string() },
                // Camera controls #36: a physical control can fail without an upstream
                // payload; the class is what the UI explains (never raw response text).
                IpcError::CameraControl {
                    reason: camdeck_desktop::ipc::types::CameraControlFailure::Unconfirmed,
                },
            ],
        }
    })
}

#[test]
fn ipc_fixture_matches_the_committed_contract() {
    let fixture = build_fixture();
    let path = fixture_path();
    if std::env::var("UPDATE_IPC_FIXTURES").as_deref() == Ok("1") {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture dir");
        }
        fs::write(
            &path,
            serde_json::to_vec_pretty(&fixture).expect("serialize"),
        )
        .expect("write fixture");
        println!("updated {}", path.display());
        return;
    }
    let raw = fs::read(&path).unwrap_or_else(|err| {
        panic!(
            "missing IPC fixture {}: {err}. Run UPDATE_IPC_FIXTURES=1 cargo test --test ipc_contract",
            path.display()
        )
    });
    // C25: the contract is the committed bytes, not merely an equivalent JSON value. A
    // hand-edit that changes formatting or ordering is drift too; the file is generated by
    // `serde_json::to_vec_pretty` and pinned to LF by `.gitattributes`.
    let expected = serde_json::to_vec_pretty(&fixture).expect("serialize");
    assert_eq!(
        raw,
        expected,
        "the committed IPC fixture drifted from the Rust wire types; regenerate with \
         UPDATE_IPC_FIXTURES=1 cargo test --test ipc_contract and update \
         apps/web/src/ipc/validate.ts in the same commit"
    );
    let committed: Value = serde_json::from_slice(&raw).expect("fixture is valid JSON");
    assert_eq!(
        committed, fixture,
        "the committed IPC fixture drifted from the Rust wire types"
    );
}

#[test]
fn command_surface_is_explicit() {
    // 36 commands through the camera-controls extension (#36) plus the C24 read-only SD
    // playback-status extension: a physical power change is distinct from playback, so it gets
    // its own command on the same control API (`camera_power_set`). PTZ keeps the existing
    // `ptz_move` wire shape. See `docs/operations/camera-controls.md` for the authorization
    // design.
    assert_eq!(COMMANDS.len(), 37);
    assert!(COMMANDS.contains(&"app_origin"));
    assert!(COMMANDS.contains(&"about_info"));
    assert!(COMMANDS.contains(&"player_diagnostics"));
    assert!(COMMANDS.contains(&"camera_power_set"));
    assert!(COMMANDS.contains(&"sd_playback_status"));
    // C16 recorded inventory extension: QR login lives on the same control API.
    for command in [
        "account_qr_start",
        "account_qr_poll",
        "account_session_status",
        "recording_start",
        "recording_stop",
        "recording_status",
        "sd_timeline",
        "sd_seek",
        "sd_live",
    ] {
        assert!(
            COMMANDS.contains(&command),
            "{command} missing from the inventory"
        );
    }
    // C08 recorded inventory extension: the lifecycle commands live on the same API.
    for command in [
        "engine_start",
        "engine_stop",
        "stream_open",
        "stream_close",
        "stream_reconnect",
        "snapshot_take",
        "ptz_move",
        "dual_lens_switch",
        "events_poll",
    ] {
        assert!(
            COMMANDS.contains(&command),
            "{command} missing from the inventory"
        );
    }
}
