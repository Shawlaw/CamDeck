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
//! Timeline takes the channel from the registered source. Playback takes it from its query,
//! so the core must explicitly pass the second lens's registered channel for both the
//! activity check and the state-changing request.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use camdeck_engine::{
    HttpClient, HttpClientError, HttpTimeouts, LoopbackEndpoint, StreamRegistration,
};
use camdeck_security::token::{self, CapabilityOps};
use camdeck_security::SessionKey;
use serde::Deserialize;

use crate::engine::EngineControl;
use crate::ipc::types::{
    Component, IpcError, IpcResult, SdLive, SdPlayback, SdPlaybackStatusDto, SdSegment, SdTimeline,
    UnavailableReason,
};
use crate::services::session_diagnostics::{format_event, record_body, LogField};

/// Playback speeds the engine route is expected to accept (VID-17). `1` is verified by the
/// route contract; `4`/`16` are forwarded and marked deferred until a real device proves
/// the MISS-side semantics.
pub const SUPPORTED_SPEEDS: [u8; 3] = [1, 4, 16];
/// Earliest plausible SD recording timestamp (2010-01-01 UTC). Anything older is a client
/// bug or a hostile value and is rejected before the engine sees it (C09B-R05).
pub const MIN_SD_TIMESTAMP_MS: u64 = 1_262_304_000_000;
/// Allowed clock skew for a "future" seek target (a device clock is not our clock).
pub const MAX_SD_FUTURE_SKEW_MS: u64 = 5 * 60 * 1000;
/// Capability lifetime for one SD operation, including its optional activity check.
const SD_CAPABILITY_TTL_SECS: u64 = 30;
/// Bounded response size for the playback-status and seek/live JSON documents.
const SD_MAX_BODY_BYTES: usize = 256 * 1024;
/// Bounded response size for the timeline document.
///
/// The timeline route merges the camera's whole SD index into one JSON body. Go streams it
/// chunked (no `Content-Length`) and the engine itself accepts a 16 MiB RDT index, so the
/// 256 KiB control-response budget is too small for a full card; 4 MiB still bounds the
/// decoded document by a hard ceiling. The run/day counts are capped separately below.
const SD_MAX_TIMELINE_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_TIMELINE_RUNS: usize = 100_000;
const MAX_TIMELINE_DAYS: usize = 400;
// One RDT read may take 20s. The timeline handler can try two request formats per
// lens, then retry through a fresh connection if reuse of an active session failed.
const TIMELINE_TIMEOUT: Duration = Duration::from_secs(90);
const PLAYBACK_TIMEOUT: Duration = Duration::from_secs(50);
/// C24: the read-only status GET. It only serializes the engine's in-memory playback state and
/// never writes to the camera, so it must not inherit the 50 s seek/live budget: a status read
/// runs after the decoder already timed out and the drawer's controls wait for its answer.
const SD_STATUS_TIMEOUT: Duration = Duration::from_secs(5);

/// Channels in the registered Xiaomi sources. The engine's MISS session key uses `2`
/// for the fixed lens, even though its on-card storage channel is `10`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SdChannel {
    Primary,
    Second,
}

impl SdChannel {
    fn query(self) -> &'static str {
        match self {
            Self::Primary => "",
            Self::Second => "&channel=2",
        }
    }
}

pub(crate) fn registered_sd_channels(
    streams: &[StreamRegistration],
) -> BTreeMap<String, SdChannel> {
    let mut seen = BTreeSet::new();
    let mut channels = BTreeMap::new();
    for stream in streams {
        let id = stream.stream_id();
        if !seen.insert(id) {
            channels.remove(id);
            continue;
        }
        let source = stream.source();
        if !source.starts_with("xiaomi://") {
            continue;
        }
        let Some((_, query)) = source.split_once('?') else {
            continue;
        };
        let mut channel = query
            .split('&')
            .filter_map(|pair| pair.strip_prefix("channel="));
        let lens = match (channel.next(), channel.next()) {
            (None, None) => SdChannel::Primary,
            (Some("2"), None) => SdChannel::Second,
            _ => continue,
        };
        channels.insert(id.to_string(), lens);
    }
    channels
}

/// SD playback surface consumed by the control API.
pub trait SdControl: Send + Sync {
    /// Replaces the controlled Xiaomi targets using the supervisor's validated registrations.
    fn set_streams(&self, _streams: &[StreamRegistration]) {}
    /// Recorded runs for one stream.
    fn timeline(&self, stream_id: &str) -> IpcResult<SdTimeline>;
    /// Seeks to a recorded position and playback speed.
    fn seek(&self, stream_id: &str, timestamp_ms: u64, speed: u8) -> IpcResult<SdPlayback>;
    /// Leaves SD playback and returns to live.
    fn live(&self, stream_id: &str) -> IpcResult<SdLive>;
    /// Reads the engine's current playback state for one stream (read-only; C24).
    ///
    /// The default is the release/placeholder answer: a build without SD integration cannot
    /// observe playback, and guessing would be worse than saying so.
    fn status(&self, _stream_id: &str) -> IpcResult<SdPlaybackStatusDto> {
        Err(IpcError::unavailable(
            Component::EngineSupervisor,
            UnavailableReason::NotIntegrated,
        ))
    }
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
    /// Streams the supervisor registered, with the lens channel the *source* selects.
    ///
    /// Always present, initially empty: a request for a stream that is not in this map is
    /// refused before any capability is minted or any request is sent (fail closed).
    channels: RwLock<BTreeMap<String, SdChannel>>,
    /// Serialises timeline/seek/live so one drawer's operations cannot interleave
    /// (a late seek must not apply after a return-to-live, or vice versa).
    playback_control: Mutex<()>,
    /// C21: bumped by every validated seek/live call. A deferred playback probe only records
    /// when this is unchanged, so a superseded seek never logs a stale state.
    probe_generation: Arc<AtomicU64>,
    /// C21: deferred probe threads alive at once (a user dragging the timeline).
    probes_in_flight: Arc<AtomicU32>,
    /// C21: how many of those slots each operation generation holds, so a superseded
    /// generation's budget can be released before its threads wake (C21-R05).
    probe_slots: Arc<Mutex<BTreeMap<u64, u32>>>,
    /// C21: when to sample the engine's playback state after an acknowledged seek/live.
    /// Empty vectors disable the sampling (deterministic tests).
    probe_delays: ProbeDelays,
    /// C21: test seam. When set, playback probes are delivered here instead of the
    /// diagnostics file, so a test can observe the samples deterministically.
    probe_sink: Option<PlaybackProbeSink>,
}

/// C21: receiver of one sampled playback state (see [`DesktopSd::probe_sink`]).
type PlaybackProbeSink =
    Arc<dyn Fn(&str, &str, Duration, &Result<PlaybackProbe, String>) + Send + Sync>;
/// C21: delays after an acknowledged operation at which the engine's playback state is
/// sampled and recorded.
///
/// An in-place seek is expected to deliver its first recording keyframe in well under a
/// second, and the engine clears its `seeking` flag only when such a keyframe passes its
/// filters. So a late sample that still says `seeking=true` is the direct evidence that the
/// camera accepted the command but never delivered a playable recording; a late sample with
/// `seeking=false` and an advancing position proves frames are flowing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeDelays {
    seek: Vec<Duration>,
    live: Vec<Duration>,
}

impl Default for ProbeDelays {
    fn default() -> Self {
        Self {
            seek: vec![Duration::from_millis(1_500), Duration::from_secs(6)],
            live: vec![Duration::from_millis(1_500)],
        }
    }
}

/// Upper bound on deferred probe threads alive at once (two per seek; a superseded seek's
/// slots are released as soon as the next operation starts).
const MAX_PLAYBACK_PROBES: u32 = 16;
/// Largest in-file position (seconds) considered plausible in a sampled state.
const MAX_PLAYBACK_POSITION_S: u64 = 10_000_000;

impl DesktopSd {
    /// Creates the service for one app instance.
    pub fn new(engine: Arc<dyn EngineControl>) -> Result<Self, IpcError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|_| IpcError::Internal {
                reason: "sd_runtime".to_string(),
            })?;
        Ok(Self {
            engine,
            runtime,
            channels: RwLock::default(),
            playback_control: Mutex::new(()),
            probe_generation: Arc::new(AtomicU64::new(0)),
            probes_in_flight: Arc::new(AtomicU32::new(0)),
            probe_slots: Arc::new(Mutex::new(BTreeMap::new())),
            probe_delays: ProbeDelays::default(),
            probe_sink: None,
        })
    }

    /// Disables the deferred playback probes (deterministic tests; diagnostics only).
    #[doc(hidden)]
    pub fn without_playback_probes(mut self) -> Self {
        self.probe_delays = ProbeDelays {
            seek: Vec::new(),
            live: Vec::new(),
        };
        self
    }

    /// Overrides the deferred playback probe delays (deterministic tests; diagnostics only).
    #[doc(hidden)]
    pub fn with_playback_probe_delays(mut self, delays: ProbeDelays) -> Self {
        self.probe_delays = delays;
        self
    }

    /// Delivers the deferred playback probes to `sink` instead of the diagnostics file
    /// (deterministic tests; diagnostics only).
    #[cfg(test)]
    fn with_playback_probe_sink<S>(mut self, sink: S) -> Self
    where
        S: Fn(&str, &str, Duration, &Result<PlaybackProbe, String>) + Send + Sync + 'static,
    {
        self.probe_sink = Some(Arc::new(sink));
        self
    }

    fn now_ms() -> u64 {
        camdeck_storage::now_ms()
    }

    /// Mints a scoped `read` capability for the given engine instance.
    fn client(&self, stream_id: &str, total: Duration) -> IpcResult<HttpClient> {
        mint_client(self.engine.as_ref(), stream_id, total)
    }

    /// Reads one bounded JSON document from the engine on the service runtime.
    fn request_json(&self, client: &HttpClient, path: &str, post: bool) -> IpcResult<Vec<u8>> {
        self.runtime.block_on(request_json(client, path, post))
    }

    /// Reads one bounded JSON document with a request-specific error mapping.
    ///
    /// Only the seek POST uses this: its two definite failures (504/422) must not be flattened
    /// into the generic `sd_timeout`/`sd_engine_status` codes the other routes keep.
    fn request_json_mapped(
        &self,
        client: &HttpClient,
        path: &str,
        post: bool,
        map_error: fn(HttpClientError) -> IpcError,
    ) -> IpcResult<Vec<u8>> {
        self.runtime
            .block_on(request_json_mapped(client, path, post, map_error))
    }

    fn timeline_body(&self, client: &HttpClient, path: &str) -> IpcResult<Vec<u8>> {
        // Timeline JSON can arrive `Transfer-Encoding: chunked` (Go does not know the length
        // up front), which the bounded JSON client rejects. Use the streaming reader instead,
        // but keep one absolute deadline across the open *and* the whole body, and bound the
        // accumulated document even without a declared `Content-Length`.
        self.runtime.block_on(async {
            tokio::time::timeout(TIMELINE_TIMEOUT, async {
                let mut response = client.open_stream(path).await.map_err(map_engine_error)?;
                let mut body = Vec::new();
                while let Some(chunk) =
                    response.read_chunk().await.map_err(|error| match error {
                        camdeck_engine::StreamError::TooLarge => response_too_large(),
                        _ => protocol_error(),
                    })?
                {
                    if body.len().saturating_add(chunk.len()) > SD_MAX_TIMELINE_BODY_BYTES {
                        return Err(response_too_large());
                    }
                    body.extend(chunk);
                }
                Ok(body)
            })
            .await
            .map_err(|_| map_engine_error(HttpClientError::Timeout))?
        })
    }

    /// Reads the engine's playback state for one registered stream.
    fn playback_state(&self, client: &HttpClient, path: &str) -> IpcResult<EnginePlaybackStatus> {
        let body = self.request_json(client, path, false)?;
        serde_json::from_slice(&body).map_err(|_| protocol_error())
    }

    /// C24: reads the playback state strictly for the read-only status command.
    ///
    /// The lenient [`EnginePlaybackStatus`] is right for seek/live diagnostics, which only use
    /// `active`; it defaults an absent or malformed `is_playback`/`seeking` to `false`. That
    /// default must never decide whether the camera started playback, so the status command
    /// requires both flags instead and refuses the observation otherwise.
    fn playback_state_strict(
        &self,
        client: &HttpClient,
        path: &str,
    ) -> IpcResult<EnginePlaybackStatusStrict> {
        let body = self.request_json(client, path, false)?;
        parse_playback_status_strict(&body).map_err(|_| protocol_error())
    }

    /// The lens channel the accepted registration selects for this stream.
    fn channel_for(&self, stream_id: &str) -> IpcResult<SdChannel> {
        self.channels
            .read()
            .expect("SD stream map")
            .get(stream_id)
            .copied()
            .ok_or_else(|| IpcError::invalid("streamId", "sd_unavailable"))
    }

    /// C21: starts a new operation generation, so probes queued by an earlier seek or
    /// return to live are dropped instead of recording a state that no longer applies, and
    /// releases the budget those superseded probes still hold (C21-R05: a user who seeks
    /// several times within the probe window keeps getting samples for the latest seek).
    fn begin_operation(&self) -> u64 {
        let mut slots = self.probe_slots.lock().expect("SD probe slots");
        let superseded: u32 = slots.values().copied().sum();
        if superseded > 0 {
            self.probes_in_flight
                .fetch_sub(superseded, Ordering::SeqCst);
        }
        slots.clear();
        drop(slots);
        self.probe_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// C21: samples the engine's playback state at each delay and records it.
    ///
    /// Each sample runs on its own short-lived thread: it must never delay the IPC response
    /// (the drawer stays responsive) and never holds the playback-control lock.
    fn schedule_playback_probes(
        &self,
        stream_id: &str,
        channel: SdChannel,
        op: &'static str,
        generation: u64,
        delays: &[Duration],
    ) {
        let recorder = match &self.probe_sink {
            Some(sink) => ProbeRecorder::Sink(Arc::clone(sink)),
            None => ProbeRecorder::Log,
        };
        self.schedule_playback_probes_with(stream_id, channel, op, generation, delays, recorder)
    }

    /// C21: the scheduling half of [`Self::schedule_playback_probes`], with the record sink
    /// injected so a test can observe the samples deterministically.
    fn schedule_playback_probes_with(
        &self,
        stream_id: &str,
        channel: SdChannel,
        op: &'static str,
        generation: u64,
        delays: &[Duration],
        recorder: ProbeRecorder,
    ) {
        if delays.is_empty() {
            return;
        }
        let in_flight = self.probes_in_flight.load(Ordering::SeqCst);
        if in_flight.saturating_add(delays.len() as u32) > MAX_PLAYBACK_PROBES {
            return;
        }
        self.reserve_probe_slots(generation, delays.len() as u32);
        let recorder = Arc::new(recorder);
        for delay in delays.iter().copied() {
            let engine = Arc::clone(&self.engine);
            let generation_counter = Arc::clone(&self.probe_generation);
            let in_flight = Arc::clone(&self.probes_in_flight);
            let probe_slots = Arc::clone(&self.probe_slots);
            let recorder = Arc::clone(&recorder);
            let stream_id = stream_id.to_string();
            let spawned = std::thread::Builder::new()
                .name("sd-playback-probe".to_string())
                .spawn(move || {
                    std::thread::sleep(delay);
                    // A newer seek/live superseded this operation: its state is not ours.
                    if generation_counter.load(Ordering::SeqCst) == generation {
                        let probe = sample_playback(engine.as_ref(), &stream_id, channel);
                        match recorder.as_ref() {
                            ProbeRecorder::Sink(sink) => sink(&stream_id, op, delay, &probe),
                            ProbeRecorder::Log => {
                                record_playback_probe(&stream_id, op, delay, &probe)
                            }
                        }
                    }
                    // Give the slot back only if this generation still holds it: a newer
                    // operation has already released the budget of a superseded one.
                    let mut slots = probe_slots.lock().expect("SD probe slots");
                    if let Some(held) = slots.get_mut(&generation) {
                        if *held <= 1 {
                            slots.remove(&generation);
                        } else {
                            *held -= 1;
                        }
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            // A probe that could not be spawned must not keep its slot for the process
            // lifetime: four such failures would silence every later seek (C21-R05).
            if spawned.is_err() {
                self.release_probe_slot(generation);
            }
        }
    }

    /// C21: reserves `count` budget slots for `generation`'s deferred probes.
    fn reserve_probe_slots(&self, generation: u64, count: u32) {
        self.probes_in_flight.fetch_add(count, Ordering::SeqCst);
        *self
            .probe_slots
            .lock()
            .expect("SD probe slots")
            .entry(generation)
            .or_default() += count;
    }

    /// C21: gives one reserved slot back (a probe that never ran).
    fn release_probe_slot(&self, generation: u64) {
        let mut slots = self.probe_slots.lock().expect("SD probe slots");
        if let Some(held) = slots.get_mut(&generation) {
            if *held <= 1 {
                slots.remove(&generation);
            } else {
                *held -= 1;
            }
            self.probes_in_flight.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// C21: where a deferred playback probe is delivered: the diagnostics file, or a test sink.
enum ProbeRecorder {
    Log,
    Sink(PlaybackProbeSink),
}

/// Mints a scoped `read` capability for the given engine instance (C21: shared with the
/// deferred playback probe, which runs outside the service).
fn mint_client(
    engine: &dyn EngineControl,
    stream_id: &str,
    total: Duration,
) -> IpcResult<HttpClient> {
    let unreachable =
        || IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable);
    let origin = engine.origin().ok_or_else(unreachable)?;
    let key: Arc<SessionKey> = engine.session_key().ok_or_else(unreachable)?;
    if engine.origin().as_deref() != Some(origin.as_str()) {
        return Err(unreachable());
    }
    let endpoint = LoopbackEndpoint::parse(&origin).map_err(|_| IpcError::Internal {
        reason: "engine_origin".to_string(),
    })?;
    let token = token::issue(
        &key,
        stream_id,
        CapabilityOps::READ,
        Duration::from_secs(SD_CAPABILITY_TTL_SECS),
        camdeck_storage::now_ms() / 1000,
    )
    .map_err(|_| IpcError::invalid("streamId", "invalid_stream"))?;
    Ok(HttpClient::new_capability(
        endpoint,
        token,
        HttpTimeouts {
            connect: Duration::from_secs(2),
            total,
        },
    ))
}

/// One bounded JSON request to the engine (typed errors, never the engine's text).
async fn request_json(client: &HttpClient, path: &str, post: bool) -> IpcResult<Vec<u8>> {
    request_json_mapped(client, path, post, map_engine_error).await
}

/// [`request_json`] with a request-specific mapping for the engine's HTTP failures.
async fn request_json_mapped(
    client: &HttpClient,
    path: &str,
    post: bool,
    map_error: fn(HttpClientError) -> IpcError,
) -> IpcResult<Vec<u8>> {
    let response = if post {
        client.post(path).await
    } else {
        client.get(path).await
    };
    let response = response.map_err(map_error)?;
    if response.body.len() > SD_MAX_BODY_BYTES {
        return Err(response_too_large());
    }
    Ok(response.body)
}

/// C21: one sample of the engine's playback state for a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlaybackProbe {
    /// A producer exists for the stream.
    active: bool,
    /// The engine believes the camera is playing a recording.
    playback: bool,
    /// The engine is still waiting for the first recording keyframe (none arrived yet).
    seeking: bool,
    speed: u8,
    /// Seconds since the engine's playback start (the accepted seek target), when both ends are
    /// known. This is **not** an in-file position: the patched engine sets `start_time` to the
    /// seek target (`file_start + offset`), not to the recording file's start.
    position_offset_s: Option<u64>,
}

/// C21: reads the engine's playback state once, or the typed error code that stopped it.
fn sample_playback(
    engine: &dyn EngineControl,
    stream_id: &str,
    channel: SdChannel,
) -> Result<PlaybackProbe, String> {
    let client = mint_client(engine, stream_id, PLAYBACK_TIMEOUT)
        .map_err(|error| diagnostic_code(&error))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "internal:sd_runtime".to_string())?;
    let body = runtime
        .block_on(request_json(
            &client,
            &playback_path(stream_id, channel),
            false,
        ))
        .map_err(|error| diagnostic_code(&error))?;
    Ok(playback_probe(&parse_playback_status(&body)?))
}

/// C21: parses one playback-status document (typed protocol error, never engine text).
fn parse_playback_status(body: &[u8]) -> Result<EnginePlaybackStatus, String> {
    serde_json::from_slice(body).map_err(|_| "internal:sd_protocol".to_string())
}

/// C24: parses the playback document strictly for the read-only status command.
fn parse_playback_status_strict(body: &[u8]) -> Result<EnginePlaybackStatusStrict, String> {
    serde_json::from_slice(body).map_err(|_| "internal:sd_protocol".to_string())
}

/// C21: reduces a playback-status document to the names/numbers a record may carry.
fn playback_probe(status: &EnginePlaybackStatus) -> PlaybackProbe {
    let position_offset_s = (status.is_playback && status.timestamp >= status.start_time)
        .then(|| status.timestamp - status.start_time)
        .filter(|offset| (status.timestamp > 0) && *offset <= MAX_PLAYBACK_POSITION_S);
    PlaybackProbe {
        active: status.active,
        playback: status.is_playback,
        seeking: status.seeking,
        speed: status.speed,
        position_offset_s,
    }
}

/// C24: reduces one strict playback-status document to the closed, read-only wire DTO.
///
/// `position_offset_ms` is **milliseconds since the engine's playback start**, which the
/// patched engine sets to the accepted seek target (`file_start + offset`), not to the start of
/// the recording file. It is only reported while the engine confirms playback is running
/// (`active`, `playback=true`, `seeking=false`): while still waiting for the first recording
/// keyframe the engine's `ts − start_time` is 0 and is not a position the user could rely on.
/// The span is bounded by [`MAX_PLAYBACK_POSITION_S`]. Absolute recording times never leave
/// this function.
///
/// `speed` is the closed vocabulary `0` (unknown) / `1` / `4` / `16`: an engine value this
/// build does not define becomes "unknown" instead of failing a read-only diagnostic command.
fn playback_status_dto(
    stream_id: &str,
    status: &EnginePlaybackStatusStrict,
) -> SdPlaybackStatusDto {
    let position_offset_ms = if status.active && status.is_playback && !status.seeking {
        match (status.start_time, status.timestamp) {
            (Some(start_time), Some(timestamp))
                if start_time > 0 && timestamp >= start_time && timestamp > 0 =>
            {
                let offset = timestamp - start_time;
                (offset <= MAX_PLAYBACK_POSITION_S)
                    .then(|| offset.checked_mul(1000))
                    .flatten()
            }
            _ => None,
        }
    } else {
        None
    };
    SdPlaybackStatusDto {
        stream_id: stream_id.to_string(),
        active: status.active,
        playback: status.is_playback,
        seeking: status.seeking,
        speed: status
            .speed
            .filter(|speed| SUPPORTED_SPEEDS.contains(speed))
            .unwrap_or(0),
        position_offset_ms,
    }
}

/// C21: names/numbers-only record of one sampled playback state.
fn playback_probe_line(
    stream_id: &str,
    op: &str,
    delay: Duration,
    probe: &Result<PlaybackProbe, String>,
) -> String {
    let stream = stream_fingerprint(stream_id);
    let mut fields = vec![
        ("stream", LogField::Text(&stream)),
        ("op", LogField::Text(op)),
        (
            "since_ms",
            LogField::Num(u64::try_from(delay.as_millis()).unwrap_or(u64::MAX)),
        ),
    ];
    match probe {
        Ok(probe) => {
            fields.extend([
                ("result", LogField::Text("ok")),
                ("active", LogField::Bool(probe.active)),
                ("playback", LogField::Bool(probe.playback)),
                ("seeking", LogField::Bool(probe.seeking)),
                ("speed", LogField::Num(u64::from(probe.speed))),
                (
                    "position_offset_s",
                    match probe.position_offset_s {
                        Some(offset) => LogField::Num(offset),
                        None => LogField::Text("-"),
                    },
                ),
            ]);
        }
        Err(code) => {
            fields.extend([
                ("result", LogField::Text("error")),
                ("code", LogField::Text(code)),
            ]);
        }
    }
    format_event("sd", "playback", &fields)
}

/// C21: the playback state observed right before a timeline/seek/live call (`pre_*`).
fn playback_state_fields(status: &EnginePlaybackStatus) -> Vec<(&'static str, LogField<'static>)> {
    vec![
        ("pre_active", LogField::Bool(status.active)),
        ("pre_playback", LogField::Bool(status.is_playback)),
        ("pre_seeking", LogField::Bool(status.seeking)),
        ("pre_speed", LogField::Num(u64::from(status.speed))),
    ]
}

fn protocol_error() -> IpcError {
    IpcError::Internal {
        reason: "sd_protocol".to_string(),
    }
}

fn response_too_large() -> IpcError {
    IpcError::Internal {
        reason: "sd_response_too_large".to_string(),
    }
}

impl SdControl for DesktopSd {
    fn set_streams(&self, streams: &[StreamRegistration]) {
        *self.channels.write().expect("SD stream map") = registered_sd_channels(streams);
    }

    fn timeline(&self, stream_id: &str) -> IpcResult<SdTimeline> {
        let started = Instant::now();
        // A timeline read changes no playback state, so it neither starts an operation
        // generation nor cancels the probes a recent seek queued (C21-R05).
        let mut pre_state = None;
        let result = (|| {
            crate::ipc::types::validate_id("streamId", stream_id)?;
            let _control = self.playback_control.lock().expect("SD playback control");
            let channel = self.channel_for(stream_id)?;
            let client = self.client(stream_id, TIMELINE_TIMEOUT)?;
            // The engine reads the timeline over the camera's *already-connected* MISS session
            // and only takes the channel from the registered source. With no active producer it
            // would dial a second camera session, which this core never allows: check first.
            let status = self.playback_state(&client, &playback_path(stream_id, channel))?;
            pre_state = Some(status);
            if !status.active {
                return Err(IpcError::invalid("sd", "no_active_stream"));
            }
            let path = format!("/api/xiaomi/timeline?src={stream_id}");
            let body = self.timeline_body(&client, &path)?;
            parse_timeline(stream_id, &body)
        })();
        log_timeline_outcome(stream_id, started, &result, pre_state.as_ref());
        result
    }

    fn seek(&self, stream_id: &str, timestamp_ms: u64, speed: u8) -> IpcResult<SdPlayback> {
        let started = Instant::now();
        // The generation starts only once the arguments are valid: a refused call must not
        // cancel the probes an earlier, acknowledged seek is still waiting for (C21-R05).
        let mut generation = 0u64;
        let mut pre_state = None;
        let result = (|| {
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
            generation = self.begin_operation();
            let _control = self.playback_control.lock().expect("SD playback control");
            let channel = self.channel_for(stream_id)?;
            let path = playback_path(stream_id, channel);
            let client = self.client(stream_id, PLAYBACK_TIMEOUT)?;
            // `SeekActive` only works on the camera's already-connected MISS producer; it never
            // opens a new camera session. Without one the engine answers 502 and the seek would
            // be lost silently, so refuse with an honest typed reason.
            let status = self.playback_state(&client, &path)?;
            pre_state = Some(status);
            if !status.active {
                return Err(IpcError::invalid("sd", "no_active_stream"));
            }
            let timestamp_secs = timestamp_ms / 1000;
            let path = format!("{path}&action=seek&ts={timestamp_secs}&speed={speed}");
            // C25: only this POST carries the two-step seek's definite failure statuses. The
            // pre-seek activity check above and every other SD route keep `map_engine_error`.
            let body = self.request_json_mapped(&client, &path, true, map_seek_engine_error)?;
            let ack: EngineSeek = serde_json::from_slice(&body).map_err(|_| protocol_error())?;
            if !ack.ok {
                return Err(IpcError::invalid("sd", "seek_rejected"));
            }
            // Go reports the accepted file start and in-file offset in **seconds**. Convert
            // exactly (rejecting overflow) and only report the position the engine accepted.
            let file_start_ms = ack
                .file_start
                .and_then(|seconds| seconds.checked_mul(1000))
                .filter(|start| *start >= MIN_SD_TIMESTAMP_MS)
                .ok_or_else(protocol_error)?;
            let offset_ms = ack
                .offset
                .and_then(|seconds| seconds.checked_mul(1000))
                .ok_or_else(protocol_error)?;
            if !file_start_ms
                .checked_add(offset_ms)
                .is_some_and(|actual| actual <= latest)
            {
                return Err(protocol_error());
            }
            // C21: the acknowledgement only proves the command was written. Sample the
            // engine's playback state afterwards to learn whether a recording started.
            self.schedule_playback_probes(
                stream_id,
                channel,
                "seek",
                generation,
                &self.probe_delays.seek,
            );
            Ok(SdPlayback {
                stream_id: stream_id.to_string(),
                timestamp_ms,
                speed,
                file_start_ms,
                offset_ms,
                accepted: true,
            })
        })();
        log_seek_outcome(stream_id, speed, started, &result, pre_state.as_ref());
        result
    }

    fn live(&self, stream_id: &str) -> IpcResult<SdLive> {
        let started = Instant::now();
        let mut generation = 0u64;
        let mut pre_state = None;
        let result = (|| {
            crate::ipc::types::validate_id("streamId", stream_id)?;
            generation = self.begin_operation();
            let _control = self.playback_control.lock().expect("SD playback control");
            let channel = self.channel_for(stream_id)?;
            let path = playback_path(stream_id, channel);
            let client = self.client(stream_id, PLAYBACK_TIMEOUT)?;
            // A producer that still exists may be in playback, or may still be applying a seek
            // whose response was lost/timed out. Always ask it to return to live; the engine's
            // `SwitchToLive` is idempotent when it is already live. If the producer is gone there
            // is nothing to unwind (the engine would answer 502 "no active stream").
            let status = self.playback_state(&client, &path)?;
            pre_state = Some(status);
            if status.active {
                let body = self.request_json(&client, &format!("{path}&action=live"), true)?;
                let ack: EngineLive =
                    serde_json::from_slice(&body).map_err(|_| protocol_error())?;
                if !ack.ok {
                    return Err(IpcError::invalid("sd", "live_rejected"));
                }
                // C21: confirm afterwards that the stream really left playback.
                self.schedule_playback_probes(
                    stream_id,
                    channel,
                    "live",
                    generation,
                    &self.probe_delays.live,
                );
            }
            Ok(SdLive {
                stream_id: stream_id.to_string(),
                accepted: true,
            })
        })();
        log_live_outcome(stream_id, started, &result, pre_state.as_ref());
        result
    }

    fn status(&self, stream_id: &str) -> IpcResult<SdPlaybackStatusDto> {
        // Read-only: unlike timeline/seek this never changes playback, so it neither starts an
        // operation generation nor cancels the probes a recent seek queued (C21-R05). It uses
        // the same validation, capability minting and error mapping as `seek`, with no new
        // engine route: the existing GET document is sampled once. The read gets its own short
        // timeout (no camera write, and the drawer's controls are waiting for it).
        crate::ipc::types::validate_id("streamId", stream_id)?;
        let _control = self.playback_control.lock().expect("SD playback control");
        let channel = self.channel_for(stream_id)?;
        let path = playback_path(stream_id, channel);
        let client = self.client(stream_id, SD_STATUS_TIMEOUT)?;
        let status = self.playback_state_strict(&client, &path)?;
        Ok(playback_status_dto(stream_id, &status))
    }
}

/// C20: names-codes-and-counts-only diagnostic code for a typed SD failure.
///
/// The owner's log had no SD outcomes at all, so an incident (timeline/seek/live) could not
/// be reconstructed. This maps the typed error to its own fixed vocabulary; engine text and
/// absolute recording timestamps never reach the record (a timestamp would reveal when
/// someone is at home, and the copied diagnostics payload leaves the machine).
fn diagnostic_code(error: &IpcError) -> String {
    match error {
        IpcError::InvalidArgument { reason, .. } => format!("invalid_argument:{reason}"),
        IpcError::Unavailable { reason, .. } => format!(
            "unavailable:{}",
            match reason {
                UnavailableReason::NotIntegrated => "not_integrated",
                UnavailableReason::Unreachable => "unreachable",
                UnavailableReason::AuthRequired => "auth_required",
            }
        ),
        IpcError::Internal { reason } => format!("internal:{reason}"),
        IpcError::Persistence { .. } => "persistence".to_string(),
        IpcError::Cloud { .. } => "cloud".to_string(),
        IpcError::CameraControl { .. } => "camera_control".to_string(),
        IpcError::NotPicked { .. } => "not_picked".to_string(),
        IpcError::Cancelled { .. } => "cancelled".to_string(),
    }
}

/// Short stable fingerprint of the stream (never the stream id itself).
fn stream_fingerprint(stream_id: &str) -> String {
    camdeck_security::hashing::sha256_hex(stream_id.as_bytes())
        .chars()
        .take(8)
        .collect()
}

/// C20/C21: one `timeline` outcome — segment/day counts and elapsed ms, or the typed error
/// code — preceded by the playback state observed before the request (`pre_*`).
fn timeline_outcome_line(
    stream_id: &str,
    elapsed_ms: u64,
    result: &IpcResult<SdTimeline>,
    pre: Option<&EnginePlaybackStatus>,
) -> String {
    let stream = stream_fingerprint(stream_id);
    let code = result.as_ref().err().map(diagnostic_code);
    let mut fields: Vec<(&str, LogField<'_>)> = vec![
        ("stream", LogField::Text(&stream)),
        ("elapsed_ms", LogField::Num(elapsed_ms)),
    ];
    match result {
        Ok(timeline) => {
            fields.extend([
                ("accepted", LogField::Bool(true)),
                (
                    "segments",
                    LogField::Num(u64::try_from(timeline.segments.len()).unwrap_or(u64::MAX)),
                ),
                (
                    "days",
                    LogField::Num(u64::try_from(timeline.days.len()).unwrap_or(u64::MAX)),
                ),
            ]);
        }
        Err(_) => {
            fields.extend([
                ("accepted", LogField::Bool(false)),
                ("code", LogField::Text(code.as_deref().unwrap_or("-"))),
            ]);
        }
    }
    if let Some(pre) = pre {
        fields.extend(playback_state_fields(pre));
    }
    format_event("sd", "timeline", &fields)
}

fn log_timeline_outcome(
    stream_id: &str,
    started: Instant,
    result: &IpcResult<SdTimeline>,
    pre: Option<&EnginePlaybackStatus>,
) {
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    record_body(&timeline_outcome_line(stream_id, elapsed_ms, result, pre));
}

/// C20/C21: one `seek` outcome — accepted/reason, in-file offset in seconds and speed —
/// preceded by the playback state observed before the request (`pre_*`).
fn seek_outcome_line(
    stream_id: &str,
    speed: u8,
    elapsed_ms: u64,
    result: &IpcResult<SdPlayback>,
    pre: Option<&EnginePlaybackStatus>,
) -> String {
    let stream = stream_fingerprint(stream_id);
    let code = result.as_ref().err().map(diagnostic_code);
    let mut fields: Vec<(&str, LogField<'_>)> = vec![
        ("stream", LogField::Text(&stream)),
        ("speed", LogField::Num(u64::from(speed))),
        ("elapsed_ms", LogField::Num(elapsed_ms)),
    ];
    match result {
        Ok(playback) => {
            fields.extend([
                ("accepted", LogField::Bool(playback.accepted)),
                ("reason", LogField::Text("ok")),
                ("offset_seconds", LogField::Num(playback.offset_ms / 1000)),
            ]);
        }
        Err(_) => {
            fields.extend([
                ("accepted", LogField::Bool(false)),
                ("reason", LogField::Text(code.as_deref().unwrap_or("-"))),
            ]);
        }
    }
    if let Some(pre) = pre {
        fields.extend(playback_state_fields(pre));
    }
    format_event("sd", "seek", &fields)
}

fn log_seek_outcome(
    stream_id: &str,
    speed: u8,
    started: Instant,
    result: &IpcResult<SdPlayback>,
    pre: Option<&EnginePlaybackStatus>,
) {
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    record_body(&seek_outcome_line(
        stream_id, speed, elapsed_ms, result, pre,
    ));
}

/// C20/C21: one `live` outcome (accepted or the typed error code), preceded by the playback
/// state observed before the request (`pre_*`).
fn live_outcome_line(
    stream_id: &str,
    elapsed_ms: u64,
    result: &IpcResult<SdLive>,
    pre: Option<&EnginePlaybackStatus>,
) -> String {
    let stream = stream_fingerprint(stream_id);
    let code = result.as_ref().err().map(diagnostic_code);
    let mut fields: Vec<(&str, LogField<'_>)> = vec![
        ("stream", LogField::Text(&stream)),
        ("elapsed_ms", LogField::Num(elapsed_ms)),
    ];
    match result {
        Ok(live) => {
            fields.push(("accepted", LogField::Bool(live.accepted)));
        }
        Err(_) => {
            fields.extend([
                ("accepted", LogField::Bool(false)),
                ("code", LogField::Text(code.as_deref().unwrap_or("-"))),
            ]);
        }
    }
    if let Some(pre) = pre {
        fields.extend(playback_state_fields(pre));
    }
    format_event("sd", "live", &fields)
}

fn log_live_outcome(
    stream_id: &str,
    started: Instant,
    result: &IpcResult<SdLive>,
    pre: Option<&EnginePlaybackStatus>,
) {
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    record_body(&live_outcome_line(stream_id, elapsed_ms, result, pre));
}

/// C21: records one sampled playback state (`source=sd event=playback`).
fn record_playback_probe(
    stream_id: &str,
    op: &str,
    delay: Duration,
    probe: &Result<PlaybackProbe, String>,
) {
    record_body(&playback_probe_line(stream_id, op, delay, probe));
}

fn playback_path(stream_id: &str, channel: SdChannel) -> String {
    format!("/api/xiaomi/playback?src={stream_id}{}", channel.query())
}

/// Parses the engine timeline document into the closed wire DTO.
///
/// The engine keys are `segments` / `days` with seconds; unknown extra keys (`raw_count`,
/// `elapsed_ms`, `protocol`) are ignored here on purpose so a future additive engine field
/// does not break 1.0 parsing, while every field this build *uses* is validated.
pub fn parse_timeline(stream_id: &str, body: &[u8]) -> IpcResult<SdTimeline> {
    let mut parsed: EngineTimeline = serde_json::from_slice(body).map_err(|_| protocol_error())?;
    if parsed.segments.len() > MAX_TIMELINE_RUNS || parsed.days.len() > MAX_TIMELINE_DAYS {
        return Err(response_too_large());
    }
    let mut segments = Vec::with_capacity(parsed.segments.len());
    for segment in parsed.segments {
        let start_ms = u64::from(segment.start) * 1000;
        if start_ms < MIN_SD_TIMESTAMP_MS || segment.end <= segment.start {
            return Err(protocol_error());
        }
        segments.push(SdSegment {
            start_ms,
            end_ms: u64::from(segment.end) * 1000,
            duration_ms: u64::from(segment.end - segment.start) * 1000,
            kind: segment.kind,
        });
    }
    if parsed.days.iter().any(|day| !valid_day(day))
        || segments.is_empty() != parsed.days.is_empty()
    {
        return Err(protocol_error());
    }
    segments.sort_by_key(|segment| segment.start_ms);
    parsed.days.sort_unstable();
    parsed.days.dedup();
    Ok(SdTimeline {
        stream_id: stream_id.to_string(),
        segments,
        days: parsed.days,
    })
}

fn valid_day(day: &str) -> bool {
    let bytes = day.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes
            .iter()
            .enumerate()
            .any(|(index, byte)| index != 4 && index != 7 && !byte.is_ascii_digit())
    {
        return false;
    }
    let year: u32 = day[..4].parse().expect("ASCII year");
    let month: u32 = day[5..7].parse().expect("ASCII month");
    let day: u32 = day[8..].parse().expect("ASCII day");
    let leap_year = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last = match month {
        2 if leap_year => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => 0,
    };
    year > 0 && (1..=last).contains(&day)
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
        HttpClientError::Timeout | HttpClientError::Status(504) => IpcError::Internal {
            reason: "sd_timeout".to_string(),
        },
        HttpClientError::Status(_) | HttpClientError::RedirectBlocked => IpcError::Internal {
            reason: "sd_engine_status".to_string(),
        },
        HttpClientError::Connect(_) | HttpClientError::Io(_) => {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
        }
        HttpClientError::ResponseTooLarge => response_too_large(),
        _ => IpcError::Internal {
            reason: "sd_engine_protocol".to_string(),
        },
    }
}

/// C25: the two definite failures of the engine's bounded two-step seek.
///
/// The engine primes playback at the recording's start and only then seeks to the chosen
/// position, answering once a recording keyframe at that position was dispatched:
/// * `504` — the camera did not start playback even at the recording's start;
/// * `422` — playback started, but the chosen position never delivered a frame.
///
/// In both cases the engine has already stopped playback and restored the live stream, so the
/// renderer must not start a decoder replacement or send a cleanup `sd_live`. Every other
/// failure (including a client-side timeout, where the command may still have been applied)
/// keeps the shared mapping and the existing cleanup behaviour.
fn map_seek_engine_error(error: HttpClientError) -> IpcError {
    match error {
        HttpClientError::Status(504) => IpcError::invalid("sd", "playback_start_timeout"),
        HttpClientError::Status(422) => IpcError::invalid("sd", "playback_position_timeout"),
        other => map_engine_error(other),
    }
}

#[derive(Deserialize)]
struct EngineTimeline {
    segments: Vec<EngineSegment>,
    days: Vec<String>,
}

#[derive(Deserialize)]
struct EngineSegment {
    start: u32,
    end: u32,
    #[serde(rename = "type")]
    kind: u8,
}

/// The engine's playback-status document (`GET /api/xiaomi/playback?src=…`).
///
/// `active` is the only field the request path depends on. The C21 fields describe what the
/// camera is really doing and are additive on the engine side, so they default when an
/// engine omits them — and, being diagnostic only, a field of an unexpected type falls back
/// to its default too instead of failing a seek that the engine accepted (C21-R11).
/// `start_time` and `ts` are absolute recording times and are never written to a record:
/// only their difference is. The patched engine sets `start_time` to the accepted seek target
/// (`file_start + offset`), so that difference is **elapsed playback since the seek target**,
/// not an in-file position.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
struct EnginePlaybackStatus {
    active: bool,
    #[serde(default, deserialize_with = "lenient")]
    start_time: u64,
    /// Unix seconds of the current recording position (0 while live or unknown).
    #[serde(default, rename = "ts", deserialize_with = "lenient")]
    timestamp: u64,
    #[serde(default, deserialize_with = "lenient")]
    speed: u8,
    #[serde(default, deserialize_with = "lenient")]
    is_playback: bool,
    #[serde(default, deserialize_with = "lenient")]
    seeking: bool,
}

/// Deserializes a diagnostic-only field leniently: a value that does not fit the type
/// becomes the type's default instead of failing the whole document.
fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + serde::de::DeserializeOwned,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// C24: the engine's playback document as needed by the read-only status command.
///
/// Unlike [`EnginePlaybackStatus`], `active`, `is_playback` and `seeking` have no default: an
/// absent or malformed required flag fails the parse (`sd_protocol`) so the renderer can say
/// "unconfirmed" instead of deriving a false diagnosis. The position fields stay lenient — a
/// missing or malformed `start_time`/`ts` only means "no numeric position".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
struct EnginePlaybackStatusStrict {
    active: bool,
    #[serde(default, deserialize_with = "lenient")]
    start_time: Option<u64>,
    /// Unix seconds of the current playback position (the seek target at first).
    #[serde(default, rename = "ts", deserialize_with = "lenient")]
    timestamp: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    speed: Option<u8>,
    is_playback: bool,
    seeking: bool,
}

#[derive(Deserialize)]
struct EngineSeek {
    ok: bool,
    file_start: Option<u64>,
    offset: Option<u64>,
}

#[derive(Deserialize)]
struct EngineLive {
    ok: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineLifecycle;
    use crate::player::UnintegratedPlayer;
    use crate::services::account::CloudAccountService;
    use crate::services::device::DeviceService;
    use crate::state::AppState;
    use camdeck_engine::StreamRegistration;
    use camdeck_micloud::{
        AccountSession, Clock, Credentials, DeviceProfileCatalog, HttpMethod, HttpRequest,
        HttpResponse, HttpTransport, Region, SystemClock, TransportError,
    };
    use camdeck_security::store::MemorySecretStore;
    use std::future::Future;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// C24 test helper: one strict playback observation.
    fn observation(
        active: bool,
        is_playback: bool,
        seeking: bool,
        start_time: Option<u64>,
        timestamp: Option<u64>,
        speed: Option<u8>,
    ) -> EnginePlaybackStatusStrict {
        EnginePlaybackStatusStrict {
            active,
            start_time,
            timestamp,
            speed,
            is_playback,
            seeking,
        }
    }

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
    ///
    /// Each connection is handled on its own thread so a test can observe whether the core
    /// serialises two operations (a serialised core sends the second request only after the
    /// first response arrived).
    struct SdFixture {
        port: u16,
        key: Arc<SessionKey>,
        requests: Arc<Mutex<Vec<String>>>,
        /// Ordered `req <line>` / `res <line>` markers for the serialisation proof.
        events: Arc<Mutex<Vec<String>>>,
        hits: Arc<AtomicUsize>,
        /// C21: what the playback-status document reports (live by default).
        playback: Arc<Mutex<FixturePlayback>>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct FixturePlayback {
        active: bool,
        is_playback: bool,
        seeking: bool,
        start_time: u64,
        ts: u64,
        speed: u8,
    }

    impl Default for FixturePlayback {
        fn default() -> Self {
            Self {
                active: true,
                is_playback: false,
                seeking: false,
                start_time: 0,
                ts: 0,
                speed: 1,
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum FixtureMode {
        Healthy,
        /// Timeline body framed with `Content-Length` instead of chunked.
        ContentLength,
        NotXiaomi,
        UnknownStream,
        Unauthorized,
        NoActive,
        Empty,
        /// Every request answers 504 (client-side request timeout mapping).
        Timeout,
        /// The timeline handler reports the engine's device-side gateway failure (502).
        Gateway,
        /// The seek POST stalls before answering, so a second operation can race it.
        SlowSeek,
        /// C25: the engine's two-step seek could not start playback at the recording's start
        /// (`504 playback_start_timeout`).
        SeekStartTimeout,
        /// C25: playback started, but the chosen position never delivered a frame
        /// (`422 playback_position_timeout`).
        SeekPositionTimeout,
        /// The seek POST connection dies before any response (a lost acknowledgement).
        DropSeek,
        RejectSeek,
        RejectLive,
        /// The engine's return-to-live handler fails with the device gateway status.
        LiveGateway,
        MalformedAck,
    }

    impl SdFixture {
        fn start(mode: FixtureMode) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let key = Arc::new(SessionKey::generate().expect("key"));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let events = Arc::new(Mutex::new(Vec::new()));
            let hits = Arc::new(AtomicUsize::new(0));
            let playback = Arc::new(Mutex::new(FixturePlayback::default()));
            let server_key = Arc::clone(&key);
            let server_requests = Arc::clone(&requests);
            let server_events = Arc::clone(&events);
            let server_hits = Arc::clone(&hits);
            let server_playback = Arc::clone(&playback);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut socket) = stream else { break };
                    let key = Arc::clone(&server_key);
                    let requests = Arc::clone(&server_requests);
                    let events = Arc::clone(&server_events);
                    let hits = Arc::clone(&server_hits);
                    let playback = Arc::clone(&server_playback);
                    std::thread::spawn(move || {
                        let request = read_request(&mut socket);
                        let line = request.lines().next().unwrap_or_default().to_string();
                        hits.fetch_add(1, Ordering::SeqCst);
                        events
                            .lock()
                            .expect("events lock")
                            .push(format!("req {line}"));
                        requests.lock().expect("requests lock").push(line.clone());
                        let response = respond(&key, &request, mode, &playback);
                        let _ = socket.write_all(&response);
                        events
                            .lock()
                            .expect("events lock")
                            .push(format!("res {line}"));
                    });
                }
            });
            Self {
                port,
                key,
                requests,
                events,
                hits,
                playback,
            }
        }

        fn set_playback(&self, playback: FixturePlayback) {
            *self.playback.lock().expect("playback lock") = playback;
        }

        fn engine(&self) -> Arc<dyn EngineControl> {
            Arc::new(StaticEngine {
                origin: format!("http://127.0.0.1:{}", self.port),
                key: Arc::clone(&self.key),
            })
        }

        fn service_with(&self, streams: &[StreamRegistration]) -> DesktopSd {
            let service = DesktopSd::new(self.engine())
                .expect("sd service")
                .without_playback_probes();
            service.set_streams(streams);
            service
        }

        fn service(&self) -> DesktopSd {
            self.service_with(&[register("cam-sd", "cam-sd", "")])
        }
    }

    fn register(id: &str, did: &str, channel: &str) -> StreamRegistration {
        StreamRegistration::xiaomi(
            id,
            format!("xiaomi://12345:cn@?did={did}&model=xiaomi.camera.082ac1{channel}"),
        )
        .expect("registration")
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

    fn respond(
        key: &SessionKey,
        request: &str,
        mode: FixtureMode,
        playback: &Mutex<FixturePlayback>,
    ) -> Vec<u8> {
        let first = request.lines().next().unwrap_or("");
        let method = first.split(' ').next().unwrap_or("");
        let path = first.split(' ').nth(1).unwrap_or("");
        let token = capability_from(request);
        let expected = path
            .split_once("?src=")
            .and_then(|(_, query)| query.split('&').next())
            .unwrap_or_default();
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
        if mode == FixtureMode::Timeout {
            return status(504, "timeout");
        }
        if path.contains("/api/xiaomi/timeline") {
            if mode == FixtureMode::Gateway {
                // The patched engine coalesces device-unsupported, camera timeout and dial
                // failure into one 502 for this route.
                return status(502, "device-side query failed");
            }
            if mode == FixtureMode::Empty {
                return status(200, r#"{"segments":[],"days":[]}"#);
            }
            return timeline_response(mode);
        }
        if path.contains("/api/xiaomi/playback") {
            if method == "GET" {
                // The patched engine's document: a device id, the file start, the current
                // recording position, speed and the three state flags.
                let state = *playback.lock().expect("playback lock");
                let active = state.active && mode != FixtureMode::NoActive;
                return status(
                    200,
                    &format!(
                        r#"{{"did":"synthetic","start_time":{},"ts":{},"speed":{},"active":{active},"is_playback":{},"seeking":{}}}"#,
                        state.start_time, state.ts, state.speed, state.is_playback, state.seeking
                    ),
                );
            }
            // The engine selects the MISS session (and therefore the lens) from the channel
            // the *request* carries for playback. Mirror that: a second-lens stream must send
            // `&channel=2`, and the primary lens must never carry it.
            let second_lens = expected.ends_with("ch2");
            if second_lens != path.contains("&channel=2") {
                return status(400, "wrong lens");
            }
            if path.contains("action=seek") {
                if mode == FixtureMode::SlowSeek {
                    std::thread::sleep(Duration::from_millis(150));
                }
                return match mode {
                    FixtureMode::RejectSeek => status(200, r#"{"ok":false}"#),
                    FixtureMode::SeekStartTimeout => status(504, "playback start timeout"),
                    FixtureMode::SeekPositionTimeout => status(422, "playback position timeout"),
                    FixtureMode::DropSeek => Vec::new(),
                    FixtureMode::MalformedAck => status(
                        200,
                        r#"{"ok":true,"file_start":1700000000,"offset":18446744073709551615}"#,
                    ),
                    _ => status(200, r#"{"ok":true,"file_start":1700000000,"offset":12}"#),
                };
            }
            if path.contains("action=live") {
                return match mode {
                    FixtureMode::RejectLive => status(200, r#"{"ok":false}"#),
                    FixtureMode::LiveGateway => status(502, "no active stream"),
                    _ => status(200, r#"{"ok":true,"mode":"live"}"#),
                };
            }
        }
        status(404, "not found")
    }

    /// Timeline JSON exactly as the patched engine emits it: seconds, merged runs, `days`,
    /// plus additive keys the core must ignore.
    fn timeline_json(separator: &str) -> String {
        format!(
            r#"{{"segments":[{{"start":1700000000,"end":1700000060,"duration":60,"type":1}}{separator}{{"start":1700000120,"end":1700000180,"duration":60,"type":1}}],"days":["2023-11-14"],"raw_count":2,"elapsed_ms":3,"protocol":"miss"}}"#
        )
    }

    fn timeline_response(mode: FixtureMode) -> Vec<u8> {
        let body = timeline_json(",");
        if mode == FixtureMode::ContentLength {
            // Some proxies/engine builds know the length up front: both framings must work.
            return status(200, &body);
        }
        let first = r#"{"segments":[{"start":1700000000,"end":1700000060,"duration":60,"type":1},"#;
        let last = r#"{"start":1700000120,"end":1700000180,"duration":60,"type":1}],"days":["2023-11-14"],"raw_count":2,"elapsed_ms":3,"protocol":"miss"}"#;
        debug_assert_eq!(format!("{first}{last}"), body);
        format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{first}\r\n{:x}\r\n{last}\r\n0\r\n\r\n",
            first.len(),
            last.len()
        )
        .into_bytes()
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

    #[derive(Debug)]
    struct SyntheticAccountTransport;

    impl HttpTransport for SyntheticAccountTransport {
        fn execute<'a, 'async_trait>(
            &'a self,
            request: HttpRequest,
        ) -> Pin<Box<dyn Future<Output = Result<HttpResponse, TransportError>> + Send + 'async_trait>>
        where
            'a: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                assert_eq!(request.method, HttpMethod::Post);
                assert!(request.url.ends_with("/v2/home/device_list_page"));
                let payload = serde_json::json!({"code": 0, "result": {"list": [
                    {"did":"sd", "name":"Synthetic dual camera", "model":"xiaomi.camera.082ac1", "localip":"", "isOnline":true},
                    {"did":"bad-host", "name":"Synthetic invalid source", "model":"chuangmi.camera.ipc019", "localip":"invalid.example"}
                ]}});
                Ok(HttpResponse::new(
                    200,
                    vec![],
                    payload.to_string().into_bytes(),
                ))
            })
        }
    }

    /// C21: collects deferred probe records until `count` arrived or the deadline passed.
    fn wait_for_probe_lines(sink: &Arc<Mutex<Vec<String>>>, count: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let lines = sink.lock().expect("probe lines lock").clone();
            if lines.len() >= count || Instant::now() > deadline {
                return lines;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    type ProbeLines = Arc<Mutex<Vec<String>>>;

    fn probe_sink() -> (PlaybackProbeSink, ProbeLines) {
        let lines: ProbeLines = Arc::new(Mutex::new(Vec::new()));
        let sink: PlaybackProbeSink = {
            let lines = Arc::clone(&lines);
            Arc::new(move |stream_id, op, delay, probe| {
                lines
                    .lock()
                    .expect("probe lines lock")
                    .push(playback_probe_line(stream_id, op, delay, probe));
            })
        };
        (sink, lines)
    }

    #[test]
    fn a_seek_the_camera_never_starts_is_evident_from_the_deferred_playback_probe() {
        // The acknowledgement says the command was written; only a later sample shows the
        // engine is still waiting for the first recording keyframe (the owner's "跳转失败").
        let fixture = SdFixture::start(FixtureMode::Healthy);
        fixture.set_playback(FixturePlayback {
            is_playback: true,
            seeking: true,
            start_time: 1_700_000_000,
            ts: 1_700_000_012,
            ..FixturePlayback::default()
        });
        let (sink, lines) = probe_sink();
        let service = DesktopSd::new(fixture.engine())
            .expect("sd service")
            .with_playback_probe_delays(ProbeDelays {
                seek: vec![Duration::from_millis(20), Duration::from_millis(60)],
                live: Vec::new(),
            })
            .with_playback_probe_sink(move |stream_id, op, delay, probe| {
                sink(stream_id, op, delay, probe)
            });
        service.set_streams(&[register("cam-sd", "cam-sd", "")]);

        let playback = service
            .seek("cam-sd", 1_700_000_012_000, 1)
            .expect("acknowledged seek");
        assert!(playback.accepted);

        let recorded = wait_for_probe_lines(&lines, 2);
        assert_eq!(recorded.len(), 2, "{recorded:?}");
        for line in &recorded {
            for expected in [
                "event=playback",
                "op=seek",
                "result=ok",
                "active=true",
                "playback=true",
                "seeking=true",
                "speed=1",
                "position_offset_s=12",
            ] {
                assert!(line.contains(expected), "{expected} missing from {line}");
            }
            // Absolute recording times never reach a record: only their difference does.
            assert!(!line.contains("1700000000"), "{line}");
            assert!(!line.contains("1700000012"), "{line}");
            assert!(
                !line.contains("cam-sd"),
                "the stream id must be fingerprinted: {line}"
            );
        }
        assert!(recorded[0].contains("since_ms=20"), "{recorded:?}");
        assert!(recorded[1].contains("since_ms=60"), "{recorded:?}");
    }

    #[test]
    fn a_probe_of_a_superseded_operation_is_dropped() {
        // A seek followed at once by "return to live": the pending seek sample describes a
        // state that no longer applies and must not be recorded; the live sample is.
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let (sink, lines) = probe_sink();
        let service = DesktopSd::new(fixture.engine())
            .expect("sd service")
            .with_playback_probe_delays(ProbeDelays {
                seek: vec![Duration::from_millis(250)],
                live: vec![Duration::from_millis(20)],
            })
            .with_playback_probe_sink(move |stream_id, op, delay, probe| {
                sink(stream_id, op, delay, probe)
            });
        service.set_streams(&[register("cam-sd", "cam-sd", "")]);
        service
            .seek("cam-sd", 1_700_000_012_000, 1)
            .expect("acknowledged seek");
        service.live("cam-sd").expect("acknowledged live");

        // Wait past the dropped seek sample's delay, then count what was recorded.
        std::thread::sleep(Duration::from_millis(500));
        let recorded = lines.lock().expect("probe lines lock").clone();
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        assert!(recorded[0].contains("op=live"), "{recorded:?}");
        assert!(recorded[0].contains("playback=false"), "{recorded:?}");
        assert!(recorded[0].contains("seeking=false"), "{recorded:?}");
        assert!(recorded[0].contains("position_offset_s=-"), "{recorded:?}");
    }

    #[test]
    fn a_superseded_seek_releases_its_probe_budget_and_a_refused_call_cancels_nothing() {
        // C21-R05: several seeks inside the probe window must keep producing samples for the
        // latest one, the budget of a superseded seek is released at once, a refused call and
        // a timeline read cancel nothing, and a released slot is never given back twice.
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let (sink, lines) = probe_sink();
        let service = DesktopSd::new(fixture.engine())
            .expect("sd service")
            .with_playback_probe_delays(ProbeDelays {
                seek: vec![Duration::from_millis(150), Duration::from_millis(300)],
                live: Vec::new(),
            })
            .with_playback_probe_sink(move |stream_id, op, delay, probe| {
                sink(stream_id, op, delay, probe)
            });
        service.set_streams(&[register("cam-sd", "cam-sd", "")]);
        let in_flight = || service.probes_in_flight.load(Ordering::SeqCst);

        service
            .seek("cam-sd", 1_700_000_012_000, 1)
            .expect("acknowledged seek");
        assert_eq!(in_flight(), 2);
        // A refused seek starts no operation generation.
        assert_eq!(
            service.seek("cam-sd", 1_700_000_012_500, 1),
            Err(IpcError::invalid("timestampMs", "not_whole_second"))
        );
        assert_eq!(in_flight(), 2);
        // Neither does reading the timeline.
        service.timeline("cam-sd").expect("timeline");
        assert_eq!(in_flight(), 2);

        // A second seek supersedes the first: its two slots are released before the new
        // ones are reserved, so the budget never runs out under rapid seeking.
        service
            .seek("cam-sd", 1_700_000_030_000, 1)
            .expect("acknowledged seek");
        assert_eq!(in_flight(), 2);
        for step in 0..20u64 {
            service
                .seek("cam-sd", 1_700_000_040_000 + step * 1_000, 1)
                .expect("acknowledged seek");
        }
        assert_eq!(in_flight(), 2, "every superseded seek gave its slots back");

        // Only the last seek's probes survive to record; afterwards the budget is exactly 0.
        let recorded = wait_for_probe_lines(&lines, 2);
        assert_eq!(recorded.len(), 2, "{recorded:?}");
        assert!(
            recorded.iter().all(|line| line.contains("op=seek")),
            "{recorded:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while in_flight() != 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            in_flight(),
            0,
            "released slots must not be subtracted twice"
        );
    }

    #[test]
    fn playback_probe_records_are_bounded_names_and_numbers() {
        // An engine that cannot answer the sample is recorded as a typed code, never text.
        let line = playback_probe_line(
            "cam-sd",
            "seek",
            Duration::from_millis(1_500),
            &Err("invalid_argument:no_active_stream".to_string()),
        );
        assert!(line.contains("result=error"), "{line}");
        assert!(
            line.contains("code=invalid_argument:no_active_stream"),
            "{line}"
        );
        assert!(line.contains("since_ms=1500"), "{line}");

        // An older engine that omits the C21 fields still parses (defaults) and reports no
        // position; a position before the file start is not a position.
        let minimal = parse_playback_status(br#"{"active":true}"#).expect("minimal document");
        assert_eq!(
            minimal,
            EnginePlaybackStatus {
                active: true,
                start_time: 0,
                timestamp: 0,
                speed: 0,
                is_playback: false,
                seeking: false
            }
        );
        assert_eq!(playback_probe(&minimal).position_offset_s, None);
        // C21-R11: a diagnostic field of an unexpected type falls back to its default; the
        // activity answer and therefore the seek/live result never depend on it.
        let odd = parse_playback_status(
            br#"{"active":true,"start_time":"soon","ts":1700000012.5,"speed":300,"is_playback":"yes","seeking":null}"#,
        )
        .expect("a document with odd diagnostic fields still parses");
        assert_eq!(
            odd,
            EnginePlaybackStatus {
                active: true,
                ..EnginePlaybackStatus::default()
            }
        );
        let backwards = parse_playback_status(
            br#"{"active":true,"start_time":1700000100,"ts":1700000000,"speed":1,"is_playback":true,"seeking":false}"#,
        )
        .expect("document");
        assert_eq!(playback_probe(&backwards).position_offset_s, None);
        let advancing = parse_playback_status(
            br#"{"active":true,"start_time":1700000000,"ts":1700000059,"speed":4,"is_playback":true,"seeking":false}"#,
        )
        .expect("document");
        assert_eq!(
            playback_probe(&advancing),
            PlaybackProbe {
                active: true,
                playback: true,
                seeking: false,
                speed: 4,
                position_offset_s: Some(59)
            }
        );
        assert!(parse_playback_status(b"not json").is_err());
    }

    #[test]
    fn playback_status_reports_the_engine_state_and_never_absolute_times() {
        // C24: the read-only status call samples the same playback document the seek/live
        // activity check uses, and reports only the bounded position since the seek target
        // (never absolute times). The lead's engine probe on 2026-12-11 confirmed that the
        // patched engine sets start_time to seek ack `file_start + offset`.
        let fixture = SdFixture::start(FixtureMode::Healthy);
        fixture.set_playback(FixturePlayback {
            is_playback: true,
            seeking: false,
            start_time: 1_700_000_000,
            ts: 1_700_000_032,
            speed: 1,
            ..FixturePlayback::default()
        });
        let status = fixture.service().status("cam-sd").expect("status");
        assert_eq!(
            status,
            SdPlaybackStatusDto {
                stream_id: "cam-sd".to_string(),
                active: true,
                playback: true,
                seeking: false,
                speed: 1,
                position_offset_ms: Some(32_000),
            }
        );
        // Exactly one GET: the read-only command never sends a state-changing request.
        assert_eq!(
            fixture.requests.lock().expect("requests").as_slice(),
            ["GET /api/xiaomi/playback?src=cam-sd HTTP/1.1"]
        );
        let value = serde_json::to_value(&status).expect("serialize");
        assert_eq!(value["positionOffsetMs"], 32_000u64);
        let encoded = value.to_string();
        for leaked in [
            "1700000000",
            "1700000032",
            "startTime",
            "timestamp",
            "\"ts\"",
        ] {
            assert!(!encoded.contains(leaked), "{leaked} leaked into {encoded}");
        }
    }

    #[test]
    fn playback_status_withholds_the_position_while_still_seeking() {
        // The engine's `ts - start_time` is 0 immediately after an accepted seek and may still
        // be populated while `seeking=true`; it is not a confirmed playback position then.
        let fixture = SdFixture::start(FixtureMode::Healthy);
        fixture.set_playback(FixturePlayback {
            is_playback: true,
            seeking: true,
            start_time: 1_700_000_000,
            ts: 1_700_000_017,
            speed: 1,
            ..FixturePlayback::default()
        });
        let status = fixture.service().status("cam-sd").expect("status");
        assert!(status.playback);
        assert!(status.seeking);
        assert_eq!(status.position_offset_ms, None);
    }

    #[test]
    fn playback_status_requires_the_playback_and_seeking_flags() {
        // C24: a missing/malformed required flag cannot prove either state, so the status
        // command refuses the observation instead of defaulting it to "live" (which would turn
        // a camera that never started playback into "the recording is playing").
        let valid = parse_playback_status_strict(
            br#"{"active":true,"start_time":1700000000,"ts":1700000012,"speed":1,"is_playback":true,"seeking":false}"#,
        )
        .expect("valid strict document");
        assert_eq!(
            valid,
            observation(
                true,
                true,
                false,
                Some(1_700_000_000),
                Some(1_700_000_012),
                Some(1),
            )
        );
        // Optional fields may be absent or malformed without hiding the required flags.
        assert_eq!(
            parse_playback_status_strict(
                br#"{"active":true,"is_playback":true,"seeking":true,"start_time":"soon","ts":null,"speed":"fast"}"#,
            )
            .expect("optional fields are lenient"),
            observation(true, true, true, None, None, None)
        );
        for document in [
            br#"{"active":true}"#.as_slice(),
            br#"{"active":true,"is_playback":"yes","seeking":false}"#,
            br#"{"active":true,"is_playback":true,"seeking":null}"#,
            br#"{"active":"yes","is_playback":true,"seeking":false}"#,
            br#"{"is_playback":true,"seeking":false}"#,
        ] {
            assert!(
                parse_playback_status_strict(document).is_err(),
                "{} should be refused",
                String::from_utf8_lossy(document)
            );
        }
        // The lenient seek/live parser still accepts the minimal document unchanged.
        assert_eq!(
            parse_playback_status(br#"{"active":true}"#).expect("legacy seek/live document"),
            EnginePlaybackStatus {
                active: true,
                ..EnginePlaybackStatus::default()
            }
        );
    }

    #[test]
    fn playback_status_position_is_since_the_seek_target_and_only_when_confirmed() {
        // Twelve seconds after the accepted seek target (not twelve seconds into the file).
        let playing = observation(
            true,
            true,
            false,
            Some(1_700_000_000),
            Some(1_700_000_012),
            Some(4),
        );
        assert_eq!(
            playback_status_dto("cam-sd", &playing).position_offset_ms,
            Some(12_000)
        );
        // Seeking, not playing, or inactive: no confirmed position even when both ends exist.
        for unconfirmed in [
            observation(
                true,
                true,
                true,
                Some(1_700_000_000),
                Some(1_700_000_012),
                Some(4),
            ),
            observation(
                true,
                false,
                false,
                Some(1_700_000_000),
                Some(1_700_000_012),
                Some(4),
            ),
            observation(
                false,
                true,
                false,
                Some(1_700_000_000),
                Some(1_700_000_012),
                Some(4),
            ),
        ] {
            assert_eq!(
                playback_status_dto("cam-sd", &unconfirmed).position_offset_ms,
                None
            );
        }
        // Either end unknown -> no position (a live engine reports zeroes).
        for unknown in [
            observation(true, true, false, Some(0), Some(1_700_000_012), Some(4)),
            observation(true, true, false, Some(1_700_000_000), Some(0), Some(4)),
            observation(true, true, false, None, Some(1_700_000_012), Some(4)),
            observation(true, true, false, Some(1_700_000_000), None, Some(4)),
        ] {
            assert_eq!(
                playback_status_dto("cam-sd", &unknown).position_offset_ms,
                None
            );
        }
        // A position before the seek target is not a position.
        assert_eq!(
            playback_status_dto(
                "cam-sd",
                &observation(
                    true,
                    true,
                    false,
                    Some(1_700_000_000),
                    Some(1_699_999_999),
                    Some(4)
                )
            )
            .position_offset_ms,
            None
        );
        // The plausible-span bound is a hard ceiling, not a rounding rule.
        assert_eq!(
            playback_status_dto(
                "cam-sd",
                &observation(
                    true,
                    true,
                    false,
                    Some(1),
                    Some(MAX_PLAYBACK_POSITION_S + 2),
                    Some(4)
                )
            )
            .position_offset_ms,
            None
        );
        assert_eq!(
            playback_status_dto(
                "cam-sd",
                &observation(
                    true,
                    true,
                    false,
                    Some(1),
                    Some(MAX_PLAYBACK_POSITION_S + 1),
                    Some(4)
                )
            )
            .position_offset_ms,
            Some(MAX_PLAYBACK_POSITION_S * 1000)
        );
        // The live/default document is all-zero and has no position.
        assert_eq!(
            playback_status_dto(
                "cam-sd",
                &observation(false, false, false, None, None, None)
            ),
            SdPlaybackStatusDto {
                stream_id: "cam-sd".to_string(),
                active: false,
                playback: false,
                seeking: false,
                speed: 0,
                position_offset_ms: None,
            }
        );
    }

    #[test]
    fn playback_status_speed_is_a_closed_vocabulary_with_zero_meaning_unknown() {
        let base = observation(true, true, false, None, None, Some(4));
        assert_eq!(playback_status_dto("cam-sd", &base).speed, 4);
        // An engine value this build does not define is reported as unknown, never as a speed
        // the UI could present as verified.
        for undefined in [2, 3, 8, 30, u8::MAX] {
            assert_eq!(
                playback_status_dto(
                    "cam-sd",
                    &observation(true, true, false, None, None, Some(undefined))
                )
                .speed,
                0,
                "speed {undefined}"
            );
        }
        assert_eq!(
            playback_status_dto("cam-sd", &observation(true, true, false, None, None, None)).speed,
            0
        );
    }

    #[test]
    fn playback_status_refuses_bad_or_unregistered_streams_without_reaching_the_engine() {
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let service = fixture.service_with(&[]);
        assert_eq!(
            service.status("cam-sd"),
            Err(IpcError::invalid("streamId", "sd_unavailable"))
        );
        assert_eq!(
            service.status("cam sd"),
            Err(IpcError::invalid("streamId", "invalid_characters"))
        );
        assert_eq!(
            fixture.hits.load(Ordering::SeqCst),
            0,
            "a refused status call never mints a capability or reaches the engine"
        );
        // The placeholder build says it cannot observe playback instead of guessing.
        assert_eq!(
            UnavailableSd.status("cam-sd"),
            Err(IpcError::unavailable(
                Component::EngineSupervisor,
                UnavailableReason::NotIntegrated
            ))
        );
    }

    #[test]
    fn playback_status_is_read_only_and_does_not_cancel_the_seeks_pending_probes() {
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let (sink, lines) = probe_sink();
        let service = DesktopSd::new(fixture.engine())
            .expect("sd service")
            .with_playback_probe_delays(ProbeDelays {
                seek: vec![Duration::from_millis(80)],
                live: Vec::new(),
            })
            .with_playback_probe_sink(move |stream_id, op, delay, probe| {
                sink(stream_id, op, delay, probe)
            });
        service.set_streams(&[register("cam-sd", "cam-sd", "")]);
        service
            .seek("cam-sd", 1_700_000_012_000, 1)
            .expect("acknowledged seek");
        assert_eq!(service.probes_in_flight.load(Ordering::SeqCst), 1);
        service.status("cam-sd").expect("status");
        assert_eq!(
            service.probes_in_flight.load(Ordering::SeqCst),
            1,
            "a read-only status call must not supersede the seek's deferred probe"
        );
        let recorded = wait_for_probe_lines(&lines, 1);
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        assert!(recorded[0].contains("op=seek"), "{recorded:?}");
    }

    #[test]
    fn every_sd_outcome_carries_the_playback_state_observed_before_it() {
        let before = EnginePlaybackStatus {
            active: true,
            start_time: 1_700_000_000,
            timestamp: 1_700_000_030,
            speed: 1,
            is_playback: true,
            seeking: false,
        };
        let live_line = live_outcome_line(
            "cam-sd",
            76,
            &Ok(SdLive {
                stream_id: "cam-sd".to_string(),
                accepted: true,
            }),
            Some(&before),
        );
        for expected in [
            "event=live",
            "accepted=true",
            "elapsed_ms=76",
            "pre_active=true",
            "pre_playback=true",
            "pre_seeking=false",
            "pre_speed=1",
        ] {
            assert!(
                live_line.contains(expected),
                "{expected} missing from {live_line}"
            );
        }
        // The absolute recording position is not part of the record.
        assert!(!live_line.contains("1700000030"), "{live_line}");

        // A request refused before the state could be read has no pre-state at all.
        let refused_line = seek_outcome_line(
            "cam-sd",
            1,
            3,
            &Err(IpcError::invalid("speed", "unsupported")),
            None,
        );
        assert!(refused_line.contains("accepted=false"), "{refused_line}");
        assert!(
            refused_line.contains("reason=invalid_argument:unsupported"),
            "{refused_line}"
        );
        assert!(!refused_line.contains("pre_"), "{refused_line}");
        let timeline_line = timeline_outcome_line(
            "cam-sd",
            237,
            &Err(IpcError::invalid("sd", "no_active_stream")),
            Some(&EnginePlaybackStatus::default()),
        );
        assert!(
            timeline_line.contains("code=invalid_argument:no_active_stream"),
            "{timeline_line}"
        );
        assert!(
            timeline_line.contains("pre_active=false"),
            "{timeline_line}"
        );
        // And a seek record that reached the state carries it.
        let seek_line = seek_outcome_line(
            "cam-sd",
            4,
            9,
            &Ok(SdPlayback {
                stream_id: "cam-sd".to_string(),
                timestamp_ms: 1_700_000_012_000,
                speed: 4,
                file_start_ms: 1_700_000_000_000,
                offset_ms: 12_000,
                accepted: true,
            }),
            Some(&before),
        );
        for expected in [
            "event=seek",
            "accepted=true",
            "reason=ok",
            "offset_seconds=12",
            "speed=4",
            "pre_playback=true",
        ] {
            assert!(
                seek_line.contains(expected),
                "{expected} missing from {seek_line}"
            );
        }
        assert!(!seek_line.contains("1700000012"), "{seek_line}");
    }

    #[test]
    fn live_account_projection_exposes_only_registered_slots_and_controls_the_exact_lens() {
        use crate::ipc::types::{AppOrigin, DataSource, OriginAllocation};
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let engine = fixture.engine();
        let store = Arc::new(MemorySecretStore::default());
        let clock = Arc::new(SystemClock);
        let credentials = Credentials::from_login(
            "12345",
            Some("synthetic-pass"),
            Some("synthetic-service"),
            "c3ludGhldGlj",
            clock.now_ms(),
        )
        .expect("synthetic credentials");
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(camdeck_micloud::token::persist(
                store.as_ref(),
                &credentials,
            ))
            .expect("memory store");
        let account = Arc::new(
            CloudAccountService::new(AccountSession::new(
                store,
                Arc::new(SyntheticAccountTransport),
                clock,
                Region::Cn,
                DeviceProfileCatalog::empty(),
            ))
            .expect("account service"),
        );
        account
            .switch_account("12345")
            .expect("load synthetic account");
        let origin = AppOrigin {
            origin: "http://127.0.0.1:5000".to_string(),
            scheme: "http".to_string(),
            host: "127.0.0.1".to_string(),
            port: 5000,
            allocation: OriginAllocation::Ephemeral,
        };
        let state = AppState::in_memory(
            origin,
            Arc::clone(&account) as Arc<dyn DeviceService>,
            Arc::clone(&engine),
            Arc::new(UnintegratedPlayer),
        )
        .with_sd(Arc::new(
            DesktopSd::new(engine)
                .expect("SD service")
                .without_playback_probes(),
        ));
        let list = state
            .device_list(false)
            .expect("production device projection");
        assert_eq!(list.source, DataSource::Live);
        // The cloud/profile projection never proves SD playback (the profile has no field
        // for it); the capability below comes only from the accepted engine registration.
        let snapshot = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(account.session().devices(false))
            .expect("synthetic device snapshot");
        assert!(
            snapshot
                .slots
                .iter()
                .all(|slot| !slot.camera.capabilities.sd_playback),
            "the projection must not inherit a model-derived SD claim"
        );
        let projected: BTreeMap<_, _> = list
            .devices
            .into_iter()
            .map(|device| (device.id, device.capabilities.sd_playback))
            .collect();
        assert_eq!(
            projected,
            BTreeMap::from([
                ("cam_bad-host".to_string(), false),
                ("cam_sd".to_string(), true),
                ("cam_sd_ch2".to_string(), true),
            ])
        );
        assert!(
            state
                .device_reconnect("cam_sd_ch2")
                .expect("production reconnect")
                .capabilities
                .sd_playback
        );
        state.reconcile_account_with_engine();
        assert_eq!(
            state.sd_timeline("cam_bad-host"),
            Err(IpcError::invalid("streamId", "sd_unavailable"))
        );
        state
            .sd_timeline("cam_sd_ch2")
            .expect("second lens timeline");
        state
            .sd_seek("cam_sd_ch2", 1_700_000_005_000, 1)
            .expect("second lens seek");
        state.sd_live("cam_sd_ch2").expect("second lens live");
        state
            .sd_seek("cam_sd", 1_700_000_005_000, 1)
            .expect("primary lens seek");
        // Every request went to the registered stream, and every second-lens request carried
        // the channel its registration selected (`channel=2`); the primary never did.
        assert_eq!(fixture.requests.lock().expect("requests").as_slice(), [
            "GET /api/xiaomi/playback?src=cam_sd_ch2&channel=2 HTTP/1.1",
            "GET /api/xiaomi/timeline?src=cam_sd_ch2 HTTP/1.1",
            "GET /api/xiaomi/playback?src=cam_sd_ch2&channel=2 HTTP/1.1",
            "POST /api/xiaomi/playback?src=cam_sd_ch2&channel=2&action=seek&ts=1700000005&speed=1 HTTP/1.1",
            "GET /api/xiaomi/playback?src=cam_sd_ch2&channel=2 HTTP/1.1",
            "POST /api/xiaomi/playback?src=cam_sd_ch2&channel=2&action=live HTTP/1.1",
            "GET /api/xiaomi/playback?src=cam_sd HTTP/1.1",
            "POST /api/xiaomi/playback?src=cam_sd&action=seek&ts=1700000005&speed=1 HTTP/1.1",
        ]);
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
        // The fixture verified the scoped capability from the Authorization header. The
        // activity check comes first so the engine never dials a second camera session.
        let requests = fixture.requests.lock().expect("requests");
        assert_eq!(
            requests.as_slice(),
            [
                "GET /api/xiaomi/playback?src=cam-sd HTTP/1.1",
                "GET /api/xiaomi/timeline?src=cam-sd HTTP/1.1",
            ]
        );
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn timeline_parses_a_content_length_response_as_well_as_a_chunked_one() {
        // Go streams the timeline chunked because it does not know the body length up front;
        // a proxy or a future engine may declare `Content-Length`. Both must parse.
        for mode in [FixtureMode::Healthy, FixtureMode::ContentLength] {
            let fixture = SdFixture::start(mode);
            let timeline = fixture.service().timeline("cam-sd").expect("timeline");
            assert_eq!(timeline.segments.len(), 2, "{mode:?}");
            assert_eq!(timeline.days, vec!["2023-11-14"], "{mode:?}");
        }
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
        assert_eq!(playback.offset_ms, 12_000);
        assert_eq!(
            playback.file_start_ms + playback.offset_ms,
            1_700_000_012_000
        );
        assert!(playback.accepted);
        let request = fixture.requests.lock().expect("requests")[1].clone();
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
        let request = fixture.requests.lock().expect("requests")[1].clone();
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
            (
                FixtureMode::Timeout,
                IpcError::Internal {
                    reason: "sd_timeout".to_string(),
                },
            ),
            // The patched engine coalesces device-unsupported, camera timeout and dial
            // failure into one 502 on the timeline route; it must become one honest code.
            (
                FixtureMode::Gateway,
                IpcError::invalid("sd", "device_unreachable"),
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
    fn absent_producer_blocks_timeline_and_seek_but_live_cleanup_is_idempotent() {
        // Without an active MISS producer the engine's timeline route would dial a second
        // camera session, and SeekActive would fail. Both are refused locally before any
        // timeline/seek request; returning to live is a no-op that still succeeds.
        let fixture = SdFixture::start(FixtureMode::NoActive);
        let service = fixture.service();
        assert_eq!(
            service.timeline("cam-sd"),
            Err(IpcError::invalid("sd", "no_active_stream"))
        );
        assert_eq!(
            service.seek("cam-sd", 1_700_000_000_000, 1),
            Err(IpcError::invalid("sd", "no_active_stream"))
        );
        assert!(service.live("cam-sd").expect("already live").accepted);
        let requests = fixture.requests.lock().expect("requests");
        assert!(
            requests.iter().all(|line| line.starts_with("GET ")),
            "no state-changing request may be sent without a producer: {requests:?}"
        );
        assert!(!requests
            .iter()
            .any(|line| line.contains("/api/xiaomi/timeline")));
    }

    #[test]
    fn playback_targets_the_lens_selected_by_the_registered_source() {
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let service = fixture.service_with(&[
            register("cam-sd", "cam-sd", ""),
            register("cam-sd-ch2", "cam-sd", "&channel=2"),
        ]);
        let primary = service
            .seek("cam-sd", 1_700_000_005_000, 1)
            .expect("primary seek");
        assert_eq!(primary.stream_id, "cam-sd");
        let second = service
            .seek("cam-sd-ch2", 1_700_000_005_000, 1)
            .expect("second seek");
        assert_eq!(second.stream_id, "cam-sd-ch2");
        let requests = fixture.requests.lock().expect("requests");
        assert!(requests.iter().any(|line| line
            == "POST /api/xiaomi/playback?src=cam-sd&action=seek&ts=1700000005&speed=1 HTTP/1.1"));
        assert!(requests.iter().any(|line| line
            == "POST /api/xiaomi/playback?src=cam-sd-ch2&channel=2&action=seek&ts=1700000005&speed=1 HTTP/1.1"));
        // The core never aims a second-lens seek at channel 1 and never adds a channel to
        // the primary lens: the fixture answers 400 for a mismatched lens.
        assert!(!requests
            .iter()
            .any(|line| line.contains("src=cam-sd-ch2&action=")));
        assert!(!requests
            .iter()
            .any(|line| { line.contains("src=cam-sd&") && line.contains("channel=2") }));
    }

    #[test]
    fn a_lost_seek_acknowledgement_still_arms_live_cleanup() {
        // A seek connection that dies before any response is not a definite failure: the command
        // may already have been applied, so the renderer must still be able to return to live.
        let fixture = SdFixture::start(FixtureMode::DropSeek);
        let service = fixture.service();
        assert_eq!(
            service.seek("cam-sd", 1_700_000_005_000, 1),
            Err(IpcError::Internal {
                reason: "sd_engine_protocol".to_string()
            })
        );
        assert!(service.live("cam-sd").expect("cleanup").accepted);
        let requests = fixture.requests.lock().expect("requests");
        assert!(
            requests.iter().any(|line| line.contains("action=live")),
            "cleanup must POST live after a seek without a definite result: {requests:?}"
        );
    }

    #[test]
    fn the_two_step_seek_failures_are_typed_definite_failures() {
        // C25: the engine's bounded two-step seek answers 504 (not even the recording's start
        // played) or 422 (playback started, the chosen position never delivered a frame). Both
        // are definite: no acknowledgement, no cleanup request, and a typed diagnostic record.
        for (mode, reason) in [
            (FixtureMode::SeekStartTimeout, "playback_start_timeout"),
            (
                FixtureMode::SeekPositionTimeout,
                "playback_position_timeout",
            ),
        ] {
            let fixture = SdFixture::start(mode);
            let service = fixture.service();
            let error = service
                .seek("cam-sd", 1_700_000_005_000, 1)
                .expect_err("the engine refused the seek");
            assert_eq!(error, IpcError::invalid("sd", reason), "{mode:?}");
            assert_eq!(
                diagnostic_code(&error),
                format!("invalid_argument:{reason}"),
                "{mode:?}"
            );

            // No acknowledgement: only the pre-seek activity check and the seek POST ran. The
            // engine already restored the live stream, so the core sends no cleanup `sd_live`.
            let requests = fixture.requests.lock().expect("requests");
            assert_eq!(requests.len(), 2, "{mode:?}: {requests:?}");
            assert!(requests[0].starts_with("GET "), "{mode:?}: {requests:?}");
            assert!(
                requests[1].starts_with("POST ") && requests[1].contains("action=seek"),
                "{mode:?}: {requests:?}"
            );
            assert!(
                !requests.iter().any(|line| line.contains("action=live")),
                "{mode:?}: {requests:?}"
            );

            // The outcome record names the typed reason and never claims acceptance.
            let line = seek_outcome_line("cam-sd", 1, 42, &Err(error), None);
            assert!(line.contains("event=seek"), "{line}");
            assert!(line.contains("accepted=false"), "{line}");
            assert!(
                line.contains(&format!("reason=invalid_argument:{reason}")),
                "{line}"
            );
            assert!(!line.contains("accepted=true"), "{line}");
            // The raw stream id is never recorded, only its fingerprint.
            assert!(!line.contains("cam-sd"), "{line}");
        }
    }

    #[test]
    fn only_the_seek_call_uses_the_two_step_error_mapping() {
        // C25: the engine answers 504/422 with those exact HTTP statuses, so the control client
        // surfaces `HttpClientError::Status`; the seek call maps only those two. Everything else
        // (and the shared mapping used by timeline/live/status) stays unchanged.
        assert_eq!(
            map_seek_engine_error(HttpClientError::Status(504)),
            IpcError::invalid("sd", "playback_start_timeout")
        );
        assert_eq!(
            map_seek_engine_error(HttpClientError::Status(422)),
            IpcError::invalid("sd", "playback_position_timeout")
        );
        for error in [
            HttpClientError::Status(409),
            HttpClientError::Status(500),
            HttpClientError::Timeout,
        ] {
            assert_eq!(
                map_seek_engine_error(error.clone()),
                map_engine_error(error.clone()),
                "{error:?}"
            );
        }
        assert_eq!(
            map_engine_error(HttpClientError::Status(504)),
            IpcError::Internal {
                reason: "sd_timeout".to_string()
            }
        );
    }

    #[test]
    fn failed_return_to_live_is_a_typed_retryable_error() {
        for (mode, expected) in [
            (
                FixtureMode::LiveGateway,
                IpcError::invalid("sd", "device_unreachable"),
            ),
            (
                FixtureMode::RejectLive,
                IpcError::invalid("sd", "live_rejected"),
            ),
        ] {
            let fixture = SdFixture::start(mode);
            let service = fixture.service();
            assert_eq!(
                service.live("cam-sd").expect_err("refused"),
                expected,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn serialises_timeline_seek_and_live_so_a_late_seek_cannot_beat_live() {
        // The fixture stalls the seek POST for 150 ms. A serialised core cannot send the
        // return-to-live request until that seek response arrived, so the live GET is
        // accepted after the seek response was written.
        let fixture = SdFixture::start(FixtureMode::SlowSeek);
        let service = Arc::new(fixture.service());
        let seek_service = Arc::clone(&service);
        let seek = std::thread::spawn(move || seek_service.seek("cam-sd", 1_700_000_005_000, 1));
        std::thread::sleep(Duration::from_millis(40));
        let live = service.live("cam-sd").expect("live after seek");
        assert!(live.accepted);
        assert!(seek.join().expect("seek thread").is_ok());
        let events = fixture.events.lock().expect("events");
        let seek_response = events
            .iter()
            .position(|event| event.starts_with("res POST ") && event.contains("action=seek"))
            .expect("seek response");
        let activity_checks: Vec<usize> = events
            .iter()
            .enumerate()
            .filter(|(_, event)| {
                event.as_str() == "req GET /api/xiaomi/playback?src=cam-sd HTTP/1.1"
            })
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            activity_checks.len(),
            2,
            "one activity check per operation: {events:?}"
        );
        assert!(activity_checks[0] < seek_response);
        assert!(
            activity_checks[1] > seek_response,
            "live must wait for the in-flight seek: {events:?}"
        );
        assert!(
            events.iter().any(|event| event.contains("action=live")),
            "live must be requested after the seek: {events:?}"
        );
    }

    #[test]
    fn replacing_the_registered_streams_fails_closed_immediately() {
        // Logout/account switch/engine restart clears the map before any request can be
        // sent; a late caller for the old stream is refused instead of reaching an engine
        // that may belong to another account.
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let service = fixture.service();
        service.timeline("cam-sd").expect("timeline");
        let hits = fixture.hits.load(Ordering::SeqCst);
        service.set_streams(&[]);
        assert_eq!(
            service.timeline("cam-sd"),
            Err(IpcError::invalid("streamId", "sd_unavailable"))
        );
        assert_eq!(
            service.seek("cam-sd", 1_700_000_000_000, 1),
            Err(IpcError::invalid("streamId", "sd_unavailable"))
        );
        assert_eq!(
            service.live("cam-sd"),
            Err(IpcError::invalid("streamId", "sd_unavailable"))
        );
        assert_eq!(
            fixture.hits.load(Ordering::SeqCst),
            hits,
            "a cleared registration map must not reach the engine"
        );
    }

    #[test]
    fn explicitly_empty_timeline_and_failed_playback_acknowledgments_remain_distinct() {
        let empty = SdFixture::start(FixtureMode::Empty)
            .service()
            .timeline("cam-sd")
            .expect("empty card");
        assert!(empty.segments.is_empty());
        assert!(empty.days.is_empty());
        assert_eq!(
            SdFixture::start(FixtureMode::MalformedAck).service().seek(
                "cam-sd",
                1_700_000_000_000,
                1
            ),
            Err(protocol_error())
        );
        assert_eq!(
            SdFixture::start(FixtureMode::RejectLive)
                .service()
                .live("cam-sd"),
            Err(IpcError::invalid("sd", "live_rejected"))
        );
    }

    #[test]
    fn ambiguous_and_non_xiaomi_registrations_cannot_control_a_lens() {
        let fixture = SdFixture::start(FixtureMode::Healthy);
        let service = fixture.service();
        service.set_streams(&[
            register("ambiguous", "primary", ""),
            register("ambiguous", "second", "&channel=2"),
            register("invalid-channel", "primary", "&channel=1&channel=2"),
            StreamRegistration::new("rtsp", "rtsp://127.0.0.1:1234/fixture").expect("rtsp"),
        ]);
        for stream in ["cam-sd", "ambiguous", "invalid-channel", "rtsp"] {
            assert_eq!(
                service.timeline(stream),
                Err(IpcError::invalid("streamId", "sd_unavailable"))
            );
            assert_eq!(
                service.seek(stream, 1_700_000_000_000, 1),
                Err(IpcError::invalid("streamId", "sd_unavailable"))
            );
        }
        assert_eq!(fixture.hits.load(Ordering::SeqCst), 0);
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
