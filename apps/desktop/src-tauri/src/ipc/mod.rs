//! Typed IPC core: command bodies, the same-origin dispatch envelope, and the window
//! control seam.
//!
//! There is intentionally **no** `#[tauri::command]` surface. C04's gate review found that
//! a loopback-served page is `Origin::Remote` to Tauri, so `invoke` requires a capability
//! listing the page origin in `remote.urls` — and a random runtime port cannot be pinned
//! in a build-time capability. The renderer therefore calls [`crate::server::CONTROL_PATH`]
//! on the same loopback origin; [`dispatch`] validates the envelope, runs the same pure
//! command body and returns the same typed error shape. No Tauri capability is granted to
//! the page at all.
//!
//! [`WindowControl`] is the small seam for the two commands that need the host window
//! (native folder picker, fullscreen). The production implementation uses the Tauri
//! `AppHandle`; tests use a fake.

use serde::Serialize;
use serde_json::{json, Value};
use std::time::Instant;

use crate::ipc::types::{
    expect_closed_object, expect_no_args, optional_bool, required_str, required_typed, AboutInfo,
    Account, AppOrigin, CameraPowerSet, CapabilityGrant, CapabilityScope, Device, DeviceList,
    DualLensSwitched, EngineStatus, EventsPoll, Layout, PickKind, PickedDir, PlaybackTransport,
    PlayerDiagnostics, PlayerStatsDto, PtzMoved, RecordingResult, RecordingStarted,
    RecordingStatus, SdLive, SdPlayback, SdPlaybackStatusDto, SdTimeline, Settings, ShutdownState,
    SnapshotTaken, StatsAccepted, StreamClosed, StreamOpened, StreamReconnect, WindowState,
};
pub use crate::ipc::types::{IpcError, IpcResult};
use crate::services::session_diagnostics::{fingerprint, ipc_error_code, LogField};
use crate::state::AppState;

pub mod types;

/// Command names as exposed by [`dispatch`] (must equal [`types::COMMANDS`]).
pub const REGISTERED_COMMANDS: &[&str] = types::COMMANDS;

/// C21: device and camera operations whose outcome is part of the main-flow record.
///
/// Each call leaves one names/numbers-only line (`source=ipc event=op`): the command, a
/// fingerprinted target instead of the device/stream id, the typed result code and the
/// elapsed time. Playback (`stream_*`), SD (`sd_*`) and statistics commands already write
/// richer lifecycle records, and `account_qr_poll`/`issue_capability` repeat every few
/// seconds, so none of them is repeated here.
const LOGGED_COMMANDS: [&str; 13] = [
    "device_list",
    "device_reconnect",
    "account_switch",
    "account_logout",
    "account_qr_start",
    "engine_start",
    "engine_stop",
    "ptz_move",
    "camera_power_set",
    "dual_lens_switch",
    "snapshot_take",
    "recording_start",
    "recording_stop",
];

/// Host-window operations the renderer can request through typed commands.
pub trait WindowControl: Send + Sync + 'static {
    /// Applies the fullscreen flag to the main window.
    fn set_fullscreen(&self, enabled: bool) -> IpcResult<WindowState>;
    /// Opens the native folder picker and returns the chosen directory.
    fn pick_directory(&self, kind: PickKind) -> IpcResult<std::path::PathBuf>;
}

/// Command bodies, testable without Tauri.
pub mod core {
    use super::*;

    /// Returns the loopback origin the page is served from.
    pub fn app_origin(state: &AppState) -> IpcResult<AppOrigin> {
        Ok(state.origin().clone())
    }

    /// Returns build pins and the upstream feature summary.
    pub fn about_info(state: &AppState) -> IpcResult<AboutInfo> {
        Ok(state.about())
    }

    /// Device list; payload: `{ refresh?: bool }`.
    pub fn device_list(state: &AppState, payload: &Value) -> IpcResult<DeviceList> {
        let map = expect_closed_object(payload, &["refresh"])?;
        let refresh = optional_bool(map, "refresh", false)?;
        state.device_list(refresh)
    }

    /// Reconnect one device; payload: `{ deviceId: string }`.
    pub fn device_reconnect(state: &AppState, payload: &Value) -> IpcResult<Device> {
        let map = expect_closed_object(payload, &["deviceId"])?;
        let device_id = required_str(map, "deviceId")?;
        state.device_reconnect(device_id)
    }

    /// Switch account; payload: `{ accountId: string }`.
    pub fn account_switch(state: &AppState, payload: &Value) -> IpcResult<Account> {
        let map = expect_closed_object(payload, &["accountId"])?;
        let account_id = required_str(map, "accountId")?;
        state.account_switch(account_id)
    }

    /// Sign out; no arguments.
    pub fn account_logout(state: &AppState, payload: &Value) -> IpcResult<Account> {
        expect_no_args(payload)?;
        state.account_logout()
    }

    /// Current login state; no arguments (C16).
    pub fn account_session_status(
        state: &AppState,
        payload: &Value,
    ) -> IpcResult<crate::ipc::types::AccountSessionStatus> {
        expect_no_args(payload)?;
        state.account_session_status()
    }

    /// Starts QR login; no arguments (C16).
    pub fn account_qr_start(
        state: &AppState,
        payload: &Value,
    ) -> IpcResult<crate::ipc::types::AccountQrStart> {
        expect_no_args(payload)?;
        state.account_qr_start()
    }

    /// Polls QR login; payload: `{ sessionId: string }` (C16).
    pub fn account_qr_poll(
        state: &AppState,
        payload: &Value,
    ) -> IpcResult<crate::ipc::types::AccountQrPoll> {
        let map = expect_closed_object(payload, &["sessionId"])?;
        let session_id = required_str(map, "sessionId")?;
        state.account_qr_poll(session_id)
    }

    /// Engine status; no arguments.
    pub fn engine_status(state: &AppState, payload: &Value) -> IpcResult<EngineStatus> {
        expect_no_args(payload)?;
        state.engine_status()
    }

    /// Current layout; no arguments.
    pub fn layout_get(state: &AppState, payload: &Value) -> IpcResult<Layout> {
        expect_no_args(payload)?;
        state.layout_get()
    }

    /// Replace layout; payload: `{ layout: Layout }`.
    pub fn layout_set(state: &AppState, payload: &Value) -> IpcResult<Layout> {
        let map = expect_closed_object(payload, &["layout"])?;
        let layout: Layout = required_typed(map, "layout")?;
        state.layout_set(layout)
    }

    /// Current settings; no arguments.
    pub fn settings_get(state: &AppState, payload: &Value) -> IpcResult<Settings> {
        expect_no_args(payload)?;
        state.settings_get()
    }

    /// Replace settings; payload: `{ settings: Settings }`.
    pub fn settings_set(state: &AppState, payload: &Value) -> IpcResult<Settings> {
        let map = expect_closed_object(payload, &["settings"])?;
        let settings: Settings = required_typed(map, "settings")?;
        state.settings_set(settings)
    }

    /// Native folder picker; payload: `{ kind: "snapshot" | "recording" }`.
    ///
    /// The returned path is added to the session allowlist by the state, so
    /// `settings_set` only ever accepts directories the user actually picked.
    pub fn snapshot_dir_pick(
        state: &AppState,
        control: &dyn WindowControl,
        payload: &Value,
    ) -> IpcResult<PickedDir> {
        let kind = parse_pick_kind(payload)?;
        let path = control.pick_directory(kind)?;
        state.record_picked_dir(kind, &path)
    }

    /// Apply the fullscreen flag; payload: `{ enabled: bool }`.
    pub fn window_set_fullscreen(
        control: &dyn WindowControl,
        payload: &Value,
    ) -> IpcResult<WindowState> {
        let enabled = parse_fullscreen(payload)?;
        control.set_fullscreen(enabled)
    }

    /// Release engine/player resources; no arguments. Idempotent.
    pub fn shutdown(state: &AppState, payload: &Value) -> IpcResult<ShutdownState> {
        expect_no_args(payload)?;
        state.shutdown_state()
    }

    /// Mint a short-lived one-stream capability; payload:
    /// `{ streamId: string, scope: "playback" | "audio" }`.
    ///
    /// C07 defines the contract; C08 mints real tokens. The token is returned over the
    /// typed control channel and must never be logged or placed in a URL.
    pub fn issue_capability(state: &AppState, payload: &Value) -> IpcResult<CapabilityGrant> {
        let map = expect_closed_object(payload, &["streamId", "scope"])?;
        let stream_id = required_str(map, "streamId")?;
        let scope: CapabilityScope = required_typed(map, "scope")?;
        state.issue_capability(stream_id, scope)
    }

    /// Accept one bounded playback statistics sample; payload: `{ stats: PlayerStatsDto }`.
    pub fn report_player_stats(state: &AppState, payload: &Value) -> IpcResult<StatsAccepted> {
        let map = expect_closed_object(payload, &["stats"])?;
        let stats: PlayerStatsDto = required_typed(map, "stats")?;
        state.report_player_stats(&stats)
    }

    /// Read the latest player statistics and the redacted diagnostics tail; no arguments
    /// (C17 recorded inventory extension).
    ///
    /// This is the read side of the telemetry `report_player_stats` writes: the latest
    /// accepted sample per tile plus the bounded tail of the player/engine diagnostics log.
    /// It carries no token, URL, device id or account id by construction.
    pub fn player_diagnostics(state: &AppState, payload: &Value) -> IpcResult<PlayerDiagnostics> {
        expect_no_args(payload)?;
        state.player_diagnostics()
    }

    /// Starts the engine; no arguments.
    pub fn engine_start(state: &AppState, payload: &Value) -> IpcResult<EngineStatus> {
        expect_no_args(payload)?;
        state.engine_start()
    }

    /// Stops the engine; no arguments.
    pub fn engine_stop(state: &AppState, payload: &Value) -> IpcResult<EngineStatus> {
        expect_no_args(payload)?;
        state.engine_stop()
    }

    /// Opens one tile session; payload:
    /// `{ streamId: string, tile: u32, transport?: "mse"|"webrtc", muted?: bool }`.
    ///
    /// The capability token must already have been minted through `issue_capability` in
    /// this session; this command never returns a token.
    pub fn stream_open(state: &AppState, payload: &Value) -> IpcResult<StreamOpened> {
        let map = expect_closed_object(payload, &["streamId", "tile", "transport", "muted"])?;
        let stream_id = required_str(map, "streamId")?;
        let tile = required_u32(map, "tile")?;
        if tile > 15 {
            return Err(IpcError::invalid("tile", "out_of_range"));
        }
        let transport = match map.get("transport") {
            None | Some(Value::Null) => PlaybackTransport::Mse,
            Some(Value::String(value)) => match value.as_str() {
                "mse" => PlaybackTransport::Mse,
                "webrtc" => PlaybackTransport::WebRtc,
                _ => return Err(IpcError::invalid("transport", "unknown_variant")),
            },
            Some(_) => return Err(IpcError::invalid("transport", "expected_string")),
        };
        let muted = optional_bool(map, "muted", true)?;
        state.stream_open(stream_id, tile, transport, muted)
    }

    /// Closes one tile session; payload: `{ tile: u32 }`.
    pub fn stream_close(state: &AppState, payload: &Value) -> IpcResult<StreamClosed> {
        let map = expect_closed_object(payload, &["tile"])?;
        state.stream_close(required_u32(map, "tile")?)
    }

    /// Bounded reconnect plan; payload: `{ tile: u32 }`.
    pub fn stream_reconnect(state: &AppState, payload: &Value) -> IpcResult<StreamReconnect> {
        let map = expect_closed_object(payload, &["tile"])?;
        state.stream_reconnect(required_u32(map, "tile")?)
    }

    /// Takes and writes one snapshot; payload: `{ streamId: string }`.
    pub fn snapshot_take(state: &AppState, payload: &Value) -> IpcResult<SnapshotTaken> {
        let map = expect_closed_object(payload, &["streamId"])?;
        state.snapshot_take(required_str(map, "streamId")?)
    }

    /// Starts a local recording; payload: `{ streamId: string, tile: u32 }` (C09b).
    ///
    /// The recording directory is the current settings value and must have been returned by
    /// the native picker (or restored from an earlier picked value); the renderer cannot
    /// pass a path. The core enforces a declared two-recording consumer budget and binds
    /// the recording to a grid tile so tile teardown finalizes it even without a live
    /// player session (C09B-R04).
    pub fn recording_start(state: &AppState, payload: &Value) -> IpcResult<RecordingStarted> {
        let map = expect_closed_object(payload, &["streamId", "tile"])?;
        let tile = required_u32(map, "tile")?;
        if tile >= 16 {
            return Err(IpcError::invalid("tile", "out_of_range"));
        }
        state.recording_start(required_str(map, "streamId")?, tile)
    }

    /// Stops a local recording; payload: `{ streamId: string }` (C09b).
    pub fn recording_stop(state: &AppState, payload: &Value) -> IpcResult<RecordingResult> {
        let map = expect_closed_object(payload, &["streamId"])?;
        state.recording_stop(required_str(map, "streamId")?)
    }

    /// Recording budget and ledger snapshot; no arguments (C09b).
    pub fn recording_status(state: &AppState, payload: &Value) -> IpcResult<RecordingStatus> {
        expect_no_args(payload)?;
        state.recording_status()
    }

    /// SD timeline for one stream; payload: `{ streamId: string }` (C09b).
    pub fn sd_timeline(state: &AppState, payload: &Value) -> IpcResult<SdTimeline> {
        let map = expect_closed_object(payload, &["streamId"])?;
        state.sd_timeline(required_str(map, "streamId")?)
    }

    /// Seeks SD playback; payload: `{ streamId, timestampMs, speed }` (C09b).
    pub fn sd_seek(state: &AppState, payload: &Value) -> IpcResult<SdPlayback> {
        let map = expect_closed_object(payload, &["streamId", "timestampMs", "speed"])?;
        let stream_id = required_str(map, "streamId")?;
        let timestamp_ms = required_u64(map, "timestampMs")?;
        let speed = required_u32(map, "speed")?;
        let speed = u8::try_from(speed).map_err(|_| IpcError::invalid("speed", "out_of_range"))?;
        state.sd_seek(stream_id, timestamp_ms, speed)
    }

    /// Returns SD playback to live; payload: `{ streamId: string }` (C09b).
    pub fn sd_live(state: &AppState, payload: &Value) -> IpcResult<SdLive> {
        let map = expect_closed_object(payload, &["streamId"])?;
        state.sd_live(required_str(map, "streamId")?)
    }

    /// Reads the engine's current playback state; payload: `{ streamId: string }` (C24).
    ///
    /// Read-only: it never changes playback and never returns an absolute recording time. The
    /// drawer uses it to tell a camera that never started playback from a failed picture swap.
    pub fn sd_playback_status(
        state: &AppState,
        payload: &Value,
    ) -> IpcResult<SdPlaybackStatusDto> {
        let map = expect_closed_object(payload, &["streamId"])?;
        state.sd_playback_status(required_str(map, "streamId")?)
    }

    /// PTZ move; payload: `{ streamId: string, pan: f64, tilt: f64, zoom: f64 }`.
    pub fn ptz_move(state: &AppState, payload: &Value) -> IpcResult<PtzMoved> {
        let map = expect_closed_object(payload, &["streamId", "pan", "tilt", "zoom"])?;
        let stream_id = required_str(map, "streamId")?;
        let pan = required_unit_f64(map, "pan")?;
        let tilt = required_unit_f64(map, "tilt")?;
        let zoom = required_unit_f64(map, "zoom")?;
        state.ptz_move(stream_id, pan, tilt, zoom)
    }

    /// Physical camera power; payload: `{ deviceId: string, on: boolean }`.
    pub fn camera_power_set(state: &AppState, payload: &Value) -> IpcResult<CameraPowerSet> {
        let map = expect_closed_object(payload, &["deviceId", "on"])?;
        let device_id = required_str(map, "deviceId")?;
        let on = required_typed::<bool>(map, "on")?;
        state.camera_power_set(device_id, on)
    }

    /// Dual-lens switch; payload: `{ streamId: string, lens: 0|1 }`.
    pub fn dual_lens_switch(state: &AppState, payload: &Value) -> IpcResult<DualLensSwitched> {
        let map = expect_closed_object(payload, &["streamId", "lens"])?;
        let stream_id = required_str(map, "streamId")?;
        let lens = required_u32(map, "lens")?;
        if lens > 1 {
            return Err(IpcError::invalid("lens", "out_of_range"));
        }
        state.dual_lens_switch(stream_id, u8::try_from(lens).unwrap_or(0))
    }

    /// Polls core→renderer events; payload: `{ afterSeq: u64 }`.
    pub fn events_poll(state: &AppState, payload: &Value) -> IpcResult<EventsPoll> {
        let map = expect_closed_object(payload, &["afterSeq"])?;
        let after_seq = required_u64(map, "afterSeq")?;
        state.events_poll(after_seq)
    }

    /// Reads a required non-negative integer that fits `u32`.
    fn required_u32(map: &serde_json::Map<String, Value>, field: &str) -> IpcResult<u32> {
        match map.get(field) {
            Some(Value::Number(number)) => number
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| IpcError::invalid(field, "out_of_range")),
            None => Err(IpcError::invalid(field, "missing")),
            Some(_) => Err(IpcError::invalid(field, "expected_integer")),
        }
    }

    /// Reads a required non-negative integer that fits `u64`.
    fn required_u64(map: &serde_json::Map<String, Value>, field: &str) -> IpcResult<u64> {
        match map.get(field) {
            Some(Value::Number(number)) => number
                .as_u64()
                .ok_or_else(|| IpcError::invalid(field, "out_of_range")),
            None => Err(IpcError::invalid(field, "missing")),
            Some(_) => Err(IpcError::invalid(field, "expected_integer")),
        }
    }

    /// Reads a required finite number in `-1.0..=1.0` (PTZ relative move).
    fn required_unit_f64(map: &serde_json::Map<String, Value>, field: &str) -> IpcResult<f64> {
        match map.get(field) {
            Some(Value::Number(number)) => number
                .as_f64()
                .filter(|value| value.is_finite() && (-1.0..=1.0).contains(value))
                .ok_or_else(|| IpcError::invalid(field, "out_of_range")),
            None => Err(IpcError::invalid(field, "missing")),
            Some(_) => Err(IpcError::invalid(field, "expected_number")),
        }
    }

    /// Parses the picker kind.
    pub fn parse_pick_kind(payload: &Value) -> IpcResult<PickKind> {
        let map = expect_closed_object(payload, &["kind"])?;
        required_typed::<PickKind>(map, "kind")
    }

    /// Parses the fullscreen flag.
    pub fn parse_fullscreen(payload: &Value) -> IpcResult<bool> {
        let map = expect_closed_object(payload, &["enabled"])?;
        match map.get("enabled") {
            Some(Value::Bool(enabled)) => Ok(*enabled),
            None => Err(IpcError::invalid("enabled", "missing")),
            Some(_) => Err(IpcError::invalid("enabled", "expected_boolean")),
        }
    }
}

/// Dispatches one control-API call and returns the serialized envelope:
/// `{"ok":true,"data":...}` or `{"ok":false,"error":{code,detail}}`.
///
/// Unknown commands and malformed envelopes produce the same typed error shape as any
/// other validation failure; they never panic and never echo request bytes.
pub fn dispatch(
    state: &AppState,
    control: &dyn WindowControl,
    command: &str,
    payload: &Value,
) -> String {
    let started = Instant::now();
    let outcome: IpcResult<Value> = match command {
        "app_origin" => serialized(core::app_origin(state)),
        "about_info" => serialized(core::about_info(state)),
        "device_list" => serialized(core::device_list(state, payload)),
        "device_reconnect" => serialized(core::device_reconnect(state, payload)),
        "account_switch" => serialized(core::account_switch(state, payload)),
        "account_logout" => serialized(core::account_logout(state, payload)),
        // C16 account/login extension (same control API, same envelope).
        "account_qr_start" => serialized(core::account_qr_start(state, payload)),
        "account_qr_poll" => serialized(core::account_qr_poll(state, payload)),
        "account_session_status" => serialized(core::account_session_status(state, payload)),
        "engine_status" => serialized(core::engine_status(state, payload)),
        "layout_get" => serialized(core::layout_get(state, payload)),
        "layout_set" => serialized(core::layout_set(state, payload)),
        "settings_get" => serialized(core::settings_get(state, payload)),
        "settings_set" => serialized(core::settings_set(state, payload)),
        "shutdown" => serialized(core::shutdown(state, payload)),
        "issue_capability" => serialized(core::issue_capability(state, payload)),
        "report_player_stats" => serialized(core::report_player_stats(state, payload)),
        // C17 recorded inventory extension: read the latest stats + the redacted log tail.
        "player_diagnostics" => serialized(core::player_diagnostics(state, payload)),
        "snapshot_dir_pick" => serialized(core::snapshot_dir_pick(state, control, payload)),
        "window_set_fullscreen" => serialized(core::window_set_fullscreen(control, payload)),
        // C08 recorded inventory extension (same control API, same envelope).
        "engine_start" => serialized(core::engine_start(state, payload)),
        "engine_stop" => serialized(core::engine_stop(state, payload)),
        "stream_open" => serialized(core::stream_open(state, payload)),
        "stream_close" => serialized(core::stream_close(state, payload)),
        "stream_reconnect" => serialized(core::stream_reconnect(state, payload)),
        "snapshot_take" => serialized(core::snapshot_take(state, payload)),
        // C09b recording extension (same control API, same envelope).
        "recording_start" => serialized(core::recording_start(state, payload)),
        "recording_stop" => serialized(core::recording_stop(state, payload)),
        "recording_status" => serialized(core::recording_status(state, payload)),
        // C09b SD playback extension (same control API, same envelope).
        "sd_timeline" => serialized(core::sd_timeline(state, payload)),
        "sd_seek" => serialized(core::sd_seek(state, payload)),
        "sd_live" => serialized(core::sd_live(state, payload)),
        // C24 recorded inventory extension: read-only playback state for the drawer.
        "sd_playback_status" => serialized(core::sd_playback_status(state, payload)),
        "ptz_move" => serialized(core::ptz_move(state, payload)),
        "camera_power_set" => serialized(core::camera_power_set(state, payload)),
        "dual_lens_switch" => serialized(core::dual_lens_switch(state, payload)),
        "events_poll" => serialized(core::events_poll(state, payload)),
        _ => Err(IpcError::invalid("command", "unknown")),
    };
    // SD commands write their own richer records when they reach the SD service; one refused
    // before that (expired session, unknown id, no SD integration) would leave no trace, so
    // their refusals get the generic record too (C21-R05).
    if command_is_logged(command, &outcome) {
        let elapsed = started.elapsed();
        crate::services::session_diagnostics::record_body(&outcome_line(
            command,
            payload,
            &outcome,
            elapsed,
        ));
    }
    match outcome {
        Ok(data) => json!({ "ok": true, "data": data }).to_string(),
        Err(error) => json!({ "ok": false, "error": error }).to_string(),
    }
}

/// C21: whether `dispatch` writes an `ipc op` record for this command result.
fn command_is_logged(command: &str, outcome: &IpcResult<Value>) -> bool {
    LOGGED_COMMANDS.contains(&command) || (command.starts_with("sd_") && outcome.is_err())
}

/// C21: the names/numbers-only record of one device or camera operation.
///
/// Ids are reduced to fingerprints, a device state to its closed vocabulary word, numbers are
/// passed through and the failure to its typed code; no payload or response text is copied.
fn outcome_line(
    command: &str,
    payload: &Value,
    outcome: &IpcResult<Value>,
    elapsed: std::time::Duration,
) -> String {
    let object = payload.as_object();
    // Owned values that the fields borrow are computed first so every borrow outlives `fields`.
    let target = |name: &str| {
        object
            .and_then(|object| object.get(name))
            .and_then(Value::as_str)
            .map(fingerprint)
    };
    let device = target("deviceId");
    let stream = target("streamId");
    let code = outcome.as_ref().err().map(ipc_error_code);
    let mut fields: Vec<(&str, LogField<'_>)> = vec![
        ("op", LogField::Text(command)),
        (
            "elapsed_ms",
            LogField::Num(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)),
        ),
    ];
    if let Some(device) = &device {
        fields.push(("device", LogField::Text(device)));
    }
    if let Some(stream) = &stream {
        fields.push(("stream", LogField::Text(stream)));
    }
    for name in ["pan", "tilt", "zoom"] {
        // A relative move is -1.0..=1.0; the record carries hundredths.
        if let Some(scaled) = object
            .and_then(|object| object.get(name))
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite() && value.abs() <= 1.0)
            .map(|value| (value * 100.0).round() as i64)
        {
            fields.push((name, LogField::Signed(scaled)));
        }
    }
    if let Some(on) = object
        .and_then(|object| object.get("on"))
        .and_then(Value::as_bool)
    {
        fields.push(("on", LogField::Bool(on)));
    }
    match outcome {
        Ok(data) => {
            fields.push(("result", LogField::Text("ok")));
            if let Some(count) = data
                .get("devices")
                .and_then(Value::as_array)
                .map(|devices| devices.len())
            {
                fields.push(("count", LogField::Num(count as u64)));
            }
            if let Some(state) = data.get("state").and_then(Value::as_str) {
                fields.push(("state", LogField::Text(state)));
            }
            if let Some(bytes) = data.get("bytes").and_then(Value::as_u64) {
                fields.push(("bytes", LogField::Num(bytes)));
            }
        }
        Err(_) => {
            fields.extend([
                ("result", LogField::Text("error")),
                ("code", LogField::Text(code.as_deref().unwrap_or("unknown"))),
            ]);
        }
    }
    crate::services::session_diagnostics::format_event("ipc", "op", &fields)
}

#[cfg(test)]
mod outcome_tests {
    use super::*;

    #[test]
    fn an_operation_record_names_the_command_and_never_the_id() {
        // C21: success carries the fingerprinted target and the result counts.
        let line = outcome_line(
            "ptz_move",
            &json!({"streamId": "cam_device-secret", "pan": 0.5, "tilt": -1.0, "zoom": 0.0}),
            &Ok(json!({"moved": true})),
            std::time::Duration::from_millis(42),
        );
        for expected in [
            "source=ipc event=op",
            "op=ptz_move",
            "elapsed_ms=42",
            "result=ok",
            "pan=50",
            "tilt=-100",
            "zoom=0",
        ] {
            assert!(line.contains(expected), "{expected} missing from {line}");
        }
        assert!(line.contains(&format!("stream={}", fingerprint("cam_device-secret"))), "{line}");
        assert!(!line.contains("device-secret"), "{line}");

        let listed = outcome_line(
            "device_list",
            &json!({"refresh": true}),
            &Ok(json!({"devices": [{"id": "a"}, {"id": "b"}, {"id": "c"}], "source": "live"})),
            std::time::Duration::from_millis(9),
        );
        assert!(listed.contains("count=3"), "{listed}");
        assert!(!listed.contains("source=live"), "response text is not copied: {listed}");
    }

    #[test]
    fn a_refused_operation_record_carries_the_typed_code_only() {
        let line = outcome_line(
            "camera_power_set",
            &json!({"deviceId": "device-secret", "on": true}),
            &Err(IpcError::invalid("deviceId", "busy")),
            std::time::Duration::from_millis(3),
        );
        for expected in [
            "op=camera_power_set",
            "on=true",
            "result=error",
            "code=invalid_argument:busy",
        ] {
            assert!(line.contains(expected), "{expected} missing from {line}");
        }
        assert!(!line.contains("device-secret"), "{line}");
        // Unknown commands and unlogged commands produce no record at all.
        assert!(!LOGGED_COMMANDS.contains(&"issue_capability"));
        assert!(!LOGGED_COMMANDS.contains(&"account_qr_poll"));
        assert!(!LOGGED_COMMANDS.contains(&"sd_seek"));
        assert!(LOGGED_COMMANDS.iter().all(|command| REGISTERED_COMMANDS.contains(command)));
    }
}
fn serialized<T: Serialize>(result: IpcResult<T>) -> IpcResult<Value> {
    let value = result?;
    serde_json::to_value(value).map_err(|_| IpcError::Internal {
        reason: "serialize_response".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{MockEngine, MockEngineScenario};
    use crate::ipc::types::{GridSize, OriginAllocation};
    use crate::services::device::UnavailableDeviceService;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    fn state() -> AppState {
        AppState::in_memory(
            AppOrigin {
                origin: "http://127.0.0.1:53100".to_string(),
                scheme: "http".to_string(),
                host: "127.0.0.1".to_string(),
                port: 53100,
                allocation: OriginAllocation::Ephemeral,
            },
            Arc::new(UnavailableDeviceService),
            Arc::new(MockEngine::new(MockEngineScenario::Ready)),
            Arc::new(crate::player::MockPlayer),
        )
    }

    #[derive(Default)]
    struct FakeWindowControl {
        fullscreen: Mutex<bool>,
        pick_result: Mutex<Option<Result<PathBuf, IpcError>>>,
        picked: Mutex<Vec<PickKind>>,
    }

    impl FakeWindowControl {
        fn accepting(path: &str) -> Self {
            let control = Self::default();
            *control.pick_result.lock().unwrap() = Some(Ok(PathBuf::from(path)));
            control
        }

        fn cancelling() -> Self {
            let control = Self::default();
            *control.pick_result.lock().unwrap() = Some(Err(IpcError::Cancelled {
                kind: PickKind::Snapshot,
            }));
            control
        }
    }

    impl WindowControl for FakeWindowControl {
        fn set_fullscreen(&self, enabled: bool) -> IpcResult<WindowState> {
            *self.fullscreen.lock().unwrap() = enabled;
            Ok(WindowState {
                fullscreen: enabled,
            })
        }

        fn pick_directory(&self, kind: PickKind) -> IpcResult<PathBuf> {
            self.picked.lock().unwrap().push(kind);
            self.pick_result
                .lock()
                .unwrap()
                .take()
                .unwrap_or(Err(IpcError::Cancelled { kind }))
        }
    }

    /// C24: a fixed SD seam so the read-only command's envelope can be asserted without an
    /// engine or a registered stream.
    #[derive(Default)]
    struct FixedSd;

    impl crate::sd::SdControl for FixedSd {
        fn timeline(&self, _stream_id: &str) -> IpcResult<SdTimeline> {
            Err(IpcError::invalid("sd", "unexpected"))
        }

        fn seek(&self, _stream_id: &str, _timestamp_ms: u64, _speed: u8) -> IpcResult<SdPlayback> {
            Err(IpcError::invalid("sd", "unexpected"))
        }

        fn live(&self, _stream_id: &str) -> IpcResult<SdLive> {
            Err(IpcError::invalid("sd", "unexpected"))
        }

        fn status(&self, stream_id: &str) -> IpcResult<SdPlaybackStatusDto> {
            Ok(SdPlaybackStatusDto {
                stream_id: stream_id.to_string(),
                active: true,
                playback: true,
                seeking: false,
                speed: 1,
                position_offset_ms: Some(12_000),
            })
        }
    }

    fn envelope_of(command: &str, payload: Value) -> Value {
        let state = state();
        let control = FakeWindowControl::default();
        let raw = dispatch(&state, &control, command, &payload);
        serde_json::from_str(&raw).expect("valid envelope json")
    }

    #[test]
    fn a_refused_sd_command_leaves_a_record_but_an_accepted_one_does_not_duplicate() {
        // C21-R05: a call refused before the SD service (here: no SD integration in this
        // state) is recorded with its typed code; an accepted one writes only the richer
        // `sd` record of the service itself.
        let state = state();
        let control = FakeWindowControl::default();
        let refused = dispatch(&state, &control, "sd_seek", &json!({"streamId": "cam-sd", "timestampMs": 1, "speed": 1}));
        let envelope: Value = serde_json::from_str(&refused).unwrap();
        assert_eq!(envelope["ok"], false, "{envelope}");
        assert!(command_is_logged("sd_seek", &Err(IpcError::invalid("sd", "sd_unavailable"))));
        assert!(!command_is_logged("sd_seek", &Ok(json!({}))));
        assert!(command_is_logged("device_list", &Ok(json!({}))), "always-logged commands stay logged on success");
    }

    #[test]
    fn sd_playback_status_has_a_closed_payload_and_one_camel_case_result() {
        // C24: read-only SD status on the same control API/envelope as the other SD commands.
        let state = state().with_sd(Arc::new(FixedSd));
        let control = FakeWindowControl::default();
        let envelope: Value = serde_json::from_str(&dispatch(
            &state,
            &control,
            "sd_playback_status",
            &json!({"streamId": "cam-sd"}),
        ))
        .expect("valid envelope json");
        assert_eq!(envelope["ok"], true, "{envelope}");
        assert_eq!(
            envelope["data"],
            json!({
                "streamId": "cam-sd",
                "active": true,
                "playback": true,
                "seeking": false,
                "speed": 1,
                "positionOffsetMs": 12_000u64
            })
        );
        assert!(envelope.get("error").is_none());
        // The payload is closed: an extra field (for example an absolute timestamp) is refused
        // before the SD service sees it.
        let unknown: Value = serde_json::from_str(&dispatch(
            &state,
            &control,
            "sd_playback_status",
            &json!({"streamId": "cam-sd", "timestamp": 1_700_000_000u64}),
        ))
        .expect("valid envelope json");
        assert_eq!(
            unknown["error"],
            json!({
                "code": "invalid_argument",
                "detail": {"field": "payload", "reason": "unknown_field"}
            })
        );
        let missing: Value = serde_json::from_str(&dispatch(
            &state,
            &control,
            "sd_playback_status",
            &json!({}),
        ))
        .expect("valid envelope json");
        assert_eq!(
            missing["error"]["detail"],
            json!({"field": "streamId", "reason": "missing"})
        );
    }

    #[test]
    fn registered_commands_match_the_shared_list() {
        assert_eq!(REGISTERED_COMMANDS, types::COMMANDS);
    }

    #[test]
    fn envelope_has_exactly_ok_and_data_for_success() {
        let envelope = envelope_of("app_origin", json!({}));
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["data"]["port"], 53100);
        assert!(envelope.get("error").is_none());
    }

    #[test]
    fn envelope_has_exactly_ok_and_error_for_failure() {
        let envelope = envelope_of("device_list", json!({"refresh": true}));
        assert_eq!(envelope["ok"], false);
        assert_eq!(
            envelope["error"],
            json!({
                "code": "unavailable",
                "detail": {"component": "device_service", "reason": "not_integrated"}
            })
        );
        assert!(envelope.get("data").is_none());
    }

    #[test]
    fn unknown_command_is_a_typed_error() {
        let envelope = envelope_of("run_shell", json!({}));
        assert_eq!(envelope["ok"], false);
        assert_eq!(
            envelope["error"],
            json!({"code": "invalid_argument", "detail": {"field": "command", "reason": "unknown"}})
        );
    }

    #[test]
    fn malformed_arguments_are_typed_errors() {
        let envelope = envelope_of("device_list", json!({"refresh": "yes"}));
        assert_eq!(envelope["ok"], false);
        assert_eq!(envelope["error"]["code"], "invalid_argument");

        let envelope = envelope_of("layout_get", json!([1, 2]));
        assert_eq!(envelope["ok"], false);
        assert_eq!(envelope["error"]["detail"]["reason"], "expected_empty");
    }

    #[test]
    fn camera_control_commands_reject_disallowed_input() {
        // Camera controls (#36): the legacy ptz_move shape stays, but only one finite
        // single axis (or all zero = stop) is a direction. These are refused before any
        // device/engine call, with the same typed errors the renderer localizes.
        let state = state();
        let control = FakeWindowControl::default();
        let case = |payload: serde_json::Value, field: &str, reason: &str| {
            let envelope: Value =
                serde_json::from_str(&dispatch(&state, &control, "ptz_move", &payload)).unwrap();
            assert_eq!(envelope["ok"], false, "{payload}");
            assert_eq!(envelope["error"]["code"], "invalid_argument", "{payload}");
            assert_eq!(
                envelope["error"]["detail"],
                json!({ "field": field, "reason": reason }),
                "{payload}"
            );
        };
        case(
            json!({"streamId": "opaque", "pan": "left", "tilt": 0.0, "zoom": 0.0}),
            "pan",
            "expected_number",
        );
        case(
            json!({"streamId": "opaque", "pan": 2.0, "tilt": 0.0, "zoom": 0.0}),
            "pan",
            "out_of_range",
        );
        case(
            json!({"streamId": "opaque", "pan": 0.0, "tilt": 0.0, "zoom": 0.1}),
            "zoom",
            "unsupported_control",
        );
        case(
            json!({"streamId": "opaque", "pan": 1.0, "tilt": -1.0, "zoom": 0.0}),
            "pan",
            "single_axis_required",
        );

        // Power: a strict boolean, a closed payload and a required opaque target.
        for (payload, field, reason) in [
            (
                json!({"deviceId": "opaque", "on": "true"}),
                "on",
                "invalid_type",
            ),
            (json!({"deviceId": "opaque", "on": 1}), "on", "invalid_type"),
            (json!({"deviceId": "opaque"}), "on", "missing"),
            (
                json!({"deviceId": "opaque", "on": true, "extra": 1}),
                "payload",
                "unknown_field",
            ),
        ] {
            let envelope: Value =
                serde_json::from_str(&dispatch(&state, &control, "camera_power_set", &payload))
                    .unwrap();
            assert_eq!(envelope["ok"], false, "{payload}");
            assert_eq!(envelope["error"]["code"], "invalid_argument", "{payload}");
            assert_eq!(
                envelope["error"]["detail"],
                json!({ "field": field, "reason": reason }),
                "{payload}"
            );
        }
    }

    #[test]
    fn layout_roundtrip_through_dispatch() {
        let state = state();
        let control = FakeWindowControl::default();
        let mut layout = crate::state::default_layout();
        layout.grid = GridSize::Nine;
        layout.slots = vec![None; 9];
        layout.slots[2] = Some("demo-cam-01".into());
        let raw = dispatch(&state, &control, "layout_set", &json!({"layout": layout}));
        let envelope: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["data"]["slots"][2], "demo-cam-01");
        let raw = dispatch(&state, &control, "layout_get", &json!({}));
        let envelope: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(envelope["data"]["grid"], "nine");
    }

    #[test]
    fn fullscreen_goes_through_the_window_control_seam() {
        let state = state();
        let control = FakeWindowControl::default();
        let raw = dispatch(
            &state,
            &control,
            "window_set_fullscreen",
            &json!({"enabled": true}),
        );
        let envelope: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(envelope["data"]["fullscreen"], true);
        assert!(*control.fullscreen.lock().unwrap());
        let raw = dispatch(
            &state,
            &control,
            "window_set_fullscreen",
            &json!({"enabled": "yes"}),
        );
        let envelope: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(envelope["ok"], false);
    }

    #[test]
    fn picker_registers_the_directory_for_settings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let selected = dir.path().join("snapshots");
        std::fs::create_dir_all(&selected).expect("mkdir");
        let state = state();
        let control = FakeWindowControl::accepting(&selected.to_string_lossy());
        let raw = dispatch(
            &state,
            &control,
            "snapshot_dir_pick",
            &json!({"kind": "snapshot"}),
        );
        let envelope: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["data"]["kind"], "snapshot");
        assert_eq!(state.picked_dir_count(), 1);

        let mut settings = state.settings_get().unwrap();
        settings.snapshot_dir = Some(envelope["data"]["path"].as_str().unwrap().to_string());
        let raw = dispatch(
            &state,
            &control,
            "settings_set",
            &json!({"settings": settings}),
        );
        let envelope: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(envelope["ok"], true);
    }

    #[test]
    fn picker_cancel_is_a_typed_error() {
        let state = state();
        let control = FakeWindowControl::cancelling();
        let raw = dispatch(
            &state,
            &control,
            "snapshot_dir_pick",
            &json!({"kind": "snapshot"}),
        );
        let envelope: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            envelope["error"],
            json!({"code": "cancelled", "detail": {"kind": "snapshot"}})
        );
        assert_eq!(state.picked_dir_count(), 0);
    }

    #[test]
    fn no_arg_commands_return_settings_and_about() {
        let envelope = envelope_of("settings_get", json!({}));
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["data"]["locale"], "zh_cn");
        assert_eq!(envelope["data"]["defaultMuted"], true);
        assert_eq!(envelope["data"]["zoomPercent"], 100);

        let envelope = envelope_of("about_info", json!({}));
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["data"]["appName"], "CamDeck Fork");
        assert_eq!(envelope["data"]["features"]["gridSixteenForkOnly"], true);

        let envelope = envelope_of("shutdown", json!({}));
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["data"]["accepted"], true);
        // Idempotent second call.
        let envelope = envelope_of("shutdown", json!({}));
        assert_eq!(envelope["data"]["accepted"], true);
    }

    #[test]
    fn capability_and_stats_commands_are_typed() {
        let state = state();
        let control = FakeWindowControl::default();

        let envelope: Value = serde_json::from_str(&dispatch(
            &state,
            &control,
            "issue_capability",
            &json!({"streamId": "demo-cam-01", "scope": "playback"}),
        ))
        .unwrap();
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["data"]["scope"], "playback");
        let token = envelope["data"]["token"].as_str().unwrap();
        assert!(
            token.starts_with("mock-capability-playback-"),
            "synthetic token"
        );

        let bad_scope: Value = serde_json::from_str(&dispatch(
            &state,
            &control,
            "issue_capability",
            &json!({"streamId": "demo-cam-01", "scope": "admin"}),
        ))
        .unwrap();
        assert_eq!(bad_scope["ok"], false);
        assert_eq!(bad_scope["error"]["code"], "invalid_argument");

        let bad_id: Value = serde_json::from_str(&dispatch(
            &state,
            &control,
            "issue_capability",
            &json!({"streamId": "../etc/passwd", "scope": "audio"}),
        ))
        .unwrap();
        assert_eq!(bad_id["ok"], false);

        let stats = json!({
            "tile": 0,
            "phase": "ready",
            "errorCode": null,
            "readerReopens": 0,
            "stalled": false,
            "stallSeconds": null,
            "transport": "mse",
            "firstFrameMs": 420,
            "presentedFrames": 300,
            "decodedFrames": 305,
            "droppedFrames": 2,
            "width": 1920,
            "height": 1080,
            "videoWidth": 1920,
            "videoHeight": 1080,
            "audioState": "muted",
            "audioEnergy": 0.0,
            "capabilityExpiresAtMs": null,
            "fallbackCount": 0,
            "replacements": 1,
            "replacementSeq": 2,
            "replacementResult": "swapped",
            "replacementReason": null
        });
        let accepted: Value = serde_json::from_str(&dispatch(
            &state,
            &control,
            "report_player_stats",
            &json!({"stats": stats}),
        ))
        .unwrap();
        assert_eq!(accepted["data"]["accepted"], true);

        // C21: an outcome outside the closed vocabulary or a reason that is not a code is
        // refused at the boundary, like any other out-of-range statistics field.
        for (field, value) in [
            ("replacementResult", json!("enlarged")),
            ("replacementReason", json!("No Frame")),
        ] {
            let mut closed = stats.clone();
            closed[field] = value;
            let rejected: Value = serde_json::from_str(&dispatch(
                &state,
                &control,
                "report_player_stats",
                &json!({"stats": closed}),
            ))
            .unwrap();
            assert_eq!(rejected["ok"], false, "{closed}");
            assert_eq!(rejected["error"]["code"], "invalid_argument", "{closed}");
        }

        let mut invalid_stats = stats.clone();
        invalid_stats["fallbackCount"] = json!(2);
        let rejected: Value = serde_json::from_str(&dispatch(
            &state,
            &control,
            "report_player_stats",
            &json!({"stats": invalid_stats}),
        ))
        .unwrap();
        assert_eq!(rejected["error"]["code"], "invalid_argument");

        // C17: the read side of the telemetry. MockPlayer keeps no samples, so the command
        // reports the honest empty list plus the (uninstalled) log file name; the shape is
        // still validated end to end through the envelope.
        let diagnostics: Value = serde_json::from_str(&dispatch(
            &state,
            &control,
            "player_diagnostics",
            &Value::Null,
        ))
        .unwrap();
        assert_eq!(diagnostics["ok"], true);
        assert_eq!(
            diagnostics["data"]["logFile"],
            crate::services::session_diagnostics::file_name()
        );
        assert_eq!(
            diagnostics["data"]["stats"].as_array().map(Vec::len),
            Some(0)
        );
        // The tail depends on whether another test installed the process-wide sink; the
        // shape is what this test owns.
        assert!(diagnostics["data"]["lines"].is_array());

        let extra: Value = serde_json::from_str(&dispatch(
            &state,
            &control,
            "player_diagnostics",
            &json!({"tile": 0}),
        ))
        .unwrap();
        assert_eq!(extra["ok"], false);
        assert_eq!(extra["error"]["detail"]["reason"], "expected_empty");
    }

    #[test]
    fn commands_reject_unknown_top_level_fields() {
        let state = state();
        let control = FakeWindowControl::default();
        let layout = serde_json::to_value(state.layout_get().expect("layout")).expect("json");
        let settings = serde_json::to_value(state.settings_get().expect("settings")).expect("json");
        let stats = json!({
            "tile": 0,
            "phase": "ready",
            "errorCode": null,
            "readerReopens": 0,
            "stalled": false,
            "stallSeconds": null,
            "transport": "mse",
            "firstFrameMs": 420,
            "presentedFrames": 300,
            "decodedFrames": 305,
            "droppedFrames": 2,
            "width": 1920,
            "height": 1080,
            "videoWidth": 1920,
            "videoHeight": 1080,
            "audioState": "muted",
            "audioEnergy": 0.0,
            "capabilityExpiresAtMs": null,
            "fallbackCount": 0
        });
        let cases = [
            ("device_list", json!({"refresh": true, "extra": true})),
            (
                "device_reconnect",
                json!({"deviceId": "demo-cam-01", "extra": true}),
            ),
            (
                "account_switch",
                json!({"accountId": "demo-account-01", "extra": true}),
            ),
            (
                "account_qr_poll",
                json!({"sessionId": "abc123", "extra": true}),
            ),
            ("layout_set", json!({"layout": layout, "extra": true})),
            ("settings_set", json!({"settings": settings, "extra": true})),
            (
                "snapshot_dir_pick",
                json!({"kind": "snapshot", "extra": true}),
            ),
            (
                "window_set_fullscreen",
                json!({"enabled": true, "extra": true}),
            ),
            (
                "issue_capability",
                json!({"streamId": "demo-cam-01", "scope": "playback", "extra": true}),
            ),
            (
                "report_player_stats",
                json!({"stats": stats, "extra": true}),
            ),
        ];
        for (command, payload) in cases {
            let envelope: Value =
                serde_json::from_str(&dispatch(&state, &control, command, &payload)).unwrap();
            assert_eq!(envelope["ok"], false, "{command} must reject extra fields");
            assert_eq!(envelope["error"]["code"], "invalid_argument", "{command}");
            assert_eq!(envelope["error"]["detail"]["field"], "payload", "{command}");
            assert_eq!(
                envelope["error"]["detail"]["reason"], "unknown_field",
                "{command}"
            );
        }
    }
}
