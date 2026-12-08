//! C16 mock-driven end-to-end test through the real loopback HTTP surface.
//!
//! The chain the owner will run by hand is exercised without a real account:
//!
//! `account_qr_start` → `GET /api/qr/<id>.png` (decoded as a real QR code) →
//! `account_qr_poll` (pending) → `account_qr_poll` (confirmed) → `account_session_status` →
//! `device_list` → `device_reconnect` → `issue_capability` → `stream_open` (one tile) →
//! `account_logout`.
//!
//! It goes through [`camdeck_desktop::server::UiServer`] and `POST /api/ipc` exactly like
//! the WebView: same Host/Origin checks, same CSP, same JSON envelope, same QR asset route.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use camdeck_desktop::control::IpcControl;
use camdeck_desktop::engine::{MockEngine, MockEngineScenario};
use camdeck_desktop::ipc::types::{
    AppOrigin, IpcError, IpcResult, OriginAllocation, PickKind, WindowState,
};
use camdeck_desktop::ipc::WindowControl;
use camdeck_desktop::server::{
    AssetSource, ControlHandler, QrImageProvider, ServedAsset, SharedEngineOrigin, UiServer,
};
use camdeck_desktop::services::device::{MockDeviceService, MockScenario};
use camdeck_desktop::state::AppState;

struct TestAssets;

impl AssetSource for TestAssets {
    fn get(&self, path: &str) -> Option<ServedAsset> {
        match path {
            "index.html" => Some(ServedAsset {
                bytes: b"<!doctype html><html><head><title>CamDeck Fork</title></head><body><div id=\"app\"></div></body></html>".to_vec(),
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
    server: UiServer,
    engine: Arc<MockEngine>,
    port: u16,
    origin: String,
}

impl Harness {
    fn start() -> Self {
        let origin = AppOrigin {
            origin: "http://127.0.0.1:53800".to_string(),
            scheme: "http".to_string(),
            host: "127.0.0.1".to_string(),
            port: 53800,
            allocation: OriginAllocation::Ephemeral,
        };
        let engine = Arc::new(MockEngine::new(MockEngineScenario::Ready));
        let player = Arc::new(camdeck_desktop::player::MockPlayer);
        let state = AppState::in_memory(
            origin,
            Arc::new(MockDeviceService::new(MockScenario::SignedOut)),
            engine.clone(),
            Arc::clone(&player) as Arc<dyn camdeck_desktop::player::PlayerBridge>,
        )
        .with_lifecycle(Arc::clone(&player) as Arc<dyn camdeck_desktop::player::PlayerLifecycle>);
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
        let origin = server.origin().to_string();
        Self {
            server,
            engine,
            port,
            origin,
        }
    }

    fn post(&self, command: &str, payload: Value) -> Value {
        let body = json!({"command": command, "payload": payload}).to_string();
        let raw = self.raw(
            &format!(
                "POST /api/ipc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                self.port,
                self.origin,
                body.len()
            ),
        );
        let (head, body) = split(&raw);
        assert!(
            head.starts_with("HTTP/1.1 200"),
            "{command}: unexpected response head: {head}"
        );
        serde_json::from_str(&body).expect("json envelope")
    }

    /// POSTs and asserts the typed `ok:true` envelope, returning `data`.
    fn ok(&self, command: &str, payload: Value) -> Value {
        let envelope = self.post(command, payload);
        assert_eq!(envelope["ok"], true, "{command}: {envelope}");
        envelope["data"].clone()
    }

    /// POSTs and returns the typed error envelope.
    fn err(&self, command: &str, payload: Value) -> Value {
        let envelope = self.post(command, payload);
        assert_eq!(envelope["ok"], false, "{command}: {envelope}");
        envelope["error"].clone()
    }

    fn get(&self, path: &str) -> (String, Vec<u8>) {
        let raw = self.raw(&format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            self.port
        ));
        let (head, body) = split_bytes(&raw);
        (head, body)
    }

    fn raw(&self, request: &str) -> Vec<u8> {
        let mut stream =
            TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).expect("connect loopback");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        stream.write_all(request.as_bytes()).expect("write");
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw);
        raw
    }
}

fn split(raw: &[u8]) -> (String, String) {
    let (head, body) = split_bytes(raw);
    (head, String::from_utf8_lossy(&body).into_owned())
}

fn split_bytes(raw: &[u8]) -> (String, Vec<u8>) {
    let marker = b"\r\n\r\n";
    let index = raw
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("response separator");
    (
        String::from_utf8_lossy(&raw[..index]).into_owned(),
        raw[index + marker.len()..].to_vec(),
    )
}

fn http_status(head: &str) -> u16 {
    head.split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("status code")
}

/// Decodes the QR PNG the shell served (same-origin route) back to its text.
fn decode_png(png: &[u8]) -> String {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .expect("PNG is decodable")
        .to_luma8();
    let mut prepared = rqrr::PreparedImage::prepare(image);
    let grids = prepared.detect_grids();
    assert_eq!(grids.len(), 1, "exactly one QR grid");
    let (_meta, content) = grids[0].decode().expect("QR decodes");
    content
}

#[test]
fn qr_login_device_list_and_one_tile_through_the_control_api() {
    let harness = Harness::start();

    // Signed out: device_list is a typed cloud error, never a fabricated list.
    let error = harness.err("device_list", json!({"refresh": false}));
    assert_eq!(error["code"], "cloud");
    assert_eq!(error["detail"]["reason"], "auth_required");

    let session_status = harness.ok("account_session_status", json!({}));
    assert_eq!(session_status["signedIn"], false);
    assert_eq!(session_status["account"], Value::Null);

    // 1. QR start: same-origin relative image URL, expiry in the future.
    let start = harness.ok("account_qr_start", json!({}));
    let session_id = start["sessionId"].as_str().expect("sessionId").to_string();
    let qr_url = start["qrPngUrl"].as_str().expect("qrPngUrl").to_string();
    assert_eq!(qr_url, format!("/api/qr/{session_id}.png"));
    assert!(start["expiresAtMs"].as_u64().expect("expires") > 0);

    // 2. The QR PNG is served same-origin, is cacheable-never and decodes as a real QR
    //    code containing the Xiaomi login URL (the mock path encodes it).
    let (head, png) = harness.get(&qr_url);
    assert_eq!(http_status(&head), 200);
    assert!(head.contains("Content-Type: image/png"));
    assert!(head.contains("Cache-Control: no-store"));
    assert!(head.contains("img-src 'self';"));
    assert!(!head.contains("data:"));
    assert!(!head
        .to_ascii_lowercase()
        .contains("access-control-allow-origin"));
    assert_eq!(
        &png[..8],
        &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
        "PNG signature"
    );
    assert_eq!(
        decode_png(&png),
        camdeck_desktop::services::qr_image::MOCK_QR_LOGIN_URL
    );

    // 3. First poll: pending. The QR is still served while the session is pending.
    let poll = harness.ok("account_qr_poll", json!({"sessionId": session_id}));
    assert_eq!(poll["state"], "pending");
    assert_eq!(poll["failure"], Value::Null);
    assert!(poll["account"].is_null());
    let (head, _) = harness.get(&qr_url);
    assert_eq!(http_status(&head), 200);

    // 4. Second poll: confirmed; the account is signed in and the engine was reconfigured.
    let poll = harness.ok("account_qr_poll", json!({"sessionId": session_id}));
    assert_eq!(poll["state"], "confirmed");
    assert_eq!(poll["account"]["authState"], "valid");
    assert!(harness.engine.has_configured_account());
    assert!(harness.engine.configured_stream_count() > 0);

    // The QR route is 404 once the session is no longer pending.
    let (head, _) = harness.get(&qr_url);
    assert_eq!(http_status(&head), 404);

    let session_status = harness.ok("account_session_status", json!({}));
    assert_eq!(session_status["signedIn"], true);
    assert_eq!(session_status["account"]["authState"], "valid");

    // 5. Device list: synthetic devices from the mock account.
    let list = harness.ok("device_list", json!({"refresh": true}));
    assert_eq!(list["source"], "mock");
    assert_eq!(list["devices"].as_array().expect("devices").len(), 7);
    assert!(list["fetchedAtMs"].as_u64().expect("fetchedAt") > 0);

    // 6. Reconnect one offline device.
    let device = harness.ok("device_reconnect", json!({"deviceId": "demo-cam-03"}));
    assert_eq!(device["state"], "online");

    // 7. Open one tile with synthetic media: capability first (the only token path), then
    //    the tile session; no token is ever part of the tile response.
    let grant = harness.ok(
        "issue_capability",
        json!({"streamId": "demo-cam-01", "scope": "playback"}),
    );
    let token = grant["token"].as_str().expect("token").to_string();
    assert!(token.starts_with("mock-capability-playback-"));
    let opened = harness.ok(
        "stream_open",
        json!({"streamId": "demo-cam-01", "tile": 0, "transport": "mse", "muted": true}),
    );
    assert_eq!(opened["accepted"], true);
    assert_eq!(opened["transport"], "mse");
    assert!(
        opened.get("token").is_none(),
        "no token in the tile response"
    );

    // 8. Logout: signed out again, engine account cleared, device list fails closed.
    let account = harness.ok("account_logout", json!({}));
    assert_eq!(account["authState"], "signed_out");
    assert!(!harness.engine.has_configured_account());
    let error = harness.err("device_list", json!({"refresh": true}));
    assert_eq!(error["detail"]["reason"], "auth_required");

    // A stale session id is a typed error, not a panic or an empty poll result.
    let error = harness.err("account_qr_poll", json!({"sessionId": "stale-session-1"}));
    assert_eq!(error["code"], "invalid_argument");
    assert_eq!(error["detail"]["field"], "sessionId");
}

#[test]
fn qr_route_and_control_api_reject_unknown_fields_and_foreign_origins() {
    let harness = Harness::start();
    let error = harness.err("account_qr_start", json!({"extra": true}));
    assert_eq!(error["code"], "invalid_argument");
    // `account_qr_start` takes no arguments; a non-empty payload is a closed-shape error.
    assert_eq!(error["detail"]["reason"], "expected_empty");

    // Foreign origin on the control path is refused before dispatch.
    let body = json!({"command": "account_qr_start", "payload": {}}).to_string();
    let raw = harness.raw(&format!(
        "POST /api/ipc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://evil.example\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        harness.port,
        body.len()
    ));
    let (head, _) = split(&raw);
    assert_eq!(http_status(&head), 403);

    // Unknown QR session on the asset route is a plain 404, not JSON and not HTML.
    let (head, body) = harness.get("/api/qr/does-not-exist.png");
    assert_eq!(http_status(&head), 404);
    assert!(!head.contains("text/html"));
    assert!(!String::from_utf8_lossy(&body).contains("<html"));
}

#[allow(dead_code)]
fn _server_origin_is_csp_source(harness: &Harness) {
    // Keeps the harness field meaningful for the compiler without widening the assertions.
    assert!(harness.server.origin().starts_with("http://127.0.0.1:"));
}
