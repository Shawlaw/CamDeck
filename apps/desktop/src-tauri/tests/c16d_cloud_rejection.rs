//! C16d: a refused device list reaches the renderer with its Xiaomi business code.
//!
//! The live defect was an IPC envelope with no reason:
//! `{"code":"cloud","detail":{"reason":"rejected"}}`. This test drives the **real** loopback
//! control surface (`POST /api/ipc`, same Host/Origin checks, same JSON envelope, same CSP
//! headers) with a device service that refuses exactly like the cloud client does, and
//! asserts the renderer receives the number and the bounded message.
//!
//! It also asserts the additive property: a failure with no business code (a timeout) keeps
//! exactly the old wire shape, so an older renderer is not broken by the new fields.
//!
//! No real account or cloud host is involved: the service is a local double and every value
//! is synthetic.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use camdeck_desktop::control::IpcControl;
use camdeck_desktop::engine::{MockEngine, MockEngineScenario};
use camdeck_desktop::ipc::types::{
    Account, AppOrigin, CloudFailure, Device, DeviceList, IpcError, IpcResult, OriginAllocation,
    PickKind, WindowState,
};
use camdeck_desktop::ipc::WindowControl;
use camdeck_desktop::server::{
    AssetSource, ControlHandler, QrImageProvider, ServedAsset, SharedEngineOrigin, UiServer,
};
use camdeck_desktop::services::account::ipc_from_cloud;
use camdeck_desktop::services::device::DeviceService;
use camdeck_desktop::state::AppState;
use camdeck_micloud::CloudError;

/// Device service that fails `list` with a scripted typed error.
struct RefusingDevices {
    error: IpcError,
}

impl DeviceService for RefusingDevices {
    fn source(&self) -> camdeck_desktop::ipc::types::DataSource {
        camdeck_desktop::ipc::types::DataSource::Live
    }

    fn list(&self, _refresh: bool) -> IpcResult<DeviceList> {
        Err(self.error.clone())
    }

    fn reconnect(&self, _device_id: &str) -> IpcResult<Device> {
        Err(self.error.clone())
    }

    fn switch_account(&self, _account_id: &str) -> IpcResult<Account> {
        Err(self.error.clone())
    }

    fn logout(&self) -> IpcResult<Account> {
        Err(self.error.clone())
    }

    fn session_status(&self) -> IpcResult<camdeck_desktop::ipc::types::AccountSessionStatus> {
        Ok(camdeck_desktop::ipc::types::AccountSessionStatus {
            signed_in: true,
            account: None,
            region: Some(camdeck_desktop::ipc::types::Region::Cn),
        })
    }
}

struct TestAssets;

impl AssetSource for TestAssets {
    fn get(&self, path: &str) -> Option<ServedAsset> {
        match path {
            "index.html" => Some(ServedAsset {
                bytes: b"<!doctype html><html><head></head><body><div id=\"app\"></div></body></html>".to_vec(),
                mime: "text/html; charset=utf-8".to_string(),
            }),
            _ => None,
        }
    }
}

struct FakeWindows;

impl WindowControl for FakeWindows {
    fn set_fullscreen(&self, enabled: bool) -> IpcResult<WindowState> {
        Ok(WindowState {
            fullscreen: enabled,
        })
    }

    fn pick_directory(&self, kind: PickKind) -> IpcResult<std::path::PathBuf> {
        Err(IpcError::Cancelled { kind })
    }
}

struct Harness {
    /// Kept alive for the duration of the test: dropping it shuts the server down.
    _server: UiServer,
    port: u16,
    origin: String,
}

impl Harness {
    fn with_error(error: IpcError) -> Self {
        let origin = AppOrigin {
            origin: "http://127.0.0.1:53801".to_string(),
            scheme: "http".to_string(),
            host: "127.0.0.1".to_string(),
            port: 53801,
            allocation: OriginAllocation::Ephemeral,
        };
        let state = AppState::in_memory(
            origin,
            Arc::new(RefusingDevices { error }),
            Arc::new(MockEngine::new(MockEngineScenario::Ready)),
            Arc::new(camdeck_desktop::player::MockPlayer),
        );
        let control = Arc::new(IpcControl::new(state, Arc::new(FakeWindows)));
        let qr: Arc<dyn QrImageProvider> = control.clone();
        let server = UiServer::start(
            Arc::new(TestAssets),
            control as Arc<dyn ControlHandler>,
            qr,
            None,
            SharedEngineOrigin::default(),
        )
        .expect("ui server");
        let port = server.port();
        Self {
            origin: server.origin().to_string(),
            _server: server,
            port,
        }
    }

    /// POSTs one command through the real loopback control endpoint.
    fn post(&self, command: &str, payload: Value) -> Value {
        let body = json!({"command": command, "payload": payload}).to_string();
        let mut stream =
            TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).expect("connect loopback");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        stream
            .write_all(
                format!(
                    "POST /api/ipc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    self.port,
                    self.origin,
                    body.len()
                )
                .as_bytes(),
            )
            .expect("write");
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw);
        let text = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = text
            .split_once("\r\n\r\n")
            .expect("response has a head and a body");
        assert!(
            head.starts_with("HTTP/1.1 200"),
            "control API answers 200 with a typed envelope: {head}"
        );
        serde_json::from_str(body).expect("json envelope")
    }
}

#[test]
fn a_refused_device_list_reaches_the_renderer_with_its_code() {
    let harness = Harness::with_error(ipc_from_cloud(CloudError::Rejected {
        code: 70016,
        message: "rejected by risk control".to_string(),
    }));

    let envelope = harness.post("device_list", json!({"refresh": true}));
    assert_eq!(envelope["ok"], false, "{envelope}");
    let error = &envelope["error"];
    assert_eq!(error["code"], "cloud");
    // The typed class is unchanged, so existing UI copy keeps working.
    assert_eq!(error["detail"]["reason"], "rejected");
    // …and the evidence is now there.
    assert_eq!(error["detail"]["cloudCode"], 70016, "{envelope}");
    assert_eq!(
        error["detail"]["message"], "rejected by risk control",
        "{envelope}"
    );
}

#[test]
fn distinct_refusals_are_distinguishable_through_the_control_api() {
    for code in [70016_i64, 70022, 87001, 1_000_003] {
        let harness = Harness::with_error(ipc_from_cloud(CloudError::Rejected {
            code,
            message: "denied".to_string(),
        }));
        let envelope = harness.post("device_list", json!({"refresh": true}));
        assert_eq!(
            envelope["error"]["detail"]["cloudCode"], code,
            "each refusal keeps its own number: {envelope}"
        );
    }
}

#[test]
fn a_failure_without_a_business_code_keeps_the_old_wire_shape() {
    let harness = Harness::with_error(ipc_from_cloud(CloudError::Timeout));
    let envelope = harness.post("device_list", json!({"refresh": true}));
    assert_eq!(envelope["error"]["code"], "cloud");
    assert_eq!(envelope["error"]["detail"]["reason"], "timeout");
    // Additive only: no empty evidence keys on a failure that has no business code.
    assert!(
        envelope["error"]["detail"].get("cloudCode").is_none(),
        "{envelope}"
    );
    assert!(
        envelope["error"]["detail"].get("message").is_none(),
        "{envelope}"
    );
}

#[test]
fn a_hostile_server_message_cannot_inject_a_line_through_the_control_api() {
    let hostile = format!("a\nb\r\nc\t{}", "z".repeat(4_000));
    let harness = Harness::with_error(ipc_from_cloud(CloudError::Rejected {
        code: 70016,
        message: hostile,
    }));
    let envelope = harness.post("device_list", json!({"refresh": true}));
    let message = envelope["error"]["detail"]["message"]
        .as_str()
        .expect("message is a string");
    assert!(
        message.chars().count() <= 200,
        "bounded on the wire, got {} chars",
        message.chars().count()
    );
    assert!(
        !message.chars().any(char::is_control),
        "no control characters reach the renderer: {message:?}"
    );
}

#[allow(dead_code)]
fn _types_are_linked(_: CloudFailure) {}
