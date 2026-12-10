//! Physical camera controls: PTZ steps/stops over the local engine route, plus the
//! shared authorization/result vocabulary used by the control-API commands.
//!
//! # What the engine actually accepts (verified against the shipped patch)
//!
//! `POST /api/xiaomi/ptz?dir=<left|right|up|down|stop>` is capability-gated
//! (`resolveCamera` in `03-security.patch`): the stream id comes from the `ptz`
//! capability token, the engine looks the registered `xiaomi://` source up itself and
//! derives the device id from it. The renderer never supplies a device id or a URL, and
//! the core only passes the engine stream id it registered. The response is
//! `{ok:true,did,dir}`; `409` means "no active MISS session" (nothing was sent), `404`
//! means the engine does not know that stream (nothing was sent), `502` means the MISS
//! send itself failed (the motor command may or may not have been executed).
//!
//! # Safety rules implemented here
//!
//! * A step is bounded: after a move the core sends the matching `stop` on the same
//!   route, including on uncertain outcomes, so a direction cannot persist.
//! * A move is never re-sent after a timeout or any uncertain outcome.
//! * Only a definite "the engine did not send" answer (`Ok(false)`) lets the caller fall
//!   back to the account's MiCloud direction method.
//! * Only finite single-axis input maps to a direction; zoom, diagonal and non-finite
//!   values are refused before anything is sent.
//! * One physical control per device at a time ([`ControlGate`]).

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use camdeck_engine::{HttpClient, HttpClientError, HttpTimeouts, LoopbackEndpoint};
use camdeck_micloud::{CameraControlDenied, CameraControlTarget, CloudError, ErrorClass, PtzDirection};
use camdeck_security::token::{self, CapabilityOps};
use serde::Deserialize;

use crate::engine::EngineControl;
use crate::ipc::types::{CameraControlFailure, CloudFailure, IpcError, IpcResult};

/// Local PTZ requests are short: connect quickly, and never let one request hang the
/// bounded operation (a step + its stop must finish while the owner still expects it).
const PTZ_HTTP_TIMEOUTS: HttpTimeouts = HttpTimeouts {
    connect: Duration::from_millis(500),
    total: Duration::from_millis(2500),
};

/// Capability lifetime for one PTZ request (minted per request, never stored).
const PTZ_CAPABILITY_TTL_SECS: u64 = 15;

/// How long a discrete step moves before the core sends the stop on the same path.
///
/// This mirrors the upstream direction-button release: the operator asks for one bounded
/// nudge, not a persistent direction that keeps moving after the renderer forgets it.
pub(crate) const STEP_HOLD: Duration = Duration::from_millis(180);

/// The current account's successfully reconciled engine registrations.
///
/// A stream is only eligible for the local route when the engine accepted its
/// registration and was (re)started with the current account plan. The set is published
/// under the shell's account-transition lock, so a control cannot observe an id from an
/// account that is being replaced.
pub struct LocalPtz<'a> {
    pub(crate) engine: &'a dyn EngineControl,
    pub(crate) streams: &'a BTreeSet<String>,
}

/// Maps an authorization refusal to a typed control-API error (never raw cloud text).
pub(crate) fn denied(field: &str, error: CameraControlDenied) -> IpcError {
    match error {
        CameraControlDenied::AuthRequired => IpcError::cloud(CloudFailure::AuthRequired),
        CameraControlDenied::AuthExpired => IpcError::cloud(CloudFailure::AuthExpired),
        CameraControlDenied::UnknownTarget => IpcError::invalid(field, "unknown_control_target"),
        CameraControlDenied::Unsupported => IpcError::invalid(field, "unsupported_control"),
    }
}

/// Maps a control send failure to a typed control-API error.
///
/// A timeout/transport/server/protocol failure is reported as `unconfirmed`: the command
/// may have reached the camera, so the UI must not present it as a clean failure (and the
/// core never retries it).
pub(crate) fn from_cloud(error: CloudError) -> IpcError {
    if error.class() == ErrorClass::AuthExpired {
        IpcError::cloud(CloudFailure::AuthExpired)
    } else if error.camera_control_unconfirmed() {
        failure(CameraControlFailure::Unconfirmed)
    } else {
        failure(CameraControlFailure::Rejected)
    }
}

pub(crate) fn failure(reason: CameraControlFailure) -> IpcError {
    IpcError::CameraControl { reason }
}

fn rejected() -> IpcError {
    failure(CameraControlFailure::Rejected)
}

/// Validates the legacy `ptz_move` fields and maps them to one discrete direction.
///
/// The wire shape is unchanged on purpose (the renderer still sends `pan/tilt/zoom`):
/// exactly one finite axis at `-1.0`/`1.0` (or all zero for an explicit stop) maps to a
/// direction. Zoom, diagonals, non-finite and out-of-range values are refused.
pub(crate) fn direction(pan: f64, tilt: f64, zoom: f64) -> IpcResult<PtzDirection> {
    for (field, value) in [("pan", pan), ("tilt", tilt), ("zoom", zoom)] {
        if !value.is_finite() || !(-1.0..=1.0).contains(&value) {
            return Err(IpcError::invalid(field, "out_of_range"));
        }
    }
    if zoom != 0.0 {
        return Err(IpcError::invalid("zoom", "unsupported_control"));
    }
    match (pan != 0.0, tilt != 0.0) {
        (true, true) => Err(IpcError::invalid("pan", "single_axis_required")),
        (true, false) if pan > 0.0 => Ok(PtzDirection::Right),
        (true, false) => Ok(PtzDirection::Left),
        (false, true) if tilt > 0.0 => Ok(PtzDirection::Up),
        (false, true) => Ok(PtzDirection::Down),
        (false, false) => Ok(PtzDirection::Stop),
    }
}

/// One physical control per device at a time.
///
/// A second submission for the device that is already being controlled is refused as
/// `busy` instead of being queued or duplicated: camera moves and power changes are not
/// idempotent requests the owner can safely have in flight twice.
#[derive(Default)]
pub(crate) struct ControlGate {
    in_flight: Mutex<BTreeSet<String>>,
}

impl ControlGate {
    fn lock(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Claims the device, or returns `None` when a control for it is already running.
    pub(crate) fn begin(&self, device: &str) -> Option<ControlPermit<'_>> {
        let mut in_flight = self.lock();
        if !in_flight.insert(device.to_string()) {
            return None;
        }
        Some(ControlPermit {
            gate: self,
            device: device.to_string(),
        })
    }
}

/// Releases one [`ControlGate`] claim on drop (including on error/panic paths).
pub(crate) struct ControlPermit<'a> {
    gate: &'a ControlGate,
    device: String,
}

impl Drop for ControlPermit<'_> {
    fn drop(&mut self) {
        self.gate.lock().remove(&self.device);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reply {
    /// The engine acknowledged the command.
    Accepted,
    /// The engine definitely did not send (no active stream / unknown stream).
    NotSent,
    /// The engine definitely refused the request before sending.
    Rejected,
    /// The command may or may not have executed.
    Unconfirmed,
}

#[derive(Deserialize)]
struct Ack {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    did: String,
    #[serde(default)]
    dir: String,
}

/// Sends one command over the pinned local PTZ route and classifies the answer.
///
/// The engine derives the device from the capability token's stream id; the route also
/// echoes both back, so the acknowledgement is matched against the target we resolved.
async fn send(client: &HttpClient, stream_id: &str, did: &str, direction: PtzDirection) -> Reply {
    let path = format!("/api/xiaomi/ptz?src={stream_id}&dir={}", direction.as_str());
    match client.post(&path).await {
        Ok(response) if response.status == 200 => {
            match serde_json::from_slice::<Ack>(&response.body) {
                Ok(ack) if ack.ok && ack.did == did && ack.dir == direction.as_str() => {
                    Reply::Accepted
                }
                // A 200 that does not acknowledge *this* device/direction is not an
                // acknowledgement. The command may have executed, so it is uncertain.
                _ => Reply::Unconfirmed,
            }
        }
        Ok(_) => Reply::Unconfirmed,
        // 409: no active MISS session; 404: the engine has no such registered stream.
        // Both are decided before the motor command is sent.
        Err(HttpClientError::Status(409 | 404)) => Reply::NotSent,
        // 403 (foreign/insufficient capability) and 400/405 (bad request shape) are
        // refusals before any send.
        Err(HttpClientError::Forbidden | HttpClientError::Status(400 | 405)) => Reply::Rejected,
        // Everything else (401, 5xx, connect/IO/timeout, protocol) is uncertain: the
        // command may have been executed and the acknowledgement lost.
        Err(_) => Reply::Unconfirmed,
    }
}

impl LocalPtz<'_> {
    /// Sends one bounded step (or an explicit stop) for one authorized target.
    ///
    /// Returns `Ok(false)` **only** when the engine is known not to have sent anything
    /// (stream not registered for this account, engine not running, "no active stream"),
    /// which is what lets the caller fall back to the account's MiCloud direction method.
    /// A rejection or an uncertain outcome is returned as an error and is never retried.
    pub(crate) async fn step(
        &self,
        target: &CameraControlTarget<'_>,
        direction: PtzDirection,
    ) -> IpcResult<bool> {
        self.step_authorized(target.stream_id(), target.did(), direction, &|| {
            target.confirm_local_ptz()
        })
        .await
    }

    /// The target-independent core of [`Self::step`] so the route logic is testable
    /// without constructing a cloud session; `confirm` re-checks the authorization right
    /// before the send.
    async fn step_authorized(
        &self,
        stream_id: &str,
        did: &str,
        direction: PtzDirection,
        confirm: &dyn Fn() -> Result<(), CloudError>,
    ) -> IpcResult<bool> {
        if !self.streams.contains(stream_id) {
            return Ok(false);
        }
        let Some(origin) = self.engine.origin() else {
            return Ok(false);
        };
        let Some(key) = self.engine.session_key() else {
            return Ok(false);
        };
        let endpoint = LoopbackEndpoint::parse(&origin).map_err(|_| rejected())?;
        let capability = token::issue(
            &key,
            stream_id,
            CapabilityOps::PTZ,
            Duration::from_secs(PTZ_CAPABILITY_TTL_SECS),
            camdeck_storage::now_ms() / 1000,
        )
        .map_err(|_| rejected())?;
        let client = HttpClient::new_capability(endpoint, capability, PTZ_HTTP_TIMEOUTS);

        // Re-check the authorization immediately before the send: the account/cache may
        // have changed while the engine client was being built.
        confirm().map_err(from_cloud)?;

        let movement = send(&client, stream_id, did, direction).await;
        match movement {
            // The engine did not send: the caller may use the cloud path.
            Reply::NotSent => return Ok(false),
            Reply::Rejected => return Err(rejected()),
            Reply::Accepted | Reply::Unconfirmed => {}
        }
        if direction == PtzDirection::Stop {
            return if movement == Reply::Accepted {
                Ok(true)
            } else {
                Err(failure(CameraControlFailure::Unconfirmed))
            };
        }
        // A direction is only held for one bounded step. Even when the move outcome is
        // unknown, a stop is attempted through the same path so a possibly-executed move
        // cannot keep the motor running.
        if movement == Reply::Accepted {
            tokio::time::sleep(STEP_HOLD).await;
        }
        let stop = send(&client, stream_id, did, PtzDirection::Stop).await;
        if movement == Reply::Accepted && stop == Reply::Accepted {
            Ok(true)
        } else {
            Err(failure(CameraControlFailure::Unconfirmed))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineLifecycle;
    use crate::ipc::types::{EngineState, EngineStatus};
    use camdeck_engine::StreamRegistration;
    use camdeck_security::SessionKey;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // ------------------------------------------------------------------ direction

    #[test]
    fn only_finite_single_axis_input_maps_to_a_direction() {
        assert_eq!(
            direction(1.0, 0.0, 0.0).expect("right"),
            PtzDirection::Right
        );
        assert_eq!(direction(-1.0, 0.0, 0.0).expect("left"), PtzDirection::Left);
        assert_eq!(direction(0.0, 1.0, 0.0).expect("up"), PtzDirection::Up);
        assert_eq!(direction(0.0, -1.0, 0.0).expect("down"), PtzDirection::Down);
        assert_eq!(direction(0.0, 0.0, 0.0).expect("stop"), PtzDirection::Stop);

        // Zoom is not a supported control (no undefined zoom/calibration surface).
        assert_eq!(
            direction(0.0, 0.0, 0.5).expect_err("zoom"),
            IpcError::invalid("zoom", "unsupported_control")
        );
        // Diagonal input is refused instead of being guessed.
        assert_eq!(
            direction(1.0, -1.0, 0.0).expect_err("diagonal"),
            IpcError::invalid("pan", "single_axis_required")
        );
        // Out of range / non-finite values never map to a direction.
        for (pan, tilt, zoom) in [
            (1.5, 0.0, 0.0),
            (0.0, -2.0, 0.0),
            (f64::NAN, 0.0, 0.0),
            (0.0, f64::INFINITY, 0.0),
        ] {
            assert!(
                matches!(
                    direction(pan, tilt, zoom),
                    Err(IpcError::InvalidArgument { .. })
                ),
                "pan={pan} tilt={tilt} zoom={zoom}"
            );
        }
    }

    // ------------------------------------------------------------------ control gate

    #[test]
    fn a_second_control_for_the_same_device_is_refused_until_the_first_ends() {
        let gate = ControlGate::default();
        let first = gate.begin("cam-device-a").expect("first control");
        assert!(
            gate.begin("cam-device-a").is_none(),
            "a duplicate submission for the same device is refused"
        );
        // A different device is a different physical operation.
        let other = gate.begin("cam-device-b").expect("other device");
        drop(other);
        drop(first);
        // Once released, the device can be controlled again.
        assert!(gate.begin("cam-device-a").is_some());
    }

    // ------------------------------------------------------------------ local engine

    struct StaticEngine {
        origin: String,
        key: Arc<SessionKey>,
    }

    impl EngineLifecycle for StaticEngine {
        fn status(&self) -> EngineStatus {
            EngineStatus {
                state: EngineState::Ready,
                reason: None,
                port: self
                    .origin
                    .rsplit(':')
                    .next()
                    .and_then(|part| part.parse().ok()),
            }
        }

        fn shutdown(&self) -> IpcResult<()> {
            Ok(())
        }
    }

    impl EngineControl for StaticEngine {
        fn start(&self) -> IpcResult<EngineStatus> {
            Ok(self.status())
        }

        fn stop(&self) -> IpcResult<EngineStatus> {
            Ok(self.status())
        }

        fn origin(&self) -> Option<String> {
            Some(self.origin.clone())
        }

        fn session_key(&self) -> Option<Arc<SessionKey>> {
            Some(Arc::clone(&self.key))
        }

        fn set_streams(&self, _streams: Vec<StreamRegistration>) -> IpcResult<()> {
            Ok(())
        }

        fn configure_account(
            &self,
            _account: Option<crate::engine::EngineAccountConfig>,
            _streams: Vec<StreamRegistration>,
        ) -> IpcResult<()> {
            Ok(())
        }

        fn supports_playback(&self) -> bool {
            true
        }
    }

    /// An engine that is not running: no origin, so the local route is unavailable.
    struct StoppedEngine;

    impl EngineLifecycle for StoppedEngine {
        fn status(&self) -> EngineStatus {
            EngineStatus {
                state: EngineState::Stopped,
                reason: None,
                port: None,
            }
        }

        fn shutdown(&self) -> IpcResult<()> {
            Ok(())
        }
    }

    impl EngineControl for StoppedEngine {
        fn start(&self) -> IpcResult<EngineStatus> {
            Ok(self.status())
        }

        fn stop(&self) -> IpcResult<EngineStatus> {
            Ok(self.status())
        }

        fn origin(&self) -> Option<String> {
            None
        }

        fn session_key(&self) -> Option<Arc<SessionKey>> {
            None
        }

        fn set_streams(&self, _streams: Vec<StreamRegistration>) -> IpcResult<()> {
            Ok(())
        }

        fn configure_account(
            &self,
            _account: Option<crate::engine::EngineAccountConfig>,
            _streams: Vec<StreamRegistration>,
        ) -> IpcResult<()> {
            Ok(())
        }

        fn supports_playback(&self) -> bool {
            true
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FixtureMode {
        Healthy,
        NoActiveStream,
        UnknownStream,
        Forbidden,
        ServerError,
        BadAck,
    }

    /// A local fixture standing in for the patched engine's PTZ route. It verifies the
    /// presented capability with the real verifier (MAC/expiry/stream/op), so every test
    /// also proves the token path.
    struct PtzFixture {
        port: u16,
        key: Arc<SessionKey>,
        requests: Arc<Mutex<Vec<String>>>,
        hits: Arc<AtomicUsize>,
    }

    impl PtzFixture {
        fn start(mode: FixtureMode) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let key = Arc::new(SessionKey::generate().expect("key"));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let hits = Arc::new(AtomicUsize::new(0));
            let server_key = Arc::clone(&key);
            let server_requests = Arc::clone(&requests);
            let server_hits = Arc::clone(&hits);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut socket) = stream else { break };
                    let request = read_request(&mut socket);
                    server_hits.fetch_add(1, Ordering::SeqCst);
                    server_requests
                        .lock()
                        .expect("requests lock")
                        .push(request.clone());
                    let response = respond(&server_key, &request, mode);
                    let _ = socket.write_all(&response);
                }
            });
            Self {
                port,
                key,
                requests,
                hits,
            }
        }

        fn engine(&self) -> Arc<dyn EngineControl> {
            Arc::new(StaticEngine {
                origin: format!("http://127.0.0.1:{}", self.port),
                key: Arc::clone(&self.key),
            })
        }

        fn directions(&self) -> Vec<String> {
            self.requests
                .lock()
                .expect("requests lock")
                .iter()
                .map(|request| {
                    request
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split("dir=")
                        .nth(1)
                        .unwrap_or("")
                        .split(' ')
                        .next()
                        .unwrap_or("")
                        .to_string()
                })
                .collect()
        }
    }

    fn read_request(socket: &mut TcpStream) -> String {
        let mut request = Vec::new();
        let mut scratch = [0u8; 2048];
        loop {
            match socket.read(&mut scratch) {
                Ok(0) => break,
                Ok(read) => {
                    request.extend_from_slice(&scratch[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&request).into_owned()
    }

    fn capability_from(request: &str) -> &str {
        request
            .lines()
            .find_map(|line| line.strip_prefix("Authorization: Bearer "))
            .map(str::trim)
            .unwrap_or("")
    }

    fn respond(key: &SessionKey, request: &str, mode: FixtureMode) -> Vec<u8> {
        if mode == FixtureMode::UnknownStream {
            return status(404, "stream not found");
        }
        let token = capability_from(request);
        let now = camdeck_storage::now_ms() / 1000;
        let verified = token::verify(
            key,
            token,
            "cam-ptz",
            camdeck_security::token::CapabilityOp::Ptz,
            now,
        );
        if verified.is_err() {
            return status(403, "forbidden");
        }
        if mode == FixtureMode::Forbidden {
            return status(403, "forbidden device");
        }
        if mode == FixtureMode::NoActiveStream {
            return status(409, "no active stream");
        }
        if mode == FixtureMode::ServerError {
            return status(502, "bad gateway");
        }
        let first = request.lines().next().unwrap_or("");
        let direction = first
            .split("dir=")
            .nth(1)
            .unwrap_or("")
            .split(' ')
            .next()
            .unwrap_or("");
        if mode == FixtureMode::BadAck {
            return status(200, r#"{"ok":true,"did":"other-device","dir":"left"}"#);
        }
        status(
            200,
            &format!(r#"{{"ok":true,"did":"did-ptz","dir":"{direction}"}}"#),
        )
    }

    fn status(code: u16, body: &str) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body.as_bytes());
        out
    }

    fn streams() -> BTreeSet<String> {
        BTreeSet::from(["cam-ptz".to_string()])
    }

    fn local<'a>(engine: &'a dyn EngineControl, streams: &'a BTreeSet<String>) -> LocalPtz<'a> {
        LocalPtz { engine, streams }
    }

    fn confirm_ok() -> Result<(), CloudError> {
        Ok(())
    }

    #[tokio::test]
    async fn a_step_is_bounded_and_sends_its_stop_on_the_same_route() {
        let fixture = PtzFixture::start(FixtureMode::Healthy);
        let engine = fixture.engine();
        let streams = streams();
        let accepted = local(engine.as_ref(), &streams)
            .step_authorized("cam-ptz", "did-ptz", PtzDirection::Left, &confirm_ok)
            .await
            .expect("step");
        assert!(accepted);
        assert_eq!(fixture.directions(), vec!["left", "stop"]);
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 2);
        // The capability travelled as a header, never in the URL.
        let requests = fixture.requests.lock().expect("requests");
        assert!(requests
            .iter()
            .all(|request| request.contains("Bearer c1.")));
        assert!(!requests[0].lines().next().unwrap_or("").contains("c1."));
    }

    #[tokio::test]
    async fn an_explicit_stop_sends_only_the_stop() {
        let fixture = PtzFixture::start(FixtureMode::Healthy);
        let engine = fixture.engine();
        let streams = streams();
        let accepted = local(engine.as_ref(), &streams)
            .step_authorized("cam-ptz", "did-ptz", PtzDirection::Stop, &confirm_ok)
            .await
            .expect("stop");
        assert!(accepted);
        assert_eq!(fixture.directions(), vec!["stop"]);
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn no_active_stream_is_the_only_engine_answer_that_allows_a_fallback() {
        let fixture = PtzFixture::start(FixtureMode::NoActiveStream);
        let engine = fixture.engine();
        let streams = streams();
        let sent = local(engine.as_ref(), &streams)
            .step_authorized("cam-ptz", "did-ptz", PtzDirection::Up, &confirm_ok)
            .await
            .expect("definite no-send");
        assert!(!sent, "the caller may use the cloud fallback");
        assert_eq!(fixture.directions(), vec!["up"], "no stop after no-send");

        // 404 (engine does not know the stream) is also a definite no-send.
        let fixture = PtzFixture::start(FixtureMode::UnknownStream);
        let engine = fixture.engine();
        let sent = local(engine.as_ref(), &streams)
            .step_authorized("cam-ptz", "did-ptz", PtzDirection::Up, &confirm_ok)
            .await
            .expect("definite no-send");
        assert!(!sent);
        assert_eq!(
            fixture.directions(),
            vec!["up"],
            "the request is sent, refused with 404, and no stop follows"
        );
    }

    #[tokio::test]
    async fn an_unregistered_stream_or_a_stopped_engine_never_sends() {
        let fixture = PtzFixture::start(FixtureMode::Healthy);
        let engine = fixture.engine();
        let empty = BTreeSet::new();
        let sent = local(engine.as_ref(), &empty)
            .step_authorized("cam-ptz", "did-ptz", PtzDirection::Left, &confirm_ok)
            .await
            .expect("not registered");
        assert!(!sent);
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 0);

        let stopped = StoppedEngine;
        let streams = streams();
        let sent = local(&stopped, &streams)
            .step_authorized("cam-ptz", "did-ptz", PtzDirection::Left, &confirm_ok)
            .await
            .expect("no engine");
        assert!(!sent);
    }

    #[tokio::test]
    async fn a_definite_refusal_is_an_error_and_is_not_treated_as_a_fallback() {
        let fixture = PtzFixture::start(FixtureMode::Forbidden);
        let engine = fixture.engine();
        let streams = streams();
        let error = local(engine.as_ref(), &streams)
            .step_authorized("cam-ptz", "did-ptz", PtzDirection::Right, &confirm_ok)
            .await
            .expect_err("refused");
        assert_eq!(error, failure(CameraControlFailure::Rejected));
        assert_eq!(fixture.directions(), vec!["right"], "no stop after refusal");
    }

    #[tokio::test]
    async fn an_uncertain_step_is_reported_unconfirmed_and_still_stops() {
        let fixture = PtzFixture::start(FixtureMode::ServerError);
        let engine = fixture.engine();
        let streams = streams();
        let error = local(engine.as_ref(), &streams)
            .step_authorized("cam-ptz", "did-ptz", PtzDirection::Down, &confirm_ok)
            .await
            .expect_err("uncertain");
        assert_eq!(error, failure(CameraControlFailure::Unconfirmed));
        assert_eq!(
            fixture.directions(),
            vec!["down", "stop"],
            "a possibly-executed move is followed by a stop"
        );
    }

    #[tokio::test]
    async fn a_mismatched_acknowledgement_is_not_success() {
        let fixture = PtzFixture::start(FixtureMode::BadAck);
        let engine = fixture.engine();
        let streams = streams();
        let error = local(engine.as_ref(), &streams)
            .step_authorized("cam-ptz", "did-ptz", PtzDirection::Left, &confirm_ok)
            .await
            .expect_err("bad ack");
        assert_eq!(error, failure(CameraControlFailure::Unconfirmed));
    }

    #[tokio::test]
    async fn a_target_that_lost_its_authorization_never_reaches_the_engine() {
        let fixture = PtzFixture::start(FixtureMode::Healthy);
        let engine = fixture.engine();
        let streams = streams();
        let revoked = || Err(CloudError::AuthExpired);
        let error = local(engine.as_ref(), &streams)
            .step_authorized("cam-ptz", "did-ptz", PtzDirection::Left, &revoked)
            .await
            .expect_err("refused");
        assert_eq!(error, IpcError::cloud(CloudFailure::AuthExpired));
        assert_eq!(
            fixture.hits.load(Ordering::SeqCst),
            0,
            "no request after the authorization re-check failed"
        );
    }
}
