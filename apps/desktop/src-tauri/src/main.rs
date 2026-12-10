// CamDeck Fork desktop shell entry point.
//
// Shipping origin strategy (ADR-0004 §3.8, measured in C03 §2.6): the UI is served from a
// loopback HTTP origin by an in-process server, NOT from `tauri://localhost` /
// `http://tauri.localhost`. The engine's loopback middleware rejects those origins with
// `403 forbidden origin` / `403 forbidden cross-site request`; the middleware is never
// weakened. Tauri still bundles the assets and owns the window.
//
// Renderer→core channel: the loopback page does not call Tauri IPC. Tauri treats that
// page as `Origin::Remote`, so `invoke` would need a capability naming the page origin —
// impossible to pin for an ephemeral port, and a standing grant if widened. The same
// loopback server therefore exposes `POST /api/ipc` with the typed command surface. No
// Tauri capability is granted to the page at all.
//
// Startup order (C08, ADR-0004 §3.8/§5.3): the loopback origin is allocated FIRST, then
// the engine supervisor is started with that exact origin as its CORS `api.origin`, then
// the asset/control server is started with the exact engine origin in the CSP, and only
// then is the window created. The engine monitor keeps the CSP's engine origin current
// across bounded engine restarts (the port changes on restart).
//
// Synthetic data: the `mock-backend` feature (never enabled in release) serves the demo
// device list. For the C08 loopback E2E a debug build additionally honours
// `CAMDECK_E2E=1` (synthetic device list) plus `CAMDECK_E2E_STREAMS`,
// `CAMDECK_ENGINE_BIN` and `CAMDECK_FFMPEG_BIN`. Release builds ignore all four.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::Manager;

use camdeck_desktop::assets::TauriAssetSource;
use camdeck_desktop::control::IpcControl;
use camdeck_desktop::engine::{
    EngineControl, EngineLaunchConfig, SupervisorEngine, UnintegratedEngine,
};
use camdeck_desktop::ipc::types::{
    AppOrigin, DataSource, IpcError, IpcResult, Layout, PickKind, Settings, WindowState,
};
use camdeck_desktop::ipc::WindowControl;
use camdeck_desktop::player::build_player_seam;
use camdeck_desktop::recording::{DesktopRecording, RecordingControl};
use camdeck_desktop::sd::{DesktopSd, SdControl};
use camdeck_desktop::server::{BoundUiServer, QrImageProvider, SharedEngineOrigin, UiServer};
use camdeck_desktop::services::account::CloudAccountService;
use camdeck_desktop::services::device::DeviceService;
use camdeck_desktop::services::session_diagnostics::{ipc_error_code, record_event, LogField};
use camdeck_desktop::services::store::{state_file, JsonStore};
use camdeck_desktop::state::{default_layout, AppState};

/// Holds the UI server so it can be stopped on window close / app exit.
struct ServerHandle(Mutex<Option<UiServer>>);

/// Workers owned by the app: engine monitor + background state handles.
struct RuntimeHandle {
    /// Stops the monitor loop on shutdown.
    stop: Arc<std::sync::atomic::AtomicBool>,
    /// Shared exact engine origin used to rebuild the CSP per response.
    engine_origin: SharedEngineOrigin,
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            // C08-R04: the UI-port override is a developer seam and does not exist in a
            // release build (no environment-controlled listener port).
            #[cfg(debug_assertions)]
            let preferred_port = match std::env::var("CAMDECK_UI_PORT") {
                Ok(raw) => match raw.trim().parse::<u16>() {
                    Ok(port) if port > 0 => Some(port),
                    _ => {
                        eprintln!("camdeck-desktop: ignoring invalid CAMDECK_UI_PORT={raw:?}");
                        None
                    }
                },
                Err(_) => None,
            };
            #[cfg(not(debug_assertions))]
            let preferred_port: Option<u16> = None;

            // 1. Allocate the loopback port. The origin is fixed for this process; the
            //    engine CORS origin and the CSP are derived from it.
            let bound = BoundUiServer::bind(preferred_port)
                .map_err(|err| format!("loopback UI server failed to bind: {err}"))?;
            let origin = AppOrigin {
                origin: bound.origin().to_string(),
                scheme: "http".to_string(),
                host: "127.0.0.1".to_string(),
                port: bound.port(),
                allocation: bound.allocation(),
            };
            eprintln!(
                "camdeck-desktop: ui origin={} allocation={:?}",
                origin.origin, origin.allocation
            );

            // 2. Shell-owned persisted state (settings/layout), validated before use.
            let config_dir = app.path().app_config_dir().ok();
            // Operational metadata for the local try build / runbook: the UI origin is not a
            // secret and writing it lets `scripts/try/run-camdeck.ps1` print the URL it must
            // open. The process still binds an ephemeral port; nothing here is an input.
            if let Some(dir) = config_dir.as_deref() {
                let _ = std::fs::create_dir_all(dir);
                // C16d: install the redacted device/cloud-failure log next to the other
                // shell-owned files so a refused device list leaves evidence behind.
                camdeck_desktop::services::device_diagnostics::install(dir);
                // C17: install the bounded/rotated player + engine lifecycle log. This is
                // the record that answers "did my camera stream freeze": the engine's own
                // stdout/stderr and every playback phase transition go into it.
                camdeck_desktop::services::session_diagnostics::install(dir);
                if let Err(error) = std::fs::write(dir.join("ui-origin.txt"), &origin.origin) {
                    eprintln!("camdeck-desktop: could not record ui origin: {error}");
                }
            }
            // C17: one startup record so the log always explains which build/player ran, even
            // when the window never shows a frame.
            camdeck_desktop::services::session_diagnostics::record_event(
                "shell",
                "app_start",
                &[
                    (
                        "channel",
                        camdeck_desktop::services::session_diagnostics::LogField::Text(
                            camdeck_desktop::buildinfo::app_channel(),
                        ),
                    ),
                    (
                        "diagnostics_file",
                        camdeck_desktop::services::session_diagnostics::LogField::Text(
                            camdeck_desktop::services::session_diagnostics::file_name(),
                        ),
                    ),
                ],
            );
            let settings = JsonStore::<Settings>::load(
                state_file(config_dir.as_deref(), "settings.json"),
                "settings",
            );
            let layout = JsonStore::<Layout>::load(
                state_file(config_dir.as_deref(), "layout.json"),
                "layout",
            );
            if camdeck_desktop::ipc::types::validate_layout(&layout.get()).is_err() {
                let _ = layout.set(
                    default_layout(),
                    camdeck_desktop::ipc::types::PersistOperation::SaveLayout,
                );
            }

            // 3. Device + engine services (feature/env gated synthetic data; otherwise the
            //    real Xiaomi cloud account service on top of `crates/micloud`).
            let (devices, engine, cloud_account) =
                build_services(&origin.origin, config_dir.as_deref());
            let engine_origin = SharedEngineOrigin::default();
            // C16f: the player is chosen structurally (real supervisor present in the build),
            // not from `origin()/session_key()`. At this point the engine has not started yet —
            // the account plan must be applied to the engine before its first spawn — so a
            // runtime-state check always selected the unintegrated placeholder in release.
            let (players, lifecycle, player_choice) = build_player_seam(Arc::clone(&engine));
            // C09b: recording capture and SD playback are core services over the same
            // engine seam. They fail closed with typed errors when the engine placeholder
            // (no origin/session key) is in use.
            let recording: Arc<dyn RecordingControl> =
                Arc::new(DesktopRecording::new(Arc::clone(&engine)));
            let sd: Option<Arc<dyn SdControl>> = DesktopSd::new(Arc::clone(&engine))
                .ok()
                .map(|service| Arc::new(service) as Arc<dyn SdControl>);

            // 4. Build the state first, restore the stored account session, apply it to the
            //    engine and only then start the engine: the account pass token and the
            //    camera stream registrations are delivered in the in-memory YAML that the
            //    supervisor writes to the child's inherited stdin at spawn.
            let mut state = AppState::new(
                origin.clone(),
                devices,
                engine.clone(),
                players,
                settings,
                layout,
            );
            if let Some(lifecycle) = lifecycle {
                state = state.with_lifecycle(lifecycle);
            }
            state = state.with_recording(recording);
            if let Some(sd) = sd {
                state = state.with_sd(sd);
            }
            if let Some(account) = &cloud_account {
                let outcome = account.restore();
                // C21: the restore result used to exist only on stderr, which a release build
                // has no console for; the same fact now reaches the diagnostics record.
                let (result, code) = match &outcome {
                    Ok(Some(_)) => ("restored", None),
                    Ok(None) => ("none", None),
                    Err(error) => ("error", Some(ipc_error_code(error))),
                };
                record_event(
                    "shell",
                    "account_restore",
                    &[
                        ("result", LogField::Text(result)),
                        (
                            "code",
                            match &code {
                                Some(code) => LogField::Text(code),
                                None => LogField::Text("-"),
                            },
                        ),
                    ],
                );
                match outcome {
                    Ok(Some(_account)) => {
                        eprintln!("camdeck-desktop: restored a stored account session")
                    }
                    Ok(None) => eprintln!("camdeck-desktop: no stored account session"),
                    Err(error) => eprintln!("camdeck-desktop: account restore reported {error:?}"),
                }
            }
            // C09B-R03: recover a previous process's interrupted recording before any new
            // writer can open the directory (only stale `.part` files are touched).
            match state.recover_recordings() {
                Ok(0) => {}
                Ok(count) => {
                    record_event(
                        "shell",
                        "recording_recovery",
                        &[("recovered", LogField::Num(u64::from(count)))],
                    );
                    eprintln!(
                        "camdeck-desktop: recovered {count} interrupted recording(s) as incomplete"
                    );
                }
                Err(camdeck_desktop::ipc::types::IpcError::NotPicked { .. }) => {}
                Err(error) => {
                    record_event(
                        "shell",
                        "recording_recovery",
                        &[
                            ("recovered", LogField::Num(0)),
                            ("code", LogField::Text(&ipc_error_code(&error))),
                        ],
                    );
                    eprintln!("camdeck-desktop: recording recovery reported {error:?}");
                }
            }
            let stream_ids = stream_ids_from_env();
            if !stream_ids.is_empty() {
                if let Err(error) = state.set_registered_streams(stream_ids.clone()) {
                    eprintln!("camdeck-desktop: stream registration reported {error:?}");
                }
            }
            if cloud_account.is_some() {
                state.reconcile_account_with_engine();
            } else if let Err(error) = engine.start() {
                eprintln!("camdeck-desktop: engine start reported {error:?}");
            }
            let current_engine_origin = engine.origin();
            engine_origin.set(current_engine_origin.clone());
            if let Some(origin) = &current_engine_origin {
                eprintln!("camdeck-desktop: engine origin={origin}");
            }
            // C16f diagnostic: state the resolved player implementation and how many stream
            // ids it holds. A release run that registers zero streams now says so explicitly
            // (and the stream-plan line above says whether that is the cloud's shape or a
            // mapping failure).
            eprintln!(
                "camdeck-desktop: {}",
                camdeck_desktop::player::player_diagnostic_line(
                    player_choice,
                    state.registered_stream_count()
                )
            );
            // C17: persist the same fact in the diagnostics log (a release build has no
            // console), so "the tile never played" always has a starting point.
            camdeck_desktop::services::session_diagnostics::record_event(
                "shell",
                "player_resolved",
                &[
                    (
                        "player",
                        camdeck_desktop::services::session_diagnostics::LogField::Text(
                            player_choice.name(),
                        ),
                    ),
                    (
                        "registered_streams",
                        camdeck_desktop::services::session_diagnostics::LogField::Num(
                            state.registered_stream_count() as u64,
                        ),
                    ),
                ],
            );
            eprintln!(
                "camdeck-desktop: data_source={:?} channel={} streams={}",
                state.data_source(),
                camdeck_desktop::buildinfo::app_channel(),
                state.registered_stream_count()
            );
            // C21: the same startup fact in the record (a release build has no console).
            record_event(
                "shell",
                "data_source",
                &[
                    (
                        "source",
                        LogField::Text(match state.data_source() {
                            DataSource::Live => "live",
                            DataSource::Mock => "mock",
                        }),
                    ),
                    (
                        "channel",
                        LogField::Text(camdeck_desktop::buildinfo::app_channel()),
                    ),
                    (
                        "streams",
                        LogField::Num(state.registered_stream_count() as u64),
                    ),
                ],
            );

            // 5. Serve assets + the same-origin control API + the same-origin QR image.
            //    The CSP is rebuilt per response from the current exact app/engine origins.
            let windows: Arc<dyn WindowControl> =
                Arc::new(TauriWindowControl::new(app.handle().clone()));
            let control = Arc::new(IpcControl::new(state.clone(), windows));
            let qr: Arc<dyn QrImageProvider> = control.clone();
            let source = Arc::new(TauriAssetSource::new(app.handle().clone()));
            let server = bound
                .serve(source, control, qr, engine_origin.clone())
                .map_err(|err| format!("loopback UI server failed to start: {err}"))?;
            app.manage(state);
            app.manage(ServerHandle(Mutex::new(Some(server))));

            // 6. Engine monitor: keeps the CSP origin current across supervisor restarts
            //    and pushes engine-status / Close / RefreshCapability directives.
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            spawn_engine_monitor(
                app.handle().clone(),
                Arc::clone(&engine),
                engine_origin.clone(),
                Arc::clone(&stop),
            );
            app.manage(RuntimeHandle {
                stop,
                engine_origin,
            });

            // 7. Window: navigation locked to the exact loopback origin/port.
            let url: tauri::Url = origin
                .origin
                .parse()
                .map_err(|err| format!("invalid loopback origin: {err}"))?;
            let expected_origin = origin.origin.clone();
            let expected_port = origin.port;
            let window =
                tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::External(url))
                    .title("CamDeck Fork")
                    .inner_size(1360.0, 860.0)
                    .min_inner_size(960.0, 640.0)
                    .resizable(true)
                    .center()
                    // Dark background before the first paint: no white flash.
                    .background_color(tauri::window::Color(11, 15, 20, 255))
                    .on_navigation(move |url| {
                        let allowed = url.scheme() == "http"
                            && url.host_str() == Some("127.0.0.1")
                            && url.port() == Some(expected_port)
                            && url.as_str().starts_with(&expected_origin);
                        if !allowed {
                            eprintln!("camdeck-desktop: blocked navigation to {url}");
                        }
                        allowed
                    })
                    .build()?;
            window.set_focus().ok();
            eprintln!("camdeck-desktop: window created label=main");
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                // Window close must release engine/child processes; shutdown is idempotent
                // and also runs on the exit-requested/exit paths below.
                shutdown(window.app_handle());
            }
        })
        .build(tauri::generate_context!())
        .expect("failed to build CamDeck Fork desktop app")
        .run(|app_handle, event| match event {
            tauri::RunEvent::ExitRequested { .. } => shutdown(app_handle),
            tauri::RunEvent::Exit => shutdown(app_handle),
            _ => {}
        });
}

/// Releases the engine and the loopback server. Idempotent; called on the close-request,
/// exit-request and exit paths so no child process or listening socket outlives the UI.
fn shutdown(app: &tauri::AppHandle) {
    if let Some(runtime) = app.try_state::<RuntimeHandle>() {
        runtime
            .stop
            .store(true, std::sync::atomic::Ordering::Relaxed);
        runtime.engine_origin.set(None);
    }
    if let Some(state) = app.try_state::<AppState>() {
        if let Err(err) = state.shutdown() {
            eprintln!("camdeck-desktop: engine shutdown reported {err:?}");
        }
    }
    if let Some(handle) = app.try_state::<ServerHandle>() {
        let mut guard = handle.0.lock().expect("ui server handle lock");
        if let Some(mut server) = guard.take() {
            server.shutdown();
            eprintln!("camdeck-desktop: loopback UI server stopped");
        }
    }
}

/// Engine monitor loop: status → CSP origin + core→renderer directives.
fn spawn_engine_monitor(
    app: tauri::AppHandle,
    engine: Arc<dyn EngineControl>,
    shared_origin: SharedEngineOrigin,
    stop: Arc<std::sync::atomic::AtomicBool>,
) {
    std::thread::Builder::new()
        .name("camdeck-engine-monitor".to_string())
        .spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                // C08b-R01: the CSP source list and the `engine_status` IPC must be derived
                // from the SAME status snapshot. Reading `engine.origin()` separately could
                // publish an origin that disagrees with the status the renderer sees (e.g.
                // origin=None while status already reports the restarted port), which serves
                // a document whose CSP cannot reach the engine at all.
                if let Some(state) = app.try_state::<AppState>() {
                    let status =
                        state
                            .engine_status()
                            .unwrap_or(camdeck_desktop::ipc::types::EngineStatus {
                            state: camdeck_desktop::ipc::types::EngineState::Unavailable,
                            reason: Some(
                                camdeck_desktop::ipc::types::EngineReason::SupervisorNotIntegrated,
                            ),
                            port: None,
                        });
                    let csp_origin = if matches!(
                        status.state,
                        camdeck_desktop::ipc::types::EngineState::Ready
                    ) {
                        status.port.map(|port| format!("http://127.0.0.1:{port}"))
                    } else {
                        None
                    };
                    shared_origin.set(csp_origin);
                    state.note_engine_status(&status);
                } else {
                    shared_origin.set(engine.origin());
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        })
        .ok();
}

/// Host-window operations for the two commands that need the real window.
struct TauriWindowControl {
    app: tauri::AppHandle,
}

impl TauriWindowControl {
    fn new(app: tauri::AppHandle) -> Self {
        Self { app }
    }
}

impl WindowControl for TauriWindowControl {
    fn set_fullscreen(&self, enabled: bool) -> IpcResult<WindowState> {
        let window = self
            .app
            .get_webview_window("main")
            .ok_or_else(|| IpcError::Internal {
                reason: "window_missing".to_string(),
            })?;
        window
            .set_fullscreen(enabled)
            .map_err(|_| IpcError::Internal {
                reason: "fullscreen_failed".to_string(),
            })?;
        let fullscreen = window.is_fullscreen().unwrap_or(enabled);
        Ok(WindowState { fullscreen })
    }

    fn pick_directory(&self, kind: PickKind) -> IpcResult<PathBuf> {
        // The WebView never supplies a starting path; the native dialog is the only way
        // to choose a directory, and the result is allowlisted by `AppState`.
        let title = match kind {
            PickKind::Snapshot => "CamDeck Fork — choose snapshot folder",
            PickKind::Recording => "CamDeck Fork — choose recording folder",
        };
        match rfd::FileDialog::new().set_title(title).pick_folder() {
            Some(path) => Ok(path),
            None => Err(IpcError::Cancelled { kind }),
        }
    }
}

/// Builds the device service, the engine seam and (production only) the cloud account
/// service.
///
/// * `mock-backend` (feature, never in release): synthetic devices + mock engine.
/// * debug + `CAMDECK_E2E=1`: synthetic devices + the **real** engine supervisor from
///   `CAMDECK_ENGINE_BIN` — the C08 loopback E2E posture, no cloud egress.
/// * otherwise (the shipped path): the real Xiaomi cloud account service on top of
///   `crates/micloud` + the engine supervisor located next to the executable (release) or
///   from the developer environment (debug).
// The three service seams the shell needs (device list, engine, optional cloud account).
type BuiltServices = (
    Arc<dyn DeviceService>,
    Arc<dyn EngineControl>,
    Option<Arc<CloudAccountService>>,
);

fn build_services(ui_origin: &str, config_dir: Option<&std::path::Path>) -> BuiltServices {
    #[cfg(feature = "mock-backend")]
    {
        use camdeck_desktop::engine::{MockEngine, MockEngineScenario};
        use camdeck_desktop::services::device::{MockDeviceService, MockScenario};
        #[cfg(debug_assertions)]
        let raw = std::env::var("CAMDECK_MOCK_SCENARIO").ok();
        #[cfg(not(debug_assertions))]
        let raw: Option<String> = None;
        let scenario = MockScenario::from_env(raw.as_deref());
        let engine_scenario = if raw.as_deref() == Some("engine_down") {
            MockEngineScenario::Down
        } else {
            MockEngineScenario::Ready
        };
        return (
            Arc::new(MockDeviceService::new(scenario)),
            Arc::new(MockEngine::new(engine_scenario)),
            None,
        );
    }
    #[cfg(not(feature = "mock-backend"))]
    {
        use camdeck_desktop::services::device::{MockDeviceService, MockScenario};

        if e2e_mode() {
            let scenario = MockScenario::from_env(mock_scenario_raw().as_deref());
            let devices = Arc::new(MockDeviceService::new(scenario)) as Arc<dyn DeviceService>;
            return (devices, build_engine(ui_origin), None);
        }
        let cloud = build_cloud_account(config_dir);
        let devices: Arc<dyn DeviceService> = match &cloud {
            Some(service) => Arc::clone(service) as Arc<dyn DeviceService>,
            None => {
                use camdeck_desktop::services::device::UnavailableDeviceService;
                eprintln!("camdeck-desktop: cloud account service unavailable in this build");
                Arc::new(UnavailableDeviceService)
            }
        };
        (devices, build_engine(ui_origin), cloud)
    }
}

/// Builds the real Xiaomi cloud account service (production transport + OS secret store).
///
/// C16c: the session also gets the bounded, rotated, redacted login-diagnostics file sink in
/// the app config directory, so a failed real scan leaves a names-only artefact the owner can
/// paste without leaking a token.
fn build_cloud_account(config_dir: Option<&std::path::Path>) -> Option<Arc<CloudAccountService>> {
    use camdeck_desktop::services::login_diagnostics::FileLoginDiagnostics;
    use camdeck_micloud::device::DeviceProfileCatalog;
    use camdeck_micloud::http::ReqwestTransport;
    use camdeck_micloud::{AccountSession, SystemClock, Timeouts};

    // The shipped device-profile catalog (capabilities/dual-lens heuristics).
    let catalog = DeviceProfileCatalog::from_json(include_str!("../../../../device_profiles.json"))
        .unwrap_or_default();
    let timeouts = Timeouts::default();
    let transport = match ReqwestTransport::new(timeouts) {
        Ok(transport) => Arc::new(transport) as Arc<dyn camdeck_micloud::HttpTransport>,
        Err(error) => {
            eprintln!("camdeck-desktop: cloud transport init failed: {error:?}");
            return None;
        }
    };
    // Tokens persist only in the OS secret store; a failure is closed (no plaintext path).
    let store = camdeck_security::open_default_store(None);
    let mut session = AccountSession::new(
        store,
        transport,
        Arc::new(SystemClock),
        camdeck_micloud::Region::Cn,
        catalog,
    );
    if let Some(dir) = config_dir {
        let diagnostics = FileLoginDiagnostics::in_config_dir(dir);
        eprintln!(
            "camdeck-desktop: login diagnostics at {}",
            diagnostics.path().display()
        );
        session = session.with_login_diagnostics(Arc::new(diagnostics));
    }
    match CloudAccountService::new(session) {
        Ok(service) => Some(Arc::new(service)),
        Err(error) => {
            eprintln!("camdeck-desktop: account service init failed: {error:?}");
            None
        }
    }
}

/// Builds the real engine supervisor, or the honest placeholder when no binary is found.
fn build_engine(ui_origin: &str) -> Arc<dyn EngineControl> {
    match engine_launch_config(ui_origin) {
        Some(config) => {
            match SupervisorEngine::new(config) {
                Ok(engine) => {
                    record_event(
                        "shell",
                        "engine_selected",
                        &[("implementation", LogField::Text("supervisor"))],
                    );
                    // C17: engine lifecycle + captured stdout/stderr go into the same log.
                    Arc::new(engine.with_log_sink(
                        camdeck_desktop::services::session_diagnostics::engine_sink(),
                    ))
                }
                Err(error) => {
                    eprintln!("camdeck-desktop: supervisor init failed: {error:?}");
                    record_event(
                        "shell",
                        "engine_selected",
                        &[("implementation", LogField::Text("placeholder"))],
                    );
                    Arc::new(UnintegratedEngine::new())
                }
            }
        }
        None => {
            eprintln!("camdeck-desktop: no engine binary found next to the executable");
            record_event(
                "shell",
                "engine_selected",
                &[("implementation", LogField::Text("none"))],
            );
            Arc::new(UnintegratedEngine::new())
        }
    }
}

/// Debug-only mock scenario name (release builds never read the environment).
#[cfg(debug_assertions)]
fn mock_scenario_raw() -> Option<String> {
    std::env::var("CAMDECK_MOCK_SCENARIO").ok()
}

#[cfg(not(debug_assertions))]
fn mock_scenario_raw() -> Option<String> {
    None
}

/// Debug-only E2E posture toggle. Release builds always return `false`.
fn e2e_mode() -> bool {
    // C08-R04: the seam does not exist in release builds (the environment cannot switch a
    // shipped app into the synthetic device/stream posture).
    #[cfg(debug_assertions)]
    {
        std::env::var("CAMDECK_E2E").as_deref() == Ok("1")
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

/// Engine launch configuration: the production path locates the engine **next to the
/// executable**; debug builds may additionally point at a developer binary via
/// `CAMDECK_ENGINE_BIN` (release builds never read the environment).
///
/// Production layout (the try build and the future installer):
///
/// ```text
/// <app dir>/
///   camdeck-desktop.exe   (or the app bundle executable)
///   camdeck-engine.exe    (the pinned C10c engine, renamed)
///   ffmpeg.exe            (optional; snapshots only)
/// ```
///
/// The binary is always an absolute path inside the executable's directory; nothing is
/// resolved through `PATH` and an environment variable can never select a binary in a
/// shipped build.
fn engine_launch_config(ui_origin: &str) -> Option<EngineLaunchConfig> {
    #[cfg(debug_assertions)]
    {
        if let Some(config) = engine_launch_config_from_env(ui_origin) {
            return Some(config);
        }
    }
    engine_launch_config_next_to_exe(ui_origin)
}

/// Locates the engine next to the running executable (production path).
fn engine_launch_config_next_to_exe(ui_origin: &str) -> Option<EngineLaunchConfig> {
    let executable = std::env::current_exe().ok()?;
    let dir = executable.parent()?;
    let candidates = ["camdeck-engine.exe", "go2rtc.exe", "camdeck-engine"];
    let binary_path = candidates
        .iter()
        .map(|name| dir.join(name))
        .find(|candidate| candidate.is_file())?;
    // Only files inside the executable's own directory are accepted; `current_exe` is
    // canonical enough for this check and the supervisor re-validates the absolute path.
    if binary_path.parent() != Some(dir) {
        return None;
    }
    let ffmpeg = dir.join("ffmpeg.exe");
    let ffmpeg_bin = ffmpeg.is_file().then_some(ffmpeg);
    Some(EngineLaunchConfig {
        binary_path,
        app_origin: ui_origin.to_string(),
        streams: Vec::new(),
        ffmpeg_bin,
        work_dir: Some(dir.to_path_buf()),
    })
}

/// Debug-only developer override (`CAMDECK_ENGINE_BIN` / E2E streams / ffmpeg / workdir).
#[cfg(debug_assertions)]
fn engine_launch_config_from_env(ui_origin: &str) -> Option<EngineLaunchConfig> {
    let binary = std::env::var("CAMDECK_ENGINE_BIN").ok()?;
    let binary_path = PathBuf::from(binary.trim());
    if !binary_path.is_absolute() {
        eprintln!("camdeck-desktop: CAMDECK_ENGINE_BIN must be absolute; engine disabled");
        return None;
    }
    let streams = match stream_registrations_from_env() {
        Ok(streams) => streams,
        Err(error) => {
            eprintln!("camdeck-desktop: ignoring CAMDECK_E2E_STREAMS ({error:?})");
            Vec::new()
        }
    };
    let ffmpeg_bin = std::env::var("CAMDECK_FFMPEG_BIN")
        .ok()
        .map(|value| PathBuf::from(value.trim()))
        .filter(|path| path.is_absolute());
    let work_dir = std::env::var("CAMDECK_ENGINE_WORKDIR")
        .ok()
        .map(|value| PathBuf::from(value.trim()))
        .filter(|path| path.is_absolute());
    Some(EngineLaunchConfig {
        binary_path,
        app_origin: ui_origin.to_string(),
        streams,
        ffmpeg_bin,
        work_dir,
    })
}
fn stream_registrations_from_env() -> IpcResult<Vec<camdeck_engine::StreamRegistration>> {
    // C08-R04: synthetic stream registration is a debug/evidence seam only.
    #[cfg(not(debug_assertions))]
    {
        return Ok(Vec::new());
    }
    #[cfg(debug_assertions)]
    {
        let raw = match std::env::var("CAMDECK_E2E_STREAMS") {
            Ok(raw) => raw,
            Err(_) => return Ok(Vec::new()),
        };
        let parsed: serde_json::Value =
            serde_json::from_str(&raw).map_err(|_| IpcError::invalid("streams", "invalid_json"))?;
        let map = parsed
            .as_object()
            .ok_or_else(|| IpcError::invalid("streams", "expected_object"))?;
        let mut streams = Vec::new();
        for (stream_id, source) in map {
            let source = source
                .as_str()
                .ok_or_else(|| IpcError::invalid("streams", "expected_string"))?;
            streams.push(
                camdeck_engine::StreamRegistration::new(stream_id.clone(), source.to_string())
                    .map_err(|_| IpcError::invalid("streams", "invalid_stream"))?,
            );
        }
        Ok(streams)
    }
}

fn stream_ids_from_env() -> Vec<String> {
    stream_registrations_from_env()
        .map(|streams| {
            streams
                .into_iter()
                .map(|stream| stream.stream_id().to_string())
                .collect()
        })
        .unwrap_or_default()
}
