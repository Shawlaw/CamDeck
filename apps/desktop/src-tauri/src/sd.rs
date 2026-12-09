//! SD-card playback over the verified engine routes (`/api/xiaomi/timeline` and
//! `/api/xiaomi/playback`).
//!
//! # What the engine actually accepts (verified against the shipped patch)
//!
//! Both routes are **capability-gated** and resolve the client's `src` parameter to a
//! *registered* engine stream (`resolveCamera` in `03-security.patch`). The stream source
//! must be a `xiaomi://` source; anything else is `400 stream is not a xiaomi stream`.
//! Timeline returns merged runs in seconds plus the calendar days they touch; playback
//! `POST` takes `action=seek&ts=<unix seconds>&speed=<1|4|16>` (or `action=live`) and
//! acknowledges the file start/offset it selected. The renderer never supplies a URL, a
//! device id or a time range: the core passes the opaque stream id it registered.
//!
//! # Honest limits
//!
//! * The routes only serve streams the C16 account path registered from a real Xiaomi
//!   account. With synthetic media there is no `xiaomi://` stream, so the live path is
//!   proven at the **contract** level (capability gating, typed errors, JSON shapes) and
//!   with a synthetic fixture transport; real-device timeline/seek is `deferred` for C14
//!   (see the C09b disposition table).
//! * `4x`/`16x` are forwarded because the engine route accepts a positive `speed`; the
//!   Xiaomi MISS playback semantics of those values are not proven without a device, so
//!   they are marked `deferred` in the disposition table. Unsupported values (anything
//!   else) are rejected locally with `invalid_argument speed=unsupported`.
//! * A seek response is accepted only when the engine says `ok:true`; a malformed body,
//!   an unknown status or a non-2xx response becomes a typed error, never a fake position.

use std::sync::Arc;
use std::time::Duration;

use camdeck_engine::{HttpClient, HttpClientError, HttpTimeouts, LoopbackEndpoint};
use camdeck_security::SessionKey;
use camdeck_security::token::{self, CapabilityOps};
use serde::Deserialize;

use crate::engine::EngineControl;
use crate::ipc::types::{
    Component, IpcError, IpcResult, SdLive, SdPlayback, SdSegment, SdTimeline, UnavailableReason,
};

/// Playback speeds the engine route is expected to accept (VID-17). `1` is verified by the
/// route contract; `4`/`16` are forwarded and marked deferred until a real device proves
/// the MISS-side semantics.
pub const SUPPORTED_SPEEDS: [u8; 3] = [1, 4, 16];
/// Earliest plausible SD recording timestamp (2010-01-01 UTC). Anything older is a client
/// bug or a hostile value and is rejected before the engine sees it (C09B-R05).
pub const MIN_SD_TIMESTAMP_MS: u64 = 1_262_304_000_000;
/// Allowed clock skew for a "future" seek target (a device clock is not our clock).
pub const MAX_SD_FUTURE_SKEW_MS: u64 = 5 * 60 * 1000;
/// Capability lifetime for one SD request (one request per mint, like snapshots).
const SD_CAPABILITY_TTL_SECS: u64 = 30;
/// Bounded response size for timeline/playback JSON (the engine returns small documents).
const SD_MAX_BODY_BYTES: usize = 256 * 1024;
const MAX_TIMELINE_RUNS: usize = 100_000;
const MAX_TIMELINE_DAYS: usize = 400;

/// SD playback surface consumed by the control API.
pub trait SdControl: Send + Sync {
    /// Recorded runs for one stream.
    fn timeline(&self, stream_id: &str) -> IpcResult<SdTimeline>;
    /// Seeks to a recorded position and playback speed.
    fn seek(&self, stream_id: &str, timestamp_ms: u64, speed: u8) -> IpcResult<SdPlayback>;
    /// Leaves SD playback and returns to live.
    fn live(&self, stream_id: &str) -> IpcResult<SdLive>;
}

/// Release/placeholder implementation: no SD integration in this build.
#[derive(Debug, Default)]
pub struct UnavailableSd;

impl UnavailableSd {
    fn unavailable<T>() -> IpcResult<T> {
        Err(IpcError::unavailable(
            Component::EngineSupervisor,
            UnavailableReason::NotIntegrated,
        ))
    }
}

impl SdControl for UnavailableSd {
    fn timeline(&self, _stream_id: &str) -> IpcResult<SdTimeline> {
        Self::unavailable()
    }

    fn seek(&self, _stream_id: &str, _timestamp_ms: u64, _speed: u8) -> IpcResult<SdPlayback> {
        Self::unavailable()
    }

    fn live(&self, _stream_id: &str) -> IpcResult<SdLive> {
        Self::unavailable()
    }
}

/// Production SD service: capability-minted loopback requests to the patched engine.
pub struct DesktopSd {
    engine: Arc<dyn EngineControl>,
    runtime: tokio::runtime::Runtime,
}

impl DesktopSd {
    /// Creates the service for one app instance.
    pub fn new(engine: Arc<dyn EngineControl>) -> Result<Self, IpcError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| IpcError::Internal {
                reason: "sd_runtime".to_string(),
            })?;
        Ok(Self { engine, runtime })
    }

    fn now_ms() -> u64 {
        camdeck_storage::now_ms()
    }

    /// Mints a one-request `read` capability and builds a client for the engine origin.
    fn client(&self, stream_id: &str) -> IpcResult<HttpClient> {
        let key: Arc<SessionKey> = self.engine.session_key().ok_or_else(|| {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
        })?;
        let origin = self.engine.origin().ok_or_else(|| {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
        })?;
        let endpoint = LoopbackEndpoint::parse(&origin).map_err(|_| IpcError::Internal {
            reason: "engine_origin".to_string(),
        })?;
        let token = token::issue(
            &key,
            stream_id,
            CapabilityOps::READ,
            Duration::from_secs(SD_CAPABILITY_TTL_SECS),
            Self::now_ms() / 1000,
        )
        .map_err(|_| IpcError::invalid("streamId", "invalid_stream"))?;
        Ok(HttpClient::new_capability(
            endpoint,
            token,
            HttpTimeouts {
                connect: Duration::from_secs(2),
                total: Duration::from_secs(20),
            },
        ))
    }

    fn request_json(&self, client: &HttpClient, path: &str, method: &str) -> IpcResult<Vec<u8>> {
        let response = if method == "POST" {
            self.runtime.block_on(client.post(path))
        } else {
            self.runtime.block_on(client.get(path))
        };
        let response = response.map_err(map_engine_error)?;
        if response.body.len() > SD_MAX_BODY_BYTES {
            return Err(IpcError::Internal {
                reason: "sd_response_too_large".to_string(),
            });
        }
        Ok(response.body)
    }
}

impl SdControl for DesktopSd {
    fn timeline(&self, stream_id: &str) -> IpcResult<SdTimeline> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        let client = self.client(stream_id)?;
        let path = format!("/api/xiaomi/timeline?src={stream_id}");
        let body = self.request_json(&client, &path, "GET")?;
        parse_timeline(stream_id, &body)
    }

    fn seek(&self, stream_id: &str, timestamp_ms: u64, speed: u8) -> IpcResult<SdPlayback> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        if !SUPPORTED_SPEEDS.contains(&speed) {
            return Err(IpcError::invalid("speed", "unsupported"));
        }
        // C09B-R05: the engine takes whole Unix seconds. Reject values that would be
        // silently truncated, implausibly old, or implausibly far in the future before the
        // capability is minted or any request is sent.
        if timestamp_ms % 1000 != 0 {
            return Err(IpcError::invalid("timestampMs", "not_whole_second"));
        }
        let latest = Self::now_ms().saturating_add(MAX_SD_FUTURE_SKEW_MS);
        if timestamp_ms < MIN_SD_TIMESTAMP_MS || timestamp_ms > latest {
            return Err(IpcError::invalid("timestampMs", "out_of_range"));
        }
        let timestamp_secs = timestamp_ms / 1000;
        let client = self.client(stream_id)?;
        let path = format!(
            "/api/xiaomi/playback?src={stream_id}&action=seek&ts={timestamp_secs}&speed={speed}"
        );
        let body = self.request_json(&client, &path, "POST")?;
        let ack: EngineSeek = serde_json::from_slice(&body).map_err(|_| IpcError::Internal {
            reason: "sd_protocol".to_string(),
        })?;
        if !ack.ok {
            return Err(IpcError::invalid("sd", "seek_rejected"));
        }
        Ok(SdPlayback {
            stream_id: stream_id.to_string(),
            timestamp_ms,
            speed,
            file_start_ms: ack.file_start.saturating_mul(1000),
            offset_ms: ack.offset,
            accepted: true,
        })
    }

    fn live(&self, stream_id: &str) -> IpcResult<SdLive> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        let client = self.client(stream_id)?;
        let path = format!("/api/xiaomi/playback?src={stream_id}&action=live");
        let body = self.request_json(&client, &path, "POST")?;
        let ack: EngineLive = serde_json::from_slice(&body).map_err(|_| IpcError::Internal {
            reason: "sd_protocol".to_string(),
        })?;
        Ok(SdLive {
            stream_id: stream_id.to_string(),
            accepted: ack.ok,
        })
    }
}

/// Parses the engine timeline document into the closed wire DTO.
///
/// The engine keys are `segments` / `days` with seconds; unknown extra keys (`raw_count`,
/// `elapsed_ms`, `protocol`) are ignored here on purpose so a future additive engine field
/// does not break 1.0 parsing, while every field this build *uses* is validated.
pub fn parse_timeline(stream_id: &str, body: &[u8]) -> IpcResult<SdTimeline> {
    let parsed: EngineTimeline = serde_json::from_slice(body).map_err(|_| IpcError::Internal {
        reason: "sd_protocol".to_string(),
    })?;
    if parsed.segments.len() > MAX_TIMELINE_RUNS || parsed.days.len() > MAX_TIMELINE_DAYS {
        return Err(IpcError::Internal {
            reason: "sd_response_too_large".to_string(),
        });
    }
    let mut segments = Vec::with_capacity(parsed.segments.len());
    for segment in parsed.segments {
        if segment.start == 0 || segment.end < segment.start {
            return Err(IpcError::Internal {
                reason: "sd_protocol".to_string(),
            });
        }
        segments.push(SdSegment {
            start_ms: segment.start.saturating_mul(1000),
            end_ms: segment.end.saturating_mul(1000),
            duration_ms: segment
                .duration
                .max(segment.end - segment.start)
                .saturating_mul(1000),
            kind: segment.kind,
        });
    }
    for day in &parsed.days {
        if !valid_day(day) {
            return Err(IpcError::Internal {
                reason: "sd_protocol".to_string(),
            });
        }
    }
    Ok(SdTimeline {
        stream_id: stream_id.to_string(),
        segments,
        days: parsed.days,
    })
}

fn valid_day(day: &str) -> bool {
    let bytes = day.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())
}

/// Maps an engine HTTP failure onto a stable typed IPC error (never the engine's text).
fn map_engine_error(error: HttpClientError) -> IpcError {
    match error {
        HttpClientError::Unauthorized => {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::AuthRequired)
        }
        HttpClientError::Forbidden => IpcError::invalid("streamId", "forbidden"),
        HttpClientError::Status(400) => IpcError::invalid("streamId", "sd_unavailable"),
        HttpClientError::Status(404) => IpcError::invalid("streamId", "unknown_stream"),
        HttpClientError::Status(409) => IpcError::invalid("sd", "no_active_stream"),
        HttpClientError::Status(502) | HttpClientError::Status(503) => {
            IpcError::invalid("sd", "device_unreachable")
        }
        HttpClientError::Status(_) | HttpClientError::RedirectBlocked => IpcError::Internal {
            reason: "sd_engine_status".to_string(),
        },
        HttpClientError::Connect(_) | HttpClientError::Io(_) => {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
        }
        HttpClientError::Timeout => {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
        }
        _ => IpcError::Internal {
            reason: "sd_engine_protocol".to_string(),
        },
    }
}

#[derive(Deserialize)]
struct EngineTimeline {
    #[serde(default)]
    segments: Vec<EngineSegment>,
    #[serde(default)]
    days: Vec<String>,
}

#[derive(Deserialize)]
struct EngineSegment {
    start: u64,
    end: u64,
    #[serde(default)]
    duration: u64,
    #[serde(rename = "type", default)]
    kind: u8,
}

#[derive(Deserialize, Default)]
struct EngineSeek {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    file_start: u64,
    #[serde(default)]
    offset: u64,
}

#[derive(Deserialize, Default)]
struct EngineLive {
    #[serde(default)]
    ok: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineLifecycle;
    use camdeck_engine::StreamRegistration;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StaticEngine {
        origin: String,
        key: Arc<SessionKey>,
    }

    impl crate::engine::EngineLifecycle for StaticEngine {
        fn status(&self) -> crate::ipc::types::EngineStatus {
            crate::ipc::types::EngineStatus {
                state: crate::ipc::types::EngineState::Ready,
                reason: None,
                port: self.origin.rsplit(':').next().and_then(|p| p.parse().ok()),
            }
        }

        fn shutdown(&self) -> IpcResult<()> {
            Ok(())
        }
    }

    impl EngineControl for StaticEngine {
        fn start(&self) -> IpcResult<crate::ipc::types::EngineStatus> {
            Ok(self.status())
        }

        fn stop(&self) -> IpcResult<crate::ipc::types::EngineStatus> {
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

    /// A local fixture standing in for the patched engine's SD routes. It verifies the
    /// presented capability with the real verifier (MAC/expiry/stream scope), so every test
    /// also proves the token path. `mode` selects status codes for the negative cases.
    struct SdFixture {
        port: u16,
        key: Arc<SessionKey>,
        requests: Arc<Mutex<Vec<String>>>,
        hits: Arc<AtomicUsize>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FixtureMode {
        Healthy,
        NotXiaomi,
        UnknownStream,
        Unauthorized,
        RejectSeek,
    }

    impl SdFixture {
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

        fn service(&self) -> DesktopSd {
            DesktopSd::new(self.engine()).expect("sd service")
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
        let first = request.lines().next().unwrap_or("");
        let path = first.split(' ').nth(1).unwrap_or("");
        let token = capability_from(request);
        let expected = if path.contains("unknown-stream") {
            "unknown-stream"
        } else {
            "cam-sd"
        };
        let verified = token::verify(
            key,
            token,
            expected,
            camdeck_security::token::CapabilityOp::Read,
            camdeck_storage::now_ms() / 1000,
        );
        if mode == FixtureMode::Unauthorized || verified.is_err() {
            return status(401, "{}");
        }
        if mode == FixtureMode::NotXiaomi {
            return status(400, "stream is not a xiaomi stream");
        }
        if mode == FixtureMode::UnknownStream {
            return status(404, "stream not found");
        }
        if path.contains("/api/xiaomi/timeline") {
            return status(
                200,
                r#"{"segments":[{"start":1700000000,"end":1700000060,"duration":60,"type":1},{"start":1700000120,"end":1700000180,"duration":60,"type":1}],"days":["2023-11-14"],"raw_count":2,"elapsed_ms":3,"protocol":"miss"}"#,
            );
        }
        if path.contains("/api/xiaomi/playback") {
            if mode == FixtureMode::RejectSeek {
                return status(200, r#"{"ok":false}"#);
            }
            if path.contains("action=seek") {
                return status(
                    200,
                    r#"{"ok":true,"did":"fixture","channel":"0","file_start":1700000000,"offset":1200,"speed":4}"#,
                );
            }
            if path.contains("action=live") {
                return status(
                    200,
                    r#"{"ok":true,"did":"fixture","channel":"0","mode":"live"}"#,
                );
            }
        }
        status(404, "not found")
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

    #[test]
    fn timeline_is_converted_to_milliseconds_and_days_are_validated() {
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let timeline = fixture.service().timeline("cam-sd").expect("timeline");
        assert_eq!(timeline.stream_id, "cam-sd");
        assert_eq!(timeline.segments.len(), 2);
        assert_eq!(timeline.segments[0].start_ms, 1_700_000_000_000);
        assert_eq!(timeline.segments[0].end_ms, 1_700_000_060_000);
        assert_eq!(timeline.segments[0].duration_ms, 60_000);
        assert_eq!(timeline.segments[0].kind, 1);
        assert_eq!(timeline.days, vec!["2023-11-14"]);
        // The capability was minted for this stream and used as a header, not a URL.
        let requests = fixture.requests.lock().expect("requests");
        assert!(
            requests
                .iter()
                .all(|request| request.contains("Bearer c1."))
        );
        let first_line = requests[0].lines().next().expect("line");
        assert!(first_line.contains("src=cam-sd"));
        assert!(!first_line.contains("c1."));
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn seek_uses_seconds_and_supported_speeds_and_returns_the_engine_ack() {
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let playback = fixture
            .service()
            .seek("cam-sd", 1_700_000_005_000, 4)
            .expect("seek");
        assert_eq!(playback.timestamp_ms, 1_700_000_005_000);
        assert_eq!(playback.speed, 4);
        assert_eq!(playback.file_start_ms, 1_700_000_000_000);
        assert_eq!(playback.offset_ms, 1200);
        assert!(playback.accepted);
        let request = fixture.requests.lock().expect("requests")[0].clone();
        assert!(request.starts_with(
            "POST /api/xiaomi/playback?src=cam-sd&action=seek&ts=1700000005&speed=4 "
        ));
    }

    #[test]
    fn unsupported_speed_and_implausible_timestamp_fail_before_any_request() {
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let service = fixture.service();
        for (timestamp, speed) in [
            (1_700_000_000_000u64, 0u8),
            (1_700_000_000_000, 2),
            (1_700_000_000_000, 30),
            (0, 1),
            (999, 1),
        ] {
            let error = service
                .seek("cam-sd", timestamp, speed)
                .expect_err("invalid seek");
            match error {
                IpcError::InvalidArgument { field, .. } => {
                    assert!(
                        field == "speed" || field == "timestampMs",
                        "unexpected field {field}"
                    );
                }
                other => panic!("unexpected error: {other:?}"),
            }
        }
        assert_eq!(
            fixture.hits.load(Ordering::SeqCst),
            0,
            "invalid seeks never reach the engine"
        );
    }

    #[test]
    fn seek_timestamp_must_be_whole_seconds_and_plausible() {
        // C09B-R05: sub-second values must not be silently truncated, and absurd/future
        // timestamps must be rejected locally instead of being forwarded to the device.
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let service = fixture.service();
        for (timestamp, reason) in [
            (1_700_000_000_500u64, "not_whole_second"),
            (MIN_SD_TIMESTAMP_MS - 1000, "out_of_range"),
            (18_446_744_073_709_551_000, "out_of_range"),
            (0, "out_of_range"),
        ] {
            assert_eq!(
                service.seek("cam-sd", timestamp, 1).expect_err("rejected"),
                IpcError::invalid("timestampMs", reason),
                "timestamp {timestamp}"
            );
        }
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 0);
        // A plausible whole-second target is forwarded with exactly those seconds.
        let playback = service
            .seek("cam-sd", 1_700_000_005_000, 1)
            .expect("valid seek");
        assert_eq!(playback.timestamp_ms, 1_700_000_005_000);
        let request = fixture.requests.lock().expect("requests")[0].clone();
        assert!(
            request.contains("ts=1700000005&speed=1"),
            "engine must see whole seconds: {request}"
        );
    }

    #[test]
    fn live_returns_to_the_live_stream() {
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let live = fixture.service().live("cam-sd").expect("live");
        assert!(live.accepted);
        assert_eq!(live.stream_id, "cam-sd");
    }

    #[test]
    fn engine_rejections_are_typed_and_do_not_leak_engine_text() {
        for (mode, expected) in [
            (
                FixtureMode::NotXiaomi,
                IpcError::invalid("streamId", "sd_unavailable"),
            ),
            (
                FixtureMode::UnknownStream,
                IpcError::invalid("streamId", "unknown_stream"),
            ),
            (
                FixtureMode::Unauthorized,
                IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::AuthRequired),
            ),
        ] {
            let fixture = SdFixture::start(mode);
            let error = fixture.service().timeline("cam-sd").expect_err("refused");
            assert_eq!(error, expected, "mode {:?}", mode);
        }
        let fixture = SdFixture::start(FixtureMode::RejectSeek);
        assert_eq!(
            fixture
                .service()
                .seek("cam-sd", 1_700_000_000_000, 1)
                .expect_err("rejected"),
            IpcError::invalid("sd", "seek_rejected")
        );
    }

    #[test]
    fn malformed_timeline_is_a_protocol_error_not_a_fake_timeline() {
        assert_eq!(
            parse_timeline("cam", b"not json").expect_err("protocol"),
            IpcError::Internal {
                reason: "sd_protocol".to_string()
            }
        );
        let bad_day = br#"{"segments":[],"days":["14/11/2023"]}"#;
        assert_eq!(
            parse_timeline("cam", bad_day).expect_err("bad day"),
            IpcError::Internal {
                reason: "sd_protocol".to_string()
            }
        );
        let inverted = br#"{"segments":[{"start":10,"end":5,"duration":0,"type":0}],"days":[]}"#;
        assert!(parse_timeline("cam", inverted).is_err());
        // An empty timeline is valid (a device with no recordings must not look broken).
        let empty = parse_timeline("cam", br#"{"segments":[],"days":[]}"#).expect("empty");
        assert!(empty.segments.is_empty());
    }

    #[test]
    fn unsupported_sd_build_fails_closed() {
        let error = UnavailableSd
            .timeline("cam-sd")
            .expect_err("not integrated");
        assert_eq!(
            error,
            IpcError::unavailable(
                Component::EngineSupervisor,
                UnavailableReason::NotIntegrated
            )
        );
    }
}
