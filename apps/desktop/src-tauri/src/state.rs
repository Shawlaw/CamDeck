//! Shared desktop-shell state.
//!
//! `AppState` is cloned into Tauri's managed state and into background tasks; it owns the
//! service seams, the persisted settings/layout stores, the picker allowlist and the
//! loopback origin. It deliberately contains no WebView handle: command logic can be
//! tested without a running Tauri app.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::buildinfo;
use crate::camera_controls::{self, LocalPtz};
use crate::engine::{EngineAccountConfig, EngineControl};
use crate::ipc::types::{
    validate_layout, validate_player_stats, validate_settings_shape, AboutInfo, Account,
    AccountQrPoll, AccountQrStart, AccountSessionStatus, AppOrigin, CameraControlFailure,
    CameraPowerSet, CapabilityGrant, CapabilityScope, DataSource, Device, DeviceList,
    DualLensSwitched, EngineState, EngineStatus, EventsPoll, IpcError, IpcResult, Layout,
    PersistOperation, PickKind, PickedDir, PlaybackTransport, PlayerDiagnostics, PlayerStatsDto,
    PtzMoved, QrLoginState, RecordingResult, RecordingStarted, RecordingStatus, SdLive, SdPlayback,
    SdTimeline, Settings, ShutdownState, SnapshotTaken, StatsAccepted, StreamClosed, StreamOpened,
    StreamReconnect,
};
use crate::player::{PlayerBridge, PlayerLifecycle, UnintegratedPlayer};
use crate::recording::{RecordingControl, UnavailableRecording};
use crate::sd::{SdControl, UnavailableSd};
use crate::services::device::{DeviceService, QrPollStep};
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
    account_engine_sync: Mutex<()>,
    settings: JsonStore<Settings>,
    layout: JsonStore<Layout>,
    picked_dirs: Mutex<BTreeSet<PathBuf>>,
    // Camera sends hold a shared guard through stop/acknowledgement. Transitions publish a
    // fresh engine registration set before another control can run.
    camera_session: RwLock<CameraSession>,
    // Set for the whole account transition (including the wait for the write guard), so a
    // control submitted while a transition is pending is refused promptly as `busy`
    // instead of queueing behind it (and instead of barging ahead of the writer).
    camera_transition: AtomicBool,
}

#[derive(Default)]
struct CameraSession {
    streams: BTreeSet<String>,
    shutting_down: bool,
}

/// Holds the account-transition write guard for the duration of a transition.
///
/// Dropping it clears the transition flag and releases the write guard. Controls observe
/// the flag before and after taking their read guard, so they either run wholly before the
/// transition or are refused with a typed `busy` — never interleaved with the session swap.
struct CameraTransition<'a> {
    inner: &'a AppStateInner,
    session: RwLockWriteGuard<'a, CameraSession>,
}

impl CameraTransition<'_> {
    fn streams(&mut self) -> &mut BTreeSet<String> {
        &mut self.session.streams
    }
}

impl Drop for CameraTransition<'_> {
    fn drop(&mut self) {
        self.inner.camera_transition.store(false, Ordering::SeqCst);
    }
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
        // new pick. C09B-R02: trust is bound to the *pick-time* canonical path — a
        // persisted directory replaced by a junction/symlink between sessions is refused
        // (a fresh pick is required) instead of silently trusting the new target.
        let persisted = settings.get();
        let mut picked = BTreeSet::new();
        for (field, raw) in [
            ("settings.snapshotDir", persisted.snapshot_dir.as_deref()),
            ("settings.recordingDir", persisted.recording_dir.as_deref()),
        ] {
            if let Some(raw) = raw {
                match trusted_persisted_dir(field, raw) {
                    Some(canonical) => {
                        picked.insert(canonical);
                    }
                    None => eprintln!(
                        "camdeck-desktop: persisted {field} is no longer the picked directory; a fresh pick is required"
                    ),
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
                account_engine_sync: Mutex::new(()),
                settings,
                layout,
                picked_dirs: Mutex::new(picked),
                camera_session: RwLock::default(),
                camera_transition: AtomicBool::new(false),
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
        sd.set_streams(&[]);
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
        let mut transition = self.begin_camera_transition();
        let account = self.inner.devices.switch_account(account_id)?;
        // Recordings own engine consumers: finalize them before the session is revoked.
        self.inner
            .recording
            .stop_all(camdeck_storage::StopReason::Shutdown);
        self.inner
            .lifecycle
            .session_revoked(camdeck_player::events::RevokeReason::AccountSwitched);
        self.sync_account_engine(transition.streams());
        Ok(account)
    }

    /// Sign out. The session is revoked locally (capabilities dropped, tiles closed, sticky
    /// `session-revoked` event); a server-side revocation cannot be proven here.
    pub fn account_logout(&self) -> IpcResult<Account> {
        let mut transition = self.begin_camera_transition();
        transition.streams().clear();
        let account = self.inner.devices.logout()?;
        self.inner
            .recording
            .stop_all(camdeck_storage::StopReason::Shutdown);
        self.inner
            .lifecycle
            .session_revoked(camdeck_player::events::RevokeReason::Logout);
        self.sync_account_engine(transition.streams());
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
    ///
    /// The network poll runs **without** the account-transition lock: a QR long poll can
    /// wait for the owner's phone for many seconds, and camera controls must not be starved
    /// for that whole time. Only the bounded confirmation (install + engine reconcile) is a
    /// transition; a control submitted then is refused with a typed `busy`.
    pub fn account_qr_poll(&self, session_id: &str) -> IpcResult<AccountQrPoll> {
        crate::ipc::types::validate_id("sessionId", session_id)?;
        match self.inner.devices.qr_poll_begin(session_id)? {
            QrPollStep::Poll(poll) => {
                if poll.state == QrLoginState::Confirmed {
                    // A synchronous service (the synthetic mock) installs the login inside
                    // the poll itself; still republish the engine plan before a control can
                    // observe the new account.
                    let mut transition = self.begin_camera_transition();
                    self.sync_account_engine(transition.streams());
                }
                Ok(poll)
            }
            QrPollStep::Confirmed => {
                let mut transition = self.begin_camera_transition();
                let poll = self.inner.devices.qr_poll_finish()?;
                if poll.state == QrLoginState::Confirmed {
                    self.sync_account_engine(transition.streams());
                }
                Ok(poll)
            }
        }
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
        let mut transition = self.begin_camera_transition();
        self.sync_account_engine(transition.streams());
    }

    /// Applies the account's engine plan and restarts the engine with it.
    ///
    /// Engine-control failures are **not** login failures: a build without an engine (or
    /// with a failed engine start) must still let the owner sign in and see the device
    /// list. Invalid stream registrations are a programming error and are returned.
    fn sync_account_engine(&self, camera_streams: &mut BTreeSet<String>) {
        let _sync = self
            .inner
            .account_engine_sync
            .lock()
            .expect("account engine sync");
        camera_streams.clear();
        self.inner.sd.set_streams(&[]);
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
                // C16f: the plan is self-explaining. One names/codes-only line records the
                // cloud total, the camera-model filter count, the streams built, the skipped
                // cameras and why — so the next owner run never silently registers `streams=0`.
                if let Some(diagnostics) = &plan.diagnostics {
                    eprintln!("camdeck-desktop: {}", diagnostics.diagnostic_line());
                }
                let mut registrations = Vec::new();
                let mut refused = 0usize;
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
                            refused = refused.saturating_add(1);
                            eprintln!(
                                "camdeck-desktop: refusing engine stream registration: {error:?}"
                            );
                        }
                    }
                }
                // Defence in depth: the plan already classifies skip reasons, so a refusal
                // here is a bug; make the count visible rather than losing it in a log line.
                eprintln!(
                    "camdeck-desktop: engine streams registered={} refused={}",
                    registrations.len(),
                    refused
                );
                let ids: Vec<_> = registrations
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
        let has_account = account.is_some();
        if let Err(error) = self
            .inner
            .engine
            .configure_account(account, streams.clone())
        {
            eprintln!("camdeck-desktop: engine account configuration failed: {error:?}");
            return;
        }
        if let Err(error) = self.inner.lifecycle.set_streams(ids.clone()) {
            eprintln!("camdeck-desktop: player stream registration failed: {error:?}");
        }
        // The in-memory YAML is delivered at spawn, so the engine must be restarted for a
        // login/logout to take effect. Both calls are bounded; a failure keeps the app
        // usable (the engine banner reports it).
        let stopped = self.inner.engine.stop();
        if let Err(error) = &stopped {
            eprintln!("camdeck-desktop: engine stop after account change: {error:?}");
        }
        match self.inner.engine.start() {
            Ok(status) => {
                // Borrow `stopped`: the SD channel-map update below still needs it.
                if has_account
                    && stopped
                        .as_ref()
                        .is_ok_and(|status| status.state == EngineState::Stopped)
                    && status.state == EngineState::Ready
                {
                    camera_streams.extend(ids);
                }
                self.inner.lifecycle.note_engine_status(&status);
            }
            Err(error) => {
                eprintln!("camdeck-desktop: engine restart after account change failed: {error:?}")
            }
        }
        // An old engine that failed to stop may still use the previous channel map.
        if stopped.is_ok() {
            self.inner.sd.set_streams(&streams);
        }
    }

    /// Number of stream ids the installed player seam holds (startup diagnostic).
    pub fn registered_stream_count(&self) -> usize {
        self.inner.lifecycle.registered_stream_count()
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
        let mut transition = self.begin_camera_transition();
        transition.session.shutting_down = true;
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

    /// Reads the latest player statistics plus the redacted diagnostics tail (C17).
    ///
    /// This is the read side of [`AppState::report_player_stats`]: the shell keeps the last
    /// accepted sample per tile and the diagnostics log keeps the transitions, so a frozen
    /// picture is diagnosable after the fact (and copyable in-app) instead of living only in
    /// an in-memory ring buffer nothing could read.
    pub fn player_diagnostics(&self) -> IpcResult<PlayerDiagnostics> {
        Ok(PlayerDiagnostics {
            log_file: crate::services::session_diagnostics::file_name().to_string(),
            lines: crate::services::session_diagnostics::tail(
                crate::services::session_diagnostics::MAX_DIAGNOSTICS_TAIL_LINES,
            ),
            stats: self.inner.players.latest_stats(),
        })
    }

    /// Starts the engine supervisor (C08). Idempotent.
    pub fn engine_start(&self) -> IpcResult<EngineStatus> {
        let _transition = self.begin_camera_transition();
        let status = self.inner.engine.start()?;
        crate::ipc::types::validate_engine_status(&status)?;
        self.inner.lifecycle.note_engine_status(&status);
        Ok(status)
    }

    /// Stops the engine supervisor and every child process.
    pub fn engine_stop(&self) -> IpcResult<EngineStatus> {
        let _transition = self.begin_camera_transition();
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
    ///
    /// C09B-R04: recording finalization is keyed by the **tile**, not by the player
    /// session. A tile can be recording without a live (or with an already terminal)
    /// playback session; closing it must still finalize the file and release the budget
    /// slot/engine consumer.
    pub fn stream_close(&self, tile: u32) -> IpcResult<StreamClosed> {
        if tile >= 16 {
            return Err(IpcError::invalid("tile", "out_of_range"));
        }
        if let Some(result) = self
            .inner
            .recording
            .stop_for_tile(tile, camdeck_storage::StopReason::TileClosed)
        {
            eprintln!(
                "camdeck-desktop: recording for tile {tile} finalized ({:?}, complete={})",
                result.reason, result.complete
            );
        }
        self.inner.lifecycle.stream_close(tile)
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
    pub fn recording_start(&self, stream_id: &str, tile: u32) -> IpcResult<RecordingStarted> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        if tile >= 16 {
            return Err(IpcError::invalid("tile", "out_of_range"));
        }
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
        self.inner.recording.start(stream_id, tile, &canonical)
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

    /// Recovers `.part` recordings left by a previous process (C09B-R03).
    ///
    /// Runs at startup for the trusted recording directory and turns stale temporaries
    /// into `...-incomplete.mp4` with an `interrupted` sidecar. The stale window
    /// ([`crate::recording::RECOVERY_STALE_AFTER_MS`]) means a live writer is never stolen.
    pub fn recover_recordings(&self) -> IpcResult<u32> {
        let settings = self.inner.settings.get();
        let Some(raw) = settings.recording_dir.as_deref() else {
            return Ok(0);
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
        crate::recording::recover_recording_dir(
            &canonical,
            crate::recording::RECOVERY_STALE_AFTER_MS,
        )
    }

    fn check_sd_account(&self, stream_id: &str) -> IpcResult<()> {
        use crate::ipc::types::{AuthState, CloudFailure};
        crate::ipc::types::validate_id("streamId", stream_id)?;
        if self.data_source() == DataSource::Live {
            let session = self.account_session_status()?;
            if session
                .account
                .is_some_and(|account| account.auth_state == AuthState::Expired)
            {
                return Err(IpcError::cloud(CloudFailure::AuthExpired));
            }
            if !session.signed_in {
                return Err(IpcError::cloud(CloudFailure::AuthRequired));
            }
        }
        Ok(())
    }

    /// SD recorded-run timeline for one stream (C09b). Never takes a URL or device id.
    pub fn sd_timeline(&self, stream_id: &str) -> IpcResult<SdTimeline> {
        self.check_sd_account(stream_id)?;
        self.inner.sd.timeline(stream_id)
    }

    /// Seeks SD playback to a recorded position at a supported speed (C09b).
    pub fn sd_seek(&self, stream_id: &str, timestamp_ms: u64, speed: u8) -> IpcResult<SdPlayback> {
        self.check_sd_account(stream_id)?;
        self.inner.sd.seek(stream_id, timestamp_ms, speed)
    }

    /// Leaves SD playback and returns to live (C09b).
    pub fn sd_live(&self, stream_id: &str) -> IpcResult<SdLive> {
        // Returning an existing producer to live needs only the still-valid engine
        // registration and scoped capability, even if the cloud session has expired.
        crate::ipc::types::validate_id("streamId", stream_id)?;
        self.inner.sd.live(stream_id)
    }

    /// Begins an account transition: from this point (flag set) every camera control is
    /// refused as `busy`, and the write guard excludes a control that is already running.
    fn begin_camera_transition(&self) -> CameraTransition<'_> {
        self.inner.camera_transition.store(true, Ordering::SeqCst);
        let session = self
            .inner
            .camera_session
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        CameraTransition {
            inner: self.inner.as_ref(),
            session,
        }
    }

    /// Takes the shared control guard, refusing promptly while a transition is pending.
    fn camera_session(&self) -> IpcResult<RwLockReadGuard<'_, CameraSession>> {
        if self.inner.camera_transition.load(Ordering::SeqCst) {
            return Err(camera_controls::failure(CameraControlFailure::Busy));
        }
        // `try_read` also fails while a writer holds (or is queued on) the lock, so a
        // control can never wait behind an account transition.
        let session = self
            .inner
            .camera_session
            .try_read()
            .map_err(|_| camera_controls::failure(CameraControlFailure::Busy))?;
        if session.shutting_down {
            return Err(camera_controls::failure(CameraControlFailure::Rejected));
        }
        Ok(session)
    }

    /// Moves or stops the PTZ motor of an authorized camera using the legacy wire fields.
    pub fn ptz_move(&self, stream_id: &str, pan: f64, tilt: f64, zoom: f64) -> IpcResult<PtzMoved> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        let direction = camera_controls::direction(pan, tilt, zoom)?;
        let session = self.camera_session()?;
        let local = LocalPtz {
            engine: self.inner.engine.as_ref(),
            streams: &session.streams,
        };
        self.inner
            .devices
            .camera_ptz(stream_id, direction, Some(local))?;
        Ok(PtzMoved {
            stream_id: stream_id.to_string(),
            accepted: true,
        })
    }

    /// Sets physical power without changing the local player or assuming the new device state.
    pub fn camera_power_set(&self, device_id: &str, on: bool) -> IpcResult<CameraPowerSet> {
        crate::ipc::types::validate_id("deviceId", device_id)?;
        let _session = self.camera_session()?;
        self.inner.devices.camera_power(device_id, on)?;
        Ok(CameraPowerSet { accepted: true })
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

/// Re-allows a directory persisted by an earlier session **only if it is still exactly the
/// canonical directory the picker returned** (C09B-R02).
///
/// A persisted path is not a credential: between sessions an attacker (or the user) can
/// replace the picked directory with a junction/symlink to another tree. Re-canonicalizing
/// such a path would silently trust the new target, so the stored string must already be
/// the current canonical path, must not be a reparse point, and must be a directory. Any
/// deviation refuses the persisted value and requires a fresh native pick.
fn trusted_persisted_dir(field: &str, raw: &str) -> Option<PathBuf> {
    crate::ipc::types::validate_path_shape(field, raw).ok()?;
    let path = Path::new(raw);
    if !path.is_absolute() {
        return None;
    }
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if is_link_like(&metadata) || !metadata.is_dir() {
        return None;
    }
    let canonical = std::fs::canonicalize(path).ok()?;
    if canonical != path {
        return None;
    }
    Some(canonical)
}

#[cfg(windows)]
fn is_link_like(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    /// Windows `FILE_ATTRIBUTE_REPARSE_POINT` (covers junctions and symlinks).
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    metadata.file_type().is_symlink()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link_like(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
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

    fn state_with_persisted_settings(
        devices: Arc<dyn DeviceService>,
        settings_path: Option<PathBuf>,
    ) -> AppState {
        AppState::new(
            origin(),
            devices,
            Arc::new(MockEngine::new(MockEngineScenario::Ready)),
            Arc::new(crate::player::MockPlayer),
            JsonStore::<Settings>::load(settings_path, "settings"),
            JsonStore::<Layout>::load(None, "layout"),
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
                control_id: None,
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

    /// Device double whose first PTZ control blocks until the test releases it.
    ///
    /// Used to hold a camera control in flight while an account transition starts, which is
    /// the only way to observe the transition lock from the outside.
    #[derive(Default)]
    struct BlockingDevices {
        started: Arc<(Mutex<bool>, std::sync::Condvar)>,
        release: Arc<(Mutex<bool>, std::sync::Condvar)>,
        calls: AtomicUsize,
    }

    impl BlockingDevices {
        fn wait_started(&self) {
            let (lock, condvar) = &*self.started;
            let mut started = lock.lock().expect("started lock");
            while !*started {
                started = condvar.wait(started).expect("started wait");
            }
        }

        fn release(&self) {
            let (lock, condvar) = &*self.release;
            *lock.lock().expect("release lock") = true;
            condvar.notify_all();
        }
    }

    impl DeviceService for BlockingDevices {
        fn source(&self) -> DataSource {
            DataSource::Mock
        }

        fn list(&self, _refresh: bool) -> IpcResult<DeviceList> {
            Ok(DeviceList {
                devices: Vec::new(),
                account: crate::services::device::demo_account(crate::ipc::types::AuthState::Valid),
                fetched_at_ms: 1,
                source: DataSource::Mock,
            })
        }

        fn reconnect(&self, device_id: &str) -> IpcResult<Device> {
            crate::ipc::types::validate_id("deviceId", device_id)?;
            Err(IpcError::unavailable(
                Component::DeviceService,
                UnavailableReason::NotIntegrated,
            ))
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

        fn camera_ptz(
            &self,
            _target: &str,
            _direction: camdeck_micloud::PtzDirection,
            _local: Option<LocalPtz<'_>>,
        ) -> IpcResult<()> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                let (lock, condvar) = &*self.started;
                *lock.lock().expect("started lock") = true;
                condvar.notify_all();
                let (lock, condvar) = &*self.release;
                let mut released = lock.lock().expect("release lock");
                while !*released {
                    released = condvar.wait(released).expect("release wait");
                }
            }
            Ok(())
        }
    }

    /// A camera control submitted while an account transition is pending is refused with a
    /// typed `busy` promptly, instead of queueing behind (or barging ahead of) the writer.
    #[test]
    fn a_control_during_an_account_transition_is_refused_as_busy_promptly() {
        let devices = Arc::new(BlockingDevices::default());
        let state = state(devices.clone());

        let control_state = state.clone();
        let control = std::thread::spawn(move || control_state.ptz_move("cam_demo", 1.0, 0.0, 0.0));
        devices.wait_started();

        let transition_state = state.clone();
        let transition =
            std::thread::spawn(move || transition_state.account_switch("demo-account-02"));

        // The transition flag is set before the writer waits, so the very next control is
        // refused without blocking on the in-flight send.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let started = std::time::Instant::now();
            let result = state.ptz_move("cam_demo", 1.0, 0.0, 0.0);
            match result {
                Err(IpcError::CameraControl {
                    reason: CameraControlFailure::Busy,
                }) => {
                    assert!(
                        started.elapsed() < std::time::Duration::from_secs(1),
                        "a control must not wait for the transition"
                    );
                    break;
                }
                other => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "control never reported busy: {other:?}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
        // Power uses the same guard.
        assert_eq!(
            state.camera_power_set("demo-control-id", true),
            Err(IpcError::CameraControl {
                reason: CameraControlFailure::Busy,
            })
        );

        devices.release();
        control
            .join()
            .expect("control thread")
            .expect("initial control completes");
        transition
            .join()
            .expect("transition thread")
            .expect("switch");
        // After the transition the guard is free again (the stub accepts controls).
        state
            .ptz_move("cam_demo", 0.0, 1.0, 0.0)
            .expect("control after the transition");
    }

    /// Recording seam double that records tile-addressed finalization calls.
    #[derive(Default)]
    struct StubRecording {
        stops: Mutex<Vec<(u32, camdeck_storage::StopReason)>>,
    }

    impl RecordingControl for StubRecording {
        fn start(&self, stream_id: &str, tile: u32, _dir: &Path) -> IpcResult<RecordingStarted> {
            Ok(RecordingStarted {
                stream_id: stream_id.to_string(),
                tile,
                started_at_ms: 1,
                max_concurrent: 2,
            })
        }

        fn stop(&self, _stream_id: &str) -> IpcResult<RecordingResult> {
            Err(IpcError::invalid("streamId", "not_recording"))
        }

        fn status(&self) -> RecordingStatus {
            RecordingStatus {
                max_concurrent: 2,
                active: Vec::new(),
                last: None,
            }
        }

        fn stop_for_tile(
            &self,
            tile: u32,
            reason: camdeck_storage::StopReason,
        ) -> Option<RecordingResult> {
            self.stops.lock().expect("stops lock").push((tile, reason));
            Some(RecordingResult {
                stream_id: "demo-cam-01".to_string(),
                tile,
                path: "C:\\Fixture\\recording.mp4".to_string(),
                bytes: 1,
                duration_ms: 1,
                complete: true,
                reason: crate::ipc::types::RecordingStopReason::TileClosed,
            })
        }

        fn stop_all(&self, _reason: camdeck_storage::StopReason) {}

        fn on_shutdown(&self) {}
    }

    #[test]
    fn stream_close_finalizes_a_tile_recording_without_a_player_session() {
        let recording = Arc::new(StubRecording::default());
        let state = state(Arc::new(StubDevices::default()))
            .with_recording(recording.clone())
            .with_lifecycle(Arc::new(crate::player::MockPlayer));
        // MockPlayer has no session for the tile: finalization must still be tile-addressed
        // (C09B-R04), not dependent on `stream_id_for_tile`.
        let closed = state.stream_close(3).expect("close");
        assert_eq!(closed.tile, 3);
        assert_eq!(
            recording.stops.lock().expect("stops").as_slice(),
            &[(3u32, camdeck_storage::StopReason::TileClosed)]
        );
        assert_eq!(
            state.stream_close(16).map(|_| ()),
            Err(IpcError::invalid("tile", "out_of_range"))
        );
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

    #[cfg(windows)]
    #[test]
    fn persisted_directory_swapped_for_a_junction_is_not_trusted_across_restart() {
        let root = tempfile::tempdir().expect("tempdir");
        let picked = root.path().join("picked");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&picked).expect("picked");
        std::fs::create_dir_all(&outside).expect("outside");
        let settings_path = root.path().join("settings.json");

        let first = state_with_persisted_settings(
            Arc::new(StubDevices::default()),
            Some(settings_path.clone()),
        );
        let snapshot_pick = first
            .record_picked_dir(PickKind::Snapshot, &picked)
            .expect("snapshot pick");
        let recording_pick = first
            .record_picked_dir(PickKind::Recording, &picked)
            .expect("recording pick");
        let mut settings = first.settings_get().expect("settings");
        settings.snapshot_dir = Some(snapshot_pick.path);
        settings.recording_dir = Some(recording_pick.path);
        first.settings_set(settings).expect("persist picked dirs");
        drop(first);

        // Between sessions the picked directory is replaced by a junction to another tree.
        std::fs::remove_dir(&picked).expect("remove picked");
        let command = format!(
            "mklink /J \"{}\" \"{}\"",
            picked.display(),
            outside.display()
        );
        // `cmd /C` needs the whole command line unescaped; Rust's default argument quoting
        // mangles the embedded quotes (`raw_arg` keeps it exactly as cmd expects).
        use std::os::windows::process::CommandExt;
        let output = std::process::Command::new("cmd")
            .arg("/C")
            .raw_arg(&command)
            .output()
            .expect("run mklink");
        assert!(
            output.status.success(),
            "mklink /J must succeed without admin ({command}): {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let restarted =
            state_with_persisted_settings(Arc::new(StubDevices::default()), Some(settings_path));
        // C09B-R02: the stored path now resolves elsewhere, so it is not re-trusted.
        assert_eq!(restarted.picked_dir_count(), 0);
        assert_eq!(
            restarted.recording_start("demo-cam-01", 0).map(|_| ()),
            Err(IpcError::NotPicked {
                kind: PickKind::Recording
            })
        );
        assert_eq!(
            restarted.snapshot_take("demo-cam-01").map(|_| ()),
            Err(IpcError::NotPicked {
                kind: PickKind::Snapshot
            })
        );
        // No media file was written into the junction target.
        assert_eq!(
            std::fs::read_dir(&outside).expect("outside").count(),
            0,
            "nothing may be written through the junction"
        );
        std::fs::remove_dir(&picked).expect("remove junction");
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

    /// A restored, already-signed-in account whose plan carries one synthetic Xiaomi camera.
    ///
    /// Used by the real-engine release gate: it exercises `reconcile_account_with_engine`
    /// exactly like `main` does after `account.restore()` succeeded, without touching a real
    /// account, the secret store or the network (the stream host is TEST-NET-1).
    struct RestoredPlanDevices;

    impl DeviceService for RestoredPlanDevices {
        fn source(&self) -> DataSource {
            DataSource::Live
        }

        fn list(&self, _refresh: bool) -> IpcResult<DeviceList> {
            Ok(DeviceList {
                devices: Vec::new(),
                account: crate::services::device::demo_account(crate::ipc::types::AuthState::Valid),
                fetched_at_ms: 1,
                source: DataSource::Live,
            })
        }

        fn reconnect(&self, device_id: &str) -> IpcResult<Device> {
            crate::ipc::types::validate_id("deviceId", device_id)?;
            Err(IpcError::unavailable(
                Component::DeviceService,
                UnavailableReason::NotIntegrated,
            ))
        }

        fn switch_account(&self, account_id: &str) -> IpcResult<Account> {
            crate::ipc::types::validate_id("accountId", account_id)?;
            Ok(crate::services::device::demo_account(
                crate::ipc::types::AuthState::Valid,
            ))
        }

        fn logout(&self) -> IpcResult<Account> {
            Ok(Account {
                account_id: "signed-out".to_string(),
                display_name: String::new(),
                region: crate::ipc::types::Region::Cn,
                shared_device_count: 0,
                auth_state: crate::ipc::types::AuthState::SignedOut,
            })
        }

        fn engine_plan(&self) -> IpcResult<Option<crate::services::account::AccountEnginePlan>> {
            let pass_token = Arc::new(
                camdeck_security::SecretBytes::from_utf8("V1:synthetic-pass-token")
                    .expect("synthetic token"),
            );
            Ok(Some(crate::services::account::AccountEnginePlan {
                user_id: "12345".to_string(),
                pass_token,
                streams: vec![crate::services::account::CameraStreamSource {
                    stream_id: "cam_synthetic-did-0001".to_string(),
                    source:
                        "xiaomi://12345:cn@192.0.2.10?did=synthetic-did-0001&model=chuangmi.camera.ipc019"
                            .to_string(),
                }],
                diagnostics: Some(camdeck_micloud::StreamPlanDiagnostics {
                    total_devices: 21,
                    filtered: 14,
                    cameras: 7,
                    built: 1,
                    skipped: 0,
                    cloud_only_cameras: 0,
                    ..camdeck_micloud::StreamPlanDiagnostics::default()
                }),
            }))
        }
    }

    /// SD seam double: records what reached the core and every registration refresh.
    #[derive(Default)]
    struct RecordingSd {
        calls: Mutex<Vec<&'static str>>,
        stream_sets: Mutex<Vec<usize>>,
    }

    impl RecordingSd {
        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().expect("calls lock").clone()
        }

        fn stream_sets(&self) -> Vec<usize> {
            self.stream_sets.lock().expect("stream sets lock").clone()
        }
    }

    impl SdControl for RecordingSd {
        fn set_streams(&self, streams: &[camdeck_engine::StreamRegistration]) {
            self.stream_sets
                .lock()
                .expect("stream sets lock")
                .push(streams.len());
        }

        fn timeline(&self, stream_id: &str) -> IpcResult<SdTimeline> {
            self.calls.lock().expect("calls lock").push("timeline");
            Ok(SdTimeline {
                stream_id: stream_id.to_string(),
                segments: Vec::new(),
                days: Vec::new(),
            })
        }

        fn seek(&self, stream_id: &str, timestamp_ms: u64, speed: u8) -> IpcResult<SdPlayback> {
            self.calls.lock().expect("calls lock").push("seek");
            Ok(SdPlayback {
                stream_id: stream_id.to_string(),
                timestamp_ms,
                speed,
                file_start_ms: timestamp_ms,
                offset_ms: 0,
                accepted: true,
            })
        }

        fn live(&self, stream_id: &str) -> IpcResult<SdLive> {
            self.calls.lock().expect("calls lock").push("live");
            Ok(SdLive {
                stream_id: stream_id.to_string(),
                accepted: true,
            })
        }
    }

    /// Live account service double with a scripted login state (no cloud, no token).
    struct ScriptedSessionDevices {
        status: AccountSessionStatus,
    }

    impl DeviceService for ScriptedSessionDevices {
        fn source(&self) -> DataSource {
            DataSource::Live
        }

        fn list(&self, _refresh: bool) -> IpcResult<DeviceList> {
            Ok(DeviceList {
                devices: Vec::new(),
                account: crate::services::device::demo_account(crate::ipc::types::AuthState::Valid),
                fetched_at_ms: 1,
                source: DataSource::Live,
            })
        }

        fn reconnect(&self, device_id: &str) -> IpcResult<Device> {
            crate::ipc::types::validate_id("deviceId", device_id)?;
            Err(IpcError::unavailable(
                Component::DeviceService,
                UnavailableReason::NotIntegrated,
            ))
        }

        fn switch_account(&self, account_id: &str) -> IpcResult<Account> {
            crate::ipc::types::validate_id("accountId", account_id)?;
            Ok(crate::services::device::demo_account(
                crate::ipc::types::AuthState::Valid,
            ))
        }

        fn logout(&self) -> IpcResult<Account> {
            Ok(Account {
                account_id: "signed-out".to_string(),
                display_name: String::new(),
                region: crate::ipc::types::Region::Cn,
                shared_device_count: 0,
                auth_state: crate::ipc::types::AuthState::SignedOut,
            })
        }

        fn session_status(&self) -> IpcResult<AccountSessionStatus> {
            Ok(self.status.clone())
        }
    }

    fn scripted_status(
        signed_in: bool,
        auth: crate::ipc::types::AuthState,
    ) -> AccountSessionStatus {
        let account = if signed_in {
            let mut account = crate::services::device::demo_account(auth);
            account.auth_state = auth;
            Some(account)
        } else {
            None
        };
        AccountSessionStatus {
            signed_in,
            account,
            region: Some(crate::ipc::types::Region::Cn),
        }
    }

    #[test]
    fn sd_queries_are_blocked_with_typed_codes_when_the_live_account_is_not_valid() {
        use crate::ipc::types::{AuthState, CloudFailure};
        let cases = [
            (
                scripted_status(true, AuthState::Expired),
                IpcError::cloud(CloudFailure::AuthExpired),
            ),
            (
                scripted_status(false, AuthState::SignedOut),
                IpcError::cloud(CloudFailure::AuthRequired),
            ),
        ];
        for (status, expected) in cases {
            let sd = Arc::new(RecordingSd::default());
            let state = state(Arc::new(ScriptedSessionDevices { status }))
                .with_sd(Arc::clone(&sd) as Arc<dyn SdControl>);
            assert_eq!(state.sd_timeline("cam_synthetic"), Err(expected.clone()));
            assert_eq!(
                state.sd_seek("cam_synthetic", 1_700_000_000_000, 1),
                Err(expected)
            );
            assert!(
                sd.calls().is_empty(),
                "an invalid live account must not reach the engine seam"
            );
            // Returning a *still registered* producer to live does not need the cloud
            // session: cleanup must remain possible while the login is being repaired.
            state
                .sd_live("cam_synthetic")
                .expect("live cleanup is not account-gated");
            assert_eq!(sd.calls(), vec!["live"]);
        }
    }

    #[test]
    fn sd_queries_are_forwarded_for_a_valid_live_account() {
        use crate::ipc::types::AuthState;
        let sd = Arc::new(RecordingSd::default());
        let state = state(Arc::new(ScriptedSessionDevices {
            status: scripted_status(true, AuthState::Valid),
        }))
        .with_sd(Arc::clone(&sd) as Arc<dyn SdControl>);
        state.sd_timeline("cam_synthetic").expect("timeline");
        state
            .sd_seek("cam_synthetic", 1_700_000_000_000, 1)
            .expect("seek");
        state.sd_live("cam_synthetic").expect("live");
        assert_eq!(sd.calls(), vec!["timeline", "seek", "live"]);
    }

    #[test]
    fn account_sync_clears_the_sd_registration_state() {
        // Logout/account switch/engine restart must drop the SD targets before the engine is
        // reconfigured; a late request for an old account's stream is then refused.
        let sd = Arc::new(RecordingSd::default());
        let state =
            state(Arc::new(StubDevices::default())).with_sd(Arc::clone(&sd) as Arc<dyn SdControl>);
        assert_eq!(
            sd.stream_sets(),
            vec![0],
            "installing the seam starts empty"
        );
        state.account_logout().expect("logout");
        let sets = sd.stream_sets();
        assert!(sets.len() >= 2, "account sync must refresh the stream set");
        assert_eq!(
            sets.last().copied(),
            Some(0),
            "signed out means no SD targets"
        );
    }

    /// C16f release gate: a **release** build that registers at least one stream when a
    /// session is restored, with the real pinned engine binary.
    ///
    /// Not part of the default suite (`#[ignore]`): it spawns the real engine process named
    /// by `CAMDECK_TEST_ENGINE_BIN` (an absolute path to the pinned `camdeck-engine`
    /// executable). The command matrix under `.agent-local/evidence/C16f` runs it with
    /// `--ignored` in the release profile. The plan is synthetic (TEST-NET-1 camera, synthetic
    /// token); no real account or credential is used.
    #[test]
    #[ignore = "spawns the pinned camdeck-engine binary named by CAMDECK_TEST_ENGINE_BIN"]
    fn release_build_registers_a_stream_when_a_session_is_restored() {
        let binary = std::env::var("CAMDECK_TEST_ENGINE_BIN")
            .expect("set CAMDECK_TEST_ENGINE_BIN to an absolute camdeck-engine binary path");
        let binary = PathBuf::from(binary);
        assert!(
            binary.is_absolute() && binary.is_file(),
            "CAMDECK_TEST_ENGINE_BIN must be an absolute existing file: {}",
            binary.display()
        );

        let engine = Arc::new(
            crate::engine::SupervisorEngine::new(crate::engine::EngineLaunchConfig {
                binary_path: binary,
                app_origin: origin().origin,
                streams: Vec::new(),
                ffmpeg_bin: None,
                work_dir: None,
            })
            .expect("supervisor engine"),
        );
        // main's startup order: choose the player BEFORE the engine starts.
        let (players, lifecycle, choice) = crate::player::build_player_seam(engine.clone());
        assert_eq!(
            choice,
            crate::player::PlayerChoice::Desktop,
            "a release build with the supervisor must install the real player"
        );
        let lifecycle = lifecycle.expect("real lifecycle");
        let state = AppState::in_memory(origin(), Arc::new(RestoredPlanDevices), engine, players)
            .with_lifecycle(lifecycle);

        // The restored session path: apply the account plan, then (re)start the engine.
        state.reconcile_account_with_engine();
        let status = state.engine_status().expect("engine status");
        assert_eq!(
            status.state,
            EngineState::Ready,
            "the real pinned engine must start with the restored plan: {status:?}"
        );
        assert_eq!(
            state.registered_stream_count(),
            1,
            "the restored account's camera stream must reach the player"
        );
        // Same diagnostic line `main` prints: resolved player + registered streams.
        eprintln!(
            "camdeck-desktop: {}",
            crate::player::player_diagnostic_line(choice, state.registered_stream_count())
        );

        let grant = state
            .issue_capability(
                "cam_synthetic-did-0001",
                crate::ipc::types::CapabilityScope::Playback,
            )
            .expect("release build mints a capability after the engine starts");
        assert!(!grant.token.is_empty());
        let opened = state
            .stream_open(
                "cam_synthetic-did-0001",
                0,
                crate::ipc::types::PlaybackTransport::Mse,
                true,
            )
            .expect("stream_open against the registered stream");
        assert!(opened.accepted);

        state.shutdown().expect("shutdown");
    }
}
