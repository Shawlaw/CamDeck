// CamDeck Fork desktop shell entry point.
//
// Shipping origin strategy (ADR-0004 §3.8, measured in C03 §2.6): the UI is served from
// a loopback HTTP origin by an in-process server, NOT from `tauri://localhost` /
// `http://tauri.localhost`. The engine's loopback middleware rejects those origins with
// `403 forbidden origin` / `403 forbidden cross-site request`; the middleware is never
// weakened. Tauri still bundles the assets and owns the window.
//
// Renderer→core channel (C04 gate review): the loopback page does not call Tauri IPC.
// Tauri treats that page as `Origin::Remote`, so `invoke` would need a capability naming
// the page origin — impossible to pin for an ephemeral port, and a standing grant if
// widened. The same loopback server therefore exposes `POST /api/ipc` with the typed
// command surface. No Tauri capability is granted to the page at all.
//
// Startup order matters for C08: the loopback origin is allocated first, then stored in
// `AppState` (exposed via the `app_origin` command). The engine supervisor must be
// started AFTER this point and configured with this exact origin as its CORS
// `api.origin`. Nothing in this shell ever changes the origin after startup.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tauri::Manager;

use camdeck_desktop::assets::TauriAssetSource;
use camdeck_desktop::control::IpcControl;
use camdeck_desktop::engine::EngineLifecycle;
use camdeck_desktop::ipc::types::{
    AppOrigin, IpcError, IpcResult, Layout, PickKind, Settings, WindowState,
};
use camdeck_desktop::ipc::WindowControl;
use camdeck_desktop::server::{BoundUiServer, UiServer};
use camdeck_desktop::services::device::DeviceService;
use camdeck_desktop::services::store::{state_file, JsonStore};
use camdeck_desktop::state::{default_layout, AppState};

/// Holds the UI server so it can be stopped on window close / app exit.
struct ServerHandle(Mutex<Option<UiServer>>);

fn main() {
    tauri::Builder::default()
        .setup(|app| {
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

            // 1. Allocate the loopback port. The origin is fixed for this process; C08
            //    derives the engine CORS allowlist from `app_origin`.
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

            // 3. Services (feature-gated mock, otherwise typed "not integrated" stubs).
            let (devices, engine) = build_services();
            let players: Arc<dyn camdeck_desktop::player::PlayerBridge> = build_players();
            let state = AppState::new(origin.clone(), devices, engine, players, settings, layout);
            eprintln!(
                "camdeck-desktop: data_source={:?} channel={}",
                state.data_source(),
                camdeck_desktop::buildinfo::app_channel()
            );

            // 4. Serve assets + the same-origin control API. The CSP is generated for this
            //    launch from the bound app origin ('self') and the exact engine origin.
            let windows: Arc<dyn WindowControl> =
                Arc::new(TauriWindowControl::new(app.handle().clone()));
            let control = Arc::new(IpcControl::new(state.clone(), windows));
            let source = Arc::new(TauriAssetSource::new(app.handle().clone()));
            let server = bound
                .serve(source, control, resolve_engine_origin())
                .map_err(|err| format!("loopback UI server failed to start: {err}"))?;
            app.manage(state);
            app.manage(ServerHandle(Mutex::new(Some(server))));

            // 5. Window: navigation locked to the exact loopback origin/port.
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

/// Builds the device service and engine lifecycle seam.
///
/// The `mock-backend` feature is opt-in (never a default feature, not enabled by release
/// builds). It provides synthetic data for UI development/tests; both services report
/// their provenance so the UI labels the session as mock.
fn build_services() -> (Arc<dyn DeviceService>, Arc<dyn EngineLifecycle>) {
    #[cfg(feature = "mock-backend")]
    {
        use camdeck_desktop::engine::{MockEngine, MockEngineScenario};
        use camdeck_desktop::services::device::{MockDeviceService, MockScenario};
        let raw = std::env::var("CAMDECK_MOCK_SCENARIO").ok();
        let scenario = MockScenario::from_env(raw.as_deref());
        let engine_scenario = if raw.as_deref() == Some("engine_down") {
            MockEngineScenario::Down
        } else {
            MockEngineScenario::Ready
        };
        (
            Arc::new(MockDeviceService::new(scenario)),
            Arc::new(MockEngine::new(engine_scenario)),
        )
    }
    #[cfg(not(feature = "mock-backend"))]
    {
        (
            Arc::new(camdeck_desktop::services::device::UnavailableDeviceService),
            Arc::new(camdeck_desktop::engine::UnintegratedEngine::new()),
        )
    }
}

/// Resolves the exact engine origin allowed by the CSP for this launch.
///
/// C08 supplies `CAMDECK_ENGINE_ORIGIN` once the supervisor has bound its port; C07's
/// mock build uses the synthetic mock origin so the shipped policy still contains an
/// exact origin rather than a loopback wildcard. An invalid value fails closed (no engine
/// origin allowed) and is logged.
fn resolve_engine_origin() -> Option<String> {
    if let Ok(raw) = std::env::var("CAMDECK_ENGINE_ORIGIN") {
        return match camdeck_desktop::server::normalize_engine_origin(&raw) {
            Some(origin) => Some(origin),
            None => {
                eprintln!(
                    "camdeck-desktop: ignoring invalid CAMDECK_ENGINE_ORIGIN={raw:?}; CSP allows no engine origin"
                );
                None
            }
        };
    }
    #[cfg(feature = "mock-backend")]
    {
        Some(format!(
            "http://127.0.0.1:{}",
            camdeck_desktop::engine::MOCK_ENGINE_PORT
        ))
    }
    #[cfg(not(feature = "mock-backend"))]
    {
        None
    }
}

/// Builds the player bridge seam (capability minting + stats intake).
fn build_players() -> Arc<dyn camdeck_desktop::player::PlayerBridge> {
    #[cfg(feature = "mock-backend")]
    {
        Arc::new(camdeck_desktop::player::MockPlayer)
    }
    #[cfg(not(feature = "mock-backend"))]
    {
        Arc::new(camdeck_desktop::player::UnintegratedPlayer)
    }
}
