//! Shared desktop-shell state.
//!
//! `AppState` is cloned into Tauri's managed state and into background tasks; it owns the
//! service seams, the persisted settings/layout stores, the picker allowlist and the
//! loopback origin. It deliberately contains no WebView handle: command logic can be
//! tested without a running Tauri app.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::buildinfo;
use crate::camera_controls::{self, LocalPtz};
use crate::engine::{EngineAccountConfig, EngineControl};
use crate::ipc::types::{
    validate_device_order, validate_layout, validate_player_stats, validate_sd_playback_status,
    validate_settings_shape, AboutInfo, Account, AccountQrPoll, AccountQrStart,
    AccountSessionStatus, AppOrigin, CameraControlFailure, CameraPowerSet, CapabilityGrant,
    CapabilityScope, DataSource, Device, DeviceList, DualLensSwitched, EngineState, EngineStatus,
    EventsPoll, IpcError, IpcResult, Layout, PersistOperation, PickKind, PickedDir,
    PlaybackTransport, PlayerDiagnostics, PlayerStatsDto, PtzMoved, QrLoginState, RecordingResult,
    RecordingStarted, RecordingStatus, SdLive, SdPlayback, SdPlaybackStatusDto, SdTimeline,
    Settings, ShutdownState, SnapshotTaken, StatsAccepted, StreamClosed, StreamOpened,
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

/// C21: a camera model that may be recorded in clear — a product code such as
/// `chuangmi.camera.038a2`.
///
/// Only `[A-Za-z0-9._+-]`, at most 64 bytes, never a long purely numeric value and never
/// three or more all-numeric dotted labels (an address is not a model). Anything else
/// yields `None`, so the record shows `-` instead of free text (C21-R03).
fn recordable_model(model: &str) -> Option<&str> {
    let looks_like_code = !model.is_empty()
        && model.len() <= 64
        && model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'));
    looks_like_code.then_some(model).filter(|model| {
        let numeric = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
        let all_digits = numeric(model);
        let dotted_address = model.split('.').count() >= 3 && model.split('.').all(numeric);
        !(dotted_address || (all_digits && model.len() > 4))
    })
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
    // Number of account transitions that are in flight **or queued** on the write guard.
    //
    // It is incremented before a transition starts waiting for the write guard and
    // decremented only *after* that guard has been released, so the non-zero state covers
    // the whole transition — including the moment between "the first transition released
    // the lock" and "the queued transition acquired it". A control submitted while this is
    // non-zero is refused promptly as `busy` instead of queueing behind, or barging ahead
    // of, a writer. It stays non-zero until the last transition has finished.
    camera_transition: AtomicUsize,
}

#[derive(Default)]
struct CameraSession {
    streams: BTreeSet<String>,
    shutting_down: bool,
}

/// Holds the account-transition write guard for the duration of a transition.
///
/// Dropping it releases the write guard **first** and only then decrements the
/// active/queued transition counter. That order is the point: a second transition can be
/// queued behind this one, and controls must keep observing `busy` until that queued
/// transition has acquired the lock and finished in turn. Controls observe the counter
/// before and after taking their read guard, so they either run wholly before the
/// transition or are refused with a typed `busy` — never interleaved with the session
/// swap and never barging ahead of a queued writer.
struct CameraTransition<'a> {
    inner: &'a AppStateInner,
    // An explicit `Option` so `Drop` can release the write guard before clearing the
    // transition state (dropping the struct's fields happens only after `Drop::drop`).
    session: Option<RwLockWriteGuard<'a, CameraSession>>,
}

impl CameraTransition<'_> {
    fn session_mut(&mut self) -> &mut CameraSession {
        self.session
            .as_mut()
            .expect("a transition holds the write guard until it is dropped")
    }

    fn streams(&mut self) -> &mut BTreeSet<String> {
        &mut self.session_mut().streams
    }

    fn mark_shutting_down(&mut self) {
        self.session_mut().shutting_down = true;
    }
}

impl Drop for CameraTransition<'_> {
    fn drop(&mut self) {
        // Release the writer before publishing "no transition". A control can only start
        // once the queue of transitions is empty, so the decrement must be the last step.
        drop(self.session.take());
        self.inner.camera_transition.fetch_sub(1, Ordering::SeqCst);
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
        // C25/O2: a hand-edited `settings.json` can carry an invalid device order (duplicate
        // ids, invalid characters, or more than the 64-id bound). Reset only the order when
        // *that* field fails validation and persist the repair; leaving it would make every
        // `settings_get` fail, and the renderer would silently run on defaults and later
        // overwrite the whole document. Unrelated invalid settings must not cost the order.
        let mut loaded_settings = settings.get();
        if validate_device_order(&loaded_settings.device_order).is_err() {
            loaded_settings.device_order.clear();
            let _ = settings.set(loaded_settings, PersistOperation::SaveSettings);
        }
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
                camera_transition: AtomicUsize::new(0),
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
        use crate::services::session_diagnostics::{fingerprint, ipc_error_code, record_event, LogField};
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
                record_event(
                    "shell",
                    "stream_plan",
                    &[
                        ("result", LogField::Text("error")),
                        ("code", LogField::Text(&ipc_error_code(&error))),
                    ],
                );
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
                    // C21: the same counts in the diagnostics record (a release build has no
                    // console, so the stderr line alone was never retrievable).
                    record_event(
                        "shell",
                        "stream_plan",
                        &[
                            ("result", LogField::Text("ok")),
                            ("total", LogField::Num(diagnostics.total_devices as u64)),
                            ("filtered", LogField::Num(diagnostics.filtered as u64)),
                            ("cameras", LogField::Num(diagnostics.cameras as u64)),
                            ("built", LogField::Num(diagnostics.built as u64)),
                            ("skipped", LogField::Num(diagnostics.skipped as u64)),
                            (
                                "cloud_only_cameras",
                                LogField::Num(diagnostics.cloud_only_cameras as u64),
                            ),
                            (
                                "unsafe_id",
                                LogField::Num(diagnostics.skipped_unsafe_id as u64),
                            ),
                            (
                                "unsafe_model",
                                LogField::Num(diagnostics.skipped_unsafe_model as u64),
                            ),
                            (
                                "non_numeric_uid",
                                LogField::Num(diagnostics.skipped_non_numeric_uid as u64),
                            ),
                            (
                                "unsafe_lan_host",
                                LogField::Num(diagnostics.skipped_unsafe_lan_host as u64),
                            ),
                        ],
                    );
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
                        Ok(registration) => {
                            // C21: one record per registered stream ties the stream
                            // fingerprint the playback records use to the camera's product
                            // model and to whether it dials a LAN host (a hostless source is
                            // the cloud-relay path). The stream id itself is never written.
                            let (model, lan) = Self::registered_stream_facts(registration.source());
                            record_event(
                                "shell",
                                "stream_registered",
                                &[
                                    ("stream", LogField::Text(&fingerprint(registration.stream_id()))),
                                    ("model", LogField::Text(model.unwrap_or("-"))),
                                    (
                                        "lan",
                                        match lan {
                                            Some(true) => LogField::Bool(true),
                                            Some(false) => LogField::Bool(false),
                                            None => LogField::Text("-"),
                                        },
                                    ),
                                ],
                            );
                            registrations.push(registration);
                        }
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
                record_event(
                    "shell",
                    "streams_registered",
                    &[
                        ("registered", LogField::Num(registrations.len() as u64)),
                        ("refused", LogField::Num(refused as u64)),
                    ],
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
            Self::record_engine_step("configure", &error);
            return;
        }
        if let Err(error) = self.inner.lifecycle.set_streams(ids.clone()) {
            eprintln!("camdeck-desktop: player stream registration failed: {error:?}");
            Self::record_engine_step("register", &error);
        }
        // The in-memory YAML is delivered at spawn, so the engine must be restarted for a
        // login/logout to take effect. Both calls are bounded; a failure keeps the app
        // usable (the engine banner reports it).
        let stopped = self.inner.engine.stop();
        if let Err(error) = &stopped {
            eprintln!("camdeck-desktop: engine stop after account change: {error:?}");
            Self::record_engine_step("stop", error);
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
                eprintln!("camdeck-desktop: engine restart after account change failed: {error:?}");
                Self::record_engine_step("start", &error);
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

    /// C21: facts a registered `xiaomi://` source carries that are safe to record — the
    /// camera's product model and whether it dials a LAN host (`None` when hostless, i.e.
    /// the cloud-relay path). Non-Xiaomi sources report no model.
    ///
    /// The model is recorded only when it is shaped like a product code (C21-R03): the plan
    /// builder already refuses models outside the engine-safe alphabet, but the record must
    /// not depend on that, so an address-shaped or free-text value becomes `-` here too.
    fn registered_stream_facts(source: &str) -> (Option<&str>, Option<bool>) {
        if !source.starts_with("xiaomi://") {
            return (None, None);
        }
        let Some((authority, query)) = source.split_once('?') else {
            return (None, None);
        };
        let hostless = authority
            .rsplit_once('@')
            .map_or(true, |(_, host)| host.is_empty());
        let model = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("model="))
            .and_then(recordable_model);
        (model, Some(!hostless))
    }

    /// C21: one failed step of applying the account to the engine (`source=shell
    /// event=account_engine`). A successful restart is already recorded by the engine
    /// lifecycle (`engine_running`), so only the failures need their own record.
    fn record_engine_step(step: &'static str, error: &crate::ipc::types::IpcError) {
        crate::services::session_diagnostics::record_event(
            "shell",
            "account_engine",
            &[
                ("step", crate::services::session_diagnostics::LogField::Text(step)),
                ("result", crate::services::session_diagnostics::LogField::Text("error")),
                (
                    "code",
                    crate::services::session_diagnostics::LogField::Text(
                        &crate::services::session_diagnostics::ipc_error_code(error),
                    ),
                ),
            ],
        );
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
        transition.mark_shutting_down();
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

    /// Reads the engine's current playback state for one stream (C24).
    ///
    /// Read-only, and like [`Self::sd_live`] it needs only the still-valid engine registration:
    /// the drawer consults it immediately after a failed picture swap, and its answer decides
    /// whether the camera never started playback or only the swap failed.
    pub fn sd_playback_status(&self, stream_id: &str) -> IpcResult<SdPlaybackStatusDto> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        let status = self.inner.sd.status(stream_id)?;
        validate_sd_playback_status(&status)?;
        Ok(status)
    }

    /// Begins an account transition: from this point every camera control is refused as
    /// `busy`, and the write guard excludes a control that is already running.
    ///
    /// The counter is incremented **before** the wait for the write guard, so a transition
    /// that is queued behind another one is already visible to controls, and it is
    /// decremented only after the guard has been released (see `CameraTransition::drop`).
    fn begin_camera_transition(&self) -> CameraTransition<'_> {
        self.inner.camera_transition.fetch_add(1, Ordering::SeqCst);
        let session = self
            .inner
            .camera_session
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        CameraTransition {
            inner: self.inner.as_ref(),
            session: Some(session),
        }
    }

    /// Takes the shared control guard, refusing promptly while a transition is active or
    /// pending (including one queued behind another transition).
    fn camera_session(&self) -> IpcResult<RwLockReadGuard<'_, CameraSession>> {
        if self.inner.camera_transition.load(Ordering::SeqCst) != 0 {
            return Err(camera_controls::failure(CameraControlFailure::Busy));
        }
        // `try_read` also fails while a writer holds (or is queued on) the lock, so a
        // control can never wait behind an account transition.
        let session = self
            .inner
            .camera_session
            .try_read()
            .map_err(|_| camera_controls::failure(CameraControlFailure::Busy))?;
        // A transition may have started (and queued behind this read guard) between the
        // check above and `try_read`; on some platforms a shared `try_read` can barge
        // ahead of a queued writer. Re-check before doing any work, so that such a control
        // still returns `busy` instead of running while the transition is pending.
        if self.inner.camera_transition.load(Ordering::SeqCst) != 0 {
            return Err(camera_controls::failure(CameraControlFailure::Busy));
        }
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
    use crate::engine::{EngineLifecycle, MockEngine, MockEngineScenario};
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
        let mut worst = std::time::Duration::ZERO;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let started = std::time::Instant::now();
            let result = state.ptz_move("cam_demo", 1.0, 0.0, 0.0);
            worst = worst.max(started.elapsed());
            match result {
                Err(IpcError::CameraControl {
                    reason: CameraControlFailure::Busy,
                }) => break,
                other => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "control never reported busy: {other:?}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
        // Power uses the same guard, and must be refused just as promptly: a control must
        // never wait behind (or be blocked by) a transition (measured: 4/4 under 100 ms in
        // the review).
        let started = std::time::Instant::now();
        assert_eq!(
            state.camera_power_set("demo-control-id", true),
            Err(IpcError::CameraControl {
                reason: CameraControlFailure::Busy,
            })
        );
        worst = worst.max(started.elapsed());
        assert!(
            worst < std::time::Duration::from_millis(100),
            "a control during a single transition must be refused promptly, worst = {worst:?}"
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

    // ------------------------------------------------- overlapping account transitions

    /// A `(flag, condvar)` pair a fake service can hold open at a chosen point.
    type Gate = Arc<(Mutex<bool>, std::sync::Condvar)>;

    fn wait_gate(gate: &Gate) {
        let (lock, condvar) = &**gate;
        let mut open = lock.lock().expect("gate lock");
        while !*open {
            open = condvar.wait(open).expect("gate wait");
        }
    }

    fn open_gate(gate: &Gate) {
        let (lock, condvar) = &**gate;
        *lock.lock().expect("gate lock") = true;
        condvar.notify_all();
    }

    fn is_gate_open(gate: &Gate) -> bool {
        *gate.0.lock().expect("gate lock")
    }

    /// Reads the shell's "a transition is active or pending" state without hard-coding its
    /// atomic representation.
    ///
    /// The regression test below must compile (and run) against both the pre-fix tree
    /// (`AtomicBool`) and the fixed tree (`AtomicUsize`), so only the invariant is named
    /// here: the state is boolean, however it is stored.
    trait TransitionPending {
        fn is_pending(&self) -> bool;
    }

    impl TransitionPending for bool {
        fn is_pending(&self) -> bool {
            *self
        }
    }

    impl TransitionPending for usize {
        fn is_pending(&self) -> bool {
            *self != 0
        }
    }

    /// Synthetic device service whose logout can be held open inside a transition.
    #[derive(Default)]
    struct SlowTransitionDevices {
        logout_entered: Gate,
        logout_release: Gate,
        ptz_calls: AtomicUsize,
        power_calls: AtomicUsize,
    }

    impl SlowTransitionDevices {
        fn logout_entered(&self) -> Gate {
            Arc::clone(&self.logout_entered)
        }

        fn logout_release(&self) -> Gate {
            Arc::clone(&self.logout_release)
        }
    }

    impl DeviceService for SlowTransitionDevices {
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
            open_gate(&self.logout_entered);
            wait_gate(&self.logout_release);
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
            self.ptz_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn camera_power(&self, _target: &str, _on: bool) -> IpcResult<()> {
            self.power_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// Engine whose first `stop` blocks, so one transition can hold the write guard while a
    /// second transition queues behind it.
    #[derive(Default)]
    struct SlowStopEngine {
        stop_entered: Gate,
        stop_release: Gate,
        stops: AtomicUsize,
    }

    impl SlowStopEngine {
        fn stop_entered(&self) -> Gate {
            Arc::clone(&self.stop_entered)
        }

        fn stop_release(&self) -> Gate {
            Arc::clone(&self.stop_release)
        }
    }

    impl EngineLifecycle for SlowStopEngine {
        fn status(&self) -> EngineStatus {
            EngineStatus {
                state: EngineState::Ready,
                reason: None,
                port: None,
            }
        }

        fn shutdown(&self) -> IpcResult<()> {
            Ok(())
        }
    }

    impl EngineControl for SlowStopEngine {
        fn start(&self) -> IpcResult<EngineStatus> {
            Ok(self.status())
        }

        fn stop(&self) -> IpcResult<EngineStatus> {
            if self.stops.fetch_add(1, Ordering::SeqCst) == 0 {
                open_gate(&self.stop_entered);
                wait_gate(&self.stop_release);
            }
            Ok(EngineStatus {
                state: EngineState::Stopped,
                reason: None,
                port: None,
            })
        }

        fn origin(&self) -> Option<String> {
            None
        }

        fn session_key(&self) -> Option<Arc<camdeck_security::SessionKey>> {
            None
        }

        fn set_streams(&self, _streams: Vec<camdeck_engine::StreamRegistration>) -> IpcResult<()> {
            Ok(())
        }

        fn configure_account(
            &self,
            _account: Option<crate::engine::EngineAccountConfig>,
            _streams: Vec<camdeck_engine::StreamRegistration>,
        ) -> IpcResult<()> {
            Ok(())
        }

        fn supports_playback(&self) -> bool {
            false
        }
    }

    fn overlap_state(
        devices: &Arc<SlowTransitionDevices>,
        engine: &Arc<SlowStopEngine>,
    ) -> AppState {
        AppState::in_memory(
            origin(),
            Arc::clone(devices) as Arc<dyn DeviceService>,
            Arc::clone(engine) as Arc<dyn EngineControl>,
            Arc::new(crate::player::MockPlayer),
        )
    }

    /// REGRESSION (independent review): with two account transitions overlapping, the first
    /// one must not restore the "no transition" state while the second one is still active
    /// or queued.
    ///
    /// Deterministic: the first transition (`engine_stop`) is held open inside a fake
    /// engine, which keeps the write guard. The second transition (`account_logout`) is
    /// started while that guard is held, so it can only be blocked in
    /// `begin_camera_transition`; the main thread releases the first transition only after
    /// the second thread has had ample time to queue. The fake device service then holds the
    /// second transition open inside its critical section, so the assertions below run
    /// while a transition is provably in flight. On the pre-fix tree the first transition's
    /// `Drop` clears the flag *before* releasing the write guard, so the flag is already
    /// `false` here and controls could run (or barge ahead of the queued writer).
    #[test]
    fn a_second_queued_transition_keeps_controls_busy_until_it_finishes() {
        let devices = Arc::new(SlowTransitionDevices::default());
        let engine = Arc::new(SlowStopEngine::default());
        let state = overlap_state(&devices, &engine);

        let stopping = {
            let state = state.clone();
            std::thread::spawn(move || state.engine_stop())
        };
        wait_gate(&engine.stop_entered());

        let logging_out = {
            let state = state.clone();
            std::thread::spawn(move || state.account_logout())
        };
        // The first transition holds the write guard, so the second can only be blocked in
        // `begin_camera_transition` (it does nothing else before that). 200 ms is ample for
        // the thread to reach that point, which is what makes the overlap real rather than
        // accidental.
        std::thread::sleep(std::time::Duration::from_millis(200));
        open_gate(&engine.stop_release());
        wait_gate(&devices.logout_entered());

        assert!(
            state
                .inner
                .camera_transition
                .load(Ordering::SeqCst)
                .is_pending(),
            "the no-transition state must not be restored while a queued transition is active"
        );
        // Both control paths use the same guard and stay refused while the second
        // transition is in flight; neither reaches the device service.
        for result in [
            state.ptz_move("cam_demo", 1.0, 0.0, 0.0).map(|_| ()),
            state.camera_power_set("demo-control-id", true).map(|_| ()),
        ] {
            assert_eq!(
                result,
                Err(IpcError::CameraControl {
                    reason: CameraControlFailure::Busy,
                })
            );
        }
        assert_eq!(devices.ptz_calls.load(Ordering::SeqCst), 0);
        assert_eq!(devices.power_calls.load(Ordering::SeqCst), 0);

        open_gate(&devices.logout_release());
        stopping.join().expect("stop thread").expect("engine stop");
        logging_out
            .join()
            .expect("logout thread")
            .expect("account logout");
        assert!(
            !state
                .inner
                .camera_transition
                .load(Ordering::SeqCst)
                .is_pending(),
            "after the last transition finishes controls must be allowed again"
        );
        state
            .ptz_move("cam_demo", 0.0, 1.0, 0.0)
            .expect("control after both transitions");
        assert_eq!(devices.ptz_calls.load(Ordering::SeqCst), 1);
    }

    /// REGRESSION (independent review): the reviewer's overlapping-transition probe.
    ///
    /// Two transitions are made to overlap (`engine_stop` holds the write guard while
    /// `account_logout` queues behind it) while three control threads hammer the PTZ path.
    /// Every control submitted after the first transition has been released and before the
    /// second has finished must be refused as `busy`: a control that executes there means
    /// it barged ahead of a queued writer. The probe runs the documented 60 rounds; a
    /// single non-busy control fails it (the reviewer measured 96 on the pre-fix tree).
    #[test]
    fn overlapping_transitions_never_let_a_control_execute() {
        const ROUNDS: usize = 60;
        let mut executed = 0usize;
        for round in 0..ROUNDS {
            let devices = Arc::new(SlowTransitionDevices::default());
            let engine = Arc::new(SlowStopEngine::default());
            let state = overlap_state(&devices, &engine);

            let stopping = {
                let state = state.clone();
                std::thread::spawn(move || state.engine_stop())
            };
            wait_gate(&engine.stop_entered());

            // The second transition queues behind the first.
            let logging_out = {
                let state = state.clone();
                std::thread::spawn(move || state.account_logout())
            };
            // The first transition holds the guard; give the second time to queue on it.
            std::thread::sleep(std::time::Duration::from_millis(20));

            let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let logout_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let executed_here = Arc::new(AtomicUsize::new(0));
            let mut storm = Vec::new();
            for _ in 0..3 {
                let control_state = state.clone();
                let thread_released = Arc::clone(&released);
                let thread_done = Arc::clone(&logout_done);
                let thread_executed = Arc::clone(&executed_here);
                storm.push(std::thread::spawn(move || {
                    while !thread_done.load(Ordering::SeqCst) {
                        let result = control_state.ptz_move("cam_demo", 1.0, 0.0, 0.0);
                        if thread_released.load(Ordering::SeqCst)
                            && !thread_done.load(Ordering::SeqCst)
                        {
                            match result {
                                Ok(_) => {
                                    thread_executed.fetch_add(1, Ordering::SeqCst);
                                }
                                Err(IpcError::CameraControl {
                                    reason: CameraControlFailure::Busy,
                                }) => {}
                                Err(other) => panic!("unexpected control error: {other:?}"),
                            }
                        }
                    }
                }));
            }
            released.store(true, Ordering::SeqCst);
            open_gate(&engine.stop_release());
            stopping.join().expect("stop thread").expect("engine stop");
            // Wait until the queued logout owns the write guard (and is held inside it).
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !is_gate_open(&devices.logout_entered) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the queued transition never started (round {round})"
                );
                std::thread::yield_now();
            }
            logout_done.store(true, Ordering::SeqCst);
            for thread in storm {
                thread.join().expect("storm thread");
            }
            executed += executed_here.load(Ordering::SeqCst);
            open_gate(&devices.logout_release());
            logging_out
                .join()
                .expect("logout thread")
                .expect("account logout");
        }
        assert_eq!(
            executed, 0,
            "controls executed while a transition was active or queued"
        );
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
    fn settings_device_order_persists_across_a_store_restart_and_legacy_files_load() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().join("settings.json");
        let first =
            state_with_persisted_settings(Arc::new(StubDevices::default()), Some(path.clone()));
        assert!(
            first
                .settings_get()
                .expect("settings")
                .device_order
                .is_empty(),
            "a fresh profile starts with no remembered order"
        );
        let mut settings = first.settings_get().expect("settings");
        settings.device_order = vec!["demo-cam-02".into(), "demo-cam-01".into()];
        let saved = first.settings_set(settings).expect("save the order");
        assert_eq!(saved.device_order, vec!["demo-cam-02", "demo-cam-01"]);
        // A refused order must not replace what is stored.
        let mut duplicate = first.settings_get().expect("settings");
        duplicate.device_order.push("demo-cam-01".into());
        assert_eq!(
            first.settings_set(duplicate).unwrap_err(),
            IpcError::invalid("settings.deviceOrder", "duplicate")
        );
        assert_eq!(
            first.settings_get().expect("settings").device_order,
            vec!["demo-cam-02", "demo-cam-01"]
        );
        drop(first);

        let restarted =
            state_with_persisted_settings(Arc::new(StubDevices::default()), Some(path.clone()));
        assert_eq!(
            restarted.settings_get().expect("settings").device_order,
            vec!["demo-cam-02", "demo-cam-01"],
            "the order is restored by the same settings store after a restart"
        );
        drop(restarted);

        // A file written before C25 has no `deviceOrder` key. It must load as a normal
        // document (empty order) instead of being treated as corrupt and reset to defaults.
        std::fs::write(
            &path,
            r#"{
                "locale": "en_us",
                "theme": "light",
                "defaultMuted": false,
                "rememberLayout": true,
                "autoLayout": false,
                "zoomPercent": 120,
                "snapshotDir": null,
                "recordingDir": null
            }"#,
        )
        .expect("write legacy settings");
        let legacy = state_with_persisted_settings(Arc::new(StubDevices::default()), Some(path));
        let loaded = legacy.settings_get().expect("legacy settings load");
        assert!(loaded.device_order.is_empty());
        assert_eq!(loaded.locale, Locale::EnUs);
        assert_eq!(loaded.zoom_percent, 120);
    }

    /// C25/O2: an invalid persisted order is repaired at startup, not left for
    /// `settings_get` to reject forever. Only the order is reset; other values survive, and
    /// the repair is written back so the next launch starts clean.
    #[test]
    fn startup_repairs_an_invalid_persisted_device_order_and_keeps_other_settings() {
        use serde_json::json;
        let cases = [
            (
                vec!["demo-cam-01".to_string(), "demo-cam-01".to_string()],
                "duplicate",
            ),
            (vec!["bad id".to_string()], "invalid characters"),
            (
                (0..=64)
                    .map(|index| format!("demo-cam-{index:02}"))
                    .collect::<Vec<String>>(),
                "more than 64",
            ),
        ];
        for (order, label) in cases {
            let root = tempfile::tempdir().expect("tempdir");
            let path = root.path().join("settings.json");
            let raw = json!({
                "locale": "en_us",
                "theme": "light",
                "defaultMuted": false,
                "rememberLayout": true,
                "autoLayout": false,
                "zoomPercent": 120,
                "snapshotDir": null,
                "recordingDir": null,
                "deviceOrder": order,
            });
            std::fs::write(&path, serde_json::to_vec_pretty(&raw).expect("json"))
                .expect("write settings");
            let state =
                state_with_persisted_settings(Arc::new(StubDevices::default()), Some(path.clone()));
            let loaded = state.settings_get().expect("repaired settings must load");
            assert!(loaded.device_order.is_empty(), "{label}");
            // Every other setting is preserved, not reset with the order.
            assert_eq!(loaded.locale, Locale::EnUs, "{label}");
            assert_eq!(loaded.theme, Theme::Light, "{label}");
            assert_eq!(loaded.zoom_percent, 120, "{label}");
            assert!(!loaded.auto_layout, "{label}");
            // The repair is on disk, so a restart does not need to repeat it.
            let stored: Settings = serde_json::from_slice(&std::fs::read(&path).expect("read"))
                .expect("stored settings");
            assert!(stored.device_order.is_empty(), "{label}");
            assert_eq!(stored.locale, Locale::EnUs, "{label}");
        }
    }

    /// C25/P2: the startup repair must key on the order field only. An unrelated invalid
    /// setting (zoom out of range) must not cost a valid remembered order, and the file stays
    /// untouched so the invalid setting is still visible to `settings_get`.
    #[test]
    fn startup_keeps_a_valid_device_order_when_another_setting_is_invalid() {
        use serde_json::json;
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().join("settings.json");
        let raw = json!({
            "locale": "en_us",
            "theme": "light",
            "defaultMuted": false,
            "rememberLayout": true,
            "autoLayout": false,
            "zoomPercent": 10,
            "snapshotDir": null,
            "recordingDir": null,
            "deviceOrder": ["demo-cam-02", "demo-cam-01"],
        });
        std::fs::write(&path, serde_json::to_vec_pretty(&raw).expect("json"))
            .expect("write settings");
        let state =
            state_with_persisted_settings(Arc::new(StubDevices::default()), Some(path.clone()));
        // The unrelated invalid zoom still fails the shape check...
        assert!(state.settings_get().is_err());
        // ...but the valid order was not cleared or rewritten.
        let stored: Settings = serde_json::from_slice(&std::fs::read(&path).expect("read"))
            .expect("stored settings");
        assert_eq!(stored.device_order, vec!["demo-cam-02", "demo-cam-01"]);
        assert_eq!(stored.zoom_percent, 10);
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

    #[test]
    fn registered_stream_facts_report_the_model_and_the_dial_path_only() {
        // C21: a LAN camera, a cloud-relay (hostless) camera, a second lens and a non-Xiaomi
        // source. The stream id (which embeds the device id) is not part of the facts.
        assert_eq!(
            AppState::registered_stream_facts(
                "xiaomi://12345:cn@192.168.1.50?did=device-secret&model=chuangmi.camera.038a2"
            ),
            (Some("chuangmi.camera.038a2"), Some(true))
        );
        assert_eq!(
            AppState::registered_stream_facts(
                "xiaomi://12345:cn@?did=device-secret&model=chuangmi.camera.038a2&channel=2"
            ),
            (Some("chuangmi.camera.038a2"), Some(false))
        );
        assert_eq!(
            AppState::registered_stream_facts("rtsp://127.0.0.1:8554/h264"),
            (None, None)
        );
        assert_eq!(
            AppState::registered_stream_facts("xiaomi://12345:cn@192.168.1.50?did=device-secret"),
            (None, Some(true))
        );
    }

    #[test]
    fn only_product_code_shaped_models_reach_the_record() {
        // C21-R03: the plan builder already refuses unsafe models, but the record must not
        // depend on it — an address, free text, a long number or an overlong value is `-`.
        let model_of = |model: &str| {
            AppState::registered_stream_facts(&format!(
                "xiaomi://12345:cn@192.168.1.50?did=device-secret&model={model}"
            ))
            .0
            .map(str::to_string)
        };
        assert_eq!(model_of("chuangmi.camera.038a2").as_deref(), Some("chuangmi.camera.038a2"));
        assert_eq!(model_of("isa.camera.hlmax_v2+eu").as_deref(), Some("isa.camera.hlmax_v2+eu"));
        for hostile in [
            "192.168.1.5",
            "10.0.0.1.254",
            "My home address",
            "user:pass@10.0.0.1",
            "1234567890123",
            "a".repeat(65).as_str(),
            "",
        ] {
            assert_eq!(model_of(hostile), None, "{hostile:?}");
        }
        assert_eq!(recordable_model("1234"), Some("1234"), "a short number is a code");    }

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
