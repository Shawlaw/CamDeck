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
    AppOrigin, IpcError, IpcResult, Layout, PickKind, Settings, WindowState,
};
use camdeck_desktop::ipc::WindowControl;
use camdeck_desktop::player::{DesktopPlayer, PlayerBridge, PlayerLifecycle, UnintegratedPlayer};
use camdeck_desktop::server::{BoundUiServer, SharedEngineOrigin, UiServer};
use camdeck_desktop::services::device::DeviceService;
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

            // 3. Device + engine services (feature/env gated synthetic data).
            let (devices, engine) = build_services(&origin.origin);
            let engine_origin = SharedEngineOrigin::default();
            let (players, lifecycle) = build_players(Arc::clone(&engine));

            // 4. Start the engine BEFORE the CSP/control server exists: the exact engine
            //    origin must be known when the asset server builds its policy. A start
            //    failure is surfaced to the UI as the engine-down banner; it never blocks
            //    the window.
            if let Err(error) = engine.start() {
                eprintln!("camdeck-desktop: engine start reported {error:?}");
            }
            let current_engine_origin = engine.origin();
            engine_origin.set(current_engine_origin.clone());
            if let Some(origin) = &current_engine_origin {
                eprintln!("camdeck-desktop: engine origin={origin}");
            }
            let mut state = AppState::new(origin.clone(), devices, engine.clone(), players, settings, layout);
            if let Some(lifecycle) = lifecycle {
                state = state.with_lifecycle(lifecycle);
            }
            let stream_ids = stream_ids_from_env();
            if let Err(error) = state.set_registered_streams(stream_ids.clone()) {
                eprintln!("camdeck-desktop: stream registration reported {error:?}");
            }
            eprintln!(
                "camdeck-desktop: data_source={:?} channel={} streams={}",
                state.data_source(),
                camdeck_desktop::buildinfo::app_channel(),
                stream_ids.len()
            );

            // 5. Serve assets + the same-origin control API. The CSP is rebuilt per
            //    response from the current exact app/engine origins.
            let windows: Arc<dyn WindowControl> =
                Arc::new(TauriWindowControl::new(app.handle().clone()));
            let control = Arc::new(IpcControl::new(state.clone(), windows));
            let source = Arc::new(TauriAssetSource::new(app.handle().clone()));
            let server = bound
                .serve(source, control, engine_origin.clone())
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
                    let status = state.engine_status().unwrap_or_else(|_| {
                        camdeck_desktop::ipc::types::EngineStatus {
                            state: camdeck_desktop::ipc::types::EngineState::Unavailable,
                            reason: Some(
                                camdeck_desktop::ipc::types::EngineReason::SupervisorNotIntegrated,
                            ),
                            port: None,
                        }
                    });
                    let csp_origin = if matches!(
                        status.state,
                        camdeck_desktop::ipc::types::EngineState::Ready
                    ) {
                        status
                            .port
                            .map(|port| format!("http://127.0.0.1:{port}"))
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

/// Builds the device service and the engine control seam.
///
/// * `mock-backend` (feature, never in release): synthetic devices + mock engine.
/// * debug + `CAMDECK_E2E=1`: synthetic devices (nine online H.264 tiles) + the **real**
///   engine supervisor from `CAMDECK_ENGINE_BIN` — the C08 loopback E2E posture.
/// * otherwise: unavailable device service + the real supervisor when a binary is
///   configured, else the honest "not integrated" engine stub.
fn build_services(ui_origin: &str) -> (Arc<dyn DeviceService>, Arc<dyn EngineControl>) {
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
        );
    }
    #[cfg(not(feature = "mock-backend"))]
    {
        use camdeck_desktop::services::device::{
            MockDeviceService, MockScenario, UnavailableDeviceService,
        };
        let synthetic_devices = e2e_mode().then(|| {
            let scenario = MockScenario::from_env(mock_scenario_raw().as_deref());
            Arc::new(MockDeviceService::new(scenario)) as Arc<dyn DeviceService>
        });
        let devices: Arc<dyn DeviceService> =
            synthetic_devices.unwrap_or_else(|| Arc::new(UnavailableDeviceService));
        let engine: Arc<dyn EngineControl> = match engine_launch_config(ui_origin) {
            Some(config) => match SupervisorEngine::new(config) {
                Ok(engine) => Arc::new(engine),
                Err(error) => {
                    eprintln!("camdeck-desktop: supervisor init failed: {error:?}");
                    Arc::new(UnintegratedEngine::new())
                }
            },
            None => Arc::new(UnintegratedEngine::new()),
        };
        (devices, engine)
    }
}

/// Builds the player bridge + lifecycle. The real implementation needs the engine seam.
fn build_players(
    engine: Arc<dyn EngineControl>,
) -> (
    Arc<dyn PlayerBridge>,
    Option<Arc<dyn PlayerLifecycle>>,
) {
    #[cfg(feature = "mock-backend")]
    {
        let mock = Arc::new(camdeck_desktop::player::MockPlayer);
        return (
            mock.clone() as Arc<dyn PlayerBridge>,
            Some(mock as Arc<dyn PlayerLifecycle>),
        );
    }
    #[cfg(not(feature = "mock-backend"))]
    {
        // The real player service needs a supervisor that can mint tokens. When the engine
        // seam is the placeholder the app stays honest: capability/stats commands return a
        // typed "not integrated" error instead of a fake token.
        if engine.origin().is_none() && engine.session_key().is_none() {
            if !e2e_mode() {
                return (
                    Arc::new(UnintegratedPlayer) as Arc<dyn PlayerBridge>,
                    Some(Arc::new(UnintegratedPlayer) as Arc<dyn PlayerLifecycle>),
                );
            }
        }
        match DesktopPlayer::new(engine) {
            Ok(player) => {
                let player = Arc::new(player);
                (
                    player.clone() as Arc<dyn PlayerBridge>,
                    Some(player as Arc<dyn PlayerLifecycle>),
                )
            }
            Err(error) => {
                eprintln!("camdeck-desktop: player init failed: {error:?}");
                (
                    Arc::new(UnintegratedPlayer) as Arc<dyn PlayerBridge>,
                    Some(Arc::new(UnintegratedPlayer) as Arc<dyn PlayerLifecycle>),
                )
            }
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

/// Builds the supervisor launch configuration from environment variables.
///
/// `CAMDECK_ENGINE_BIN` selects the real engine (absolute path). `CAMDECK_E2E_STREAMS` is
/// a JSON object `{ "<streamId>": "rtsp://127.0.0.1:<camera_port>/<name>" }` that the
/// debug-only E2E driver uses to register synthetic loopback streams. `CAMDECK_FFMPEG_BIN`
/// pins an absolute ffmpeg for snapshots. All values are validated by the engine config
/// renderer (loopback RTSP only, absolute paths only).
fn engine_launch_config(ui_origin: &str) -> Option<EngineLaunchConfig> {
    // C08-R04: `CAMDECK_ENGINE_BIN` would otherwise be an arbitrary absolute-binary spawn
    // surface (`exec`) controllable from the environment in a shipped build. It is a
    // developer/evidence seam only; release builds start no engine from the environment
    // (engine packaging/launch is C11's decision).
    #[cfg(not(debug_assertions))]
    {
        let _ = ui_origin;
        return None;
    }
    #[cfg(debug_assertions)]
    {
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
        .map(|streams| streams.into_iter().map(|stream| stream.stream_id().to_string()).collect())
        .unwrap_or_default()
}
