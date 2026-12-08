//! Shared desktop-shell state.
//!
//! `AppState` is cloned into Tauri's managed state and into background tasks; it owns the
//! service seams, the persisted settings/layout stores, the picker allowlist and the
//! loopback origin. It deliberately contains no WebView handle: command logic can be
//! tested without a running Tauri app.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::buildinfo;
use crate::engine::{EngineAccountConfig, EngineControl};
use crate::ipc::types::{
    AboutInfo, Account, AccountQrPoll, AccountQrStart, AccountSessionStatus, AppOrigin,
    CapabilityGrant, CapabilityScope, DataSource, Device, DeviceList, DualLensSwitched,
    EngineStatus, EventsPoll, IpcError, IpcResult, Layout, PersistOperation, PickKind, PickedDir,
    PlaybackTransport, PlayerStatsDto, PtzMoved, QrLoginState, RecordingResult, RecordingStarted,
    RecordingStatus, SdLive, SdPlayback, SdTimeline, Settings, ShutdownState, SnapshotTaken,
    StatsAccepted, StreamClosed, StreamOpened, StreamReconnect, validate_layout,
    validate_player_stats, validate_settings_shape,
};
use crate::player::{PlayerBridge, PlayerLifecycle, UnintegratedPlayer};
use crate::recording::{RecordingControl, UnavailableRecording};
use crate::sd::{SdControl, UnavailableSd};
use crate::services::device::DeviceService;
use crate::services::store::JsonStore;

/// Default layout for a fresh profile: an empty 4-grid (upstream's most common start).
pub fn default_layout() -> Layout {
    Layout::default()
}

/// Handle to the desktop shell state.
#[derive(Clone)]
pub struct AppState {
    inner: Arc<AppStateInner>,
}

struct AppStateInner {
    origin: AppOrigin,
    devices: Arc<dyn DeviceService>,
    engine: Arc<dyn EngineControl>,
    players: Arc<dyn PlayerBridge>,
    lifecycle: Arc<dyn PlayerLifecycle>,
    recording: Arc<dyn RecordingControl>,
    sd: Arc<dyn SdControl>,
    settings: JsonStore<Settings>,
    layout: JsonStore<Layout>,
    picked_dirs: Mutex<BTreeSet<PathBuf>>,
}

impl AppState {
    /// Creates the state from its services and persisted stores.
    pub fn new(
        origin: AppOrigin,
        devices: Arc<dyn DeviceService>,
        engine: Arc<dyn EngineControl>,
        players: Arc<dyn PlayerBridge>,
        settings: JsonStore<Settings>,
        layout: JsonStore<Layout>,
    ) -> Self {
        // A directory persisted from an earlier session was chosen through the native
        // picker then; re-allow it at startup so snapshots/settings keep working without a
        // new pick. It is re-validated here (absolute, canonical, existing directory).
        let persisted = settings.get();
        let mut picked = BTreeSet::new();
        for (field, raw) in [
            ("settings.snapshotDir", persisted.snapshot_dir.as_deref()),
            ("settings.recordingDir", persisted.recording_dir.as_deref()),
        ] {
            if let Some(raw) = raw {
                if let Ok(canonical) = canonical_dir(field, raw) {
                    picked.insert(canonical);
                }
            }
        }
        Self {
            inner: Arc::new(AppStateInner {
                origin,
                devices,
                engine,
                players,
                lifecycle: Arc::new(UnintegratedPlayer),
                recording: Arc::new(UnavailableRecording),
                sd: Arc::new(UnavailableSd),
                settings,
                layout,
                picked_dirs: Mutex::new(picked),
            }),
        }
    }

    /// Installs the C08 player lifecycle implementation (real engine wiring).
    pub fn with_lifecycle(mut self, lifecycle: Arc<dyn PlayerLifecycle>) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("state is not shared while it is being configured")
            .lifecycle = lifecycle;
        self
    }

    /// The player lifecycle seam (C08 inventory extension).
    pub fn lifecycle(&self) -> &Arc<dyn PlayerLifecycle> {
        &self.inner.lifecycle
    }

    /// Installs the C09b recording service (real engine wiring).
    pub fn with_recording(mut self, recording: Arc<dyn RecordingControl>) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("state is not shared while it is being configured")
            .recording = recording;
        self
    }

    /// The recording seam (C09b control-API extension).
    pub fn recording(&self) -> &Arc<dyn RecordingControl> {
        &self.inner.recording
    }

    /// Installs the C09b SD playback service (real engine wiring).
    pub fn with_sd(mut self, sd: Arc<dyn SdControl>) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("state is not shared while it is being configured")
            .sd = sd;
        self
    }

    /// The SD playback seam (C09b control-API extension).
    pub fn sd(&self) -> &Arc<dyn SdControl> {
        &self.inner.sd
    }

    /// Creates a fully in-memory state (tests, previews, screenshot harness).
    pub fn in_memory(
        origin: AppOrigin,
        devices: Arc<dyn DeviceService>,
        engine: Arc<dyn EngineControl>,
        players: Arc<dyn PlayerBridge>,
    ) -> Self {
        Self::new(
            origin,
            devices,
            engine,
            players,
            JsonStore::load(None, "settings"),
            JsonStore::load(None, "layout"),
        )
    }

    /// The loopback origin the page is served from. C08 must pass this exact string as the
    /// engine's CORS `api.origin` (ADR-0004 §3.8).
    pub fn origin(&self) -> &AppOrigin {
        &self.inner.origin
    }

    /// Provenance of the device data.
    pub fn data_source(&self) -> DataSource {
        self.inner.devices.source()
    }

    /// Device list command.
    pub fn device_list(&self, refresh: bool) -> IpcResult<DeviceList> {
        let list = self.inner.devices.list(refresh)?;
        if list.source != self.inner.devices.source() {
            return Err(IpcError::Internal {
                reason: "device_source_mismatch".to_string(),
            });
        }
        Ok(list)
    }

    /// Reconnect one device.
    pub fn device_reconnect(&self, device_id: &str) -> IpcResult<Device> {
        crate::ipc::types::validate_id("deviceId", device_id)?;
        self.inner.devices.reconnect(device_id)
    }

    /// Switch account. The old session is revoked: every tile/capability is dropped and a
    /// sticky `session-revoked` event is published on the events_poll channel.
    pub fn account_switch(&self, account_id: &str) -> IpcResult<Account> {
        crate::ipc::types::validate_id("accountId", account_id)?;
        let account = self.inner.devices.switch_account(account_id)?;
        // Recordings own engine consumers: finalize them before the session is revoked.
        self.inner
            .recording
            .stop_all(camdeck_storage::StopReason::Shutdown);
        self.inner
            .lifecycle
            .session_revoked(camdeck_player::events::RevokeReason::AccountSwitched);
        self.sync_account_engine();
        Ok(account)
    }

    /// Sign out. The session is revoked locally (capabilities dropped, tiles closed, sticky
    /// `session-revoked` event); a server-side revocation cannot be proven here.
    pub fn account_logout(&self) -> IpcResult<Account> {
        let account = self.inner.devices.logout()?;
        self.inner
            .recording
            .stop_all(camdeck_storage::StopReason::Shutdown);
        self.inner
            .lifecycle
            .session_revoked(camdeck_player::events::RevokeReason::Logout);
        self.sync_account_engine();
        Ok(account)
    }

    /// Current account login state (C16).
    pub fn account_session_status(&self) -> IpcResult<AccountSessionStatus> {
        self.inner.devices.session_status()
    }

    /// Starts a QR login session (C16).
    pub fn account_qr_start(&self) -> IpcResult<AccountQrStart> {
        self.inner.devices.qr_start()
    }

    /// Performs one QR long-poll step. On `confirmed` the engine is reconfigured with the
    /// account's cameras and restarted (bounded) so the next tile can play.
    pub fn account_qr_poll(&self, session_id: &str) -> IpcResult<AccountQrPoll> {
        crate::ipc::types::validate_id("sessionId", session_id)?;
        let poll = self.inner.devices.qr_poll(session_id)?;
        if poll.state == QrLoginState::Confirmed {
            self.sync_account_engine();
        }
        Ok(poll)
    }

    /// Fetches the pending QR PNG bytes for the same-origin asset route (C16).
    pub fn qr_png(&self, session_id: &str) -> IpcResult<Vec<u8>> {
        crate::ipc::types::validate_id("sessionId", session_id)?;
        self.inner.devices.qr_png(session_id)
    }

    /// Startup reconcile: applies the restored account plan to the engine and starts it.
    ///
    /// Called once at startup, before the window exists; later logins/logouts call the same
    /// path from [`AppState::account_qr_poll`] / [`AppState::account_logout`].
    pub fn reconcile_account_with_engine(&self) {
        self.sync_account_engine();
    }

    /// Applies the account's engine plan and restarts the engine with it.
    ///
    /// Engine-control failures are **not** login failures: a build without an engine (or
    /// with a failed engine start) must still let the owner sign in and see the device
    /// list. Invalid stream registrations are a programming error and are returned.
    fn sync_account_engine(&self) {
        let plan = match self.inner.devices.engine_plan() {
            Ok(plan) => plan,
            Err(error) => {
                eprintln!("camdeck-desktop: engine plan unavailable: {error:?}");
                return;
            }
        };
        let (account, streams, ids) = match plan {
            None => (None, Vec::new(), Vec::new()),
            Some(plan) => {
                let mut registrations = Vec::new();
                for stream in plan.streams {
                    // The real account plan uses `xiaomi://` sources; the mock/loopback
                    // scenarios register local RTSP sources. Both go through the engine
                    // crate's validated constructors.
                    let registration = if stream.source.starts_with("xiaomi://") {
                        camdeck_engine::StreamRegistration::xiaomi(stream.stream_id, stream.source)
                    } else {
                        camdeck_engine::StreamRegistration::new(stream.stream_id, stream.source)
                    };
                    match registration {
                        Ok(registration) => registrations.push(registration),
                        Err(error) => {
                            eprintln!(
                                "camdeck-desktop: refusing engine stream registration: {error:?}"
                            );
                        }
                    }
                }
                let ids = registrations
                    .iter()
                    .map(|registration| registration.stream_id().to_string())
                    .collect();
                (
                    Some(EngineAccountConfig {
                        user_id: plan.user_id,
                        pass_token: plan.pass_token,
                    }),
                    registrations,
                    ids,
                )
            }
        };
        if let Err(error) = self.inner.engine.configure_account(account, streams) {
            eprintln!("camdeck-desktop: engine account configuration failed: {error:?}");
            return;
        }
        if let Err(error) = self.inner.lifecycle.set_streams(ids) {
            eprintln!("camdeck-desktop: player stream registration failed: {error:?}");
        }
        // The in-memory YAML is delivered at spawn, so the engine must be restarted for a
        // login/logout to take effect. Both calls are bounded; a failure keeps the app
        // usable (the engine banner reports it).
        if let Err(error) = self.inner.engine.stop() {
            eprintln!("camdeck-desktop: engine stop after account change: {error:?}");
        }
        match self.inner.engine.start() {
            Ok(status) => self.inner.lifecycle.note_engine_status(&status),
            Err(error) => {
                eprintln!("camdeck-desktop: engine restart after account change failed: {error:?}")
            }
        }
    }

    /// Current layout.
    pub fn layout_get(&self) -> IpcResult<Layout> {
        let layout = self.inner.layout.get();
        validate_layout(&layout)?;
        Ok(layout)
    }

    /// Replace the layout after validation and persist it.
    pub fn layout_set(&self, layout: Layout) -> IpcResult<Layout> {
        validate_layout(&layout)?;
        self.inner
            .layout
            .set(layout.clone(), PersistOperation::SaveLayout)?;
        Ok(layout)
    }

    /// Current settings.
    pub fn settings_get(&self) -> IpcResult<Settings> {
        let settings = self.inner.settings.get();
        validate_settings_shape(&settings)?;
        Ok(settings)
    }

    /// Replace settings after validation and persist them.
    pub fn settings_set(&self, settings: Settings) -> IpcResult<Settings> {
        self.validate_settings(&settings)?;
        self.inner
            .settings
            .set(settings.clone(), PersistOperation::SaveSettings)?;
        Ok(settings)
    }

    /// Full settings validation: shape plus the picker allowlist and filesystem checks.
    pub fn validate_settings(&self, settings: &Settings) -> IpcResult<()> {
        validate_settings_shape(settings)?;
        let current = self.inner.settings.get();
        self.validate_dir(
            "settings.snapshotDir",
            PickKind::Snapshot,
            settings.snapshot_dir.as_deref(),
            current.snapshot_dir.as_deref(),
        )?;
        self.validate_dir(
            "settings.recordingDir",
            PickKind::Recording,
            settings.recording_dir.as_deref(),
            current.recording_dir.as_deref(),
        )?;
        Ok(())
    }

    fn validate_dir(
        &self,
        field: &str,
        kind: PickKind,
        candidate: Option<&str>,
        current: Option<&str>,
    ) -> IpcResult<()> {
        let Some(raw) = candidate else {
            return Ok(());
        };
        let canonical = canonical_dir(field, raw)?;
        if current
            .and_then(|value| canonical_dir(field, value).ok())
            .as_ref()
            == Some(&canonical)
        {
            return Ok(());
        }
        let picked = self
            .inner
            .picked_dirs
            .lock()
            .expect("picker allowlist lock")
            .contains(&canonical);
        if picked {
            Ok(())
        } else {
            Err(IpcError::NotPicked { kind })
        }
    }

    /// Records a directory returned by the native picker and returns the canonical form.
    pub fn record_picked_dir(&self, kind: PickKind, raw: &Path) -> IpcResult<PickedDir> {
        let raw_str = raw.to_string_lossy();
        let canonical = canonical_dir("pickedDir", &raw_str)?;
        self.inner
            .picked_dirs
            .lock()
            .expect("picker allowlist lock")
            .insert(canonical.clone());
        Ok(PickedDir {
            path: canonical.to_string_lossy().into_owned(),
            kind,
        })
    }

    /// Engine status command. A malformed status from an implementation is an internal
    /// error, never a crash and never raw text.
    pub fn engine_status(&self) -> IpcResult<EngineStatus> {
        let status = self.inner.engine.status();
        crate::ipc::types::validate_engine_status(&status)?;
        Ok(status)
    }

    /// About payload.
    pub fn about(&self) -> AboutInfo {
        buildinfo::about_info(self.data_source())
    }

    /// Releases the engine and child processes. Idempotent; C08 replaces the placeholder.
    pub fn shutdown(&self) -> IpcResult<()> {
        // App exit path: finalize every recording (the sidecar records pp_exit) and
        // release player consumers before the engine process is torn down.
        self.inner
            .recording
            .stop_all(camdeck_storage::StopReason::AppExit);
        self.inner.lifecycle.on_shutdown();
        self.inner.engine.shutdown()
    }

    /// Control-API `shutdown`: releases engine/player resources and acknowledges. The
    /// process exits on the window-close path (C08 may use this to flush before exit).
    pub fn shutdown_state(&self) -> IpcResult<ShutdownState> {
        self.shutdown()?;
        Ok(ShutdownState { accepted: true })
    }

    /// Mints a one-stream capability through the player bridge (C08 implements minting).
    pub fn issue_capability(
        &self,
        stream_id: &str,
        scope: CapabilityScope,
    ) -> IpcResult<CapabilityGrant> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        self.inner.players.issue_capability(stream_id, scope)
    }

    /// Accepts one bounded playback statistics sample (local only; no telemetry).
    pub fn report_player_stats(&self, stats: &PlayerStatsDto) -> IpcResult<StatsAccepted> {
        validate_player_stats(stats)?;
        self.inner.players.report_stats(stats)
    }

    /// Starts the engine supervisor (C08). Idempotent.
    pub fn engine_start(&self) -> IpcResult<EngineStatus> {
        let status = self.inner.engine.start()?;
        crate::ipc::types::validate_engine_status(&status)?;
        self.inner.lifecycle.note_engine_status(&status);
        Ok(status)
    }

    /// Stops the engine supervisor and every child process.
    pub fn engine_stop(&self) -> IpcResult<EngineStatus> {
        self.inner
            .recording
            .stop_all(camdeck_storage::StopReason::AppExit);
        self.inner.lifecycle.on_shutdown();
        let status = self.inner.engine.stop()?;
        crate::ipc::types::validate_engine_status(&status)?;
        Ok(status)
    }

    /// Registers the stream ids the core owns (called once at startup).
    pub fn set_registered_streams(&self, streams: Vec<String>) -> IpcResult<()> {
        self.inner.lifecycle.set_streams(streams)
    }

    /// Opens one tile session; the token must already have been minted through
    /// `issue_capability` (the single per-stream token source).
    pub fn stream_open(
        &self,
        stream_id: &str,
        tile: u32,
        transport: PlaybackTransport,
        muted: bool,
    ) -> IpcResult<StreamOpened> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        self.inner
            .lifecycle
            .stream_open(stream_id, tile, transport, muted)
    }

    /// Closes one tile session (idempotent) and finalizes a recording owned by that tile.
    pub fn stream_close(&self, tile: u32) -> IpcResult<StreamClosed> {
        let stream_id = self.inner.lifecycle.stream_id_for_tile(tile);
        let closed = self.inner.lifecycle.stream_close(tile)?;
        if let Some(stream_id) = stream_id {
            // A closed tile must never leave an engine recording consumer behind. The
            // storage writer finalizes the file with the `tile_closed` sidecar reason.
            let _ = self
                .inner
                .recording
                .stop_for_stream(&stream_id, camdeck_storage::StopReason::TileClosed);
        }
        Ok(closed)
    }

    /// Bounded reconnect plan for one tile.
    pub fn stream_reconnect(&self, tile: u32) -> IpcResult<StreamReconnect> {
        self.inner.lifecycle.stream_reconnect(tile)
    }

    /// Takes one JPEG snapshot through the engine with a snapshot capability.
    ///
    /// The directory must be the current settings value and must have been returned by the
    /// native picker in this session (or be unchanged from an earlier persisted value).
    pub fn snapshot_take(&self, stream_id: &str) -> IpcResult<SnapshotTaken> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        let settings = self.inner.settings.get();
        let Some(raw) = settings.snapshot_dir.as_deref() else {
            return Err(IpcError::NotPicked {
                kind: PickKind::Snapshot,
            });
        };
        let canonical = canonical_dir("settings.snapshotDir", raw)?;
        let picked = self
            .inner
            .picked_dirs
            .lock()
            .expect("picker allowlist lock")
            .contains(&canonical);
        if !picked {
            return Err(IpcError::NotPicked {
                kind: PickKind::Snapshot,
            });
        }
        self.inner.lifecycle.snapshot_take(stream_id, &canonical)
    }

    /// Starts a local recording into the picked recording directory (C09b).
    ///
    /// The path authority matches `snapshot_take`: only the current settings value that the
    /// native picker returned (or that was restored from an earlier picked value) is used.
    pub fn recording_start(&self, stream_id: &str) -> IpcResult<RecordingStarted> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        let settings = self.inner.settings.get();
        let Some(raw) = settings.recording_dir.as_deref() else {
            return Err(IpcError::NotPicked {
                kind: PickKind::Recording,
            });
        };
        let canonical = canonical_dir("settings.recordingDir", raw)?;
        let picked = self
            .inner
            .picked_dirs
            .lock()
            .expect("picker allowlist lock")
            .contains(&canonical);
        if !picked {
            return Err(IpcError::NotPicked {
                kind: PickKind::Recording,
            });
        }
        self.inner.recording.start(stream_id, &canonical)
    }

    /// Stops one recording and returns the finalized result (C09b).
    pub fn recording_stop(&self, stream_id: &str) -> IpcResult<RecordingResult> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        self.inner.recording.stop(stream_id)
    }

    /// Current recording budget/ledger snapshot (C09b).
    pub fn recording_status(&self) -> IpcResult<RecordingStatus> {
        Ok(self.inner.recording.status())
    }

    /// SD recorded-run timeline for one stream (C09b). Never takes a URL or device id.
    pub fn sd_timeline(&self, stream_id: &str) -> IpcResult<SdTimeline> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        self.inner.sd.timeline(stream_id)
    }

    /// Seeks SD playback to a recorded position at a supported speed (C09b).
    pub fn sd_seek(&self, stream_id: &str, timestamp_ms: u64, speed: u8) -> IpcResult<SdPlayback> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        self.inner.sd.seek(stream_id, timestamp_ms, speed)
    }

    /// Leaves SD playback and returns to live (C09b).
    pub fn sd_live(&self, stream_id: &str) -> IpcResult<SdLive> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        self.inner.sd.live(stream_id)
    }

    /// PTZ pass-through to the core-owned cloud seam (never a renderer URL).
    pub fn ptz_move(&self, stream_id: &str, pan: f64, tilt: f64, zoom: f64) -> IpcResult<PtzMoved> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        self.inner.lifecycle.ptz_move(stream_id, pan, tilt, zoom)
    }

    /// Dual-lens channel selection.
    pub fn dual_lens_switch(&self, stream_id: &str, lens: u8) -> IpcResult<DualLensSwitched> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        self.inner.lifecycle.dual_lens_switch(stream_id, lens)
    }

    /// Polls the frozen core→renderer event channel.
    pub fn events_poll(&self, after_seq: u64) -> IpcResult<EventsPoll> {
        self.inner.lifecycle.events_poll(after_seq)
    }

    /// Observes the engine status for the monitor thread (emits directives).
    pub fn note_engine_status(&self, status: &EngineStatus) {
        self.inner.lifecycle.note_engine_status(status);
    }

    /// The player lifecycle seam.
    pub fn player_lifecycle(&self) -> &Arc<dyn PlayerLifecycle> {
        &self.inner.lifecycle
    }

    /// Test/preview helper: number of directories in the picker allowlist.
    pub fn picked_dir_count(&self) -> usize {
        self.inner
            .picked_dirs
            .lock()
            .expect("picker allowlist lock")
            .len()
    }
}

fn canonical_dir(field: &str, raw: &str) -> IpcResult<PathBuf> {
    crate::ipc::types::validate_path_shape(field, raw)?;
    let canonical = Path::new(raw)
        .canonicalize()
        .map_err(|_| IpcError::invalid(field, "not_found"))?;
    if !canonical.is_dir() {
        return Err(IpcError::invalid(field, "not_directory"));
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{MockEngine, MockEngineScenario};
    use crate::ipc::types::{
        CameraState, Component, EngineState, GridSize, Locale, OriginAllocation, Theme,
        UnavailableReason,
    };
    use crate::services::device::UnavailableDeviceService;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn origin() -> AppOrigin {
        AppOrigin {
            origin: "http://127.0.0.1:53211".to_string(),
            scheme: "http".to_string(),
            host: "127.0.0.1".to_string(),
            port: 53211,
            allocation: OriginAllocation::Ephemeral,
        }
    }

    fn state(devices: Arc<dyn DeviceService>) -> AppState {
        AppState::in_memory(
            origin(),
            devices,
            Arc::new(MockEngine::new(MockEngineScenario::Ready)),
            Arc::new(crate::player::MockPlayer),
        )
    }

    #[derive(Default)]
    struct StubDevices {
        reconnect_calls: AtomicUsize,
        list_calls: AtomicUsize,
    }

    impl DeviceService for StubDevices {
        fn source(&self) -> DataSource {
            DataSource::Mock
        }

        fn list(&self, _refresh: bool) -> IpcResult<DeviceList> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            Ok(DeviceList {
                devices: Vec::new(),
                account: crate::services::device::demo_account(crate::ipc::types::AuthState::Valid),
                fetched_at_ms: 1,
                source: DataSource::Mock,
            })
        }

        fn reconnect(&self, device_id: &str) -> IpcResult<Device> {
            self.reconnect_calls.fetch_add(1, Ordering::SeqCst);
            crate::ipc::types::validate_id("deviceId", device_id)?;
            Ok(Device {
                id: device_id.to_string(),
                name: "x".into(),
                model: "m".into(),
                state: CameraState::Online,
                capabilities: Default::default(),
                lens_count: 1,
                shared: false,
            })
        }

        fn switch_account(&self, account_id: &str) -> IpcResult<Account> {
            crate::ipc::types::validate_id("accountId", account_id)?;
            Ok(crate::services::device::demo_account(
                crate::ipc::types::AuthState::Valid,
            ))
        }

        fn logout(&self) -> IpcResult<Account> {
            Ok(Account {
                account_id: "signed-out".into(),
                display_name: String::new(),
                region: crate::ipc::types::Region::Cn,
                shared_device_count: 0,
                auth_state: crate::ipc::types::AuthState::SignedOut,
            })
        }
    }

    #[test]
    fn unavailable_device_service_surfaces_typed_error() {
        let state = state(Arc::new(UnavailableDeviceService));
        assert_eq!(
            state.device_list(false).map(|_| ()),
            Err(IpcError::unavailable(
                Component::DeviceService,
                UnavailableReason::NotIntegrated
            ))
        );
        assert_eq!(state.data_source(), DataSource::Live);
    }

    #[test]
    fn layout_roundtrip_and_validation() {
        let state = state(Arc::new(StubDevices::default()));
        let initial = state.layout_get().expect("initial layout");
        assert_eq!(initial.slots.len(), 4);

        let mut layout = default_layout();
        layout.grid = GridSize::Nine;
        layout.slots = vec![None; 9];
        layout.slots[0] = Some("demo-cam-01".into());
        layout.fullscreen_slot = Some(0);
        let saved = state.layout_set(layout.clone()).expect("save layout");
        assert_eq!(saved, layout);
        assert_eq!(state.layout_get().expect("load layout"), layout);

        let mut bad = layout.clone();
        bad.slots.pop();
        assert!(state.layout_set(bad).is_err());
    }

    #[test]
    fn settings_roundtrip_and_defaults() {
        let state = state(Arc::new(StubDevices::default()));
        let initial = state.settings_get().expect("settings");
        assert_eq!(initial.locale, Locale::ZhCn);
        assert_eq!(initial.theme, Theme::Dark);
        assert!(initial.default_muted, "ADR-0004 freezes mute-by-default");
        assert_eq!(initial.zoom_percent, 100);

        let mut settings = initial;
        settings.locale = Locale::EnUs;
        settings.theme = Theme::Light;
        settings.zoom_percent = 120;
        let saved = state.settings_set(settings).expect("save settings");
        assert_eq!(saved.locale, Locale::EnUs);
        assert_eq!(state.settings_get().expect("reload").zoom_percent, 120);
    }

    #[test]
    fn settings_reject_unpicked_directories_but_accept_picked_ones() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = state(Arc::new(StubDevices::default()));
        let selected = dir.path().join("snapshots");
        std::fs::create_dir_all(&selected).expect("mkdir");

        let mut settings = state.settings_get().expect("settings");
        settings.snapshot_dir = Some(selected.to_string_lossy().into_owned());
        assert_eq!(
            state.settings_set(settings.clone()).map(|_| ()),
            Err(IpcError::NotPicked {
                kind: PickKind::Snapshot
            })
        );

        let picked = state
            .record_picked_dir(PickKind::Snapshot, &selected)
            .expect("record picker result");
        assert_eq!(picked.kind, PickKind::Snapshot);
        assert_eq!(state.picked_dir_count(), 1);
        state
            .settings_set(settings)
            .expect("accepted after picking");
    }

    #[test]
    fn settings_reject_missing_directories() {
        let state = state(Arc::new(StubDevices::default()));
        let mut settings = state.settings_get().expect("settings");
        settings.snapshot_dir = Some("C:\\definitely-not-here-c07\\snaps".into());
        assert!(matches!(
            state.settings_set(settings).unwrap_err(),
            IpcError::InvalidArgument { .. }
        ));
    }

    #[test]
    fn engine_status_comes_from_the_lifecycle_seam() {
        let state = state(Arc::new(StubDevices::default()));
        let status = state.engine_status().expect("status");
        assert_eq!(status.state, EngineState::Ready);
        assert_eq!(status.port, Some(crate::engine::MOCK_ENGINE_PORT));
        state.shutdown().expect("shutdown");
        assert_eq!(
            state.engine_status().expect("status after shutdown").state,
            EngineState::Stopped
        );
        state.shutdown().expect("idempotent shutdown");
    }

    #[test]
    fn about_uses_repository_pins_and_data_source() {
        let stub = Arc::new(StubDevices::default());
        let state = state(stub);
        let about = state.about();
        assert_eq!(about.data_source, DataSource::Mock);
        assert_eq!(about.upstream.commit.len(), 40);
        assert!(about.engine.patch_hash_matches_lock);
    }

    #[test]
    fn reconnect_goes_through_id_validation() {
        let stub = Arc::new(StubDevices::default());
        let state = state(stub.clone());
        assert!(state.device_reconnect("demo-cam-03").is_ok());
        assert_eq!(stub.reconnect_calls.load(Ordering::SeqCst), 1);
        assert!(state.device_reconnect("bad id").is_err());
        assert_eq!(stub.reconnect_calls.load(Ordering::SeqCst), 1);
    }
}
