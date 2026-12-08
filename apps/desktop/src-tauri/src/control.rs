//! Bridge from the loopback control endpoint to the typed IPC core.
//!
//! The server owns an `Arc<dyn ControlHandler>`; this type joins the shell [`AppState`]
//! with the [`WindowControl`] implementation (Tauri window in production, a fake in
//! tests) and delegates to [`crate::ipc::dispatch`]. Keeping the bridge separate means the
//! HTTP layer, the command bodies and the window seam are each testable in isolation.

use std::sync::Arc;

use serde_json::Value;

use crate::ipc::{dispatch, WindowControl};
use crate::server::{ControlHandler, QrImageProvider};
use crate::state::AppState;

/// Production control handler.
pub struct IpcControl {
    state: AppState,
    windows: Arc<dyn WindowControl>,
}

impl IpcControl {
    /// Creates the handler for one app instance.
    pub fn new(state: AppState, windows: Arc<dyn WindowControl>) -> Self {
        Self { state, windows }
    }
}

impl ControlHandler for IpcControl {
    fn handle(&self, command: &str, payload: &Value) -> String {
        dispatch(&self.state, self.windows.as_ref(), command, payload)
    }
}

impl QrImageProvider for IpcControl {
    fn qr_png(&self, session_id: &str) -> Option<Vec<u8>> {
        // Any typed failure (unknown/expired session, allowlist refusal, transport error)
        // is a plain 404 to the renderer: no error text, no redirect, no cross-origin image.
        self.state.qr_png(session_id).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{MockEngine, MockEngineScenario};
    use crate::ipc::types::IpcResult;
    use crate::ipc::types::{AppOrigin, IpcError, OriginAllocation, PickKind, WindowState};
    use crate::services::device::UnavailableDeviceService;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeWindows {
        fullscreen: Mutex<bool>,
    }

    impl WindowControl for FakeWindows {
        fn set_fullscreen(&self, enabled: bool) -> IpcResult<WindowState> {
            *self.fullscreen.lock().unwrap() = enabled;
            Ok(WindowState {
                fullscreen: enabled,
            })
        }

        fn pick_directory(&self, kind: PickKind) -> IpcResult<PathBuf> {
            Err(IpcError::Cancelled { kind })
        }
    }

    fn control() -> (IpcControl, Arc<FakeWindows>) {
        let windows = Arc::new(FakeWindows::default());
        let state = AppState::in_memory(
            AppOrigin {
                origin: "http://127.0.0.1:54000".to_string(),
                scheme: "http".to_string(),
                host: "127.0.0.1".to_string(),
                port: 54000,
                allocation: OriginAllocation::Ephemeral,
            },
            Arc::new(UnavailableDeviceService),
            Arc::new(MockEngine::new(MockEngineScenario::Ready)),
            Arc::new(crate::player::MockPlayer),
        );
        (
            IpcControl::new(state, windows.clone() as Arc<dyn WindowControl>),
            windows,
        )
    }

    #[test]
    fn control_handler_returns_an_envelope_for_every_command_layer() {
        let (control, windows) = control();
        let ok: Value = serde_json::from_str(&control.handle("app_origin", &Value::Null)).unwrap();
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["data"]["port"], 54000);

        let refused: Value =
            serde_json::from_str(&control.handle("not_a_command", &json!({}))).unwrap();
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["error"]["code"], "invalid_argument");

        let fullscreen: Value = serde_json::from_str(
            &control.handle("window_set_fullscreen", &json!({"enabled": true})),
        )
        .unwrap();
        assert_eq!(fullscreen["data"]["fullscreen"], true);
        assert!(*windows.fullscreen.lock().unwrap());
    }
}
