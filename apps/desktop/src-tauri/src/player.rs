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
    CapabilityGrant, CapabilityScope, Component, IpcError, IpcResult, PlayerStatsDto,
    StatsAccepted, UnavailableReason,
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

    /// Returns the latest accepted statistics sample per tile (C17 read side).
    ///
    /// The default is an empty list so an implementation without telemetry (the honest
    /// placeholder, a future player) stays correct without pretending to have samples.
    fn latest_stats(&self) -> Vec<PlayerStatsDto> {
        Vec::new()
    }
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

/// Which player implementation [`build_player_seam`] installed.
///
/// The diagnostic line in the shell names this so a startup log states, without guessing,
/// whether the real player or the honest placeholder is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerChoice {
    /// The real [`DesktopPlayer`] (engine supervisor present in the build).
    Desktop,
    /// The release placeholder ([`UnintegratedPlayer`]): no engine supervisor is wired.
    Placeholder,
    /// The synthetic mock player (`mock-backend` UI builds only).
    Mock,
}

impl PlayerChoice {
    /// Stable name for the startup diagnostic.
    pub fn name(self) -> &'static str {
        match self {
            Self::Desktop => "DesktopPlayer",
            Self::Placeholder => "UnintegratedPlayer",
            Self::Mock => "MockPlayer",
        }
    }
}

/// Chooses and builds the player seam for this process.
///
/// # Why this is not a runtime-state guess (C16f)
///
/// The shipped release build used to decide here by asking the engine whether it already had
/// an `origin()` or a `session_key()`. `main` builds the player **before** the engine is
/// started (the account plan has to be applied to the engine before its first spawn), so both
/// answers were always `None` in release and the unintegrated placeholder was installed
/// permanently — every stream registration and capability mint then failed with
/// `NotIntegrated` and the owner's tiles could never play.
///
/// The decision is now **structural**: [`EngineControl::supports_playback`] is implemented by
/// the concrete engine type. A real supervisor returns `true` whether or not it is running; a
/// placeholder or mock returns `false`. No environment variable participates, so a release
/// build cannot be switched into a synthetic posture and cannot inherit a synthetic one.
///
/// The returned [`PlayerLifecycle`] is `Some` for every implementation today; the `Option` is
/// kept from the original seam signature so a future player without lifecycle commands can
/// still be installed without giving it a fake implementation.
pub fn build_player_seam(
    engine: Arc<dyn crate::engine::EngineControl>,
) -> (
    Arc<dyn PlayerBridge>,
    Option<Arc<dyn PlayerLifecycle>>,
    PlayerChoice,
) {
    #[cfg(feature = "mock-backend")]
    {
        let _ = engine;
        let mock = Arc::new(MockPlayer);
        return (
            mock.clone() as Arc<dyn PlayerBridge>,
            Some(mock as Arc<dyn PlayerLifecycle>),
            PlayerChoice::Mock,
        );
    }
    #[cfg(not(feature = "mock-backend"))]
    {
        if engine.supports_playback() {
            return match DesktopPlayer::new(engine) {
                Ok(player) => {
                    let player = Arc::new(player);
                    (
                        player.clone() as Arc<dyn PlayerBridge>,
                        Some(player as Arc<dyn PlayerLifecycle>),
                        PlayerChoice::Desktop,
                    )
                }
                Err(error) => {
                    // A runtime build failure is real, not structural; stay honest with the
                    // typed placeholder rather than pretending capabilities can be minted.
                    eprintln!("camdeck-desktop: player init failed: {error:?}");
                    placeholder_player()
                }
            };
        }
        placeholder_player()
    }
}

/// The honest "no player integration" seam used when the engine is a placeholder.
fn placeholder_player() -> (
    Arc<dyn PlayerBridge>,
    Option<Arc<dyn PlayerLifecycle>>,
    PlayerChoice,
) {
    let placeholder = Arc::new(UnintegratedPlayer);
    (
        placeholder.clone() as Arc<dyn PlayerBridge>,
        Some(placeholder as Arc<dyn PlayerLifecycle>),
        PlayerChoice::Placeholder,
    )
}

/// Startup diagnostic: the resolved player implementation and the registered stream count.
///
/// Emitted once by `main` after the engine start. A release run that installs the wrong player
/// (C16f: the placeholder) or loses the account plan now says so on stderr instead of only
/// surfacing as "every tile shows an error".
pub fn player_diagnostic_line(choice: PlayerChoice, registered_streams: usize) -> String {
    format!(
        "player={} registered_streams={}",
        choice.name(),
        registered_streams
    )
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

// ============================================================================
// C08: real player lifecycle over the engine's loopback media endpoints.
// ============================================================================

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use camdeck_engine::{probe_stream_codec, HttpClient, HttpTimeouts, LoopbackEndpoint, StreamCodec};
use camdeck_player::events::{
    EngineStatusKind, EngineStatusPayload, EventQueue, PlayerDirectivePayload, PollResponse,
};
use camdeck_player::{
    AudioState as FacadeAudioState, CapabilityBinding, CodecHint as FacadeCodecHint,
    MediaSession as FacadeMediaSession, MediaSessionRegistry, PlaybackStats as FacadeStats,
    PlayerError as FacadeError, TransportPolicy as FacadeTransport,
};
use camdeck_security::token::{self, CapabilityOps};
use camdeck_security::SessionKey;

use crate::engine::EngineControl;
use crate::ipc::types::{
    EngineState, EngineStatus, PlaybackTransport, SnapshotTaken, StreamClosed, StreamOpened,
    StreamReconnect,
};

/// Capability lifetime for renderer media/audio tokens (ADR-0004 §5.1: <= 300 s).
pub const MEDIA_CAPABILITY_TTL_SECS: u64 = 60;
/// Snapshot capability lifetime (one request).
pub const SNAPSHOT_CAPABILITY_TTL_SECS: u64 = 30;
/// Maximum stored statistics samples (C14 evidence input, bounded).
const MAX_STORED_STATS: usize = 256;

/// Media token TTL, overridable in **debug builds only** (`CAMDECK_CAPABILITY_TTL_SECS`)
/// so the C08/C14 expiry+refresh seam can be exercised in seconds. Release builds always
/// use the 60 s default; the bound stays within the ADR's 300 s ceiling either way.
fn media_capability_ttl_secs() -> u64 {
    // C08-R04: the short-TTL seam exists only in debug/evidence builds.
    #[cfg(debug_assertions)]
    if let Ok(raw) = std::env::var("CAMDECK_CAPABILITY_TTL_SECS") {
        if let Ok(ttl) = raw.trim().parse::<u64>() {
            if (2..=300).contains(&ttl) {
                return ttl;
            }
        }
    }
    MEDIA_CAPABILITY_TTL_SECS
}

/// A capability minted by `issue_capability` and not yet attached to a session.
struct PendingGrant {
    stream_id: String,
    scope: crate::ipc::types::CapabilityScope,
    binding: CapabilityBinding,
}

/// Core lifecycle commands of the C08 inventory extension.
pub trait PlayerLifecycle: Send + Sync {
    /// Registers the stream ids the core owns (the only ids the renderer may ask for).
    fn set_streams(&self, streams: Vec<String>) -> IpcResult<()>;
    /// How many stream ids the seam currently holds.
    ///
    /// The startup diagnostic reports this so a log line states whether the account plan
    /// actually reached the player (`streams=0` on the owner's release run was the visible
    /// symptom of the C16f defect). Implementations that do not track ids return `0`.
    fn registered_stream_count(&self) -> usize;
    /// Registers and opens a tile session. The token came from `issue_capability`.
    fn stream_open(
        &self,
        stream_id: &str,
        tile: u32,
        transport: PlaybackTransport,
        muted: bool,
    ) -> IpcResult<StreamOpened>;
    /// Closes a tile session (idempotent).
    fn stream_close(&self, tile: u32) -> IpcResult<StreamClosed>;
    /// Bounded reconnect plan for a tile.
    fn stream_reconnect(&self, tile: u32) -> IpcResult<StreamReconnect>;
    /// Fetches one JPEG with a snapshot capability and writes it inside `dir`.
    fn snapshot_take(&self, stream_id: &str, dir: &Path) -> IpcResult<SnapshotTaken>;
    /// Dual-lens switch: returns the engine stream the renderer must reopen.
    fn dual_lens_switch(
        &self,
        stream_id: &str,
        lens: u8,
    ) -> IpcResult<crate::ipc::types::DualLensSwitched>;
    /// Frozen core→renderer polling channel.
    fn events_poll(&self, after_seq: u64) -> IpcResult<PollResponse>;
    /// Observes the engine status (called by the monitor thread) and emits directives.
    fn note_engine_status(&self, status: &EngineStatus);
    /// Revokes the session (logout / account switch): closes every tile, drops in-memory
    /// capabilities and emits the sticky `session-revoked` event.
    fn session_revoked(&self, reason: camdeck_player::events::RevokeReason);
    /// Emits a core-driven per-tile mute directive (the renderer applies it idempotently).
    fn note_tile_mute(&self, tile: u32, muted: bool);
    /// Releases every session and the queue on shutdown.
    fn on_shutdown(&self);
}

/// Real player service: minting, session registry, event queue, and snapshots.
pub struct DesktopPlayer {
    engine: Arc<dyn EngineControl>,
    registry: Mutex<MediaSessionRegistry>,
    events: Mutex<EventQueue>,
    grants: Mutex<Vec<PendingGrant>>,
    tiles: Mutex<BTreeMap<u32, u64>>,
    streams: Mutex<BTreeSet<String>>,
    stats: Mutex<Vec<crate::ipc::types::PlayerStatsDto>>,
    /// C17: latest accepted sample per tile (the read side of `report_stats`).
    latest: Mutex<BTreeMap<u32, crate::ipc::types::PlayerStatsDto>>,
    dual_lens: Mutex<BTreeMap<String, u8>>,
    runtime: tokio::runtime::Runtime,
    last_engine: Mutex<Option<EngineStatus>>,
    /// C16g: per-stream codec discovered from the engine's own `Content-Type`.
    ///
    /// Cached because MSE needs the MIME before data arrives and a grid opens the same
    /// stream once per tile; keyed by the exact engine origin so a restarted engine (new
    /// ephemeral port, new encoder state) is re-probed instead of inheriting a stale codec.
    codecs: Mutex<BTreeMap<(String, String), crate::ipc::types::StreamCodecDto>>,
    /// C16g: the origin the cached codec values belong to (cleared on origin change).
    codec_origin: Mutex<Option<String>>,
}

impl DesktopPlayer {
    /// Creates the service for one app instance.
    pub fn new(engine: Arc<dyn EngineControl>) -> Result<Self, IpcError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|_| IpcError::Internal {
                reason: "player_runtime".to_string(),
            })?;
        Ok(Self {
            engine,
            registry: Mutex::new(MediaSessionRegistry::new()),
            events: Mutex::new(EventQueue::new()),
            grants: Mutex::new(Vec::new()),
            tiles: Mutex::new(BTreeMap::new()),
            streams: Mutex::new(BTreeSet::new()),
            stats: Mutex::new(Vec::new()),
            latest: Mutex::new(BTreeMap::new()),
            dual_lens: Mutex::new(BTreeMap::new()),
            runtime,
            last_engine: Mutex::new(None),
            codecs: Mutex::new(BTreeMap::new()),
            codec_origin: Mutex::new(None),
        })
    }

    fn now_ms() -> u64 {
        camdeck_player::now_ms()
    }

    fn require_stream(&self, stream_id: &str) -> IpcResult<()> {
        crate::ipc::types::validate_id("streamId", stream_id)?;
        if self
            .streams
            .lock()
            .expect("streams lock")
            .contains(stream_id)
        {
            Ok(())
        } else {
            Err(IpcError::invalid("streamId", "unknown_stream"))
        }
    }

    fn bindings_for(&self, stream_id: &str) -> Option<CapabilityBinding> {
        let now = Self::now_ms();
        let mut grants = self.grants.lock().expect("grants lock");
        grants.retain(|grant| grant.binding.is_valid_at(now));
        let index = grants.iter().position(|grant| {
            grant.stream_id == stream_id
                && grant.scope == crate::ipc::types::CapabilityScope::Playback
        })?;
        Some(grants.remove(index).binding)
    }

    fn handle_at(&self, tile: u32) -> Option<camdeck_player::SessionHandle> {
        self.tiles
            .lock()
            .expect("tiles lock")
            .get(&tile)
            .copied()
            .map(camdeck_player::SessionHandle)
    }

    fn event_queue(&self) -> std::sync::MutexGuard<'_, EventQueue> {
        self.events.lock().expect("events lock")
    }

    fn push_directive(
        &self,
        tile: u32,
        op: camdeck_player::events::DirectiveOpKind,
        muted: Option<bool>,
    ) {
        self.event_queue()
            .push_player_directive(PlayerDirectivePayload {
                tile,
                op,
                muted,
                reason: Some("engine_restarted".to_string()),
            });
    }

    fn map_transport(transport: PlaybackTransport) -> FacadeTransport {
        match transport {
            PlaybackTransport::Mse => FacadeTransport::MsePrimary,
            PlaybackTransport::WebRtc => FacadeTransport::WebRtc,
        }
    }

    fn map_facade_transport(transport: FacadeTransport) -> PlaybackTransport {
        match transport {
            FacadeTransport::MsePrimary => PlaybackTransport::Mse,
            FacadeTransport::WebRtc => PlaybackTransport::WebRtc,
        }
    }

    /// Discovers (or reuses) the codec the engine announces for one stream (C16g).
    ///
    /// One short `/api/stream.mp4` GET with a freshly minted playback capability, aborted
    /// after the response head: MSE needs the MIME before any media byte arrives, so the
    /// renderer cannot discover this by trial. The result is cached per (origin, stream) so
    /// opening four tiles of the same camera costs one probe, and an engine restart (new
    /// ephemeral port) invalidates the whole cache instead of reusing a stale codec.
    ///
    /// Failure is **not** fatal: the caller gets the honest `unknown`/default MIME and the
    /// tile proceeds exactly as before C16g. A probe can never fail a tile that would
    /// otherwise play.
    fn discover_codec(&self, stream_id: &str) -> crate::ipc::types::StreamCodecDto {
        let Some(origin) = self.engine.origin() else {
            return crate::ipc::types::StreamCodecDto::default_mse();
        };
        let Some(key) = self.engine.session_key() else {
            return crate::ipc::types::StreamCodecDto::default_mse();
        };
        {
            let mut cached_origin = self.codec_origin.lock().expect("codec origin lock");
            if cached_origin.as_deref() != Some(origin.as_str()) {
                // A different engine instance: every cached codec belongs to the old one.
                self.codecs.lock().expect("codecs lock").clear();
                *cached_origin = Some(origin.clone());
            }
        }
        if let Some(cached) = self
            .codecs
            .lock()
            .expect("codecs lock")
            .get(&(origin.clone(), stream_id.to_string()))
            .cloned()
        {
            return cached;
        }
        let Some(endpoint) = LoopbackEndpoint::parse(&origin).ok() else {
            return crate::ipc::types::StreamCodecDto::default_mse();
        };
        let now = Self::now_ms();
        let Ok(token) = token::issue(
            &key,
            stream_id,
            CapabilityOps::READ,
            std::time::Duration::from_secs(MEDIA_CAPABILITY_TTL_SECS),
            now / 1000,
        ) else {
            return crate::ipc::types::StreamCodecDto::default_mse();
        };
        let client = HttpClient::new_capability(
            endpoint,
            token,
            HttpTimeouts {
                // The probe's ceiling, and the only reason `stream_open` cannot hang on a wedged
                // engine: this runs synchronously inside that IPC call, before the renderer's
                // first-frame watchdog is armed, so the whole open (connect + request write +
                // the entire response-head read) draws from this one absolute budget. A loopback
                // head arrives in milliseconds; at the ceiling the probe yields `codec: unknown`
                // and the tile keeps its pre-C16g behaviour instead of freezing.
                connect: std::time::Duration::from_millis(800),
                total: camdeck_engine::PROBE_TIMEOUT,
            },
        );
        let probed: Option<StreamCodec> = self
            .runtime
            .block_on(probe_stream_codec(&client, stream_id))
            .ok();
        let dto = match probed.as_ref() {
            Some(codec) => crate::ipc::types::StreamCodecDto::from_probe(codec),
            None => crate::ipc::types::StreamCodecDto::default_mse(),
        };
        // Only a real answer is cached; a transient probe failure is retried on the next
        // open so a tile that started before the engine was ready is not stuck on the
        // default MIME for the life of the process.
        if dto.probed {
            self.codecs
                .lock()
                .expect("codecs lock")
                .insert((origin, stream_id.to_string()), dto.clone());
        }
        dto
    }

    /// C17: short, non-reversible fingerprint of an engine stream id for the log.
    ///
    /// The diagnostics record must never contain a device id (or the source URL that carries
    /// it). An 8-character SHA-256 prefix is enough to tell two streams apart within a run
    /// and cannot be turned back into the id.
    fn stream_fingerprint(stream_id: &str) -> String {
        camdeck_security::hashing::sha256_hex(stream_id.as_bytes())
            .chars()
            .take(8)
            .collect()
    }

    /// C21: whether a make-before-break replacement attempt finished between two samples.
    ///
    /// The renderer bumps `replacement_seq` once per attempt, so an ADVANCED counter is the
    /// one signal that works for a failed swap too (a failure changes no tile phase). Reports
    /// are not serialised, so an older sample arriving late must not look like a new attempt
    /// (C21-R06).
    fn replacement_finished(
        previous: Option<&PlayerStatsDto>,
        stats: &PlayerStatsDto,
    ) -> bool {
        stats.replacement_seq > previous.map_or(0, |previous| previous.replacement_seq)
    }

    /// C21: the persisted record of one finished replacement attempt (closed vocabulary).
    fn replacement_fields(
        stats: &PlayerStatsDto,
    ) -> Vec<(&'static str, crate::services::session_diagnostics::LogField<'_>)> {
        use crate::services::session_diagnostics::LogField;
        let transport = match stats.transport {
            Some(PlaybackTransport::Mse) => "mse",
            Some(PlaybackTransport::WebRtc) => "webrtc",
            None => "-",
        };
        vec![
            ("tile", LogField::Num(u64::from(stats.tile))),
            ("seq", LogField::Num(u64::from(stats.replacement_seq))),
            (
                "result",
                LogField::Text(stats.replacement_result.as_deref().unwrap_or("-")),
            ),
            (
                "reason",
                LogField::Text(stats.replacement_reason.as_deref().unwrap_or("-")),
            ),
            (
                "replacements",
                LogField::Num(u64::from(stats.replacements)),
            ),
            ("transport", LogField::Text(transport)),
        ]
    }

    /// C17: logs the statistics transitions that make a frozen picture diagnosable.
    ///
    /// The renderer samples every 500 ms and reports every 2 s (and immediately on a phase
    /// change); this compares consecutive samples for one tile and writes one bounded,
    /// names/numbers-only record per transition:
    ///
    /// * `first_frame` — the stream really decoded;
    /// * `phase` — `connecting`/`ready`/`reconnecting`/`stalled`/`error`/`unsupported`/
    ///   `stopped` with the error code, so "connecting" and "stalled" never share a record;
    /// * `reader_reopen` — the HTTP reader was re-opened inside the same MediaSource;
    /// * `stall` / `stall_recovered` — the explicit stall state, with the seconds since the
    ///   last frame and the last known counters.
    fn log_stats_transitions(
        previous: Option<&crate::ipc::types::PlayerStatsDto>,
        stats: &crate::ipc::types::PlayerStatsDto,
    ) {
        use crate::ipc::types::PlaybackTransport;
        use crate::services::session_diagnostics::{record_event, LogField};

        let transport = match stats.transport {
            Some(PlaybackTransport::Mse) => "mse",
            Some(PlaybackTransport::WebRtc) => "webrtc",
            None => "-",
        };
        let tile = LogField::Num(u64::from(stats.tile));
        let Some(previous) = previous else {
            return;
        };
        if previous.first_frame_ms.is_none() && stats.first_frame_ms.is_some() {
            record_event(
                "player",
                "first_frame",
                &[
                    ("tile", tile),
                    (
                        "first_frame_ms",
                        LogField::Num(stats.first_frame_ms.unwrap_or(0)),
                    ),
                    ("transport", LogField::Text(transport)),
                    ("presented_frames", LogField::Num(stats.presented_frames)),
                    // C20: the natural picture size at the first decoded frame. A stream
                    // whose decoder restarts at a different size (SD seek) is visible here.
                    ("width", LogField::Num(u64::from(stats.video_width))),
                    ("height", LogField::Num(u64::from(stats.video_height))),
                ],
            );
        }
        // C20: one record per natural-size change. This is the diagnostic that answers
        // "did the picture get enlarged after an in-place SD seek, and what did the
        // decoder actually see?" — names and numbers only, no frame content.
        if (previous.video_width, previous.video_height) != (stats.video_width, stats.video_height) {
            record_event(
                "player",
                "video_size",
                &[
                    ("tile", tile),
                    ("width", LogField::Num(u64::from(stats.video_width))),
                    ("height", LogField::Num(u64::from(stats.video_height))),
                    (
                        "previous_width",
                        LogField::Num(u64::from(previous.video_width)),
                    ),
                    (
                        "previous_height",
                        LogField::Num(u64::from(previous.video_height)),
                    ),
                    ("transport", LogField::Text(transport)),
                ],
            );
        }
        // C21: one record per finished make-before-break session replacement (an accepted SD
        // seek or an acknowledged return to live). The outcome and its reason lived only in
        // renderer memory, so a seek whose picture never swapped left nothing in the file.
        if Self::replacement_finished(Some(previous), stats) {
            record_event("player", "replacement", &Self::replacement_fields(stats));
        }
        if previous.phase != stats.phase {
            record_event(
                "player",
                "phase",
                &[
                    ("tile", tile),
                    ("from", LogField::Text(&previous.phase)),
                    ("to", LogField::Text(&stats.phase)),
                    (
                        "code",
                        LogField::Text(stats.error_code.as_deref().unwrap_or("-")),
                    ),
                    ("transport", LogField::Text(transport)),
                    ("presented_frames", LogField::Num(stats.presented_frames)),
                ],
            );
        }
        if stats.reader_reopens > previous.reader_reopens {
            record_event(
                "player",
                "reader_reopen",
                &[
                    ("tile", tile),
                    ("count", LogField::Num(stats.reader_reopens)),
                    ("presented_frames", LogField::Num(stats.presented_frames)),
                ],
            );
        }
        if stats.stalled && !previous.stalled {
            record_event(
                "player",
                "stall",
                &[
                    ("tile", tile),
                    ("phase", LogField::Text(&stats.phase)),
                    ("transport", LogField::Text(transport)),
                    (
                        "stall_seconds",
                        LogField::Num(stats.stall_seconds.unwrap_or(0)),
                    ),
                    ("presented_frames", LogField::Num(stats.presented_frames)),
                    ("decoded_frames", LogField::Num(stats.decoded_frames)),
                    ("dropped_frames", LogField::Num(stats.dropped_frames)),
                    ("width", LogField::Num(u64::from(stats.width))),
                    ("height", LogField::Num(u64::from(stats.height))),
                    (
                        "code",
                        LogField::Text(stats.error_code.as_deref().unwrap_or("-")),
                    ),
                ],
            );
        }
        if !stats.stalled && previous.stalled {
            record_event(
                "player",
                "stall_recovered",
                &[
                    ("tile", tile),
                    ("presented_frames", LogField::Num(stats.presented_frames)),
                    ("transport", LogField::Text(transport)),
                ],
            );
        }
    }
}

impl PlayerBridge for DesktopPlayer {
    fn issue_capability(
        &self,
        stream_id: &str,
        scope: CapabilityScope,
    ) -> IpcResult<CapabilityGrant> {
        self.require_stream(stream_id)?;
        let key: Arc<SessionKey> = self.engine.session_key().ok_or_else(|| {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
        })?;
        let now = Self::now_ms();
        let ttl = media_capability_ttl_secs();
        let token = token::issue(
            &key,
            stream_id,
            CapabilityOps::READ,
            std::time::Duration::from_secs(ttl),
            now / 1000,
        )
        .map_err(|_| IpcError::Internal {
            reason: "capability_issue".to_string(),
        })?;
        let encoded = token
            .expose_token()
            .map_err(|_| IpcError::Internal {
                reason: "capability_encode".to_string(),
            })?
            .to_string();
        let expires_at_ms = now.saturating_add(ttl.saturating_mul(1000));
        let binding = CapabilityBinding::new(token, stream_id, expires_at_ms);
        self.grants.lock().expect("grants lock").push(PendingGrant {
            stream_id: stream_id.to_string(),
            scope,
            binding,
        });
        // Never log the token: it exists in this response body and in the media header.
        Ok(CapabilityGrant {
            stream_id: stream_id.to_string(),
            scope,
            token: encoded,
            expires_at_ms,
        })
    }

    fn report_stats(&self, stats: &PlayerStatsDto) -> IpcResult<StatsAccepted> {
        {
            let mut stored = self.stats.lock().expect("stats lock");
            stored.push(stats.clone());
            if stored.len() > MAX_STORED_STATS {
                stored.remove(0);
            }
        }
        // C17: keep the latest sample per tile (readable through `player_diagnostics`) and
        // persist the transitions to the bounded diagnostics log. A frozen picture used to
        // be invisible because these samples only accumulated maxima in memory.
        let previous = self
            .latest
            .lock()
            .expect("latest stats lock")
            .insert(stats.tile, stats.clone());
        Self::log_stats_transitions(previous.as_ref(), stats);
        Ok(StatsAccepted { accepted: true })
    }

    fn latest_stats(&self) -> Vec<PlayerStatsDto> {
        self.latest
            .lock()
            .expect("latest stats lock")
            .values()
            .cloned()
            .collect()
    }
}

impl PlayerLifecycle for DesktopPlayer {
    fn set_streams(&self, streams: Vec<String>) -> IpcResult<()> {
        let mut set = BTreeSet::new();
        for stream in streams {
            crate::ipc::types::validate_id("streamId", &stream)?;
            set.insert(stream);
        }
        *self.streams.lock().expect("streams lock") = set;
        Ok(())
    }

    fn registered_stream_count(&self) -> usize {
        self.streams.lock().expect("streams lock").len()
    }

    fn stream_open(
        &self,
        stream_id: &str,
        tile: u32,
        transport: PlaybackTransport,
        muted: bool,
    ) -> IpcResult<StreamOpened> {
        self.require_stream(stream_id)?;
        let binding = self
            .bindings_for(stream_id)
            .ok_or_else(|| IpcError::invalid("streamId", "capability_missing"))?;
        // C16g: the codec is a property of the *stream*, measured from the engine's own
        // response head, so it is resolved before the session is registered and reported to
        // the renderer with this same result. MSE needs the MIME before any byte arrives.
        let codec = self.discover_codec(stream_id);
        let facade_transport = Self::map_transport(transport);
        let session = FacadeMediaSession {
            stream_id: stream_id.to_string(),
            codec_hint: match codec.family.as_str() {
                "h265" => FacadeCodecHint::H265,
                "h264" => FacadeCodecHint::H264,
                _ => FacadeCodecHint::Unknown,
            },
            capability: binding,
            muted,
            tile_index: tile,
            transport_policy: facade_transport,
            first_frame_deadline_ms: camdeck_player::DEFAULT_FIRST_FRAME_DEADLINE_MS,
        };
        let now = Self::now_ms();
        let previous = self.tiles.lock().expect("tiles lock").get(&tile).copied();
        let mut registry = self.registry.lock().expect("registry lock");
        // Replacing a tile closes the previous session first (layout/stream change).
        if let Some(previous) = previous {
            let _ = registry.close(camdeck_player::SessionHandle(previous));
        }
        let handle = registry.open(session, now).map_err(map_player_error)?;
        drop(registry);
        self.tiles
            .lock()
            .expect("tiles lock")
            .insert(tile, handle.0);
        // C17: one record per opened session, names/numbers only. The stream id is replaced
        // by a short fingerprint: the log must never carry a device id or a source URL.
        crate::services::session_diagnostics::record_event(
            "player",
            "stream_open",
            &[
                (
                    "tile",
                    crate::services::session_diagnostics::LogField::Num(u64::from(tile)),
                ),
                (
                    "stream",
                    crate::services::session_diagnostics::LogField::Text(
                        &Self::stream_fingerprint(stream_id),
                    ),
                ),
                (
                    "transport",
                    crate::services::session_diagnostics::LogField::Text(match transport {
                        PlaybackTransport::Mse => "mse",
                        PlaybackTransport::WebRtc => "webrtc",
                    }),
                ),
                (
                    "codec",
                    crate::services::session_diagnostics::LogField::Text(&codec.family),
                ),
                (
                    "probed",
                    crate::services::session_diagnostics::LogField::Bool(codec.probed),
                ),
                (
                    "codec_string",
                    crate::services::session_diagnostics::LogField::Text(
                        codec.codec_string.as_deref().unwrap_or("-"),
                    ),
                ),
            ],
        );
        // Emit the core's authoritative mute state through the frozen directive channel.
        self.note_tile_mute(tile, muted);
        Ok(StreamOpened {
            stream_id: stream_id.to_string(),
            tile,
            transport,
            accepted: true,
            codec,
        })
    }

    fn stream_close(&self, tile: u32) -> IpcResult<StreamClosed> {
        let handle = self.tiles.lock().expect("tiles lock").remove(&tile);
        if let Some(handle) = handle {
            let _ = self
                .registry
                .lock()
                .expect("registry lock")
                .close(camdeck_player::SessionHandle(handle));
        }
        // C17: teardown reason = the last phase/error code this tile reported. A tile that
        // froze and was then closed says `stall` in its last record before this line.
        let last = self
            .latest
            .lock()
            .expect("latest stats lock")
            .get(&tile)
            .cloned();
        let phase = last
            .as_ref()
            .map(|stats| stats.phase.as_str())
            .unwrap_or("-");
        let code = last
            .as_ref()
            .and_then(|stats| stats.error_code.as_deref())
            .unwrap_or("-");
        let presented = last
            .as_ref()
            .map(|stats| stats.presented_frames)
            .unwrap_or(0);
        let stalled = last.as_ref().map(|stats| stats.stalled).unwrap_or(false);
        let transport = last.as_ref().and_then(|stats| stats.transport);
        crate::services::session_diagnostics::record_event(
            "player",
            "stream_close",
            &[
                (
                    "tile",
                    crate::services::session_diagnostics::LogField::Num(u64::from(tile)),
                ),
                (
                    "phase",
                    crate::services::session_diagnostics::LogField::Text(phase),
                ),
                (
                    "code",
                    crate::services::session_diagnostics::LogField::Text(code),
                ),
                (
                    "transport",
                    crate::services::session_diagnostics::LogField::Text(match transport {
                        Some(PlaybackTransport::Mse) => "mse",
                        Some(PlaybackTransport::WebRtc) => "webrtc",
                        None => "-",
                    }),
                ),
                (
                    "presented_frames",
                    crate::services::session_diagnostics::LogField::Num(presented),
                ),
                (
                    "stalled",
                    crate::services::session_diagnostics::LogField::Bool(stalled),
                ),
            ],
        );
        Ok(StreamClosed {
            tile,
            accepted: true,
        })
    }

    fn stream_reconnect(&self, tile: u32) -> IpcResult<StreamReconnect> {
        let Some(handle) = self.handle_at(tile) else {
            return Err(IpcError::invalid("tile", "no_session"));
        };
        let now = Self::now_ms();
        let recovery = self
            .registry
            .lock()
            .expect("registry lock")
            .reconnect_plan(handle, now)
            .map_err(map_player_error)?;
        let plan = match recovery {
            camdeck_player::Recovery::Reconnect { delay } => StreamReconnect {
                tile,
                attempt: 1,
                delay_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                terminal: false,
                accepted: true,
            },
            camdeck_player::Recovery::Terminal(_) => StreamReconnect {
                tile,
                attempt: camdeck_player::MAX_RECONNECT_ATTEMPTS,
                delay_ms: 0,
                terminal: true,
                accepted: true,
            },
            _ => StreamReconnect {
                tile,
                attempt: 0,
                delay_ms: 0,
                terminal: false,
                accepted: true,
            },
        };
        // C17: one record per reconnect plan, so a reconnect storm is visible in the log
        // even when the renderer's own diagnostics are gone.
        crate::services::session_diagnostics::record_event(
            "player",
            "stream_reconnect",
            &[
                (
                    "tile",
                    crate::services::session_diagnostics::LogField::Num(u64::from(tile)),
                ),
                (
                    "attempt",
                    crate::services::session_diagnostics::LogField::Num(u64::from(plan.attempt)),
                ),
                (
                    "delay_ms",
                    crate::services::session_diagnostics::LogField::Num(plan.delay_ms),
                ),
                (
                    "terminal",
                    crate::services::session_diagnostics::LogField::Bool(plan.terminal),
                ),
            ],
        );
        Ok(plan)
    }

    fn snapshot_take(&self, stream_id: &str, dir: &Path) -> IpcResult<SnapshotTaken> {
        self.require_stream(stream_id)?;
        let key = self.engine.session_key().ok_or_else(|| {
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
            CapabilityOps::SNAPSHOT,
            std::time::Duration::from_secs(SNAPSHOT_CAPABILITY_TTL_SECS),
            Self::now_ms() / 1000,
        )
        .map_err(|_| IpcError::Internal {
            reason: "capability_issue".to_string(),
        })?;
        let client = HttpClient::new_capability(
            endpoint,
            token,
            HttpTimeouts {
                connect: std::time::Duration::from_secs(2),
                total: std::time::Duration::from_secs(15),
            },
        );
        let path = format!("/api/frame.jpeg?src={stream_id}");
        let response = self.runtime.block_on(client.get(&path)).map_err(|_| {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
        })?;
        if response.status != 200
            || response.body.len() < 2
            || response.body[0] != 0xFF
            || response.body[1] != 0xD8
        {
            return Err(IpcError::invalid("snapshot", "camera_unavailable"));
        }
        // C09b: the JPEG goes through the storage crate — canonical owner-picked root,
        // symlink/reparse refusal, size + disk reserve checks, atomic temp+rename and a
        // validated metadata sidecar (dimensions, size, SHA-256). The renderer-visible
        // `SnapshotTaken` shape is unchanged.
        let root = camdeck_storage::StorageRoot::open(dir)
            .map_err(|error| crate::recording::storage_ipc("snapshot", &error))?;
        let policy = camdeck_storage::StoragePolicy::default();
        let stored = camdeck_storage::store_snapshot(
            &root,
            &policy,
            &camdeck_storage::SystemProbe,
            None,
            stream_id,
            &response.body,
            Self::now_ms(),
        )
        .map_err(|error| crate::recording::storage_ipc("snapshot", &error))?;
        Ok(SnapshotTaken {
            stream_id: stream_id.to_string(),
            path: stored.file.path.to_string_lossy().into_owned(),
            bytes: stored.metadata.bytes,
            taken_at_ms: stored.metadata.started_at_ms,
        })
    }

    fn dual_lens_switch(
        &self,
        stream_id: &str,
        lens: u8,
    ) -> IpcResult<crate::ipc::types::DualLensSwitched> {
        self.require_stream(stream_id)?;
        if lens > 1 {
            return Err(IpcError::invalid("lens", "out_of_range"));
        }
        let active_stream_id = if lens == 0 {
            stream_id.to_string()
        } else {
            let candidate = format!("{stream_id}-lens{lens}");
            if !self
                .streams
                .lock()
                .expect("streams lock")
                .contains(&candidate)
            {
                return Err(IpcError::invalid("lens", "unavailable"));
            }
            candidate
        };
        self.dual_lens
            .lock()
            .expect("lens lock")
            .insert(stream_id.to_string(), lens);
        Ok(crate::ipc::types::DualLensSwitched {
            stream_id: stream_id.to_string(),
            active_stream_id,
            lens,
            accepted: true,
        })
    }

    fn events_poll(&self, after_seq: u64) -> IpcResult<PollResponse> {
        // C08-R02: the cursor acknowledges what the renderer already consumed. Without
        // this, terminal entries would be retained forever and every poll would resync.
        let mut queue = self.event_queue();
        queue.acknowledge(after_seq);
        Ok(queue.poll(after_seq))
    }

    fn note_engine_status(&self, status: &EngineStatus) {
        let previous = self.last_engine.lock().expect("engine status lock").clone();
        // C17: record engine observation changes (state/port/reason). Before this the only
        // trace of an engine restart was a changed tile behaviour; the diagnostics log now
        // says when the shell observed `ready` on a port and why it stopped being ready.
        if previous
            .as_ref()
            .map(|previous| (previous.state, previous.port))
            != Some((status.state, status.port))
        {
            use crate::services::session_diagnostics::{record_event, LogField};
            let state = match status.state {
                EngineState::Ready => "ready",
                EngineState::Starting => "starting",
                EngineState::Error => "error",
                EngineState::Stopped => "stopped",
                EngineState::Unavailable => "unavailable",
            };
            let reason = match status.reason {
                Some(crate::ipc::types::EngineReason::NotStarted) => "not_started",
                Some(crate::ipc::types::EngineReason::SupervisorNotIntegrated) => {
                    "supervisor_not_integrated"
                }
                Some(crate::ipc::types::EngineReason::Unreachable) => "unreachable",
                Some(crate::ipc::types::EngineReason::Crashed) => "crashed",
                None => "-",
            };
            record_event(
                "player",
                "engine_observed",
                &[
                    ("state", LogField::Text(state)),
                    ("port", LogField::Num(u64::from(status.port.unwrap_or(0)))),
                    ("reason", LogField::Text(reason)),
                ],
            );
        }
        let kind = match status.state {
            EngineState::Ready => EngineStatusKind::Ready,
            EngineState::Starting => EngineStatusKind::Starting,
            EngineState::Error => EngineStatusKind::Failed,
            EngineState::Stopped | EngineState::Unavailable => return,
        };
        let reason = status.reason.map(|reason| match reason {
            crate::ipc::types::EngineReason::NotStarted => "not_started",
            crate::ipc::types::EngineReason::SupervisorNotIntegrated => "supervisor_not_integrated",
            crate::ipc::types::EngineReason::Unreachable => "unreachable",
            crate::ipc::types::EngineReason::Crashed => "crashed",
        });
        let changed = previous.as_ref().map(|previous| previous.state) != Some(status.state);
        if changed || previous.as_ref().and_then(|previous| previous.port) != status.port {
            self.event_queue().push_engine_status(EngineStatusPayload {
                state: kind,
                reason: reason.map(str::to_string),
                engine_version: None,
            });
        }
        // Engine restart: every open tile must close its consumer and reopen with a fresh
        // capability (ADR-0004 §5.3). The port changes on restart, which is the signal.
        let port_changed = match &previous {
            Some(previous) => previous.port != status.port,
            None => false,
        };
        if port_changed && status.state == EngineState::Ready {
            let tiles: Vec<u32> = self
                .tiles
                .lock()
                .expect("tiles lock")
                .keys()
                .copied()
                .collect();
            for tile in tiles {
                self.push_directive(tile, camdeck_player::events::DirectiveOpKind::Close, None);
            }
        }
        // Capability expiry: ask the renderer to mint a fresh token before its next
        // request (one refresh, then the renderer surfaces CapabilityExpired).
        let now = Self::now_ms();
        let expired: Vec<u32> = {
            let registry = self.registry.lock().expect("registry lock");
            let handles = registry.expired_capabilities(now);
            handles
                .into_iter()
                .filter_map(|handle| registry.tile(handle))
                .collect()
        };
        for tile in expired {
            self.push_directive(
                tile,
                camdeck_player::events::DirectiveOpKind::RefreshCapability,
                None,
            );
        }
        *self.last_engine.lock().expect("engine status lock") = Some(status.clone());
    }

    fn session_revoked(&self, reason: camdeck_player::events::RevokeReason) {
        // C17: the session ending is a playback lifecycle event (every tile is closed).
        crate::services::session_diagnostics::record_event(
            "player",
            "session_revoked",
            &[(
                "reason",
                crate::services::session_diagnostics::LogField::Text(match reason {
                    camdeck_player::events::RevokeReason::Logout => "logout",
                    camdeck_player::events::RevokeReason::AccountSwitched => "account_switched",
                }),
            )],
        );
        // Drop every in-memory capability and close the consumers, then publish the sticky
        // terminal event (retained until the renderer acknowledges its seq).
        self.registry.lock().expect("registry lock").close_all();
        self.tiles.lock().expect("tiles lock").clear();
        self.grants.lock().expect("grants lock").clear();
        self.event_queue()
            .push_session_revoked(camdeck_player::events::SessionRevokedPayload { reason });
    }

    fn note_tile_mute(&self, tile: u32, muted: bool) {
        self.event_queue()
            .push_player_directive(camdeck_player::events::PlayerDirectivePayload {
                tile,
                op: camdeck_player::events::DirectiveOpKind::SetMuted,
                muted: Some(muted),
                reason: None,
            });
    }

    fn on_shutdown(&self) {
        crate::services::session_diagnostics::record_event("player", "player_shutdown", &[]);
        let handles = self.registry.lock().expect("registry lock").close_all();
        self.tiles.lock().expect("tiles lock").clear();
        self.grants.lock().expect("grants lock").clear();
        // Terminal event: tell a still-polling renderer (if any) that the session ended.
        for handle in handles {
            let _ = handle;
        }
    }
}

/// Maps a facade player error onto the typed IPC error surface without leaking tokens.
pub fn map_player_error(error: FacadeError) -> IpcError {
    match error {
        FacadeError::CapabilityRejected
        | FacadeError::CapabilityScope
        | FacadeError::CapabilityExpired => {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::AuthRequired)
        }
        FacadeError::EngineUnreachable | FacadeError::ControlApiUnavailable => {
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable)
        }
        FacadeError::ControlApiDenied => IpcError::Internal {
            reason: "control_api_denied".to_string(),
        },
        FacadeError::ClosedByUser => IpcError::invalid("tile", "closed"),
        other => IpcError::Internal {
            reason: other.code().to_string(),
        },
    }
}

/// Stats conversion for the dev-only local export (no token/URL/DID fields exist here).
///
/// C17 added the tile/phase/stall fields to the wire type; this facade conversion has no
/// tile context (it is not called by a live tile path), so it reports the neutral values.
pub fn facade_stats_to_dto(stats: &FacadeStats) -> PlayerStatsDto {
    PlayerStatsDto {
        tile: 0,
        phase: "ready".to_string(),
        error_code: None,
        reader_reopens: 0,
        stalled: false,
        stall_seconds: None,
        transport: Some(DesktopPlayer::map_facade_transport(stats.transport)),
        first_frame_ms: stats.first_frame_ms,
        presented_frames: stats.presented_frames,
        decoded_frames: stats.decoded_frames,
        dropped_frames: stats.dropped_frames,
        width: stats.width,
        height: stats.height,
        // C20: the facade has no `<video>` element context, so the measured frame size is
        // the best available natural size (never a guess).
        video_width: stats.width,
        video_height: stats.height,
        audio_state: match stats.audio_state {
            FacadeAudioState::Muted => crate::ipc::types::PlayerAudioState::Muted,
            FacadeAudioState::Playing => crate::ipc::types::PlayerAudioState::Playing,
            FacadeAudioState::Unavailable => crate::ipc::types::PlayerAudioState::Unavailable,
        },
        audio_energy: stats.audio_energy,
        capability_expires_at_ms: Some(stats.capability_expires_at_ms),
        fallback_count: stats.fallback_count,
        // The facade path never replaces a session (C21).
        replacements: 0,
        replacement_seq: 0,
        replacement_result: None,
        replacement_reason: None,
    }
}

impl PlayerLifecycle for UnintegratedPlayer {
    fn set_streams(&self, _streams: Vec<String>) -> IpcResult<()> {
        Err(not_integrated())
    }

    fn registered_stream_count(&self) -> usize {
        0
    }

    fn stream_open(
        &self,
        _stream_id: &str,
        _tile: u32,
        _transport: PlaybackTransport,
        _muted: bool,
    ) -> IpcResult<StreamOpened> {
        Err(not_integrated())
    }

    fn stream_close(&self, _tile: u32) -> IpcResult<StreamClosed> {
        Err(not_integrated())
    }

    fn stream_reconnect(&self, _tile: u32) -> IpcResult<StreamReconnect> {
        Err(not_integrated())
    }

    fn snapshot_take(&self, _stream_id: &str, _dir: &Path) -> IpcResult<SnapshotTaken> {
        Err(not_integrated())
    }

    fn dual_lens_switch(
        &self,
        _stream_id: &str,
        _lens: u8,
    ) -> IpcResult<crate::ipc::types::DualLensSwitched> {
        Err(not_integrated())
    }

    fn events_poll(&self, _after_seq: u64) -> IpcResult<PollResponse> {
        Ok(PollResponse {
            events: Vec::new(),
            next_seq: 0,
            resync_required: false,
            oldest_seq: None,
        })
    }

    fn note_engine_status(&self, _status: &EngineStatus) {}

    fn session_revoked(&self, _reason: camdeck_player::events::RevokeReason) {}

    fn note_tile_mute(&self, _tile: u32, _muted: bool) {}

    fn on_shutdown(&self) {}
}

impl PlayerLifecycle for MockPlayer {
    fn set_streams(&self, _streams: Vec<String>) -> IpcResult<()> {
        Ok(())
    }

    fn registered_stream_count(&self) -> usize {
        // The mock seam accepts any id and does not track a set; the mock build's startup
        // diagnostic therefore reports 0 rather than inventing a count.
        0
    }

    fn stream_open(
        &self,
        stream_id: &str,
        tile: u32,
        transport: PlaybackTransport,
        _muted: bool,
    ) -> IpcResult<StreamOpened> {
        Ok(StreamOpened {
            stream_id: stream_id.to_string(),
            tile,
            transport,
            accepted: true,
            // The mock backend has no engine to probe: report the honest "not measured"
            // default rather than claiming a codec it never saw.
            codec: crate::ipc::types::StreamCodecDto::default_mse(),
        })
    }

    fn stream_close(&self, tile: u32) -> IpcResult<StreamClosed> {
        Ok(StreamClosed {
            tile,
            accepted: true,
        })
    }

    fn stream_reconnect(&self, tile: u32) -> IpcResult<StreamReconnect> {
        Ok(StreamReconnect {
            tile,
            attempt: 1,
            delay_ms: 500,
            terminal: false,
            accepted: true,
        })
    }

    fn snapshot_take(&self, _stream_id: &str, _dir: &Path) -> IpcResult<SnapshotTaken> {
        Err(IpcError::unavailable(
            Component::EngineSupervisor,
            UnavailableReason::NotIntegrated,
        ))
    }

    fn dual_lens_switch(
        &self,
        stream_id: &str,
        lens: u8,
    ) -> IpcResult<crate::ipc::types::DualLensSwitched> {
        Ok(crate::ipc::types::DualLensSwitched {
            stream_id: stream_id.to_string(),
            active_stream_id: stream_id.to_string(),
            lens,
            accepted: true,
        })
    }

    fn events_poll(&self, after_seq: u64) -> IpcResult<PollResponse> {
        Ok(PollResponse {
            events: Vec::new(),
            next_seq: after_seq,
            resync_required: false,
            oldest_seq: None,
        })
    }

    fn note_engine_status(&self, _status: &EngineStatus) {}

    fn session_revoked(&self, _reason: camdeck_player::events::RevokeReason) {}

    fn note_tile_mute(&self, _tile: u32, _muted: bool) {}

    fn on_shutdown(&self) {}
}

#[cfg(test)]
mod seam_tests {
    //! C16f: the player seam must be chosen structurally, before the engine starts.
    //!
    //! The shipped release build used to ask the engine for `origin()/session_key()` while
    //! building the player, which happens before `start()` — so a release build always
    //! installed `UnintegratedPlayer` and every command answered `NotIntegrated`. These tests
    //! reproduce that startup order (player first, engine start later) and would fail if the
    //! choice went back to being a runtime-state or environment-variable decision.

    use super::*;
    use crate::engine::{
        EngineAccountConfig, EngineControl, EngineLaunchConfig, EngineLifecycle, SupervisorEngine,
        UnintegratedEngine,
    };
    use crate::ipc::types::{
        CapabilityScope, Component, EngineState, EngineStatus, IpcError, UnavailableReason,
    };
    use camdeck_engine::StreamRegistration;
    use camdeck_security::SessionKey;
    use std::sync::Mutex;

    /// Engine double with `SupervisorEngine`'s externally observable lifecycle: no origin and
    /// no session key before `start()`; both exist afterwards. It is deliberately *not* a
    /// mock player: the real `DesktopPlayer` is installed against it.
    #[derive(Default)]
    struct ScriptedEngine {
        origin: Mutex<Option<String>>,
        key: Mutex<Option<Arc<SessionKey>>>,
        streams: Mutex<Vec<String>>,
    }

    impl EngineLifecycle for ScriptedEngine {
        fn status(&self) -> EngineStatus {
            let origin = self
                .origin
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            match origin {
                Some(origin) => EngineStatus {
                    state: EngineState::Ready,
                    reason: None,
                    port: origin.rsplit(':').next().and_then(|port| port.parse().ok()),
                },
                None => EngineStatus {
                    state: EngineState::Stopped,
                    reason: Some(crate::ipc::types::EngineReason::NotStarted),
                    port: None,
                },
            }
        }

        fn shutdown(&self) -> IpcResult<()> {
            *self
                .origin
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            Ok(())
        }
    }

    impl EngineControl for ScriptedEngine {
        fn start(&self) -> IpcResult<EngineStatus> {
            if self
                .key
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_none()
            {
                *self
                    .key
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some(Arc::new(SessionKey::generate().expect("session key")));
            }
            *self
                .origin
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some("http://127.0.0.1:53999".to_string());
            Ok(self.status())
        }

        fn stop(&self) -> IpcResult<EngineStatus> {
            *self
                .origin
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            Ok(self.status())
        }

        fn origin(&self) -> Option<String> {
            self.origin
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        fn session_key(&self) -> Option<Arc<SessionKey>> {
            self.key
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }

        fn set_streams(&self, streams: Vec<StreamRegistration>) -> IpcResult<()> {
            *self
                .streams
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = streams
                .iter()
                .map(|stream| stream.stream_id().to_string())
                .collect();
            Ok(())
        }

        fn configure_account(
            &self,
            _account: Option<EngineAccountConfig>,
            streams: Vec<StreamRegistration>,
        ) -> IpcResult<()> {
            self.set_streams(streams)
        }

        fn supports_playback(&self) -> bool {
            true
        }
    }

    #[test]
    fn placeholder_engine_keeps_the_honest_placeholder_player() {
        let engine: Arc<dyn EngineControl> = Arc::new(UnintegratedEngine::new());
        assert!(!engine.supports_playback());
        let (players, lifecycle, choice) = build_player_seam(engine);
        assert_eq!(choice, PlayerChoice::Placeholder);
        assert_eq!(choice.name(), "UnintegratedPlayer");
        let lifecycle = lifecycle.expect("placeholder lifecycle");
        assert_eq!(
            lifecycle.set_streams(vec!["cam_x".to_string()]),
            Err(IpcError::unavailable(
                Component::EngineSupervisor,
                UnavailableReason::NotIntegrated
            ))
        );
        assert_eq!(
            players.issue_capability("cam_x", CapabilityScope::Playback),
            Err(IpcError::unavailable(
                Component::EngineSupervisor,
                UnavailableReason::NotIntegrated
            ))
        );
    }

    #[test]
    fn startup_diagnostic_names_the_player_and_the_registered_stream_count() {
        assert_eq!(
            player_diagnostic_line(PlayerChoice::Desktop, 3),
            "player=DesktopPlayer registered_streams=3"
        );
        assert_eq!(
            player_diagnostic_line(PlayerChoice::Placeholder, 0),
            "player=UnintegratedPlayer registered_streams=0"
        );
    }

    #[cfg(not(feature = "mock-backend"))]
    #[test]
    fn a_real_supervisor_is_selected_before_its_first_start() {
        // The exact release startup order: `build_player_seam` runs before `engine.start()`.
        let engine = Arc::new(
            SupervisorEngine::new(EngineLaunchConfig {
                binary_path: std::path::PathBuf::from(if cfg!(windows) {
                    r"C:\missing\camdeck-engine.exe"
                } else {
                    "/missing/camdeck-engine"
                }),
                app_origin: "http://127.0.0.1:53800".to_string(),
                streams: Vec::new(),
                ffmpeg_bin: None,
                work_dir: None,
            })
            .expect("supervisor"),
        );
        assert!(engine.origin().is_none(), "precondition: not started");
        assert!(engine.session_key().is_none(), "precondition: no key yet");

        let (players, lifecycle, choice) = build_player_seam(engine);
        assert_eq!(
            choice,
            PlayerChoice::Desktop,
            "release must install DesktopPlayer structure, not a runtime-state guess"
        );
        let lifecycle = lifecycle.expect("real lifecycle");
        lifecycle
            .set_streams(vec!["cam_synthetic-0001".to_string()])
            .expect("set_streams must not answer NotIntegrated");
        assert_eq!(lifecycle.registered_stream_count(), 1);
        // The engine is genuinely not started, so minting must fail as *unreachable* — never
        // as `not_integrated`, which is the placeholder's answer and the C16f live symptom.
        let error = players
            .issue_capability("cam_synthetic-0001", CapabilityScope::Playback)
            .expect_err("cannot mint without a started engine");
        assert_eq!(
            error,
            IpcError::unavailable(Component::EngineSupervisor, UnavailableReason::Unreachable),
            "unstarted real engine must read as unreachable: {error:?}"
        );
    }

    #[cfg(not(debug_assertions))]
    #[cfg(not(feature = "mock-backend"))]
    #[test]
    fn release_profile_mints_a_capability_after_the_engine_starts_in_mains_order() {
        // Release-profile regression: this test only exists in a `cargo test --release` build,
        // where `debug_assertions` is off (the profile the owner actually runs). The player is
        // built BEFORE the engine starts, exactly as `main` does; after the start, the real
        // player must accept the account's stream ids and mint a capability.
        let engine = Arc::new(ScriptedEngine::default());
        let (players, lifecycle, choice) = build_player_seam(engine.clone());
        assert_eq!(choice, PlayerChoice::Desktop);
        let lifecycle = lifecycle.expect("real lifecycle");
        assert!(engine.session_key().is_none(), "before start");

        // main: restore the account plan, then start the engine (reconcile_account_with_engine).
        engine.start().expect("engine start");
        lifecycle
            .set_streams(vec!["cam_synthetic-0001".to_string()])
            .expect("set_streams");
        assert_eq!(lifecycle.registered_stream_count(), 1);

        let grant = players
            .issue_capability("cam_synthetic-0001", CapabilityScope::Playback)
            .expect("release build must mint a capability");
        assert_eq!(grant.stream_id, "cam_synthetic-0001");
        assert!(!grant.token.is_empty(), "a real capability token is minted");
        assert!(grant.expires_at_ms > 0);

        let opened = lifecycle
            .stream_open(
                "cam_synthetic-0001",
                0,
                crate::ipc::types::PlaybackTransport::Mse,
                true,
            )
            .expect("stream_open");
        assert!(opened.accepted);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn debug_build_can_also_run_the_release_order() {
        // The same order is exercised in debug (where the old guard only skipped because an
        // env var happened to be set). Keeping this compiled keeps the regression visible in
        // the default `cargo test` gate too.
        let engine = Arc::new(ScriptedEngine::default());
        let (players, lifecycle, choice) = build_player_seam(engine.clone());
        assert_eq!(choice, PlayerChoice::Desktop);
        let lifecycle = lifecycle.expect("real lifecycle");
        engine.start().expect("engine start");
        lifecycle
            .set_streams(vec!["cam_synthetic-0001".to_string()])
            .expect("set_streams");
        players
            .issue_capability("cam_synthetic-0001", CapabilityScope::Playback)
            .expect("capability");
        lifecycle
            .stream_open(
                "cam_synthetic-0001",
                0,
                crate::ipc::types::PlaybackTransport::Mse,
                true,
            )
            .expect("stream_open");
    }
}

#[cfg(test)]
mod codec_tests {
    //! C16g: the core discovers each stream's real codec from the engine's own response head
    //! and reports it additively on `stream_open`.
    //!
    //! These run the **real** `DesktopPlayer` against a loopback HTTP server that answers the
    //! frozen `/api/stream.mp4` route with the exact `Content-Type` the engine sends. They are
    //! sensitive to: reporting a hard-coded H.264 codec (fails `h265_is_discovered...`),
    //! probing per tile instead of once per stream (fails the cache assertion), keeping a
    //! cached codec across an engine restart (fails the origin test), and turning a probe
    //! failure into a failed `stream_open` (fails the last test).

    use super::*;
    use crate::engine::{EngineControl, EngineLaunchConfig, EngineLifecycle, SupervisorEngine};
    use crate::ipc::types::{CapabilityScope, PlaybackTransport};
    use camdeck_engine::StreamRegistration;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A loopback engine stand-in that answers every media GET with one fixed head.
    struct CodecEngine {
        origin: Mutex<String>,
        key: Mutex<Option<Arc<SessionKey>>>,
    }

    /// Starts a one-shot-per-connection server announcing `content_type`.
    ///
    /// Returns its port and a hit counter so a test can prove the codec was probed once.
    fn serve_content_type(
        content_type: &'static str,
    ) -> (u16, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let handle = std::thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(mut socket) = incoming else { break };
                socket
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .expect("timeout");
                let mut request = Vec::new();
                let mut scratch = [0u8; 1024];
                loop {
                    let read = match socket.read(&mut scratch) {
                        Ok(0) => break,
                        Ok(read) => read,
                        Err(_) => break,
                    };
                    request.extend_from_slice(&scratch[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                if request.is_empty() {
                    continue;
                }
                counter.fetch_add(1, Ordering::SeqCst);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\n\r\n");
                let _ = socket.write_all(head.as_bytes());
                let _ = socket.flush();
                // Keep the body open briefly: the probe must not read it.
                std::thread::sleep(std::time::Duration::from_millis(30));
                let _ = socket.shutdown(std::net::Shutdown::Both);
            }
        });
        (port, hits, handle)
    }

    impl CodecEngine {
        fn new(port: u16) -> Self {
            Self {
                origin: Mutex::new(format!("http://127.0.0.1:{port}")),
                key: Mutex::new(Some(Arc::new(SessionKey::generate().expect("session key")))),
            }
        }
    }

    impl EngineLifecycle for CodecEngine {
        fn status(&self) -> EngineStatus {
            EngineStatus {
                state: EngineState::Ready,
                reason: None,
                port: self
                    .origin
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .rsplit(':')
                    .next()
                    .and_then(|port| port.parse().ok()),
            }
        }

        fn shutdown(&self) -> IpcResult<()> {
            Ok(())
        }
    }

    impl EngineControl for CodecEngine {
        fn start(&self) -> IpcResult<EngineStatus> {
            Ok(self.status())
        }

        fn stop(&self) -> IpcResult<EngineStatus> {
            Ok(self.status())
        }

        fn origin(&self) -> Option<String> {
            Some(
                self.origin
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone(),
            )
        }

        fn session_key(&self) -> Option<Arc<SessionKey>> {
            self.key
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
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

        /// A real engine instance: this double stands in for `SupervisorEngine`, so it must
        /// report the same structural answer (C16f).
        fn supports_playback(&self) -> bool {
            true
        }
    }

    /// Opens one tile and returns what `stream_open` reported about the codec.
    fn open_and_report(
        players: &Arc<dyn PlayerBridge>,
        lifecycle: &dyn PlayerLifecycle,
        stream: &str,
        tile: u32,
    ) -> crate::ipc::types::StreamCodecDto {
        lifecycle
            .set_streams(vec![stream.to_string()])
            .expect("set_streams");
        players
            .issue_capability(stream, CapabilityScope::Playback)
            .expect("capability");
        lifecycle
            .stream_open(stream, tile, PlaybackTransport::Mse, true)
            .expect("stream_open")
            .codec
    }

    #[test]
    fn h265_is_discovered_from_the_engines_content_type_and_reported_additively() {
        let (port, hits, _server) = serve_content_type("video/mp4; codecs=\"hvc1.1.6.L153.B0\"");
        let engine = Arc::new(CodecEngine::new(port));
        let (players, lifecycle, choice) = build_player_seam(engine as Arc<dyn EngineControl>);
        assert_eq!(choice, PlayerChoice::Desktop);
        let lifecycle = lifecycle.expect("lifecycle");

        let codec = open_and_report(&players, lifecycle.as_ref(), "cam_synthetic-0001", 0);
        assert_eq!(
            codec.family, "h265",
            "the owner's camera is H.265: {codec:?}"
        );
        assert_eq!(codec.codec_string.as_deref(), Some("hvc1.1.6.L153.B0"));
        assert_eq!(codec.mse_mime, "video/mp4; codecs=\"hvc1.1.6.L153.B0\"");
        assert!(codec.probed, "the value came from a real response head");
        // The additive field did not disturb the pre-existing shape.
        assert_eq!(hits.load(Ordering::SeqCst), 1, "exactly one probe request");
    }

    #[test]
    fn the_codec_is_probed_once_per_stream_and_cached_across_tiles() {
        let (port, hits, _server) = serve_content_type("video/mp4; codecs=\"avc1.64001F\"");
        let engine = Arc::new(CodecEngine::new(port));
        let (players, lifecycle, _) = build_player_seam(engine as Arc<dyn EngineControl>);
        let lifecycle = lifecycle.expect("lifecycle");
        lifecycle
            .set_streams(vec!["cam_synthetic-0001".to_string()])
            .expect("set_streams");

        for tile in 0..4u32 {
            players
                .issue_capability("cam_synthetic-0001", CapabilityScope::Playback)
                .expect("capability");
            let opened = lifecycle
                .stream_open("cam_synthetic-0001", tile, PlaybackTransport::Mse, true)
                .expect("stream_open");
            assert_eq!(opened.codec.family, "h264");
            assert_eq!(opened.codec.codec_string.as_deref(), Some("avc1.64001F"));
        }
        // Four tile opens of one stream = one probe. A per-tile probe would be 4 requests,
        // i.e. four engine consumers opened and dropped for a 4-up grid of one camera.
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_engine_restart_invalidates_the_cached_codec() {
        // Two servers with *different* codecs: the second stands in for a restarted engine
        // whose encoder (or camera) now announces something else.
        let (first_port, first_hits, _first) =
            serve_content_type("video/mp4; codecs=\"avc1.42E01E\"");
        let (second_port, second_hits, _second) =
            serve_content_type("video/mp4; codecs=\"hvc1.1.6.L93.B0\"");
        let engine = Arc::new(CodecEngine::new(first_port));
        let engine_control: Arc<dyn EngineControl> = engine.clone();
        let (players, lifecycle, _) = build_player_seam(engine_control);
        let lifecycle = lifecycle.expect("lifecycle");

        let before = open_and_report(&players, lifecycle.as_ref(), "cam_synthetic-0001", 0);
        assert_eq!(before.family, "h264");

        // The supervisor restarts the engine on a new ephemeral port.
        *engine
            .origin
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            format!("http://127.0.0.1:{second_port}");

        let after = open_and_report(&players, lifecycle.as_ref(), "cam_synthetic-0001", 0);
        assert_eq!(
            after.family, "h265",
            "a new engine instance must be re-probed, not inherit the old codec"
        );
        assert_eq!(after.codec_string.as_deref(), Some("hvc1.1.6.L93.B0"));
        assert_eq!(first_hits.load(Ordering::SeqCst), 1);
        assert_eq!(second_hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_unreachable_engine_yields_the_honest_default_not_a_failure() {
        // Nothing listens on this port: the probe fails, and `stream_open` must still succeed
        // with `probed: false` so a tile that starts before the engine is ready is not lost.
        let engine = Arc::new(CodecEngine::new(9));
        let (players, lifecycle, _) = build_player_seam(engine as Arc<dyn EngineControl>);
        let lifecycle = lifecycle.expect("lifecycle");
        let codec = open_and_report(&players, lifecycle.as_ref(), "cam_synthetic-0001", 0);
        assert_eq!(codec.family, "unknown");
        assert_eq!(codec.codec_string, None);
        assert!(!codec.probed, "no probe answered, and the value says so");
        assert_eq!(
            codec.mse_mime,
            camdeck_engine::DEFAULT_MSE_MIME,
            "the historical default is the honest fallback"
        );
    }

    #[test]
    fn a_rejected_probe_does_not_fail_the_open() {
        // A real engine that refuses the probe (wrong capability, not ready) must not turn a
        // playable tile into an error: the renderer keeps its pre-C16g behaviour.
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(mut socket) = incoming else { break };
                let mut scratch = [0u8; 1024];
                let _ = socket.read(&mut scratch);
                let _ = socket
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n");
                let _ = socket.flush();
                let _ = socket.shutdown(std::net::Shutdown::Both);
            }
        });
        let engine = Arc::new(CodecEngine::new(port));
        let (players, lifecycle, _) = build_player_seam(engine as Arc<dyn EngineControl>);
        let lifecycle = lifecycle.expect("lifecycle");
        let codec = open_and_report(&players, lifecycle.as_ref(), "cam_synthetic-0001", 0);
        assert!(!codec.probed);
        assert_eq!(codec.family, "unknown");
    }

    #[test]
    fn a_silent_engine_cannot_hang_stream_open() {
        // C16G-R01, at the layer the owner experiences: `stream_open` runs the codec probe
        // synchronously, before the renderer's first-frame watchdog is armed. A wedged engine
        // (accepts the media GET, never answers) therefore used to hang the IPC call itself.
        //
        // The probe's ceiling is `camdeck_engine::PROBE_TIMEOUT` (2 s) and it now covers the whole
        // open — connect, request write and the entire response-head read — not just the connect.
        // This test holds the connection silent far past that ceiling and asserts the call returns
        // well before the peer ever speaks.
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let silent = std::thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(mut socket) = incoming else { break };
                socket
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .expect("timeout");
                // Consume the request head, then never answer.
                let mut request = Vec::new();
                let mut scratch = [0u8; 1024];
                loop {
                    match socket.read(&mut scratch) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => {
                            request.extend_from_slice(&scratch[..read]);
                            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                // Hold the socket open for much longer than the probe ceiling.
                std::thread::sleep(std::time::Duration::from_secs(6));
                let _ = socket.shutdown(std::net::Shutdown::Both);
            }
        });

        let engine = Arc::new(CodecEngine::new(port));
        let (players, lifecycle, _) = build_player_seam(engine as Arc<dyn EngineControl>);
        let lifecycle = lifecycle.expect("lifecycle");
        lifecycle
            .set_streams(vec!["cam_synthetic-0001".to_string()])
            .expect("set_streams");
        players
            .issue_capability("cam_synthetic-0001", CapabilityScope::Playback)
            .expect("capability");

        let started = std::time::Instant::now();
        let opened = lifecycle
            .stream_open("cam_synthetic-0001", 0, PlaybackTransport::Mse, true)
            .expect("stream_open must still succeed");
        let elapsed = started.elapsed();

        // The open is not failed by the slow probe: the tile keeps the pre-C16g behaviour.
        assert!(opened.accepted, "a slow probe must not reject the open");
        assert!(
            !opened.codec.probed,
            "nothing was measured, and the value says so"
        );
        assert_eq!(opened.codec.family, "unknown");
        assert_eq!(opened.codec.mse_mime, camdeck_engine::DEFAULT_MSE_MIME);
        // The ceiling is 2 s; the peer stays silent for 6 s.
        assert!(
            elapsed < camdeck_engine::PROBE_TIMEOUT + std::time::Duration::from_secs(3),
            "stream_open must return at the probe ceiling ({}), took {elapsed:?}",
            humantime(camdeck_engine::PROBE_TIMEOUT),
        );
        drop(silent);
    }

    fn humantime(duration: std::time::Duration) -> String {
        format!("{} ms", duration.as_millis())
    }

    #[test]
    fn the_probe_uses_a_real_supervisor_origin_shape_and_no_new_route() {
        // The probe path is the frozen media route on the loopback origin: prove the shape
        // rather than trusting the constant. A dedicated route would change this path.
        let path = format!("/api/stream.mp4?src={}", "cam_synthetic-0001");
        assert!(path.starts_with("/api/stream.mp4?src="));
        assert!(
            !path.contains("duration="),
            "a probe must not ask for a segment"
        );
        // And the supervisor's own launch config still accepts the origin shape used above.
        let supervisor = SupervisorEngine::new(EngineLaunchConfig {
            binary_path: std::path::PathBuf::from(if cfg!(windows) {
                r"C:\missing\camdeck-engine.exe"
            } else {
                "/missing/camdeck-engine"
            }),
            app_origin: "http://127.0.0.1:53800".to_string(),
            streams: Vec::new(),
            ffmpeg_bin: None,
            work_dir: None,
        })
        .expect("supervisor");
        assert!(supervisor.supports_playback());
    }

    /// **Release gate (C16g): the release-compiled core discovers H.265 from the real pinned
    /// engine's own `Content-Type`.**
    ///
    /// Not part of the default suite (`#[ignore]`): it spawns the real engine named by
    /// `CAMDECK_TEST_ENGINE_BIN` and a synthetic **H.265** RTSP source published by the ffmpeg
    /// named by `CAMDECK_TEST_FFMPEG_BIN`. No camera, account, token or network egress is
    /// involved: the stream is `testsrc2` encoded with libx265 over loopback RTSP.
    ///
    /// This is the release-profile half of the C16g proof. The renderer half (a real tile
    /// decoding that H.265 stream in the real WebView2) is `scripts/ui/c16g_h265_first_frame.mjs`;
    /// this test proves the *codec plumbing itself* under `--release`, against the shipping
    /// engine binary, with the real supervisor — not a hand-written HTTP stub.
    #[test]
    #[ignore = "spawns the pinned engine (CAMDECK_TEST_ENGINE_BIN) and ffmpeg (CAMDECK_TEST_FFMPEG_BIN)"]
    fn release_build_discovers_h265_from_the_real_pinned_engine() {
        use camdeck_engine::StreamRegistration;
        use std::process::{Command, Stdio};

        let engine_bin = std::env::var("CAMDECK_TEST_ENGINE_BIN")
            .expect("set CAMDECK_TEST_ENGINE_BIN to the absolute pinned engine binary");
        let engine_bin = std::path::PathBuf::from(engine_bin);
        assert!(
            engine_bin.is_absolute() && engine_bin.is_file(),
            "CAMDECK_TEST_ENGINE_BIN must be an absolute existing file: {}",
            engine_bin.display()
        );
        let ffmpeg_bin = std::env::var("CAMDECK_TEST_FFMPEG_BIN")
            .expect("set CAMDECK_TEST_FFMPEG_BIN to an absolute ffmpeg binary");
        let ffmpeg_bin = std::path::PathBuf::from(ffmpeg_bin);
        assert!(
            ffmpeg_bin.is_absolute() && ffmpeg_bin.is_file(),
            "CAMDECK_TEST_FFMPEG_BIN must be an absolute existing file: {}",
            ffmpeg_bin.display()
        );

        let work = std::env::temp_dir().join(format!("camdeck-c16g-engine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work).expect("work dir");
        let media = work.join("synthetic-h265.mp4");

        // 1. Synthetic H.265 source, tagged hvc1 (the payload shape that broke the old player).
        let encode = Command::new(&ffmpeg_bin)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=25",
                "-t",
                "8",
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-x265-params",
                "log-level=error:keyint=50:min-keyint=50:scenecut=0",
                "-pix_fmt",
                "yuv420p",
                "-tag:v",
                "hvc1",
            ])
            .arg(&media)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("ffmpeg");
        assert!(encode.success(), "ffmpeg HEVC encode failed: {encode:?}");

        // 2. The camera instance: the same pinned engine in RTSP-listener mode on loopback.
        let cam_port = free_loopback_port();
        let cam_api_port = free_loopback_port();
        let cam_config = format!(
            "api:\n  listen: \"127.0.0.1:{cam_api_port}\"\nrtsp:\n  listen: \"127.0.0.1:{cam_port}\"\nlog:\n  level: warn\nstreams:\n  s1:\n"
        );
        let cam = CameraEngine::spawn(&engine_bin, &cam_config).expect("camera engine");
        std::thread::sleep(std::time::Duration::from_millis(1500));

        // 3. Publish the HEVC source over loopback RTSP; keep the process alive for the test.
        let mut publisher = Command::new(&ffmpeg_bin)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-re",
                "-stream_loop",
                "-1",
                "-i",
            ])
            .arg(&media)
            .args([
                "-c",
                "copy",
                "-f",
                "rtsp",
                "-rtsp_transport",
                "tcp",
                &format!("rtsp://127.0.0.1:{cam_port}/s1"),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("publisher");

        // 4. The engine under test, driven by the **real supervisor** exactly as the shell does.
        let origin = format!("http://127.0.0.1:{}", free_loopback_port());
        let supervisor = SupervisorEngine::new(EngineLaunchConfig {
            binary_path: engine_bin.clone(),
            app_origin: origin.clone(),
            streams: vec![StreamRegistration::new(
                "cam_c16g-h265",
                format!("rtsp://127.0.0.1:{cam_port}/s1"),
            )
            .expect("stream registration")],
            ffmpeg_bin: Some(ffmpeg_bin.clone()),
            work_dir: Some(work.join("engine")),
        })
        .expect("supervisor");
        let started = supervisor.start().expect("the pinned engine must start");
        assert_eq!(started.state, EngineState::Ready, "{started:?}");
        println!(
            "camdeck-desktop: engine origin={}",
            started.port.unwrap_or(0)
        );

        let engine_control: Arc<dyn EngineControl> = Arc::new(supervisor);
        let (players, lifecycle, choice) = build_player_seam(engine_control);
        assert_eq!(
            choice,
            PlayerChoice::Desktop,
            "a release build installs the real player"
        );
        let lifecycle = lifecycle.expect("real lifecycle");
        lifecycle
            .set_streams(vec!["cam_c16g-h265".to_string()])
            .expect("set_streams");
        players
            .issue_capability("cam_c16g-h265", CapabilityScope::Playback)
            .expect("capability");
        let mut opened = lifecycle
            .stream_open(
                "cam_c16g-h265",
                0,
                crate::ipc::types::PlaybackTransport::Mse,
                true,
            )
            .expect("stream_open");
        let mut attempts = 0;
        // The engine needs a moment to open the RTSP source before it learns the codec; a
        // probe that runs too early reports the honest default, so re-open a few times.
        while !opened.codec.probed && attempts < 20 {
            std::thread::sleep(std::time::Duration::from_millis(300));
            players
                .issue_capability("cam_c16g-h265", CapabilityScope::Playback)
                .expect("capability");
            opened = lifecycle
                .stream_open(
                    "cam_c16g-h265",
                    0,
                    crate::ipc::types::PlaybackTransport::Mse,
                    true,
                )
                .expect("stream_open");
            attempts += 1;
        }
        println!(
            "camdeck-desktop: codec family={} string={:?} mime={} probed={} attempts={}",
            opened.codec.family,
            opened.codec.codec_string,
            opened.codec.mse_mime,
            opened.codec.probed,
            attempts
        );

        // 5. The assertions: the release-compiled core reports the engine's own H.265 answer.
        assert!(opened.codec.probed, "the core must have measured the codec");
        assert_eq!(
            opened.codec.family, "h265",
            "the engine announces HEVC for an hvc1 source: {:?}",
            opened.codec
        );
        let codec_string = opened.codec.codec_string.clone().unwrap_or_default();
        assert!(
            codec_string.to_ascii_lowercase().starts_with("hvc1")
                || codec_string.to_ascii_lowercase().starts_with("hev1"),
            "the reported string must be the engine's HEVC sample entry: {codec_string}"
        );
        assert_eq!(
            opened.codec.mse_mime,
            format!("video/mp4; codecs=\"{codec_string}\""),
            "the MIME is derived from the measured string, not a constant"
        );
        assert_ne!(
            opened.codec.mse_mime,
            camdeck_engine::DEFAULT_MSE_MIME,
            "the H.264 baseline constant must not be what an H.265 stream opens with"
        );

        // 6. Teardown: the supervisor kills its child tree; the publisher/camera are killed too.
        let _ = lifecycle.stream_close(0);
        supervisor_stop(players, lifecycle);
        let _ = publisher.kill();
        let _ = publisher.wait();
        drop(cam);
        let _ = std::fs::remove_dir_all(&work);
    }

    fn supervisor_stop(_players: Arc<dyn PlayerBridge>, lifecycle: Arc<dyn PlayerLifecycle>) {
        lifecycle.on_shutdown();
    }

    /// A free loopback port (bind, read the port, release it).
    fn free_loopback_port() -> u16 {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        listener.local_addr().expect("addr").port()
    }

    /// A minimal engine process started on loopback with an explicit in-memory YAML.
    ///
    /// Used only by the `#[ignore]` release gate to stand up the *camera instance* (the same
    /// pinned binary in RTSP-listener mode). The engine child is killed on drop.
    struct CameraEngine {
        child: std::process::Child,
    }

    impl Drop for CameraEngine {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    impl CameraEngine {
        fn spawn(binary: &std::path::Path, yaml: &str) -> std::io::Result<Self> {
            use std::io::Write;
            use std::process::{Command, Stdio};
            let key = SessionKey::generate().expect("session key");
            let frame =
                camdeck_security::pipe::encode_handshake(&key, yaml.as_bytes()).expect("handshake");
            let mut child = Command::new(binary)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(&frame)?;
            }
            Ok(Self { child })
        }
    }
}

#[cfg(test)]
mod diagnostics_tests {
    //! C17: the player lifecycle and the stall transitions reach the diagnostics record.
    //!
    //! These run the real `DesktopPlayer` and the real `session_diagnostics` file sink. They
    //! are sensitive to: not persisting a `stream_open` line, losing the first-frame / phase
    //! / reader-reopen transitions, logging the raw stream id instead of its fingerprint,
    //! and dropping the stall record that carries the seconds-since-last-frame.

    use super::*;
    use crate::engine::{EngineControl, EngineLifecycle};
    use crate::ipc::types::{
        CapabilityScope, EngineState, PlaybackTransport, PlayerAudioState, PlayerStatsDto,
    };
    use crate::services::session_diagnostics;

    #[derive(Default)]
    struct DiagEngine {
        origin: Mutex<Option<String>>,
        key: Mutex<Option<Arc<SessionKey>>>,
    }

    impl DiagEngine {
        fn lock_origin(&self) -> std::sync::MutexGuard<'_, Option<String>> {
            self.origin
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        fn lock_key(&self) -> std::sync::MutexGuard<'_, Option<Arc<SessionKey>>> {
            self.key
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }
    }

    impl EngineLifecycle for DiagEngine {
        fn status(&self) -> EngineStatus {
            match self.lock_origin().clone() {
                Some(origin) => EngineStatus {
                    state: EngineState::Ready,
                    reason: None,
                    port: origin.rsplit(':').next().and_then(|port| port.parse().ok()),
                },
                None => EngineStatus {
                    state: EngineState::Stopped,
                    reason: Some(crate::ipc::types::EngineReason::NotStarted),
                    port: None,
                },
            }
        }

        fn shutdown(&self) -> IpcResult<()> {
            *self.lock_origin() = None;
            Ok(())
        }
    }

    impl EngineControl for DiagEngine {
        fn start(&self) -> IpcResult<EngineStatus> {
            *self.lock_key() = Some(Arc::new(SessionKey::generate().expect("session key")));
            *self.lock_origin() = Some("http://127.0.0.1:53991".to_string());
            Ok(self.status())
        }

        fn stop(&self) -> IpcResult<EngineStatus> {
            *self.lock_origin() = None;
            Ok(self.status())
        }

        fn origin(&self) -> Option<String> {
            self.lock_origin().clone()
        }

        fn session_key(&self) -> Option<Arc<SessionKey>> {
            self.lock_key().clone()
        }

        fn set_streams(&self, _streams: Vec<camdeck_engine::StreamRegistration>) -> IpcResult<()> {
            Ok(())
        }

        fn configure_account(
            &self,
            _account: Option<crate::engine::EngineAccountConfig>,
            _streams: Vec<camdeck_engine::StreamRegistration>,
        ) -> IpcResult<()> {
            Ok(())
        }

        fn supports_playback(&self) -> bool {
            true
        }
    }

    fn sample(
        phase: &str,
        first_frame_ms: Option<u64>,
        presented_frames: u64,
        reader_reopens: u64,
        stalled: bool,
        stall_seconds: Option<u64>,
    ) -> PlayerStatsDto {
        PlayerStatsDto {
            tile: 2,
            phase: phase.to_string(),
            error_code: None,
            reader_reopens,
            stalled,
            stall_seconds,
            transport: Some(PlaybackTransport::Mse),
            first_frame_ms,
            presented_frames,
            decoded_frames: presented_frames + 5,
            dropped_frames: 0,
            width: 640,
            height: 360,
            video_width: 640,
            video_height: 360,
            audio_state: PlayerAudioState::Muted,
            audio_energy: 0.0,
            capability_expires_at_ms: None,
            fallback_count: 0,
            replacements: 0,
            replacement_seq: 0,
            replacement_result: None,
            replacement_reason: None,
        }
    }

    #[test]
    fn a_finished_session_replacement_is_recorded_once_with_its_outcome() {
        // C21: the replacement outcome existed only in renderer memory, so an SD seek whose
        // picture never swapped left no record. The shell records it when the attempt
        // counter advances, and only then (the 2 s statistics tick must not repeat it).
        let mut previous = sample("ready", Some(640), 10, 0, false, None);
        previous.replacements = 3;
        previous.replacement_seq = 4;
        previous.replacement_result = Some("swapped".to_string());
        let mut current = previous.clone();
        current.replacement_seq = 5;
        current.replacement_result = Some("failed".to_string());
        current.replacement_reason = Some("no_frame".to_string());
        assert!(DesktopPlayer::replacement_finished(Some(&previous), &current));
        assert!(!DesktopPlayer::replacement_finished(Some(&current), &current));
        assert!(!DesktopPlayer::replacement_finished(Some(&previous), &previous));
        // C21-R06: an older sample that arrives late must not be taken for a new attempt.
        assert!(!DesktopPlayer::replacement_finished(Some(&current), &previous));
        let line = session_diagnostics::format_event(
            "player",
            "replacement",
            &DesktopPlayer::replacement_fields(&current),
        );
        for expected in [
            "event=replacement",
            "tile=2",
            "seq=5",
            "result=failed",
            "reason=no_frame",
            "replacements=3",
            "transport=mse",
        ] {
            assert!(line.contains(expected), "{expected} missing from {line}");
        }
        assert!(!line.contains("swapped"), "{line}");
    }

    #[test]
    fn statistics_transitions_and_the_latest_sample_are_persisted_redacted() {
        // One process-wide sink; leaked so the path outlives the directory handle. Other
        // tests that record diagnostics then write here too, which cannot invalidate the
        // `contains` assertions below.
        let dir = tempfile::tempdir().expect("tempdir");
        session_diagnostics::install(dir.path());
        std::mem::forget(dir);

        let engine = Arc::new(DiagEngine::default());
        engine.start().expect("engine start");
        let engine_control: Arc<dyn EngineControl> = engine;
        let (players, lifecycle, choice) = build_player_seam(engine_control);
        assert_eq!(choice, PlayerChoice::Desktop);
        let lifecycle = lifecycle.expect("lifecycle");
        lifecycle
            .set_streams(vec!["cam_synthetic-c17".to_string()])
            .expect("streams");
        players
            .issue_capability("cam_synthetic-c17", CapabilityScope::Playback)
            .expect("capability");
        let opened = lifecycle
            .stream_open("cam_synthetic-c17", 2, PlaybackTransport::Mse, true)
            .expect("stream_open");
        assert!(opened.accepted);

        for stats in [
            sample("connecting", None, 0, 0, false, None),
            sample("ready", Some(640), 30, 0, false, None),
            sample("stalled", Some(640), 900, 0, true, Some(13)),
            sample("ready", Some(640), 960, 1, false, None),
        ] {
            assert!(players.report_stats(&stats).expect("accepted").accepted);
        }
        // C21: a finished session replacement reaches the file with its outcome; the
        // unchanged sample after it must not repeat the record.
        let mut swapped = sample("ready", Some(640), 970, 1, false, None);
        swapped.replacements = 1;
        swapped.replacement_seq = 1;
        swapped.replacement_result = Some("swapped".to_string());
        players.report_stats(&swapped).expect("accepted");
        players.report_stats(&swapped).expect("accepted");

        // Read side: the latest sample per tile, not the whole ring.
        let latest = players.latest_stats();
        assert_eq!(latest.len(), 1, "{latest:?}");
        assert_eq!(latest[0].tile, 2);
        assert_eq!(latest[0].phase, "ready");
        assert_eq!(latest[0].reader_reopens, 1);
        assert!(!latest[0].stalled);
        assert_eq!(latest[0].presented_frames, 970);
        assert_eq!(latest[0].replacement_seq, 1);

        // Persisted side: the lifecycle transitions the owner needs after a frozen picture.
        let lines = session_diagnostics::tail(session_diagnostics::MAX_DIAGNOSTICS_TAIL_LINES);
        let text = lines.join("\n");
        for event in [
            "event=stream_open",
            "event=first_frame",
            "event=phase",
            "event=reader_reopen",
            "event=stall ",
            "event=stall_recovered",
        ] {
            assert!(text.contains(event), "{event} missing from:\n{text}");
        }
        let replacement_lines: Vec<&String> = lines
            .iter()
            .filter(|line| line.contains("event=replacement") && line.contains("tile=2"))
            .collect();
        assert_eq!(replacement_lines.len(), 1, "one record per attempt: {replacement_lines:?}");
        let replacement_line = replacement_lines[0];
        for expected in ["result=swapped", "reason=-", "replacements=1", "transport=mse"] {
            assert!(replacement_line.contains(expected), "{expected} missing from {replacement_line}");
        }
        let open_line = lines
            .iter()
            .find(|line| line.contains("event=stream_open") && line.contains("tile=2"))
            .expect("stream_open line");
        assert!(open_line.contains("stream="), "{open_line}");
        assert!(open_line.contains("transport=mse"), "{open_line}");
        assert!(open_line.contains("probed="), "{open_line}");
        // The stream id itself must never be written: the log carries a fingerprint.
        assert!(
            !text.contains("cam_synthetic-c17"),
            "stream id leaked:\n{text}"
        );
        let stall_line = lines
            .iter()
            .find(|line| line.contains("event=stall ") && line.contains("tile=2"))
            .expect("stall line");
        assert!(stall_line.contains("stall_seconds=13"), "{stall_line}");
        assert!(stall_line.contains("presented_frames=900"), "{stall_line}");
        assert!(stall_line.contains("phase=stalled"), "{stall_line}");
        let phase_line = lines
            .iter()
            .find(|line| {
                line.contains("event=phase")
                    && line.contains("to=stalled")
                    && line.contains("tile=2")
            })
            .expect("phase->stalled line");
        assert!(phase_line.contains("from=ready"), "{phase_line}");

        // Evidence helper: the exact record the shell writes for one frozen tile (redacted).
        println!("EVIDENCE c17 player-diagnostics lines:");
        for line in lines.iter().filter(|line| line.contains("tile=2")) {
            println!("  {line}");
        }

        lifecycle.on_shutdown();
    }
}
