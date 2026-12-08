//! Player façade: per-tile lifecycle, transport policy, capability binding, typed errors
//! and the bounded reconnect/fallback state machine (ADR-0004 §5.1).
//!
//! # Where the decoding happens
//!
//! Decoding happens in the WebView2 renderer (MSE H.264 primary, one bounded WebRTC H.264
//! fallback, WebRTC PCMA/PCMU audio-only for unmuted tiles). This crate is the thin,
//! testable Rust façade the ADR requires: it owns everything the *core* must guarantee —
//! the per-tile session registry, the ≤9-concurrent-consumer bound, the single-fallback
//! rule, capability-expiry/refresh policy, bounded reconnect scheduling, the typed error
//! taxonomy and the media request shape (path + capability header only).
//!
//! A future native backend would implement [`PlayerBackend`] in Rust; the shipping 1.0
//! backend is the renderer, driven through the same-origin control API.
//!
//! # Capability tokens
//!
//! The renderer never receives the session key or an admin capability. It receives one
//! short-lived per-stream token minted by the Rust core (`issue_capability`, single token
//! source) and hands it to this façade as a [`CapabilityBinding`]. The token is written
//! into the `X-CamDeck-Capability` header **only** by [`MediaRequest::header_pairs`]; it is
//! redacted in `Debug`, never serialized, never placed in a path/URL, never returned in an
//! error and never persisted.
//!
//! # Events
//!
//! [`events`] implements the frozen `events_poll` queue (sequence, coalescing, terminal
//! stickiness, 64-event/64 KiB response bounds, 256-entry queue, resync).

#![deny(missing_docs)]

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use camdeck_security::token::CapabilityToken;
use serde::{Deserialize, Serialize};

pub mod events;

/// Maximum concurrent video consumers approved by ADR-0004 §5.1 (16-up is deferred).
pub const MAX_CONCURRENT_CONSUMERS: usize = 9;
/// Default deadline for the first presented frame.
pub const DEFAULT_FIRST_FRAME_DEADLINE_MS: u64 = 8_000;
/// First reconnect delay.
pub const RECONNECT_BASE: Duration = Duration::from_millis(500);
/// Longest reconnect delay (bounded exponential backoff).
pub const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(8);
/// Maximum reconnect attempts before the tile surfaces a terminal error.
pub const MAX_RECONNECT_ATTEMPTS: u32 = 5;
/// Requested fMP4 segment duration in seconds (the planner only, the renderer appends).
pub const MSE_SEGMENT_SECS: u32 = 4;
/// Header carrying the per-stream capability to the engine.
pub const CAPABILITY_HEADER: &str = "X-CamDeck-Capability";
/// MSE fMP4 endpoint path.
pub const MSE_PATH: &str = "/api/stream.mp4";
/// WebRTC signalling endpoint path.
pub const WEBRTC_PATH: &str = "/api/webrtc";
/// JPEG snapshot endpoint path.
pub const SNAPSHOT_PATH: &str = "/api/frame.jpeg";

/// Codec hint carried by a media session (ADR-0004 §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodecHint {
    /// H.264 / AVC (primary path).
    H264,
    /// H.265 / HEVC (conditional; explicit unsupported state when it fails the gate).
    H265,
    /// Unknown until the engine reports the stream.
    Unknown,
}

/// Transport policy frozen by ADR-0004 §3.3. Never user-selectable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportPolicy {
    /// MSE primary; the renderer may fall back once on a recoverable MSE-class error.
    MsePrimary,
    /// WebRTC only (the fallback decision, or the audio-only consumer).
    WebRtc,
}

impl TransportPolicy {
    /// Wire label used by `report_player_stats` (`mse` / `webrtc`).
    pub fn wire(self) -> &'static str {
        match self {
            TransportPolicy::MsePrimary => "mse",
            TransportPolicy::WebRtc => "webrtc",
        }
    }
}

/// Audio state of a tile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioState {
    /// Muted; no audio consumer open (product default).
    #[default]
    Muted,
    /// Audio consumer open.
    Playing,
    /// Device has no audio or the codec is unavailable.
    Unavailable,
}

/// One-stream capability handed to the player module by the control API.
///
/// Created by the Rust core from a freshly minted [`CapabilityToken`]; the token is
/// redacted in `Debug` and is deliberately not `Serialize`/`Clone`.
pub struct CapabilityBinding {
    token: CapabilityToken,
    stream_id: String,
    expires_at_ms: u64,
}

impl CapabilityBinding {
    /// Binds a minted token to its stream and expiry (as returned by `issue_capability`).
    pub fn new(token: CapabilityToken, stream_id: impl Into<String>, expires_at_ms: u64) -> Self {
        Self {
            token,
            stream_id: stream_id.into(),
            expires_at_ms,
        }
    }

    /// Stream the token is scoped to.
    pub fn stream_id(&self) -> &str {
        &self.stream_id
    }

    /// Expiry, Unix milliseconds.
    pub fn expires_at_ms(&self) -> u64 {
        self.expires_at_ms
    }

    /// Whether the grant is still valid at `now_ms`.
    pub fn is_valid_at(&self, now_ms: u64) -> bool {
        now_ms < self.expires_at_ms
    }
}

impl fmt::Debug for CapabilityBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapabilityBinding")
            .field("stream_id", &self.stream_id)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// One open media session.
pub struct MediaSession {
    /// Engine stream id (opaque, app-internal).
    pub stream_id: String,
    /// Codec hint for the renderer probe.
    pub codec_hint: CodecHint,
    /// One-stream capability (minted by the core).
    pub capability: CapabilityBinding,
    /// Muted at open (product default: true).
    pub muted: bool,
    /// Grid slot index.
    pub tile_index: u32,
    /// Transport policy.
    pub transport_policy: TransportPolicy,
    /// First-frame deadline in milliseconds.
    pub first_frame_deadline_ms: u64,
}

impl fmt::Debug for MediaSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaSession")
            .field("stream_id", &self.stream_id)
            .field("codec_hint", &self.codec_hint)
            .field("capability", &self.capability)
            .field("muted", &self.muted)
            .field("tile_index", &self.tile_index)
            .field("transport_policy", &self.transport_policy)
            .field("first_frame_deadline_ms", &self.first_frame_deadline_ms)
            .finish()
    }
}

/// Stable player error classes (ADR-0004 §5.1). No variant carries a token or a URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PlayerError {
    /// Engine control API unreachable.
    #[error("engine unreachable")]
    EngineUnreachable,
    /// WebRTC signalling rejected.
    #[error("signalling rejected (status {status})")]
    SignallingRejected {
        /// HTTP status.
        status: u16,
    },
    /// MSE fMP4 request rejected.
    #[error("MSE request rejected (status {status})")]
    MseRejected {
        /// HTTP status.
        status: u16,
    },
    /// Capability token rejected at establishment (HTTP 401).
    #[error("capability rejected")]
    CapabilityRejected,
    /// Valid capability used for the wrong stream/op (HTTP 403).
    #[error("capability scope violation")]
    CapabilityScope,
    /// Token expired; one refresh was attempted and failed.
    #[error("capability expired")]
    CapabilityExpired,
    /// Control API rejected the request (foreign origin/host) — a build/config failure.
    #[error("control API denied")]
    ControlApiDenied,
    /// The loopback control API is not reachable.
    #[error("control API unavailable")]
    ControlApiUnavailable,
    /// Codec cannot be played on this renderer.
    #[error("codec unsupported: {codec} ({reason})")]
    CodecUnsupported {
        /// Codec name.
        codec: String,
        /// Fixed reason code (`os_decoder_missing`, `probe_rejected`, ...).
        reason: String,
    },
    /// Decoder stalled after open.
    #[error("decode stalled")]
    DecodeStalled,
    /// MediaSource failed at a named stage.
    #[error("media source failed at stage {stage}")]
    MediaSourceFailed {
        /// Stage name (`sourceopen`, `append`, ...).
        stage: String,
    },
    /// One fallback attempt was used.
    #[error("transport fallback")]
    TransportFallback,
    /// The single permitted fallback also failed.
    #[error("fallback exhausted")]
    FallbackExhausted,
    /// Audio consumer unavailable.
    #[error("audio unavailable")]
    AudioUnavailable,
    /// Deadline timeout.
    #[error("timeout")]
    Timeout,
    /// Closed by the user.
    #[error("closed by user")]
    ClosedByUser,
    /// Unexpected internal failure.
    #[error("internal player failure")]
    Internal,
}

impl PlayerError {
    /// Maps an engine HTTP status on a media/signalling endpoint to a typed error.
    pub fn from_http_status(transport: TransportPolicy, status: u16) -> Self {
        match status {
            401 => PlayerError::CapabilityRejected,
            403 => PlayerError::CapabilityScope,
            _ => match transport {
                TransportPolicy::MsePrimary => PlayerError::MseRejected { status },
                TransportPolicy::WebRtc => PlayerError::SignallingRejected { status },
            },
        }
    }

    /// Whether this error is a recoverable MSE-class failure that may use the single
    /// permitted WebRTC fallback. A 401/403 is a token problem and never a fallback.
    pub fn is_fallback_class(&self) -> bool {
        match self {
            PlayerError::MseRejected { status } => *status >= 500,
            PlayerError::MediaSourceFailed { .. }
            | PlayerError::DecodeStalled
            | PlayerError::Timeout => true,
            _ => false,
        }
    }

    /// Fixed wire code for UI/telemetry (never a raw message).
    pub fn code(&self) -> &'static str {
        match self {
            PlayerError::EngineUnreachable => "engine_unreachable",
            PlayerError::SignallingRejected { .. } => "signalling_rejected",
            PlayerError::MseRejected { .. } => "mse_rejected",
            PlayerError::CapabilityRejected => "capability_rejected",
            PlayerError::CapabilityScope => "capability_scope",
            PlayerError::CapabilityExpired => "capability_expired",
            PlayerError::ControlApiDenied => "control_api_denied",
            PlayerError::ControlApiUnavailable => "control_api_unavailable",
            PlayerError::CodecUnsupported { .. } => "codec_unsupported",
            PlayerError::DecodeStalled => "decode_stalled",
            PlayerError::MediaSourceFailed { .. } => "media_source_failed",
            PlayerError::TransportFallback => "transport_fallback",
            PlayerError::FallbackExhausted => "fallback_exhausted",
            PlayerError::AudioUnavailable => "audio_unavailable",
            PlayerError::Timeout => "timeout",
            PlayerError::ClosedByUser => "closed_by_user",
            PlayerError::Internal => "internal",
        }
    }
}

/// Renderer playback statistics sample, forwarded to the core by `report_player_stats`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RendererSample {
    /// Frames presented to the compositor.
    pub presented_frames: u64,
    /// Frames decoded.
    pub decoded_frames: u64,
    /// Frames dropped.
    pub dropped_frames: u64,
    /// Video width (0 when unknown).
    pub width: u32,
    /// Video height (0 when unknown).
    pub height: u32,
    /// Decoded audio energy, 0.0..=1.0.
    pub audio_energy: f64,
    /// Audio state as seen by the renderer.
    pub audio_state: AudioState,
}

/// Playback statistics assembled by the façade for C14 evidence (no secrets).
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackStats {
    /// Transport actually in use.
    pub transport: TransportPolicy,
    /// First presented frame, milliseconds after open.
    pub first_frame_ms: Option<u64>,
    /// Frames presented.
    pub presented_frames: u64,
    /// Frames decoded.
    pub decoded_frames: u64,
    /// Frames dropped.
    pub dropped_frames: u64,
    /// Video width.
    pub width: u32,
    /// Video height.
    pub height: u32,
    /// Audio state.
    pub audio_state: AudioState,
    /// Decoded audio energy.
    pub audio_energy: f64,
    /// Capability expiry, Unix milliseconds.
    pub capability_expires_at_ms: u64,
    /// Number of transport fallbacks in this session (max 1).
    pub fallback_count: u8,
    /// Last typed error, if any.
    pub last_error: Option<PlayerError>,
}

/// Renderer codec probe result (ADR-0004 §5.1 `probe`). Filled by the renderer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderCapabilities {
    /// `MediaSource.isTypeSupported` for H.264 baseline.
    pub h264_baseline: bool,
    /// `MediaSource.isTypeSupported` for H.264 high profile.
    pub h264_high: bool,
    /// H.265 `hvc1` accepted.
    pub h265_hvc1: bool,
    /// H.265 `hev1` accepted.
    pub h265_hev1: bool,
    /// WebRTC receiver offers PCMA/PCMU.
    pub webrtc_audio: bool,
    /// OS HEVC extension detected (Windows).
    pub hevc_os_extension: bool,
}

/// Recovery decision after a typed player error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovery {
    /// No session change needed (e.g. a stale error for a closed tile).
    Keep,
    /// Use the one permitted fallback transport.
    Fallback {
        /// Transport to switch to.
        to: TransportPolicy,
    },
    /// Reconnect after the bounded delay.
    Reconnect {
        /// Delay before the next attempt.
        delay: Duration,
    },
    /// Terminal for this tile; surface the typed error.
    Terminal(PlayerError),
}

/// Opaque session handle owned by the façade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionHandle(
    /// Monotonic handle value; opaque to the renderer.
    pub u64,
);

/// Lifecycle phase of one tile session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPhase {
    /// Opening; waiting for the first frame.
    Opening,
    /// First frame presented; playing.
    Playing,
    /// Reconnect scheduled/attempted.
    Reconnecting,
    /// Terminal failure; the tile shows the typed error.
    Failed,
    /// Closed (idempotent terminal state).
    Closed,
}

/// Media request the renderer must issue (path + capability header only).
#[derive(Clone, PartialEq, Eq)]
pub struct MediaRequest {
    /// HTTP method.
    pub method: &'static str,
    /// Absolute path on the engine origin (no URL, no token).
    pub path: String,
    /// Header pairs; the capability value is only present through
    /// [`MediaRequest::header_pairs`].
    headers: Vec<(String, String)>,
}

impl fmt::Debug for MediaRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Header values are redacted: the capability token must never reach a log.
        f.debug_struct("MediaRequest")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("header_names", &self.header_names())
            .finish()
    }
}

impl MediaRequest {
    /// Header pairs for the fetch call. The capability header value is exposed only here.
    pub fn header_pairs(&self) -> Vec<(String, String)> {
        self.headers.clone()
    }

    /// Header names (safe for logs/diagnostics).
    pub fn header_names(&self) -> Vec<&str> {
        self.headers.iter().map(|(name, _)| name.as_str()).collect()
    }
}

/// One tracked tile session.
struct Session {
    stream_id: String,
    tile: u32,
    phase: SessionPhase,
    transport: TransportPolicy,
    muted: bool,
    opened_at: Instant,
    first_frame_ms: Option<u64>,
    deadline_ms: u64,
    fallback_count: u8,
    reconnect_attempts: u32,
    capability: CapabilityBinding,
    sample: RendererSample,
    last_error: Option<PlayerError>,
}

impl Session {
    fn stats(&self) -> PlaybackStats {
        PlaybackStats {
            transport: self.transport,
            first_frame_ms: self.first_frame_ms,
            presented_frames: self.sample.presented_frames,
            decoded_frames: self.sample.decoded_frames,
            dropped_frames: self.sample.dropped_frames,
            width: self.sample.width,
            height: self.sample.height,
            audio_state: if self.muted {
                AudioState::Muted
            } else {
                self.sample.audio_state
            },
            audio_energy: if self.muted {
                0.0
            } else {
                self.sample.audio_energy
            },
            capability_expires_at_ms: self.capability.expires_at_ms(),
            fallback_count: self.fallback_count,
            last_error: self.last_error.clone(),
        }
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("stream_id", &self.stream_id)
            .field("tile", &self.tile)
            .field("phase", &self.phase)
            .field("transport", &self.transport)
            .field("fallback_count", &self.fallback_count)
            .field("capability", &self.capability)
            .finish_non_exhaustive()
    }
}

/// The per-tile media session registry (the core-side player façade).
#[derive(Debug, Default)]
pub struct MediaSessionRegistry {
    next_handle: u64,
    sessions: BTreeMap<SessionHandle, Session>,
}

impl MediaSessionRegistry {
    /// New empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of sessions that are not closed.
    pub fn active_count(&self) -> usize {
        self.sessions
            .values()
            .filter(|session| session.phase != SessionPhase::Closed)
            .count()
    }

    /// Phase of one session.
    pub fn phase(&self, handle: SessionHandle) -> Option<SessionPhase> {
        self.sessions.get(&handle).map(|session| session.phase)
    }

    /// Opens a session, enforcing the ≤9-consumer bound and the token expiry.
    ///
    /// Opening a tile that already has a session closes the previous one first (layout
    /// change / stream switch), which keeps the engine consumer count exact.
    pub fn open(
        &mut self,
        session: MediaSession,
        now_ms: u64,
    ) -> Result<SessionHandle, PlayerError> {
        if !session.capability.is_valid_at(now_ms) {
            return Err(PlayerError::CapabilityExpired);
        }
        if session.capability.stream_id() != session.stream_id {
            return Err(PlayerError::CapabilityScope);
        }
        if session.first_frame_deadline_ms == 0 {
            return Err(PlayerError::Internal);
        }
        if self.active_count() >= MAX_CONCURRENT_CONSUMERS {
            // Replace the oldest session on the same tile, otherwise refuse: 16-up is not
            // approved and there is no silent eviction across tiles.
            if let Some(existing) = self
                .sessions
                .iter()
                .find(|(_, entry)| {
                    entry.tile == session.tile_index && entry.phase != SessionPhase::Closed
                })
                .map(|(handle, _)| *handle)
            {
                let _ = self.close(existing);
            } else {
                return Err(PlayerError::Internal);
            }
        }
        // Same tile: close whatever was there (layout/stream change).
        if let Some(existing) = self
            .sessions
            .iter()
            .find(|(_, entry)| {
                entry.tile == session.tile_index && entry.phase != SessionPhase::Closed
            })
            .map(|(handle, _)| *handle)
        {
            let _ = self.close(existing);
        }
        self.next_handle += 1;
        let handle = SessionHandle(self.next_handle);
        self.sessions.insert(
            handle,
            Session {
                stream_id: session.stream_id,
                tile: session.tile_index,
                phase: SessionPhase::Opening,
                transport: session.transport_policy,
                muted: session.muted,
                opened_at: Instant::now(),
                first_frame_ms: None,
                deadline_ms: session.first_frame_deadline_ms,
                fallback_count: 0,
                reconnect_attempts: 0,
                capability: session.capability,
                sample: RendererSample::default(),
                last_error: None,
            },
        );
        Ok(handle)
    }

    /// Records the first presented frame (idempotent).
    pub fn first_frame(&mut self, handle: SessionHandle) -> Result<(), PlayerError> {
        let session = self.session_mut(handle)?;
        if session.first_frame_ms.is_none() {
            let elapsed = session.opened_at.elapsed().as_millis();
            session.first_frame_ms = Some(u64::try_from(elapsed).unwrap_or(u64::MAX));
            if session.phase == SessionPhase::Opening || session.phase == SessionPhase::Reconnecting
            {
                session.phase = SessionPhase::Playing;
            }
        }
        Ok(())
    }

    /// Whether the first-frame deadline elapsed without a frame.
    pub fn first_frame_deadline_exceeded(&self, handle: SessionHandle) -> bool {
        match self.sessions.get(&handle) {
            Some(session) => {
                session.first_frame_ms.is_none()
                    && session.phase != SessionPhase::Closed
                    && session.opened_at.elapsed().as_millis() > u128::from(session.deadline_ms)
            }
            None => false,
        }
    }

    /// Replaces the renderer statistics sample.
    pub fn update_sample(
        &mut self,
        handle: SessionHandle,
        sample: RendererSample,
    ) -> Result<(), PlayerError> {
        if !sample.audio_energy.is_finite() || !(0.0..=1.0).contains(&sample.audio_energy) {
            return Err(PlayerError::Internal);
        }
        let session = self.session_mut(handle)?;
        session.sample = sample;
        Ok(())
    }

    /// Stats for `report_player_stats` / C14.
    pub fn stats(&self, handle: SessionHandle) -> Result<PlaybackStats, PlayerError> {
        self.sessions
            .get(&handle)
            .map(Session::stats)
            .ok_or(PlayerError::Internal)
    }

    /// Handles a typed renderer error and decides fallback / reconnect / terminal.
    pub fn on_error(
        &mut self,
        handle: SessionHandle,
        error: PlayerError,
        now_ms: u64,
    ) -> Result<Recovery, PlayerError> {
        let (phase, transport, fallback_count) = {
            let session = self.session_mut(handle)?;
            (session.phase, session.transport, session.fallback_count)
        };
        if phase == SessionPhase::Closed {
            return Ok(Recovery::Keep);
        }
        // Record the typed error first; it is what C14 and the UI surface.
        if let Some(session) = self.sessions.get_mut(&handle) {
            session.last_error = Some(error.clone());
        }
        match &error {
            // Token problems are terminal; the directive channel asks for a refresh before
            // the next request, it is not a fallback trigger.
            PlayerError::CapabilityRejected
            | PlayerError::CapabilityScope
            | PlayerError::CapabilityExpired => {
                let session = self.session_mut(handle)?;
                session.phase = SessionPhase::Failed;
                Ok(Recovery::Terminal(error))
            }
            PlayerError::CodecUnsupported { .. } | PlayerError::AudioUnavailable => {
                let session = self.session_mut(handle)?;
                session.phase = SessionPhase::Failed;
                Ok(Recovery::Terminal(error))
            }
            // The single fallback was already used: a second transport failure is terminal.
            _ if fallback_count > 0 => {
                let session = self.session_mut(handle)?;
                session.phase = SessionPhase::Failed;
                Ok(Recovery::Terminal(PlayerError::FallbackExhausted))
            }
            _ if error.is_fallback_class() && transport == TransportPolicy::MsePrimary => {
                let session = self.session_mut(handle)?;
                session.fallback_count = 1;
                session.transport = TransportPolicy::WebRtc;
                session.phase = SessionPhase::Opening;
                session.first_frame_ms = None;
                session.opened_at = Instant::now();
                Ok(Recovery::Fallback {
                    to: TransportPolicy::WebRtc,
                })
            }
            _ => self.reconnect_locked(handle, now_ms),
        }
    }

    /// Plans a bounded reconnect for a tile (explicit `stream_reconnect` command).
    pub fn reconnect_plan(
        &mut self,
        handle: SessionHandle,
        now_ms: u64,
    ) -> Result<Recovery, PlayerError> {
        self.reconnect_locked(handle, now_ms)
    }

    fn reconnect_locked(
        &mut self,
        handle: SessionHandle,
        _now_ms: u64,
    ) -> Result<Recovery, PlayerError> {
        let session = self.session_mut(handle)?;
        if session.phase == SessionPhase::Closed {
            return Ok(Recovery::Keep);
        }
        if session.reconnect_attempts >= MAX_RECONNECT_ATTEMPTS {
            session.phase = SessionPhase::Failed;
            let error = session
                .last_error
                .clone()
                .unwrap_or(PlayerError::EngineUnreachable);
            return Ok(Recovery::Terminal(error));
        }
        session.reconnect_attempts += 1;
        session.phase = SessionPhase::Reconnecting;
        let delay = reconnect_delay(session.reconnect_attempts);
        Ok(Recovery::Reconnect { delay })
    }

    /// Supplies a fresh capability for the **next** request of a session.
    pub fn refresh_capability(
        &mut self,
        handle: SessionHandle,
        capability: CapabilityBinding,
        now_ms: u64,
    ) -> Result<(), PlayerError> {
        if !capability.is_valid_at(now_ms) {
            return Err(PlayerError::CapabilityExpired);
        }
        let session = self.session_mut(handle)?;
        if capability.stream_id() != session.stream_id {
            return Err(PlayerError::CapabilityScope);
        }
        session.capability = capability;
        Ok(())
    }

    /// Sets the mute state; opens/closes the audio consumer on the renderer side.
    pub fn set_muted(&mut self, handle: SessionHandle, muted: bool) -> Result<(), PlayerError> {
        let session = self.session_mut(handle)?;
        if session.phase == SessionPhase::Closed {
            return Err(PlayerError::ClosedByUser);
        }
        session.muted = muted;
        Ok(())
    }

    /// Repositions a session without recreating the decoder.
    pub fn set_tile_slot(&mut self, handle: SessionHandle, tile: u32) -> Result<(), PlayerError> {
        let session = self.session_mut(handle)?;
        session.tile = tile;
        Ok(())
    }

    /// Records the transport actually in use after a fallback decision.
    pub fn set_transport(
        &mut self,
        handle: SessionHandle,
        transport: TransportPolicy,
    ) -> Result<(), PlayerError> {
        let session = self.session_mut(handle)?;
        session.transport = transport;
        Ok(())
    }

    /// Closes a session; idempotent, and a closed tile keeps no consumer.
    pub fn close(&mut self, handle: SessionHandle) -> Result<(), PlayerError> {
        let session = self.session_mut(handle)?;
        session.phase = SessionPhase::Closed;
        session.first_frame_ms = None;
        Ok(())
    }

    /// Closes every session (teardown / account switch). Returns the closed handles.
    pub fn close_all(&mut self) -> Vec<SessionHandle> {
        let handles: Vec<SessionHandle> = self
            .sessions
            .iter()
            .filter(|(_, session)| session.phase != SessionPhase::Closed)
            .map(|(handle, _)| *handle)
            .collect();
        for handle in &handles {
            if let Some(session) = self.sessions.get_mut(handle) {
                session.phase = SessionPhase::Closed;
                session.first_frame_ms = None;
            }
        }
        handles
    }

    /// Sessions whose capability expired at `now_ms` (the core pushes
    /// `RefreshCapability` or `Close` directives for them).
    pub fn expired_capabilities(&self, now_ms: u64) -> Vec<SessionHandle> {
        self.sessions
            .iter()
            .filter(|(_, session)| {
                session.phase != SessionPhase::Closed && !session.capability.is_valid_at(now_ms)
            })
            .map(|(handle, _)| *handle)
            .collect()
    }

    /// Stream id of a session (needed by the core to mint the next token).
    pub fn stream_id(&self, handle: SessionHandle) -> Option<&str> {
        self.sessions
            .get(&handle)
            .map(|session| session.stream_id.as_str())
    }

    /// Tile of a session.
    pub fn tile(&self, handle: SessionHandle) -> Option<u32> {
        self.sessions.get(&handle).map(|session| session.tile)
    }

    /// Builds the media request the renderer must issue for a session.
    ///
    /// The `engine_origin` is the exact loopback origin from the supervisor; the path is
    /// always `/api/...` on that origin (never a renderer-supplied URL).
    pub fn media_request(
        &self,
        handle: SessionHandle,
        engine_origin: &EngineOrigin,
    ) -> Result<MediaRequest, PlayerError> {
        let session = self.sessions.get(&handle).ok_or(PlayerError::Internal)?;
        if session.phase == SessionPhase::Closed {
            return Err(PlayerError::ClosedByUser);
        }
        if !engine_origin.is_loopback() {
            return Err(PlayerError::ControlApiDenied);
        }
        let token = session
            .capability
            .token
            .expose_token()
            .map_err(|_| PlayerError::Internal)?;
        let path = match session.transport {
            TransportPolicy::MsePrimary => format!(
                "{MSE_PATH}?src={}&duration={MSE_SEGMENT_SECS}",
                session.stream_id
            ),
            TransportPolicy::WebRtc => format!("{WEBRTC_PATH}?src={}", session.stream_id),
        };
        Ok(MediaRequest {
            method: if session.transport == TransportPolicy::MsePrimary {
                "GET"
            } else {
                "POST"
            },
            path,
            headers: vec![
                (CAPABILITY_HEADER.to_string(), token.to_string()),
                ("Content-Type".to_string(), "application/sdp".to_string()),
            ],
        })
    }

    fn session_mut(&mut self, handle: SessionHandle) -> Result<&mut Session, PlayerError> {
        self.sessions.get_mut(&handle).ok_or(PlayerError::Internal)
    }
}

/// Exact loopback engine origin (`http://127.0.0.1:<port>`), never a wildcard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineOrigin {
    origin: String,
    port: u16,
}

impl EngineOrigin {
    /// Parses `http://127.0.0.1:<1..=65535>`; anything else is [`PlayerError::ControlApiDenied`].
    pub fn parse(raw: &str) -> Result<Self, PlayerError> {
        let raw = raw.trim().trim_end_matches('/');
        let Some(port_text) = raw.strip_prefix("http://127.0.0.1:") else {
            return Err(PlayerError::ControlApiDenied);
        };
        if port_text.is_empty()
            || port_text.len() > 5
            || !port_text.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(PlayerError::ControlApiDenied);
        }
        let port: u16 = port_text
            .parse()
            .map_err(|_| PlayerError::ControlApiDenied)?;
        if port == 0 {
            return Err(PlayerError::ControlApiDenied);
        }
        Ok(Self {
            origin: format!("http://127.0.0.1:{port}"),
            port,
        })
    }

    /// The canonical origin string.
    pub fn as_str(&self) -> &str {
        &self.origin
    }

    /// Port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Always true for a successfully parsed origin; kept explicit so callers cannot
    /// forget the loopback invariant.
    pub fn is_loopback(&self) -> bool {
        self.origin.starts_with("http://127.0.0.1:")
    }
}

/// Exponential reconnect delay: `base * 2^(attempt-1)`, capped.
pub fn reconnect_delay(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(16);
    let millis = RECONNECT_BASE
        .as_millis()
        .saturating_mul(1u128 << shift)
        .min(RECONNECT_MAX_DELAY.as_millis());
    Duration::from_millis(u64::try_from(millis).unwrap_or(u64::MAX)).min(RECONNECT_MAX_DELAY)
}

/// Current Unix milliseconds (capability expiry comparisons).
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Renderer-facing player backend contract (implemented by the WebView renderer in 1.0).
///
/// Kept in this crate so a future native backend implements the same trait; the desktop
/// shell drives the renderer through the same-origin control API and the
/// [`MediaSessionRegistry`] above.
pub trait PlayerBackend: Send + Sync {
    /// Opens a session; the renderer requests the media with the returned request shape.
    fn open(&self, session: MediaSession) -> Result<SessionHandle, PlayerError>;
    /// Closes a session; idempotent.
    fn close(&self, handle: SessionHandle) -> Result<(), PlayerError>;
    /// Returns the latest playback statistics.
    fn stats(&self, handle: SessionHandle) -> Result<PlaybackStats, PlayerError>;
    /// Opens/closes the audio-only WebRTC consumer.
    fn set_muted(&self, handle: SessionHandle, muted: bool) -> Result<(), PlayerError>;
    /// Supplies the token for the next request.
    fn refresh_capability(
        &self,
        handle: SessionHandle,
        capability: CapabilityBinding,
    ) -> Result<(), PlayerError>;
    /// Repositions a session without recreating the decoder.
    fn set_tile_slot(&self, handle: SessionHandle, tile: u32) -> Result<(), PlayerError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use camdeck_security::SessionKey;
    use camdeck_security::token::{CapabilityOps, issue};

    fn binding(key: &SessionKey, stream: &str, now: u64) -> CapabilityBinding {
        let token = issue(
            key,
            stream,
            CapabilityOps::READ,
            Duration::from_secs(60),
            now / 1000,
        )
        .expect("issue token");
        CapabilityBinding::new(token, stream, now + 60_000)
    }

    fn session(handle_stream: &str, tile: u32, now: u64) -> MediaSession {
        let key = SessionKey::generate().expect("csprng");
        MediaSession {
            stream_id: handle_stream.to_string(),
            codec_hint: CodecHint::H264,
            capability: binding(&key, handle_stream, now),
            muted: true,
            tile_index: tile,
            transport_policy: TransportPolicy::MsePrimary,
            first_frame_deadline_ms: DEFAULT_FIRST_FRAME_DEADLINE_MS,
        }
    }

    #[test]
    fn open_tracks_phase_first_frame_and_close_is_idempotent() {
        let mut registry = MediaSessionRegistry::new();
        let now = now_ms();
        let handle = registry
            .open(session("stream-1", 0, now), now)
            .expect("open");
        assert_eq!(registry.phase(handle), Some(SessionPhase::Opening));
        assert_eq!(registry.active_count(), 1);
        registry.first_frame(handle).expect("first frame");
        assert_eq!(registry.phase(handle), Some(SessionPhase::Playing));
        let stats = registry.stats(handle).expect("stats");
        assert!(stats.first_frame_ms.is_some());
        assert_eq!(stats.audio_state, AudioState::Muted);
        registry.close(handle).expect("close");
        registry.close(handle).expect("close twice");
        assert_eq!(registry.phase(handle), Some(SessionPhase::Closed));
        assert_eq!(registry.active_count(), 0);
        assert_eq!(registry.close_all(), Vec::<SessionHandle>::new());
    }

    #[test]
    fn capability_expiry_and_stream_mismatch_are_rejected() {
        let mut registry = MediaSessionRegistry::new();
        let now = now_ms();
        let expired = session("stream-1", 0, now.saturating_sub(120_000));
        assert_eq!(
            registry.open(expired, now).unwrap_err(),
            PlayerError::CapabilityExpired
        );
        let mut wrong_scope = session("stream-1", 0, now);
        wrong_scope.capability = binding(&SessionKey::generate().expect("csprng"), "stream-2", now);
        assert_eq!(
            registry.open(wrong_scope, now).unwrap_err(),
            PlayerError::CapabilityScope
        );
        let handle = registry
            .open(session("stream-1", 0, now), now)
            .expect("open");
        assert_eq!(
            registry
                .refresh_capability(
                    handle,
                    binding(&SessionKey::generate().unwrap(), "stream-9", now),
                    now
                )
                .unwrap_err(),
            PlayerError::CapabilityScope
        );
        let fresh = binding(&SessionKey::generate().unwrap(), "stream-1", now);
        registry
            .refresh_capability(handle, fresh, now)
            .expect("refresh");
    }

    #[test]
    fn at_most_nine_concurrent_consumers() {
        let mut registry = MediaSessionRegistry::new();
        let now = now_ms();
        let mut handles = Vec::new();
        for tile in 0..MAX_CONCURRENT_CONSUMERS {
            handles.push(
                registry
                    .open(session(&format!("stream-{tile}"), tile as u32, now), now)
                    .expect("open"),
            );
        }
        assert_eq!(registry.active_count(), 9);
        // A tenth tile is refused (16-up is not approved).
        assert_eq!(
            registry
                .open(session("stream-10", 10, now), now)
                .unwrap_err(),
            PlayerError::Internal
        );
        // Replacing an existing tile is allowed and keeps the consumer count exact.
        let replacement = registry
            .open(session("stream-0", 0, now), now)
            .expect("replace tile 0");
        assert_eq!(registry.active_count(), 9);
        assert_eq!(registry.phase(handles[0]), Some(SessionPhase::Closed));
        assert_eq!(registry.phase(replacement), Some(SessionPhase::Opening));
    }

    #[test]
    fn mse_failure_uses_the_single_fallback_then_goes_terminal() {
        let mut registry = MediaSessionRegistry::new();
        let now = now_ms();
        let handle = registry
            .open(session("stream-1", 0, now), now)
            .expect("open");
        let recovery = registry
            .on_error(handle, PlayerError::MseRejected { status: 500 }, now)
            .expect("error");
        assert_eq!(
            recovery,
            Recovery::Fallback {
                to: TransportPolicy::WebRtc
            }
        );
        assert_eq!(registry.stats(handle).unwrap().fallback_count, 1);
        assert_eq!(
            registry.stats(handle).unwrap().transport,
            TransportPolicy::WebRtc
        );
        let recovery = registry
            .on_error(handle, PlayerError::SignallingRejected { status: 500 }, now)
            .expect("error");
        assert_eq!(recovery, Recovery::Terminal(PlayerError::FallbackExhausted));
        assert_eq!(registry.phase(handle), Some(SessionPhase::Failed));
    }

    #[test]
    fn token_errors_are_terminal_and_never_fall_back() {
        let mut registry = MediaSessionRegistry::new();
        let now = now_ms();
        for error in [
            PlayerError::CapabilityRejected,
            PlayerError::CapabilityScope,
            PlayerError::CapabilityExpired,
        ] {
            let handle = registry
                .open(session("stream-1", 0, now), now)
                .expect("open");
            let recovery = registry
                .on_error(handle, error.clone(), now)
                .expect("error");
            assert_eq!(recovery, Recovery::Terminal(error));
        }
    }

    #[test]
    fn reconnect_backoff_is_bounded_and_exhausts() {
        assert_eq!(reconnect_delay(1), Duration::from_millis(500));
        assert_eq!(reconnect_delay(2), Duration::from_millis(1000));
        assert_eq!(reconnect_delay(3), Duration::from_millis(2000));
        assert_eq!(reconnect_delay(4), Duration::from_millis(4000));
        assert_eq!(reconnect_delay(5), Duration::from_millis(8000));
        assert_eq!(reconnect_delay(99), RECONNECT_MAX_DELAY);

        let mut registry = MediaSessionRegistry::new();
        let now = now_ms();
        let handle = registry
            .open(session("stream-1", 0, now), now)
            .expect("open");
        for attempt in 1..=MAX_RECONNECT_ATTEMPTS {
            let recovery = registry.reconnect_plan(handle, now).expect("plan");
            assert_eq!(
                recovery,
                Recovery::Reconnect {
                    delay: reconnect_delay(attempt)
                }
            );
            assert_eq!(registry.phase(handle), Some(SessionPhase::Reconnecting));
        }
        assert_eq!(
            registry.reconnect_plan(handle, now).expect("plan"),
            Recovery::Terminal(PlayerError::EngineUnreachable)
        );
    }

    #[test]
    fn stats_are_bounded_and_mute_controls_audio_state() {
        let mut registry = MediaSessionRegistry::new();
        let now = now_ms();
        let handle = registry
            .open(session("stream-1", 0, now), now)
            .expect("open");
        let mut sample = RendererSample {
            presented_frames: 120,
            decoded_frames: 121,
            dropped_frames: 1,
            width: 640,
            height: 360,
            audio_energy: 0.4,
            audio_state: AudioState::Playing,
        };
        registry
            .update_sample(handle, sample.clone())
            .expect("sample");
        let stats = registry.stats(handle).expect("stats");
        assert_eq!(stats.presented_frames, 120);
        assert_eq!(stats.audio_state, AudioState::Muted);
        assert_eq!(stats.audio_energy, 0.0);
        registry.set_muted(handle, false).expect("unmute");
        let stats = registry.stats(handle).expect("stats");
        assert_eq!(stats.audio_state, AudioState::Playing);
        assert_eq!(stats.audio_energy, 0.4);
        sample.audio_energy = 1.5;
        assert_eq!(
            registry.update_sample(handle, sample).unwrap_err(),
            PlayerError::Internal
        );
    }

    #[test]
    fn media_request_is_path_plus_header_and_never_leaks_the_token_in_debug() {
        let mut registry = MediaSessionRegistry::new();
        let now = now_ms();
        let handle = registry
            .open(session("stream-1", 0, now), now)
            .expect("open");
        let origin = EngineOrigin::parse("http://127.0.0.1:39201").expect("origin");
        let request = registry.media_request(handle, &origin).expect("request");
        assert_eq!(request.method, "GET");
        assert!(request.path.starts_with("/api/stream.mp4?src=stream-1"));
        assert!(request.path.contains("duration="));
        let pairs = request.header_pairs();
        let token = pairs
            .iter()
            .find(|(name, _)| name == CAPABILITY_HEADER)
            .map(|(_, value)| value.clone())
            .expect("capability header");
        assert!(token.starts_with("c1."));
        // Path/Debug/header-names never contain the token.
        assert!(!request.path.contains(&token));
        let debug = format!("{request:?}");
        assert!(!debug.contains(token.as_str()), "{debug}");
        assert_eq!(
            request.header_names(),
            vec![CAPABILITY_HEADER, "Content-Type"]
        );
        // WebRTC request shape switches method/path.
        registry
            .set_transport(handle, TransportPolicy::WebRtc)
            .expect("transport");
        let request = registry.media_request(handle, &origin).expect("request");
        assert_eq!(request.method, "POST");
        assert!(request.path.starts_with("/api/webrtc?src=stream-1"));
    }

    #[test]
    fn engine_origin_rejects_widening_and_non_loopback() {
        assert_eq!(
            EngineOrigin::parse("http://127.0.0.1:39201/")
                .expect("origin")
                .as_str(),
            "http://127.0.0.1:39201"
        );
        for bad in [
            "http://127.0.0.1:*",
            "http://127.0.0.1:0",
            "http://localhost:39201",
            "https://127.0.0.1:39201",
            "http://0.0.0.0:39201",
            "http://evil.example:39201",
            "*",
        ] {
            assert_eq!(
                EngineOrigin::parse(bad).unwrap_err(),
                PlayerError::ControlApiDenied,
                "must reject {bad:?}"
            );
        }
    }

    #[test]
    fn expired_capabilities_are_reported() {
        let mut registry = MediaSessionRegistry::new();
        let now = now_ms();
        let handle = registry
            .open(session("stream-1", 0, now), now)
            .expect("open");
        assert!(registry.expired_capabilities(now).is_empty());
        assert_eq!(registry.expired_capabilities(now + 120_000), vec![handle]);
        // Closing removes it from the expiry list.
        registry.close(handle).expect("close");
        assert!(registry.expired_capabilities(now + 120_000).is_empty());
    }

    #[test]
    fn error_status_classification() {
        assert_eq!(
            PlayerError::from_http_status(TransportPolicy::MsePrimary, 401),
            PlayerError::CapabilityRejected
        );
        assert_eq!(
            PlayerError::from_http_status(TransportPolicy::WebRtc, 403),
            PlayerError::CapabilityScope
        );
        assert_eq!(
            PlayerError::from_http_status(TransportPolicy::MsePrimary, 503),
            PlayerError::MseRejected { status: 503 }
        );
        assert!(PlayerError::MseRejected { status: 503 }.is_fallback_class());
        assert!(!PlayerError::MseRejected { status: 404 }.is_fallback_class());
        assert!(!PlayerError::CapabilityRejected.is_fallback_class());
        assert_eq!(PlayerError::Timeout.code(), "timeout");
    }
}
