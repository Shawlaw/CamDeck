//! Player backend interface — **C07 defines the interface only**.
//!
//! ADR-0004 freezes the player architecture: MSE H.264 primary, one bounded WebRTC H.264
//! fallback, WebRTC PCMA/PCMU audio-only for unmuted tiles, no native/mpv backend. C08
//! implements this trait in `crates/player` and wires it to the WebView renderer; C07's
//! UI has no player and must never fake video.
//!
//! Page-side responsibilities deliberately mirrored here (so the typed UI store and C08
//! agree on vocabulary):
//! * per-tile mute default `true` (no audio consumer while muted);
//! * at most one fallback attempt per `open`;
//! * `CapabilityToken` is opaque, redacted in `Debug`/`Display`, and may only be exposed
//!   when writing the media request header — never in a URL, log or persisted storage;
//! * `close` is idempotent and a closed tile must not leave an engine consumer behind.

use std::fmt;

use crate::ipc::types::{
    CapabilityGrant, CapabilityScope, Component, IpcError, IpcResult, PlayerStatsDto, StatsAccepted,
    UnavailableReason,
};

/// Codec hint carried by a media session (ADR-0004 §3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecHint {
    /// H.264 / AVC (primary path).
    H264,
    /// H.265 / HEVC (conditional; explicit unsupported state when it fails the gate).
    H265,
    /// Unknown until the engine reports the stream.
    Unknown,
}

/// Transport policy frozen by ADR-0004 §3.3. Never user-selectable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportPolicy {
    /// MSE primary; the renderer may fall back once on a recoverable MSE-class error.
    MsePrimary,
    /// WebRTC only (fallback decision, or the audio-only consumer).
    WebRtc,
}

/// Short-lived per-stream capability minted by the Rust core (ADR-0002/0004).
///
/// The renderer receives one stream only. The token is not serializable to the UI on
/// purpose: C08 hands it to the player module, which writes it as an HTTP header.
#[derive(Clone, PartialEq, Eq)]
pub struct CapabilityToken(String);

impl CapabilityToken {
    /// Wraps a token minted by the control plane.
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    /// Exposes the raw value **only** for writing the media request header.
    pub fn expose_for_header(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CapabilityToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CapabilityToken(<redacted>)")
    }
}

impl fmt::Display for CapabilityToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// One open media session.
#[derive(Debug, Clone)]
pub struct MediaSession {
    /// Engine stream id (opaque, app-internal).
    pub stream_id: String,
    /// Codec hint for the renderer probe.
    pub codec_hint: CodecHint,
    /// One-stream capability.
    pub capability: CapabilityToken,
    /// Muted at open (product default: true).
    pub muted: bool,
    /// Grid slot index.
    pub tile_index: u32,
    /// Transport policy.
    pub transport_policy: TransportPolicy,
    /// First-frame deadline in milliseconds.
    pub first_frame_deadline_ms: u64,
}

/// Playback statistics for C14 evidence (no secrets).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlaybackStats {
    /// Transport actually in use.
    pub transport: Option<TransportPolicy>,
    /// First presented frame, milliseconds after open.
    pub first_frame_ms: Option<u64>,
    /// Frames presented to the compositor.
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
    /// Decoded audio energy (WebRTC consumer).
    pub audio_energy: f32,
    /// Last typed error, if any.
    pub last_error: Option<PlayerError>,
    /// Capability expiry, Unix milliseconds.
    pub capability_expires_at_ms: Option<u64>,
    /// Number of transport fallbacks in this session (max 1).
    pub fallback_count: u8,
}

/// Audio state of a tile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AudioState {
    /// Muted; no audio consumer open (default).
    #[default]
    Muted,
    /// Audio consumer open.
    Playing,
    /// Device has no audio or the codec is unavailable.
    Unavailable,
}

/// Renderer codec probe result (ADR-0004 §5.1 `probe`).
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// Stable player error classes (ADR-0004 §5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerError {
    /// Engine control API unreachable.
    EngineUnreachable,
    /// WebRTC signalling rejected.
    SignallingRejected {
        /// HTTP status.
        status: u16,
    },
    /// MSE fMP4 request rejected.
    MseRejected {
        /// HTTP status.
        status: u16,
    },
    /// Codec cannot be played on this renderer.
    CodecUnsupported {
        /// Codec name.
        codec: String,
        /// Why.
        reason: String,
    },
    /// Decoder stalled after open.
    DecodeStalled,
    /// MediaSource failed at a named stage.
    MediaSourceFailed {
        /// Stage name.
        stage: String,
    },
    /// Capability token rejected.
    CapabilityRejected,
    /// Capability token expired.
    CapabilityExpired,
    /// One fallback attempt was used.
    TransportFallback,
    /// Audio consumer unavailable.
    AudioUnavailable,
    /// Deadline timeout.
    Timeout,
    /// Closed by the user.
    ClosedByUser,
    /// Unexpected internal failure.
    Internal,
}

/// Typed player events forwarded to the Rust core.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    /// Session opened.
    Opened,
    /// First frame presented.
    FirstFrame,
    /// Stream stalled.
    Stalled,
    /// Transport fallback happened (max once per open).
    FellBack {
        /// Previous transport.
        from: TransportPolicy,
        /// New transport.
        to: TransportPolicy,
        /// Typed reason.
        reason: PlayerError,
    },
    /// Codec unusable; terminal for the tile.
    CodecUnsupported {
        /// Codec.
        codec: String,
        /// Reason.
        reason: String,
    },
    /// Capability rejected/expired; the tile must surface it.
    CapabilityLost,
    /// Engine restarted; the supervisor must reopen affected tiles.
    EngineRestarted,
    /// Session closed.
    Closed,
    /// Typed error.
    Error(PlayerError),
}

/// Opaque session handle owned by the player backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionHandle(pub u64);

/// The player backend contract. Implemented by C08; not implemented in C07.
pub trait PlayerBackend: Send + Sync {
    /// Opens a session.
    fn open(&self, session: MediaSession) -> Result<SessionHandle, PlayerError>;
    /// Closes a session; idempotent.
    fn close(&self, handle: SessionHandle) -> Result<(), PlayerError>;
    /// Returns statistics for C14.
    fn stats(&self, handle: SessionHandle) -> Result<PlaybackStats, PlayerError>;
    /// Opens/closes the audio-only WebRTC consumer.
    fn set_muted(&self, handle: SessionHandle, muted: bool) -> Result<(), PlayerError>;
    /// Refreshes the per-stream capability before expiry.
    fn refresh_capability(
        &self,
        handle: SessionHandle,
        capability: CapabilityToken,
    ) -> Result<(), PlayerError>;
    /// Runtime codec probe.
    fn probe(&self) -> RenderCapabilities;
    /// Repositions a session without recreating the decoder.
    fn set_tile_slot(&self, handle: SessionHandle, tile_index: u32) -> Result<(), PlayerError>;
}

/// Renderer↔core player bridge exposed over the control API (C08 implements the real
/// token minting; C07 only defines the seam and ships an explicit "not integrated" stub).
pub trait PlayerBridge: Send + Sync {
    /// Mints a short-lived, one-stream capability for a playback/audio session.
    ///
    /// C08 replaces the stub with `camdeck_security::token::CapabilityToken` minting from
    /// the Rust core. The token must never be logged or put in a URL.
    fn issue_capability(
        &self,
        stream_id: &str,
        scope: CapabilityScope,
    ) -> IpcResult<CapabilityGrant>;
    /// Accepts one bounded playback statistics sample (C14 evidence input, local only).
    fn report_stats(&self, stats: &PlayerStatsDto) -> IpcResult<StatsAccepted>;
}

/// Release-build placeholder: player integration lands with C08.
#[derive(Debug, Default)]
pub struct UnintegratedPlayer;

fn not_integrated() -> IpcError {
    IpcError::unavailable(
        Component::EngineSupervisor,
        UnavailableReason::NotIntegrated,
    )
}

impl PlayerBridge for UnintegratedPlayer {
    fn issue_capability(
        &self,
        _stream_id: &str,
        _scope: CapabilityScope,
    ) -> IpcResult<CapabilityGrant> {
        Err(not_integrated())
    }

    fn report_stats(&self, _stats: &PlayerStatsDto) -> IpcResult<StatsAccepted> {
        Err(not_integrated())
    }
}

/// Synthetic player bridge used by the `mock-backend` build so the UI/test harness can
/// exercise the typed contract without a player or engine. Token values are clearly
/// synthetic and never valid against a real engine.
#[derive(Debug, Default)]
pub struct MockPlayer;

impl MockPlayer {
    /// Synthetic capability expiry (Unix ms); fixed for deterministic fixtures.
    pub const MOCK_EXPIRY_MS: u64 = 1_765_000_060_000;
}

impl PlayerBridge for MockPlayer {
    fn issue_capability(
        &self,
        stream_id: &str,
        scope: CapabilityScope,
    ) -> IpcResult<CapabilityGrant> {
        let scope_name = match scope {
            CapabilityScope::Playback => "playback",
            CapabilityScope::Audio => "audio",
        };
        Ok(CapabilityGrant {
            stream_id: stream_id.to_string(),
            scope,
            token: format!("mock-capability-{scope_name}-{stream_id}"),
            expires_at_ms: Self::MOCK_EXPIRY_MS,
        })
    }

    fn report_stats(&self, _stats: &PlayerStatsDto) -> IpcResult<StatsAccepted> {
        Ok(StatsAccepted { accepted: true })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_token_never_debugs_its_value() {
        let token = CapabilityToken::new("secret-token-value");
        assert_eq!(format!("{token:?}"), "CapabilityToken(<redacted>)");
        assert_eq!(format!("{token}"), "<redacted>");
        assert!(!format!("{token:?}").contains("secret"));
        assert_eq!(token.expose_for_header(), "secret-token-value");
    }

    #[test]
    fn audio_defaults_to_muted() {
        assert_eq!(AudioState::default(), AudioState::Muted);
        assert_eq!(PlaybackStats::default().audio_state, AudioState::Muted);
        assert_eq!(PlaybackStats::default().fallback_count, 0);
    }
}
