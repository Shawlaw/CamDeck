//! Wire types and validation for the desktop IPC layer.
//!
//! This module is the single source of truth for the request/response shape shared with
//! the TypeScript side (`apps/web/src/ipc/types.ts`). The Rust types are serialized to
//! camelCase JSON; enum *values* stay snake_case. `apps/desktop/fixtures/ipc_contract.json`
//! is generated from these types by a test and validated against the TS schemas, so the
//! two representations cannot drift silently.
//!
//! Validation rules (all enforced here, never in the WebView):
//! * every command takes one JSON `payload` object that is parsed and checked against a
//!   closed shape (`deny_unknown_fields`); malformed input becomes
//!   [`IpcError::InvalidArgument`] and never a raw serde string;
//! * ids are opaque but constrained (1..=128 chars, ASCII alphanumeric plus `-_.:`);
//! * layout slots must match the grid capacity and only contain occupied full-screen
//!   slots;
//! * settings carry a bounded zoom and only directories returned by the native folder
//!   picker in this session (see [`crate::state::AppState`]);
//! * no command accepts a URL, an arbitrary path, a shell string or a file name.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{Map, Value};

/// Maximum length of an opaque identifier accepted over IPC.
const MAX_ID_LEN: usize = 128;
/// Maximum length of a directory path accepted from a picker.
const MAX_PATH_LEN: usize = 1024;
/// C25: maximum number of remembered camera ids. A larger list is refused rather than
/// silently truncated, so the persisted order is always the whole order.
const MAX_DEVICE_ORDER: usize = 64;

// --------------------------------------------------------------------------- commands

/// IPC command names. Kept in one list so the Rust handler registration, the TS command
/// map and the control-API fixture can be compared mechanically.
///
/// The first 16 are the frozen C07 inventory (ADR-0004 §5.1). The C08 extension below is
/// the **recorded inventory extension** on the same control API (ADR-0004 §5.1, C08
/// TASKS): `engine_start`, `engine_stop`, stream open/close/reconnect, `snapshot_take`,
/// `ptz_move`, `dual_lens_switch` and `events_poll`. There is no second channel, and
/// `issue_capability` remains the only per-stream token source.
pub const COMMANDS: &[&str] = &[
    "account_logout",
    "account_qr_poll",
    "account_qr_start",
    "account_session_status",
    "account_switch",
    "app_origin",
    "about_info",
    "device_list",
    "device_reconnect",
    "dual_lens_switch",
    "engine_start",
    "engine_status",
    "engine_stop",
    "events_poll",
    "issue_capability",
    "layout_get",
    "layout_set",
    "player_diagnostics",
    "ptz_move",
    "recording_start",
    "recording_status",
    "recording_stop",
    "report_player_stats",
    "sd_live",
    "sd_playback_status",
    "sd_seek",
    "sd_timeline",
    "settings_get",
    "settings_set",
    "shutdown",
    "snapshot_dir_pick",
    "snapshot_take",
    "stream_close",
    "stream_open",
    "stream_reconnect",
    "window_set_fullscreen",
    // Camera controls inventory extension (#36). A physical power change is distinct from playback.
    "camera_power_set",
];

// --------------------------------------------------------------------------- primitives

/// 1/4/9/16 grid sizes. `Sixteen` is a fork-only addition (upstream VID-04 has no 16
/// grid) and is marked as such in the UI; it is not a parity claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GridSize {
    /// 1x1.
    One,
    /// 2x2.
    Four,
    /// 3x3.
    Nine,
    /// 4x4 (fork addition).
    Sixteen,
}

impl GridSize {
    /// Number of slots in this grid.
    pub const fn capacity(self) -> usize {
        match self {
            GridSize::One => 1,
            GridSize::Four => 4,
            GridSize::Nine => 9,
            GridSize::Sixteen => 16,
        }
    }

    /// All sizes, ascending.
    pub const ALL: [GridSize; 4] = [
        GridSize::One,
        GridSize::Four,
        GridSize::Nine,
        GridSize::Sixteen,
    ];
}

/// State of one device as known by the device service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraState {
    /// Being refreshed.
    Loading,
    /// Online and stream-capable.
    Online,
    /// Known but offline.
    Offline,
    /// Last operation failed.
    Error,
}

/// Authentication state of the active account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthState {
    /// Session valid.
    Valid,
    /// Session expired; the UI must prompt for re-login.
    Expired,
    /// No account is signed in.
    SignedOut,
}

/// Xiaomi cloud region. Unknown regions are rejected by the account service (C06).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Region {
    /// Mainland China.
    Cn,
    /// Germany.
    De,
    /// India (i2).
    I2,
    /// India (i3, pattern-derived; C16 adds it for the real login path).
    I3,
    /// Russia.
    Ru,
    /// Singapore.
    Sg,
    /// Taiwan (pattern-derived; C16 adds it for the real login path).
    Tw,
    /// United States.
    Us,
}

/// Where the device list came from. `Mock` is surfaced in the UI so synthetic data is
/// never mistaken for a real account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataSource {
    /// Synthetic fixture (mock-backend feature or the web mock transport).
    Mock,
    /// Real device service (C06).
    Live,
}

/// Proven device capabilities. Every flag defaults to `false`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    /// Pan/tilt/zoom accepted.
    pub ptz: bool,
    /// More than one lens.
    pub dual_lens: bool,
    /// SD-card playback available.
    pub sd_playback: bool,
    /// Live audio track available.
    pub audio: bool,
    /// Two-way talk available (absent upstream; kept in the model for completeness).
    pub talk: bool,
    /// Device can deliver H.265.
    pub h265: bool,
    /// Snapshot supported.
    pub snapshot: bool,
    /// Local recording supported.
    pub recording: bool,
}

/// One camera in the device list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    /// Opaque playback device id.
    pub id: String,
    /// Session-scoped target for physical camera controls. Omitted for read-only slots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_id: Option<String>,
    /// Account-owner display name.
    pub name: String,
    /// Device model string.
    pub model: String,
    /// Current state.
    pub state: CameraState,
    /// Proven capabilities.
    pub capabilities: Capabilities,
    /// Number of lenses (1 for classic models).
    pub lens_count: u8,
    /// Device is shared from another family account (DEV-02 is deferred upstream;
    /// the badge exists so the UI can explain a limited-control device).
    pub shared: bool,
}

/// Active account summary (never contains tokens).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    /// Opaque account id.
    pub account_id: String,
    /// Display name (synthetic in mock mode).
    pub display_name: String,
    /// Cloud region.
    pub region: Region,
    /// Number of shared devices visible to this account.
    pub shared_device_count: u32,
    /// Authentication state.
    pub auth_state: AuthState,
}

/// Device list response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceList {
    /// Devices of the active account.
    pub devices: Vec<Device>,
    /// Active account.
    pub account: Account,
    /// Unix milliseconds when the list was fetched.
    pub fetched_at_ms: u64,
    /// Provenance of the list.
    pub source: DataSource,
}

/// Persisted grid layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Layout {
    /// Grid size.
    pub grid: GridSize,
    /// Device id per slot (`None` = empty tile). Must match `grid.capacity()`.
    pub slots: Vec<Option<String>>,
    /// Slot shown full screen inside the grid.
    pub fullscreen_slot: Option<u32>,
}

impl Default for Layout {
    /// Fresh profile: an empty 4-grid (upstream's most common start state).
    fn default() -> Self {
        Self {
            grid: GridSize::Four,
            slots: vec![None; GridSize::Four.capacity()],
            fullscreen_slot: None,
        }
    }
}

/// Theme selection (upstream UI-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// Dark theme (product default).
    Dark,
    /// Light theme.
    Light,
}

/// UI locale. Upstream is Chinese; zh-CN is the default, en-US ships as a second locale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Locale {
    /// Simplified Chinese.
    ZhCn,
    /// English.
    EnUs,
}

/// UI settings persisted by the shell (not by the WebView).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    /// UI language.
    pub locale: Locale,
    /// Colour theme.
    pub theme: Theme,
    /// Every tile starts muted (ADR-0004 §3.4: mute by default).
    pub default_muted: bool,
    /// Restore the persisted layout on start.
    pub remember_layout: bool,
    /// Pick the smallest grid that fits the visible cameras.
    pub auto_layout: bool,
    /// UI zoom, 80..=140 percent.
    pub zoom_percent: u16,
    /// Snapshot directory (only a path returned by the native picker).
    pub snapshot_dir: Option<String>,
    /// Recording directory (only a path returned by the native picker).
    pub recording_dir: Option<String>,
    /// C25: the camera order the user sees, by device id.
    ///
    /// The renderer remembers the first list it saw and lets the user reorder it; this field
    /// is that order, so the cloud's per-launch ordering never reaches the rail or the grid.
    /// An older `settings.json` has no such key and must still load: `default` yields the
    /// empty list, which the renderer treats as "first run, adopt the received order".
    /// Ids are validated by [`validate_settings_shape`]; the order is global to this
    /// installation, not per account.
    #[serde(default)]
    pub device_order: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            locale: Locale::ZhCn,
            theme: Theme::Dark,
            default_muted: true,
            remember_layout: true,
            auto_layout: true,
            zoom_percent: 100,
            snapshot_dir: None,
            recording_dir: None,
            device_order: Vec::new(),
        }
    }
}

/// Engine supervisor state. C07 does not start the engine (C08 owns that); the shell
/// reports `Unavailable` until the supervisor is integrated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    /// Engine process not running yet.
    Stopped,
    /// Supervisor starting the engine.
    Starting,
    /// Engine health check passed.
    Ready,
    /// Engine failed.
    Error,
    /// Supervisor not integrated in this build.
    Unavailable,
}

/// Why the engine is not ready. Typed so the UI localizes it instead of printing raw text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineReason {
    /// No engine has been started by this build yet.
    NotStarted,
    /// Engine supervisor lands in C08.
    SupervisorNotIntegrated,
    /// Connect/health check failed.
    Unreachable,
    /// Engine exited unexpectedly.
    Crashed,
}

/// Engine status response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    /// Current state.
    pub state: EngineState,
    /// Reason for a non-ready state.
    pub reason: Option<EngineReason>,
    /// Loopback port when the engine is running.
    pub port: Option<u16>,
}

/// Where the loopback page port came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginAllocation {
    /// OS-assigned ephemeral port (production default).
    Ephemeral,
    /// Fixed port from `CAMDECK_UI_PORT` (development/test only).
    FixedEnv,
}

/// The loopback origin the UI is served from. C08 must configure the engine's exact
/// CORS `api.origin` from this value (ADR-0004 §3.8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppOrigin {
    /// Full origin, e.g. `http://127.0.0.1:53412`.
    pub origin: String,
    /// URL scheme (always `http`).
    pub scheme: String,
    /// Loopback host (always `127.0.0.1`).
    pub host: String,
    /// Bound port.
    pub port: u16,
    /// How the port was chosen.
    pub allocation: OriginAllocation,
}

/// Directory picker kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PickKind {
    /// Snapshot directory.
    Snapshot,
    /// Recording directory.
    Recording,
}

impl PickKind {
    /// Permission identifier fragment for ACL diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            PickKind::Snapshot => "snapshot",
            PickKind::Recording => "recording",
        }
    }
}

/// A directory returned by the native picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickedDir {
    /// Absolute path chosen by the user.
    pub path: String,
    /// Which setting the path is for.
    pub kind: PickKind,
}

/// Window fullscreen state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowState {
    /// Whether the app window is fullscreen.
    pub fullscreen: bool,
}

/// Shutdown acknowledgement. Engine/player resources are released; the process exits on
/// the window-close path (C08 may use this command to flush before exit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShutdownState {
    /// Always true when the idempotent shutdown ran.
    pub accepted: bool,
}

/// Scope of a one-stream capability token (ADR-0002/0004).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityScope {
    /// Video playback (fMP4 / WebRTC signalling).
    Playback,
    /// Audio-only WebRTC consumer for an unmuted tile.
    Audio,
}

/// One-stream capability handed to the renderer/player module (C08).
///
/// The token is short-lived, minimally scoped and must only be written into the media
/// request header by the player module: never a URL, log, toast or persisted store.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityGrant {
    /// Engine stream id this grant is bound to.
    pub stream_id: String,
    /// Scope.
    pub scope: CapabilityScope,
    /// Opaque token (never logged; redacted by the manual `Debug` impl).
    pub token: String,
    /// Expiry, Unix milliseconds.
    pub expires_at_ms: u64,
}

impl std::fmt::Debug for CapabilityGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // C08-R08: the derived form printed the raw bearer token. The wire type is still
        // serialized for the renderer (that is the one allowed exposure), but any debug
        // formatting — logs, panics, diagnostics — must never contain it.
        f.debug_struct("CapabilityGrant")
            .field("stream_id", &self.stream_id)
            .field("scope", &self.scope)
            .field("token", &"<redacted>")
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

/// Transport a tile actually used (`report_player_stats`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackTransport {
    /// MSE H.264 primary path.
    Mse,
    /// WebRTC H.264 fallback / audio-only consumer. The wire value is `webrtc` (the C07
    /// TypeScript contract), not serde's default `web_rtc` for this variant name.
    #[serde(rename = "webrtc")]
    WebRtc,
}

/// Audio state of a tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerAudioState {
    /// Muted; no audio consumer.
    Muted,
    /// Audio consumer open.
    Playing,
    /// Device/codec has no audio.
    Unavailable,
}

/// Renderer playback statistics reported to the local core (C14 evidence input).
///
/// Bounded and closed-shape: no strings, no token, no URLs. Stats stay local.
///
/// C17 adds the fields that make a **frozen picture distinguishable from a failure**: the
/// sample now says which tile it belongs to, which renderer phase it was taken in, whether
/// the controller detected a stall and for how long frames have not advanced, and how many
/// reader reopens the session performed. The shell persists the transitions to the
/// player-diagnostics log and serves the latest sample per tile over
/// `player_diagnostics`, so the telemetry is no longer write-only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlayerStatsDto {
    /// Grid tile this sample belongs to (C17; the sample is otherwise unattributable).
    pub tile: u32,
    /// Renderer phase at sample time (closed vocabulary, see [`PLAYER_PHASES`]).
    pub phase: String,
    /// Last typed player error/reason code (bounded, closed-ish vocabulary; C17).
    pub error_code: Option<String>,
    /// HTTP reader reopens inside one MSE session (C17).
    pub reader_reopens: u64,
    /// The controller currently reports a stalled picture (C17).
    pub stalled: bool,
    /// Seconds since the last presented frame while stalled (C17).
    pub stall_seconds: Option<u64>,
    /// Transport used, if a session existed.
    pub transport: Option<PlaybackTransport>,
    /// First frame latency, milliseconds.
    pub first_frame_ms: Option<u64>,
    /// Frames presented.
    pub presented_frames: u64,
    /// Frames decoded.
    pub decoded_frames: u64,
    /// Frames dropped.
    pub dropped_frames: u64,
    /// Video width (0 when unknown).
    pub width: u32,
    /// Video height (0 when unknown).
    pub height: u32,
    /// Natural width of the renderer's `<video>` element (`videoWidth`), 0 when no frame has
    /// decoded yet (C20, additive).
    ///
    /// This is what makes an in-place SD seek diagnosable: an in-place seek changes the
    /// content the already-connected MSE decoder receives, so the owner's "picture got
    /// enlarged" symptom shows up here as a size change the core can log.
    pub video_width: u32,
    /// Natural height of the renderer's `<video>` element (`videoHeight`), 0 when unknown.
    pub video_height: u32,
    /// Audio state.
    pub audio_state: PlayerAudioState,
    /// Decoded audio energy (0.0..=1.0).
    pub audio_energy: f64,
    /// Capability expiry, Unix milliseconds.
    pub capability_expires_at_ms: Option<u64>,
    /// Fallback count (max 1 per open).
    pub fallback_count: u8,
    /// Make-before-break media-session replacements this tile completed (C21, additive).
    ///
    /// An accepted SD seek and an acknowledged return to live each replace the tile's MSE
    /// session so the decoder restarts on the new content.
    pub replacements: u32,
    /// Increments once per replacement attempt, whether or not it swapped (C21, additive).
    ///
    /// A change between two samples is what tells the shell that an attempt finished, so
    /// the attempt is logged exactly once even when the tile's phase did not change.
    pub replacement_seq: u32,
    /// Outcome of the most recent replacement attempt (C21, additive): one of
    /// [`REPLACEMENT_RESULTS`], `None` before the first attempt.
    pub replacement_result: Option<String>,
    /// Why the most recent attempt did not swap: a closed snake_case code from the renderer
    /// such as `no_frame` or `start_timeout` (C21, additive).
    pub replacement_reason: Option<String>,
}

/// Outcomes a statistics sample may report for a session replacement (C21).
pub const REPLACEMENT_RESULTS: [&str; 4] = ["swapped", "failed", "refused", "skipped"];

/// Upper bound for the per-tile replacement counters (sanity bound, not a product limit).
const MAX_REPLACEMENTS: u32 = 1_000_000;

/// Renderer phases a statistics sample may name (C17).
///
/// A closed vocabulary: the renderer's tile phase is the only thing this field can carry, so
/// it can never be used to smuggle text into the persisted record or the diagnostics view.
pub const PLAYER_PHASES: [&str; 8] = [
    "idle",
    "connecting",
    "ready",
    "reconnecting",
    "stalled",
    "error",
    "stopped",
    "unsupported",
];

/// Acknowledgement for a stats report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsAccepted {
    /// Always true when the sample was accepted locally.
    pub accepted: bool,
}

/// Read-side of the player telemetry (C17): the latest sample per tile plus the redacted
/// tail of the player/engine diagnostics log.
///
/// Before C17 the statistics the renderer reported every 2 s were appended to an in-memory
/// ring buffer that nothing could read: the telemetry was write-only. `player_diagnostics`
/// is the additive read command (recorded inventory extension #35) that makes those samples
/// and the persisted log lines available to the in-app diagnostics view, so the owner can
/// hand over evidence without hunting through the app data directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerDiagnostics {
    /// Diagnostics file name (never a full path: the copied evidence stays path-free).
    pub log_file: String,
    /// Redacted, bounded tail lines (oldest first, at most 200).
    pub lines: Vec<String>,
    /// Latest accepted statistics sample per tile, ordered by tile index.
    pub stats: Vec<PlayerStatsDto>,
}

// -------------------------------------------------- C08 player lifecycle extension

/// Result of `stream_open`: the core registered the tile session and the engine consumer
/// is expected from the renderer's next media request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamOpened {
    /// Engine stream id.
    pub stream_id: String,
    /// Grid tile index.
    pub tile: u32,
    /// Transport the session starts on.
    pub transport: PlaybackTransport,
    /// Accepted by the core.
    pub accepted: bool,
    /// C16g (additive): the codec this stream really carries, discovered from the engine's
    /// own `Content-Type` for this stream — never from a device-model table.
    pub codec: StreamCodecDto,
}

/// Additively reported codec facts for one stream (C16g).
///
/// This is what makes the renderer's MIME choice honest: it opens the `MediaSource` for the
/// codec the engine said it will send, instead of one hard-coded H.264 string. MSE needs the
/// MIME before any media byte arrives, so the value cannot be discovered by trial.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamCodecDto {
    /// Closed vocabulary: `h264` | `h265` | `unknown` (`crates/engine` `CodecFamily::wire`).
    pub family: String,
    /// The exact `codecs="…"` parameter the engine announced (absent when unknown).
    pub codec_string: Option<String>,
    /// The `MediaSource` MIME the renderer must open for this stream.
    pub mse_mime: String,
    /// Whether the probe actually ran and answered (false when the engine could not be
    /// asked, so the renderer knows it is looking at a default rather than a measurement).
    pub probed: bool,
}

impl StreamCodecDto {
    /// The renderer-side default: no probe result (the historical H.264 baseline string).
    pub fn default_mse() -> Self {
        Self {
            family: "unknown".to_string(),
            codec_string: None,
            mse_mime: camdeck_engine::DEFAULT_MSE_MIME.to_string(),
            probed: false,
        }
    }

    /// Projects a probed codec onto the wire shape.
    pub fn from_probe(codec: &camdeck_engine::StreamCodec) -> Self {
        Self {
            family: codec.family().wire().to_string(),
            codec_string: codec.codec_string().map(str::to_string),
            mse_mime: codec.mime(),
            probed: true,
        }
    }
}

/// Result of `stream_close`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamClosed {
    /// Grid tile index.
    pub tile: u32,
    /// Always true (idempotent close).
    pub accepted: bool,
}

/// Result of `stream_reconnect`: the bounded backoff plan for the tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamReconnect {
    /// Grid tile index.
    pub tile: u32,
    /// Reconnect attempt number (1..=5).
    pub attempt: u32,
    /// Delay before the next attempt, milliseconds.
    pub delay_ms: u64,
    /// The reconnect budget is exhausted; the tile is terminal.
    pub terminal: bool,
    /// The command was accepted (false when the tile has no session).
    pub accepted: bool,
}

/// Result of `snapshot_take`: the core fetched the JPEG with a snapshot capability and
/// wrote it inside the picked snapshot directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotTaken {
    /// Engine stream id.
    pub stream_id: String,
    /// Absolute path of the written file.
    pub path: String,
    /// File size in bytes.
    pub bytes: u64,
    /// Unix milliseconds when the snapshot was taken.
    pub taken_at_ms: u64,
}

/// Why a recording stopped (stable wire vocabulary; mirrors the storage sidecar code).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingStopReason {
    /// The user pressed stop.
    CleanStop,
    /// The tile was closed or replaced while recording.
    TileClosed,
    /// The application is exiting and finalized the file first.
    AppExit,
    /// The engine connection failed mid-recording.
    EngineCrash,
    /// The per-file size cap was reached.
    SizeLimit,
    /// The per-file duration cap was reached.
    DurationLimit,
    /// The volume reserve was reached.
    DiskFull,
    /// A write failed.
    WriteError,
    /// A previous process left the file behind.
    Interrupted,
    /// A bounded shutdown timeout elapsed.
    Shutdown,
}

impl RecordingStopReason {
    /// Stable machine-readable code (matches the JSON sidecar).
    pub fn code(self) -> &'static str {
        match self {
            RecordingStopReason::CleanStop => "clean_stop",
            RecordingStopReason::TileClosed => "tile_closed",
            RecordingStopReason::AppExit => "app_exit",
            RecordingStopReason::EngineCrash => "engine_crash",
            RecordingStopReason::SizeLimit => "size_limit",
            RecordingStopReason::DurationLimit => "duration_limit",
            RecordingStopReason::DiskFull => "disk_full",
            RecordingStopReason::WriteError => "write_error",
            RecordingStopReason::Interrupted => "interrupted",
            RecordingStopReason::Shutdown => "shutdown",
        }
    }
}

impl From<camdeck_storage::StopReason> for RecordingStopReason {
    fn from(reason: camdeck_storage::StopReason) -> Self {
        match reason {
            camdeck_storage::StopReason::CleanStop => RecordingStopReason::CleanStop,
            camdeck_storage::StopReason::TileClosed => RecordingStopReason::TileClosed,
            camdeck_storage::StopReason::AppExit => RecordingStopReason::AppExit,
            camdeck_storage::StopReason::EngineCrash => RecordingStopReason::EngineCrash,
            camdeck_storage::StopReason::SizeLimit => RecordingStopReason::SizeLimit,
            camdeck_storage::StopReason::DurationLimit => RecordingStopReason::DurationLimit,
            camdeck_storage::StopReason::DiskFull => RecordingStopReason::DiskFull,
            camdeck_storage::StopReason::WriteError => RecordingStopReason::WriteError,
            camdeck_storage::StopReason::Interrupted => RecordingStopReason::Interrupted,
            camdeck_storage::StopReason::Shutdown => RecordingStopReason::Shutdown,
        }
    }
}

/// Result of `recording_start`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingStarted {
    /// Engine stream id.
    pub stream_id: String,
    /// Grid tile that owns this recording (C09B-R04).
    pub tile: u32,
    /// Unix milliseconds when the recording started.
    pub started_at_ms: u64,
    /// Maximum concurrent recordings this core enforces (budget declaration).
    pub max_concurrent: u32,
}

/// One recording that is currently active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingActive {
    /// Engine stream id.
    pub stream_id: String,
    /// Grid tile that owns this recording (C09B-R04).
    pub tile: u32,
    /// Unix milliseconds when the recording started.
    pub started_at_ms: u64,
    /// Bytes written so far (progress; the final size is in [`RecordingResult`]).
    pub bytes: u64,
}

/// Result of `recording_stop` (and the last finalized recording in [`RecordingStatus`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingResult {
    /// Engine stream id.
    pub stream_id: String,
    /// Grid tile that owned this recording (C09B-R04).
    pub tile: u32,
    /// Absolute path of the finalized MP4 (inside the picked recording directory).
    pub path: String,
    /// File size in bytes.
    pub bytes: u64,
    /// Recorded duration, milliseconds.
    pub duration_ms: u64,
    /// True only for a cleanly stopped, structurally complete fMP4 file.
    pub complete: bool,
    /// Why the recording stopped.
    pub reason: RecordingStopReason,
}

/// `recording_status` response: the explicit budget accounting visible to the renderer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingStatus {
    /// Maximum concurrent recordings this core enforces.
    pub max_concurrent: u32,
    /// Active recordings (at most `max_concurrent` entries).
    pub active: Vec<RecordingActive>,
    /// Most recently finalized recording, if any.
    pub last: Option<RecordingResult>,
}

// ------------------------------------------------- C09b SD playback (timeline/seek/live)

/// One recorded run on the device's SD card (merged contiguous segments).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SdSegment {
    /// Run start, Unix milliseconds.
    pub start_ms: u64,
    /// Run end, Unix milliseconds.
    pub end_ms: u64,
    /// Run duration, milliseconds.
    pub duration_ms: u64,
    /// Raw Xiaomi event type byte (kept verbatim; the UI only groups by it).
    pub kind: u8,
}

/// `sd_timeline` response: the recorded runs the device reports for one stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SdTimeline {
    /// Engine stream id.
    pub stream_id: String,
    /// Chronological recorded runs.
    pub segments: Vec<SdSegment>,
    /// Calendar days that contain media (`YYYY-MM-DD`).
    pub days: Vec<String>,
}

/// `sd_seek` response: the engine acknowledged a playback position/speed change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SdPlayback {
    /// Engine stream id.
    pub stream_id: String,
    /// Requested position, Unix milliseconds.
    pub timestamp_ms: u64,
    /// Playback speed (`1`, `4` or `16`).
    pub speed: u8,
    /// Start of the SD file the engine is playing, Unix milliseconds.
    pub file_start_ms: u64,
    /// Offset into that file, milliseconds.
    pub offset_ms: u64,
    /// Accepted by the engine.
    pub accepted: bool,
}

/// `sd_live` response: playback left the SD card and returned to live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SdLive {
    /// Engine stream id.
    pub stream_id: String,
    /// Accepted by the engine.
    pub accepted: bool,
}

/// `sd_playback_status` response (C24): what the engine's playback producer is really doing.
///
/// This is the read-only counterpart of `sd_seek`/`sd_live`: the renderer consults it after a
/// failed picture swap to tell "the camera never started playback from the requested position"
/// from "the recording is playing and only the picture swap failed". It carries no absolute
/// recording times; `position_offset_ms` is the bounded time since the engine's playback start
/// (the accepted seek target, `file_start + offset` — **not** the start of the recording file),
/// reported only while playback is confirmed (`active`, `playback`, and not `seeking`).
///
/// This type is **output-only**: the core emits the response and the desktop never reads it
/// back, so only `Serialize` is derived. That avoids accepting a positional JSON array or an
/// unknown object field through an unused deserializer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SdPlaybackStatusDto {
    /// Engine stream id.
    pub stream_id: String,
    /// A producer exists for the stream.
    pub active: bool,
    /// The engine believes the camera is playing a recording.
    pub playback: bool,
    /// The engine is still waiting for the first recording keyframe (none arrived yet).
    pub seeking: bool,
    /// Playback speed (`0` = unknown, otherwise `1`, `4` or `16`).
    pub speed: u8,
    /// Milliseconds since the engine's playback start (the accepted seek target), when playback
    /// is confirmed; never an absolute recording time and never the in-file start.
    pub position_offset_ms: Option<u64>,
}

/// Result of `ptz_move` with the legacy field names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtzMoved {
    /// The requested session-scoped control target.
    pub stream_id: String,
    /// The step and any required stop were acknowledged.
    pub accepted: bool,
}

/// Acknowledgement of one `camera_power_set` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraPowerSet {
    /// The action was acknowledged. Online and hardware power state are reported separately.
    pub accepted: bool,
}

/// Result of `dual_lens_switch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DualLensSwitched {
    /// Requested stream id.
    pub stream_id: String,
    /// Stream id the renderer must reopen (lens-suffixed engine stream).
    pub active_stream_id: String,
    /// Selected lens index.
    pub lens: u8,
    /// Accepted by the core.
    pub accepted: bool,
}

/// One `events_poll` response: the frozen core→renderer schema (ADR-0004 §5.1).
pub type EventsPoll = camdeck_player::events::PollResponse;

// ------------------------------------------------------------- C16 account/login extension

/// Observable state of one QR login (`account_qr_poll`).
///
/// `scanned` is part of the frozen C16 contract; the ported Xiaomi long-poll protocol only
/// distinguishes "waiting" from success/expiry, so this build reports `pending` until it
/// can report `confirmed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QrLoginState {
    /// Waiting for the user to scan/confirm.
    Pending,
    /// Reserved: scanned but not confirmed (no ported protocol signal yet).
    Scanned,
    /// Login completed; the account is signed in.
    Confirmed,
    /// Deadline elapsed or the server rejected the QR code.
    Expired,
    /// The flow failed; `failure` carries the typed reason.
    Failed,
}

/// Typed reason for [`QrLoginState::Failed`]. Never carries server text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QrFailureReason {
    /// No HTTP response (DNS/connect/reset).
    Network,
    /// A deadline elapsed.
    Timeout,
    /// The cloud refused the login.
    Rejected,
    /// The cloud rate-limited the request.
    RateLimited,
    /// The cloud answered a server/TLS error.
    Upstream,
    /// The response did not match the protocol.
    Protocol,
    /// The OS secret store refused to persist the session (fail closed).
    SecretStore,
    /// Local configuration problem.
    NotConfigured,
}

/// `account_qr_start` response.
///
/// `qr_png_url` is a **same-origin relative** URL (`/api/qr/<sessionId>.png`); the frozen
/// CSP is `img-src 'self'`, so the QR bytes are served by the shell's loopback server and
/// never embedded as `data:` or loaded from a remote host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountQrStart {
    /// Opaque session id to poll.
    pub session_id: String,
    /// Same-origin PNG URL for the QR image.
    pub qr_png_url: String,
    /// Expiry of the QR session, Unix milliseconds.
    pub expires_at_ms: u64,
}

/// `account_qr_poll` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountQrPoll {
    /// Current state.
    pub state: QrLoginState,
    /// Typed failure reason when `state == failed`.
    pub failure: Option<QrFailureReason>,
    /// Redacted, names-only confirm-payload detail when `state == failed` (C16c).
    ///
    /// Recorded as part of the C16c repair: it lets the UI show *which* expected fields
    /// were present/missing. It contains allowlisted field/parameter/cookie names only —
    /// never a token, cookie value or account id.
    pub detail: Option<String>,
    /// Account when `state == confirmed`.
    pub account: Option<Account>,
}

/// `account_session_status` response (never a token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSessionStatus {
    /// An account session with a usable token is active.
    pub signed_in: bool,
    /// Active account, when known.
    pub account: Option<Account>,
    /// Cloud region in use.
    pub region: Option<Region>,
}

/// Typed cloud failure class surfaced by the account/device commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudFailure {
    /// No HTTP response.
    Network,
    /// A deadline elapsed.
    Timeout,
    /// The token expired; re-login is required.
    AuthExpired,
    /// The cloud refused access.
    Rejected,
    /// The cloud rate-limited the request.
    RateLimited,
    /// The cloud answered a server error.
    Upstream,
    /// The response did not match the protocol.
    Protocol,
    /// The OS secret store failed (fail closed).
    SecretStore,
    /// No account is signed in / local configuration missing.
    NotConfigured,
    /// The command needs a signed-in account first.
    AuthRequired,
}

/// Upstream pins displayed on the About page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamPins {
    /// Upstream repository.
    pub repository: String,
    /// Evaluated upstream release tag.
    pub tag: String,
    /// Evaluated upstream commit SHA.
    pub commit: String,
    /// When these pins were recorded (`tools.lock.toml`).
    pub recorded_at: String,
}

/// Engine pins displayed on the About page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnginePins {
    /// Engine repository.
    pub repository: String,
    /// Engine base commit pinned in `tools.lock.toml`.
    pub base_commit: String,
    /// Commit recorded in `engine_patch/BASE_COMMIT` at build time.
    pub base_commit_file: String,
    /// Whether the two base-commit sources agree.
    pub base_commit_matches_lock: bool,
    /// Patch path (repository relative).
    pub patch_path: String,
    /// SHA-256 of the patch bytes at build time.
    pub patch_sha256: String,
    /// SHA-256 pin recorded in `tools.lock.toml`.
    pub patch_lock_sha256: String,
    /// Whether the computed patch hash matches the lock.
    pub patch_hash_matches_lock: bool,
    /// Engine licence.
    pub license: String,
}

/// Upstream feature-matrix summary (counts, never a parity claim).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureSummary {
    /// Total matrix rows.
    pub total: u32,
    /// Rows upstream implements.
    pub implemented: u32,
    /// Rows absent upstream.
    pub absent: u32,
    /// Rows the fork targets for 1.0 but has not ported.
    pub deferred: u32,
    /// Rows required for 1.0.
    pub required: u32,
    /// Rows not applicable to the desktop product.
    pub not_applicable: u32,
    /// The 16-grid is a fork-only addition (upstream has no 16 grid).
    pub grid_sixteen_fork_only: bool,
}

/// Player policy summary shown on About (ADR-0004, interface only in C07).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerPolicy {
    /// Primary transport.
    pub primary: String,
    /// Permitted fallback.
    pub fallback: String,
    /// Audio path.
    pub audio: String,
    /// Native/mpv backend shipped?
    pub native_backend: bool,
    /// ADR reference.
    pub adr: String,
    /// Player host integration task.
    pub integrated_by: String,
}

/// About response. Every SHA is derived from repository pins at build time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AboutInfo {
    /// Product name.
    pub app_name: String,
    /// App version (semver, pre-release for development builds).
    pub app_version: String,
    /// Channel label, e.g. `development`.
    pub app_channel: String,
    /// Upstream pins.
    pub upstream: UpstreamPins,
    /// Engine pins.
    pub engine: EnginePins,
    /// Feature matrix counts.
    pub features: FeatureSummary,
    /// Player policy (ADR-0004).
    pub player: PlayerPolicy,
    /// Mock or live data.
    pub data_source: DataSource,
}

// --------------------------------------------------------------------------- errors

/// Components a typed unavailable error can refer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Component {
    /// Device/account service (C06).
    DeviceService,
    /// Engine supervisor (C08).
    EngineSupervisor,
    /// Native folder picker.
    FilePicker,
    /// Loopback UI server.
    UiServer,
}

/// Why a component is unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    /// The integration task has not landed in this build.
    NotIntegrated,
    /// The service could not be reached.
    Unreachable,
    /// Authentication is required.
    AuthRequired,
}

/// Persistence operations that can fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistOperation {
    /// Reading settings.
    LoadSettings,
    /// Writing settings.
    SaveSettings,
    /// Reading layout.
    LoadLayout,
    /// Writing layout.
    SaveLayout,
}

/// Typed camera-control failure with no upstream response data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraControlFailure {
    /// Another physical control or account transition is in progress.
    Busy,
    /// The control was refused or could not be sent.
    Rejected,
    /// A command may have executed without an acknowledgement.
    Unconfirmed,
    /// A current device list could not be obtained before sending.
    RefreshRequired,
}

/// Typed IPC error returned by every command.
///
/// Serialized as `{ "code": "...", "detail": { ... } }`. Messages are codes, not prose,
/// so the WebView localizes them; details never contain file contents, tokens or raw
/// serde error strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", content = "detail", rename_all = "snake_case")]
pub enum IpcError {
    /// An argument failed validation.
    InvalidArgument {
        /// Field path (fixed vocabulary, never an attacker-supplied string).
        field: String,
        /// Fixed reason code.
        reason: String,
    },
    /// A directory is not the current value and was not returned by the picker.
    NotPicked {
        /// Picker kind.
        kind: PickKind,
    },
    /// The user cancelled the picker.
    Cancelled {
        /// Picker kind.
        kind: PickKind,
    },
    /// A component required by the command is unavailable.
    Unavailable {
        /// Component.
        component: Component,
        /// Reason.
        reason: UnavailableReason,
    },
    /// Persisting or loading shell state failed.
    Persistence {
        /// Operation.
        operation: PersistOperation,
    },
    /// A cloud/account operation failed with a typed reason (never server text).
    Cloud {
        /// Failure class.
        reason: CloudFailure,
        /// Fine-grained cloud error class from `crates/micloud` (C16d).
        ///
        /// `reason` is the coarse retry/UI class; several distinct cloud verdicts collapse
        /// into `rejected` (a business refusal, a rejected `passToken`, HTTP 403, a 4xx).
        /// This field keeps them distinguishable so the UI can offer the right action —
        /// "sign in again" for a rejected token, "check the region" for a 403, "report the
        /// code" for a business refusal. Closed vocabulary (`ErrorClass::as_str`), no
        /// server text, no secret.
        #[serde(
            rename = "cloudClass",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        cloud_class: Option<String>,
        /// Xiaomi business code when the failure is a business rejection (C16d).
        ///
        /// Absent for transport/status/timeout failures, which have no business code. This is
        /// the number that used to be discarded: it is what lets the owner and the support
        /// path see *why* Xiaomi refused the request (see `crates/micloud` `CloudRejection`).
        #[serde(rename = "cloudCode", default, skip_serializing_if = "Option::is_none")]
        cloud_code: Option<i64>,
        /// Bounded, control-free server message for that rejection (C16d).
        ///
        /// Empty/absent when the server sent none. Never a token, `ssecurity`, cookie or
        /// account id: it comes from the cloud's own error message and is sanitized in
        /// `crates/micloud` before it can reach this layer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        /// Names/codes-only summary of the bounded authentication recovery (C16e).
        ///
        /// Present only when the client ran its single-shot refresh-and-replay for an
        /// authentication-class business rejection (for example `70016`). Shape:
        /// `class=rejected code=70016 refresh=succeeded refresh_class=- token_source=refreshed replay=unchanged`.
        ///
        /// It exists because the code alone does not distinguish "the fresh token was refused"
        /// from "we never refreshed"; the closed vocabulary here is class names, numeric codes,
        /// the token *source name* and two outcome words. Never a token, `ssecurity`, cookie or
        /// account id.
        #[serde(
            rename = "authRecovery",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        auth_recovery: Option<String>,
    },
    /// A physical camera control failed.
    #[serde(rename = "camera")]
    CameraControl {
        /// Stable result class with no raw response data.
        reason: CameraControlFailure,
    },
    /// An unexpected internal failure (details are only logged locally, redacted).
    Internal {
        /// Fixed reason code.
        reason: String,
    },
}

impl IpcError {
    /// Convenience constructor for a validation failure.
    pub fn invalid(field: &str, reason: &str) -> Self {
        Self::InvalidArgument {
            field: field.to_string(),
            reason: reason.to_string(),
        }
    }

    /// Convenience constructor for an unavailable component.
    pub fn unavailable(component: Component, reason: UnavailableReason) -> Self {
        Self::Unavailable { component, reason }
    }

    /// Convenience constructor for a typed cloud failure with no business code.
    pub fn cloud(reason: CloudFailure) -> Self {
        Self::Cloud {
            reason,
            cloud_class: None,
            cloud_code: None,
            message: None,
            auth_recovery: None,
        }
    }

    /// Constructor for a typed cloud failure that carries its fine-grained class (C16d).
    pub fn cloud_classified(reason: CloudFailure, cloud_class: &str) -> Self {
        Self::Cloud {
            reason,
            cloud_class: Some(cloud_class.to_string()),
            cloud_code: None,
            message: None,
            auth_recovery: None,
        }
    }

    /// Constructor for a typed cloud failure that carries the cloud's business code (C16d).
    pub fn cloud_rejected(reason: CloudFailure, cloud_code: i64, message: String) -> Self {
        Self::Cloud {
            reason,
            cloud_class: Some("rejected".to_string()),
            cloud_code: Some(cloud_code),
            message: Some(message),
            auth_recovery: None,
        }
    }
}

/// Every command returns this result type.
pub type IpcResult<T> = Result<T, IpcError>;

// --------------------------------------------------------------------------- parsing

/// Returns the payload as an object, rejecting arrays/scalars/null.
/// Expects an object payload and rejects any field outside `allowed` (closed request
/// shape). The rejected field name is never echoed back; the error is a fixed code.
pub fn expect_closed_object<'a>(
    payload: &'a Value,
    allowed: &[&str],
) -> IpcResult<&'a Map<String, Value>> {
    let map = expect_object(payload)?;
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            // Never echo the submitted field name back to the renderer.
            return Err(IpcError::invalid("payload", "unknown_field"));
        }
    }
    Ok(map)
}

/// Expects a JSON object payload (shape-only; commands should use
/// [`expect_closed_object`] so unknown fields are rejected).
pub fn expect_object(payload: &Value) -> IpcResult<&Map<String, Value>> {
    payload
        .as_object()
        .ok_or_else(|| IpcError::invalid("payload", "expected_object"))
}

/// Accepts only `null` or an empty object for commands without arguments.
pub fn expect_no_args(payload: &Value) -> IpcResult<()> {
    match payload {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        _ => Err(IpcError::invalid("payload", "expected_empty")),
    }
}

/// Reads an optional boolean member with a default.
pub fn optional_bool(map: &Map<String, Value>, field: &str, default: bool) -> IpcResult<bool> {
    match map.get(field) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(IpcError::invalid(field, "expected_boolean")),
    }
}

/// Reads a required string member.
pub fn required_str<'a>(map: &'a Map<String, Value>, field: &str) -> IpcResult<&'a str> {
    match map.get(field) {
        Some(Value::String(value)) => Ok(value.as_str()),
        None => Err(IpcError::invalid(field, "missing")),
        Some(_) => Err(IpcError::invalid(field, "expected_string")),
    }
}

/// Deserializes a nested member into a closed-shape type.
pub fn required_typed<T: DeserializeOwned>(map: &Map<String, Value>, field: &str) -> IpcResult<T> {
    let value = map
        .get(field)
        .ok_or_else(|| IpcError::invalid(field, "missing"))?;
    serde_json::from_value(value.clone()).map_err(|err| {
        let text = err.to_string();
        let reason = if text.contains("unknown field") {
            "unknown_field"
        } else if text.contains("missing field") {
            "missing_field"
        } else if text.contains("invalid type") {
            "invalid_type"
        } else if text.contains("unknown variant") {
            "unknown_variant"
        } else {
            "invalid_shape"
        };
        IpcError::invalid(field, reason)
    })
}

/// Validates an opaque identifier (`deviceId`, `accountId`).
pub fn validate_id(field: &str, raw: &str) -> IpcResult<()> {
    if raw.is_empty() {
        return Err(IpcError::invalid(field, "empty"));
    }
    if raw.len() > MAX_ID_LEN {
        return Err(IpcError::invalid(field, "too_long"));
    }
    let allowed = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':');
    if !raw.chars().all(allowed) {
        return Err(IpcError::invalid(field, "invalid_characters"));
    }
    Ok(())
}

/// Validates a layout structurally and against the device id format.
///
/// Does not require ids to exist in the device list: a device can go offline between
/// `device_list` and `layout_set`, and dropping the layout in that case would lose the
/// user's arrangement. The device service remains the authority for what can be played.
pub fn validate_layout(layout: &Layout) -> IpcResult<()> {
    let capacity = layout.grid.capacity();
    if layout.slots.len() != capacity {
        return Err(IpcError::invalid("layout.slots", "capacity_mismatch"));
    }
    for (index, slot) in layout.slots.iter().enumerate() {
        if let Some(id) = slot {
            validate_id(&format!("layout.slots[{index}]"), id)?;
        }
    }
    if let Some(slot) = layout.fullscreen_slot {
        let slot = slot as usize;
        if slot >= capacity {
            return Err(IpcError::invalid("layout.fullscreenSlot", "out_of_range"));
        }
        if layout.slots[slot].is_none() {
            return Err(IpcError::invalid("layout.fullscreenSlot", "empty_slot"));
        }
    }
    Ok(())
}

/// Validates the remembered camera order (C25).
///
/// The list is a closed shape, not a free-form array: every entry must satisfy the same
/// opaque-id rule as `deviceId` / layout slots, ids are unique, and the list is bounded.
/// A duplicate or an invalid id is reported with one field/reason pair
/// (`settings.deviceOrder` + `duplicate` / `invalid`) so the renderer can explain the
/// rejection without echoing a device id it never proved.
pub fn validate_device_order(ids: &[String]) -> IpcResult<()> {
    if ids.len() > MAX_DEVICE_ORDER {
        return Err(IpcError::invalid("settings.deviceOrder", "too_many"));
    }
    let mut seen = std::collections::HashSet::with_capacity(ids.len());
    for id in ids {
        if validate_id("settings.deviceOrder", id).is_err() {
            return Err(IpcError::invalid("settings.deviceOrder", "invalid"));
        }
        if !seen.insert(id) {
            return Err(IpcError::invalid("settings.deviceOrder", "duplicate"));
        }
    }
    Ok(())
}

/// Validates the settings values that do not need filesystem/session context.
pub fn validate_settings_shape(settings: &Settings) -> IpcResult<()> {
    if !(80..=140).contains(&settings.zoom_percent) {
        return Err(IpcError::invalid("settings.zoomPercent", "out_of_range"));
    }
    validate_device_order(&settings.device_order)?;
    if let Some(path) = &settings.snapshot_dir {
        validate_path_shape("settings.snapshotDir", path)?;
    }
    if let Some(path) = &settings.recording_dir {
        validate_path_shape("settings.recordingDir", path)?;
    }
    Ok(())
}

/// Shape checks for a directory path supplied over IPC. Session allowlisting and
/// filesystem checks happen in [`crate::state::AppState::validate_settings`].
pub fn validate_path_shape(field: &str, raw: &str) -> IpcResult<()> {
    if raw.is_empty() {
        return Err(IpcError::invalid(field, "empty"));
    }
    if raw.len() > MAX_PATH_LEN {
        return Err(IpcError::invalid(field, "too_long"));
    }
    if raw.chars().any(|ch| ch.is_control() || ch == '\0') {
        return Err(IpcError::invalid(field, "invalid_characters"));
    }
    let path = std::path::Path::new(raw);
    if !path.is_absolute() {
        return Err(IpcError::invalid(field, "not_absolute"));
    }
    Ok(())
}

/// Validates an engine status object coming from a service implementation.
pub fn validate_engine_status(status: &EngineStatus) -> IpcResult<()> {
    if status.state == EngineState::Ready && status.port.is_none() {
        return Err(IpcError::invalid("engineStatus.port", "missing"));
    }
    if let Some(port) = status.port {
        if port == 0 {
            return Err(IpcError::invalid("engineStatus.port", "out_of_range"));
        }
    }
    Ok(())
}

/// Largest plausible in-file SD position (10,000,000 s), in milliseconds.
///
/// Mirrors the bound the SD service uses when it reduces the engine's playback document to an
/// in-file position, so an implausible offset can never reach the renderer.
const MAX_SD_POSITION_OFFSET_MS: u64 = 10_000_000 * 1000;

/// Validates the playback-status result produced by an SD service (`sd_playback_status`).
///
/// `speed` is a closed vocabulary: `0` means "unknown" (an engine that omits it, or reports a
/// speed this build does not define), and the three route speeds are the only others.
/// A numeric position is only meaningful while playback is confirmed, so a DTO that carries one
/// while inactive, not playing or still seeking is refused instead of reaching the drawer.
pub fn validate_sd_playback_status(status: &SdPlaybackStatusDto) -> IpcResult<()> {
    validate_id("streamId", &status.stream_id)?;
    if !matches!(status.speed, 0 | 1 | 4 | 16) {
        return Err(IpcError::invalid("speed", "unsupported"));
    }
    if status
        .position_offset_ms
        .is_some_and(|offset| offset > MAX_SD_POSITION_OFFSET_MS)
    {
        return Err(IpcError::invalid("positionOffsetMs", "out_of_range"));
    }
    if status.position_offset_ms.is_some()
        && !(status.active && status.playback && !status.seeking)
    {
        return Err(IpcError::invalid("positionOffsetMs", "unconfirmed"));
    }
    Ok(())
}

/// Maximum width/height accepted in a playback statistics sample.
const MAX_VIDEO_DIMENSION: u32 = 16_384;
/// Maximum frames accepted in one statistics sample (sanity bound, not a product limit).
const MAX_FRAME_COUNT: u64 = 10_000_000_000;

/// Validates a renderer playback statistics sample (C08 reports these locally; C14 reads
/// them from the shell, never from the WebView memory).
pub fn validate_player_stats(stats: &PlayerStatsDto) -> IpcResult<()> {
    // C17: the sample is attributed to a tile and the phase/error code are closed
    // vocabularies, so the persisted record and the diagnostics view can never receive
    // arbitrary renderer text through this path.
    if stats.tile > 15 {
        return Err(IpcError::invalid("stats.tile", "out_of_range"));
    }
    if !PLAYER_PHASES.contains(&stats.phase.as_str()) {
        return Err(IpcError::invalid("stats.phase", "unknown_variant"));
    }
    if let Some(code) = &stats.error_code {
        let valid = !code.is_empty()
            && code.len() <= 64
            && code.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | ':' | '-')
            });
        if !valid {
            return Err(IpcError::invalid("stats.errorCode", "invalid_characters"));
        }
    }
    if stats.reader_reopens > MAX_FRAME_COUNT {
        return Err(IpcError::invalid("stats.readerReopens", "out_of_range"));
    }
    if let Some(seconds) = stats.stall_seconds {
        if seconds > 86_400 {
            return Err(IpcError::invalid("stats.stallSeconds", "out_of_range"));
        }
    }
    if let Some(first_frame) = stats.first_frame_ms {
        if first_frame > 3_600_000 {
            return Err(IpcError::invalid("stats.firstFrameMs", "out_of_range"));
        }
    }
    for (field, value) in [
        ("stats.presentedFrames", stats.presented_frames),
        ("stats.decodedFrames", stats.decoded_frames),
        ("stats.droppedFrames", stats.dropped_frames),
    ] {
        if value > MAX_FRAME_COUNT {
            return Err(IpcError::invalid(field, "out_of_range"));
        }
    }
    if stats.width > MAX_VIDEO_DIMENSION || stats.height > MAX_VIDEO_DIMENSION {
        return Err(IpcError::invalid("stats.width", "out_of_range"));
    }
    if stats.video_width > MAX_VIDEO_DIMENSION || stats.video_height > MAX_VIDEO_DIMENSION {
        return Err(IpcError::invalid("stats.videoWidth", "out_of_range"));
    }
    if !stats.audio_energy.is_finite() || !(0.0..=1.0).contains(&stats.audio_energy) {
        return Err(IpcError::invalid("stats.audioEnergy", "out_of_range"));
    }
    if stats.fallback_count > 1 {
        return Err(IpcError::invalid("stats.fallbackCount", "out_of_range"));
    }
    // C21: the replacement outcome is a closed vocabulary and the reason is a bounded code,
    // so the persisted replacement record can never carry renderer text.
    if stats.replacements > MAX_REPLACEMENTS || stats.replacement_seq > MAX_REPLACEMENTS {
        return Err(IpcError::invalid("stats.replacementSeq", "out_of_range"));
    }
    if let Some(result) = &stats.replacement_result {
        if !REPLACEMENT_RESULTS.contains(&result.as_str()) {
            return Err(IpcError::invalid(
                "stats.replacementResult",
                "unknown_variant",
            ));
        }
    }
    if let Some(reason) = &stats.replacement_reason {
        // The renderer emits snake_case codes (`no_frame`), so a leading underscore is not a
        // code either; all three sides of the contract agree on this alphabet (C21-R04).
        let valid = !reason.is_empty()
            && reason.len() <= 32
            && reason.starts_with(|character: char| character.is_ascii_lowercase())
            && reason
                .chars()
                .all(|character| character.is_ascii_lowercase() || character == '_');
        if !valid {
            return Err(IpcError::invalid(
                "stats.replacementReason",
                "invalid_characters",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn slot_layout(grid: GridSize) -> Layout {
        Layout {
            grid,
            slots: vec![None; grid.capacity()],
            fullscreen_slot: None,
        }
    }

    #[test]
    fn command_list_is_unique_and_snake_case() {
        let mut seen = std::collections::BTreeSet::new();
        for command in COMMANDS {
            assert!(seen.insert(*command), "duplicate command {command}");
            assert!(
                command
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch == '_'),
                "command {command} is not snake_case"
            );
        }
        // 25 frozen C07/C08 + 3 C16 account/login + 6 C09b recording/SD + 1 C17 read-only
        // diagnostics command (`player_diagnostics`, recorded inventory extension #35) + 1
        // camera-controls power command (#36) + 1 C24 read-only SD playback-status command.
        assert_eq!(
            COMMANDS.len(),
            37,
            "36 commands + the C24 read-only SD playback-status extension"
        );
        for command in [
            "account_qr_start",
            "account_qr_poll",
            "account_session_status",
            "player_diagnostics",
            "camera_power_set",
            "sd_playback_status",
        ] {
            assert!(COMMANDS.contains(&command), "{command} missing");
        }
    }

    #[test]
    fn account_login_wire_values_are_snake_case() {
        assert_eq!(
            serde_json::to_string(&QrLoginState::Pending).expect("json"),
            "\"pending\""
        );
        assert_eq!(
            serde_json::to_string(&QrLoginState::Confirmed).expect("json"),
            "\"confirmed\""
        );
        assert_eq!(
            serde_json::to_string(&QrFailureReason::SecretStore).expect("json"),
            "\"secret_store\""
        );
        assert_eq!(
            serde_json::to_string(&CloudFailure::AuthExpired).expect("json"),
            "\"auth_expired\""
        );
        let status = AccountSessionStatus {
            signed_in: false,
            account: None,
            region: None,
        };
        assert_eq!(
            serde_json::to_value(&status).expect("json"),
            json!({"signedIn": false, "account": null, "region": null})
        );
        let start = AccountQrStart {
            session_id: "abc123".to_string(),
            qr_png_url: "/api/qr/abc123.png".to_string(),
            expires_at_ms: 1_765_000_240_000,
        };
        assert_eq!(
            serde_json::to_value(&start).expect("json"),
            json!({
                "sessionId": "abc123",
                "qrPngUrl": "/api/qr/abc123.png",
                "expiresAtMs": 1_765_000_240_000u64
            })
        );
        // C16c: the failed poll carries a redacted, names-only detail (or null).
        let failed = AccountQrPoll {
            state: QrLoginState::Failed,
            failure: Some(QrFailureReason::Protocol),
            detail: Some(
                "missing=ssecurity body_keys=[code] location_query=[] cookies=[serviceToken]"
                    .to_string(),
            ),
            account: None,
        };
        let value = serde_json::to_value(&failed).expect("json");
        assert_eq!(value["state"], "failed");
        assert_eq!(value["failure"], "protocol");
        assert_eq!(
            value["detail"],
            "missing=ssecurity body_keys=[code] location_query=[] cookies=[serviceToken]"
        );
        let clean = AccountQrPoll {
            state: QrLoginState::Pending,
            failure: None,
            detail: None,
            account: None,
        };
        assert_eq!(
            serde_json::to_value(&clean).expect("json")["detail"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn player_stats_are_bounded() {
        let mut stats = PlayerStatsDto {
            tile: 0,
            phase: "ready".to_string(),
            error_code: None,
            reader_reopens: 1,
            stalled: false,
            stall_seconds: None,
            transport: None,
            first_frame_ms: Some(450),
            presented_frames: 300,
            decoded_frames: 305,
            dropped_frames: 2,
            width: 1920,
            height: 1080,
            video_width: 1920,
            video_height: 1080,
            audio_state: PlayerAudioState::Muted,
            audio_energy: 0.0,
            capability_expires_at_ms: None,
            fallback_count: 0,
            replacements: 1,
            replacement_seq: 2,
            replacement_result: Some("failed".to_string()),
            replacement_reason: Some("no_frame".to_string()),
        };
        assert!(validate_player_stats(&stats).is_ok());
        // C17: the closed field vocabulary is enforced at the IPC boundary, not only in the
        // renderer, so nothing arbitrary can reach the diagnostics record.
        stats.tile = 16;
        assert_eq!(
            validate_player_stats(&stats),
            Err(IpcError::invalid("stats.tile", "out_of_range"))
        );
        stats.tile = 3;
        stats.phase = "connecting".to_string();
        stats.stalled = true;
        stats.stall_seconds = Some(13);
        assert!(validate_player_stats(&stats).is_ok());
        stats.phase = "ready\ninjected".to_string();
        assert_eq!(
            validate_player_stats(&stats),
            Err(IpcError::invalid("stats.phase", "unknown_variant"))
        );
        stats.phase = "stalled".to_string();
        stats.error_code = Some("mse_fetch_503".to_string());
        assert!(validate_player_stats(&stats).is_ok());
        stats.error_code = Some("token=abcdefghijklmnopqrstuvwxyz".to_string());
        assert_eq!(
            validate_player_stats(&stats),
            Err(IpcError::invalid("stats.errorCode", "invalid_characters"))
        );
        stats.error_code = None;
        stats.stall_seconds = Some(90_000);
        assert_eq!(
            validate_player_stats(&stats),
            Err(IpcError::invalid("stats.stallSeconds", "out_of_range"))
        );
        stats.stall_seconds = Some(13);
        stats.reader_reopens = MAX_FRAME_COUNT + 1;
        assert!(validate_player_stats(&stats).is_err());
        stats.reader_reopens = 0;
        assert!(validate_player_stats(&stats).is_ok());
        stats.fallback_count = 2;
        assert_eq!(
            validate_player_stats(&stats),
            Err(IpcError::invalid("stats.fallbackCount", "out_of_range"))
        );
        stats.fallback_count = 0;
        stats.audio_energy = 1.5;
        assert!(validate_player_stats(&stats).is_err());
        stats.audio_energy = 0.0;
        stats.width = 20_000;
        assert!(validate_player_stats(&stats).is_err());
        stats.width = 1920;
        stats.first_frame_ms = Some(4_000_000);
        assert!(validate_player_stats(&stats).is_err());
        // C21: the replacement outcome is a closed vocabulary and its reason a bounded
        // snake_case code, so the persisted record cannot carry renderer text.
        stats.first_frame_ms = Some(450);
        stats.replacement_result = Some("swapped!".to_string());
        assert_eq!(
            validate_player_stats(&stats),
            Err(IpcError::invalid(
                "stats.replacementResult",
                "unknown_variant"
            ))
        );
        stats.replacement_result = Some("swapped".to_string());
        stats.replacement_reason = Some("No Frame".to_string());
        assert_eq!(
            validate_player_stats(&stats),
            Err(IpcError::invalid(
                "stats.replacementReason",
                "invalid_characters"
            ))
        );
        // C21-R04: a leading underscore is not a renderer code either (all three sides agree).
        stats.replacement_reason = Some("_no_frame".to_string());
        assert_eq!(
            validate_player_stats(&stats),
            Err(IpcError::invalid(
                "stats.replacementReason",
                "invalid_characters"
            ))
        );
        stats.replacement_reason = Some("start_timeout".to_string());
        assert!(validate_player_stats(&stats).is_ok());
        stats.replacement_seq = MAX_REPLACEMENTS + 1;
        assert_eq!(
            validate_player_stats(&stats),
            Err(IpcError::invalid("stats.replacementSeq", "out_of_range"))
        );
        stats.replacement_seq = 2;
        stats.replacement_result = None;
        stats.replacement_reason = None;
        assert!(validate_player_stats(&stats).is_ok());
    }

    #[test]
    fn grid_capacity_matches_carve_up() {
        assert_eq!(GridSize::One.capacity(), 1);
        assert_eq!(GridSize::Four.capacity(), 4);
        assert_eq!(GridSize::Nine.capacity(), 9);
        assert_eq!(GridSize::Sixteen.capacity(), 16);
    }

    #[test]
    fn layout_rejects_wrong_slot_count() {
        let mut layout = slot_layout(GridSize::Four);
        layout.slots.pop();
        assert_eq!(
            validate_layout(&layout),
            Err(IpcError::invalid("layout.slots", "capacity_mismatch"))
        );
    }

    #[test]
    fn layout_rejects_bad_fullscreen_slots() {
        let mut layout = slot_layout(GridSize::Four);
        layout.fullscreen_slot = Some(4);
        assert_eq!(
            validate_layout(&layout),
            Err(IpcError::invalid("layout.fullscreenSlot", "out_of_range"))
        );
        layout.fullscreen_slot = Some(1);
        assert_eq!(
            validate_layout(&layout),
            Err(IpcError::invalid("layout.fullscreenSlot", "empty_slot"))
        );
        layout.slots[1] = Some("demo-cam-01".into());
        assert!(validate_layout(&layout).is_ok());
    }

    #[test]
    fn layout_rejects_malformed_device_ids() {
        for bad in [
            String::new(),
            "has space".into(),
            "new\nline".into(),
            "x".repeat(MAX_ID_LEN + 1),
            "semi;colon".into(),
        ] {
            let mut layout = slot_layout(GridSize::One);
            layout.slots[0] = Some(bad);
            assert!(validate_layout(&layout).is_err());
        }
        let mut layout = slot_layout(GridSize::One);
        layout.slots[0] = Some("demo-cam_01.x:y".into());
        assert!(validate_layout(&layout).is_ok());
    }

    #[test]
    fn settings_zoom_is_bounded() {
        let mut settings = Settings::default();
        assert!(validate_settings_shape(&settings).is_ok());
        settings.zoom_percent = 79;
        assert_eq!(
            validate_settings_shape(&settings),
            Err(IpcError::invalid("settings.zoomPercent", "out_of_range"))
        );
        settings.zoom_percent = 141;
        assert!(validate_settings_shape(&settings).is_err());
        settings.zoom_percent = 140;
        assert!(validate_settings_shape(&settings).is_ok());
    }

    /// C25: the order is new, so both the default and an older `settings.json` (no
    /// `deviceOrder` key) must yield the empty list without losing the other settings.
    #[test]
    fn settings_default_and_legacy_files_have_an_empty_device_order() {
        assert!(Settings::default().device_order.is_empty());
        let legacy = json!({
            "locale": "en_us",
            "theme": "light",
            "defaultMuted": false,
            "rememberLayout": false,
            "autoLayout": false,
            "zoomPercent": 120,
            "snapshotDir": null,
            "recordingDir": null
        });
        let parsed: Settings = serde_json::from_value(legacy).expect("legacy settings load");
        assert!(parsed.device_order.is_empty());
        // The rest of the file is not thrown away by the missing key.
        assert_eq!(parsed.locale, Locale::EnUs);
        assert_eq!(parsed.theme, Theme::Light);
        assert_eq!(parsed.zoom_percent, 120);
        // The wire name is camelCase, and an empty order is an empty array (not omitted).
        let value = serde_json::to_value(Settings::default()).expect("serialize");
        assert_eq!(value["deviceOrder"], json!([]));
    }

    /// C25: closed shape — opaque ids only, no duplicates, bounded at 64 entries.
    #[test]
    fn settings_device_order_is_closed_and_bounded() {
        let with_order = |order: Vec<String>| Settings {
            device_order: order,
            ..Settings::default()
        };
        assert!(validate_settings_shape(&with_order(Vec::new())).is_ok());
        assert!(validate_settings_shape(&with_order(vec![
            "demo-cam-02".into(),
            "demo-cam-01".into()
        ]))
        .is_ok());
        assert_eq!(
            validate_settings_shape(&with_order(vec![
                "demo-cam-01".into(),
                "demo-cam-01".into()
            ])),
            Err(IpcError::invalid("settings.deviceOrder", "duplicate"))
        );
        for bad in ["", "has space", "new\nline", "摄像头", "semi;colon"] {
            assert_eq!(
                validate_settings_shape(&with_order(vec![bad.into()])),
                Err(IpcError::invalid("settings.deviceOrder", "invalid")),
                "{bad:?} must be refused"
            );
        }
        assert_eq!(
            validate_settings_shape(&with_order(vec!["x".repeat(MAX_ID_LEN + 1)])),
            Err(IpcError::invalid("settings.deviceOrder", "invalid"))
        );
        // Exactly the bound is accepted; one more is not.
        let at_bound: Vec<String> = (0..MAX_DEVICE_ORDER)
            .map(|index| format!("demo-cam-{index:02}"))
            .collect();
        assert!(validate_settings_shape(&with_order(at_bound)).is_ok());
        let too_many: Vec<String> = (0..=MAX_DEVICE_ORDER)
            .map(|index| format!("demo-cam-{index:02}"))
            .collect();
        assert_eq!(
            validate_settings_shape(&with_order(too_many)),
            Err(IpcError::invalid("settings.deviceOrder", "too_many"))
        );
    }

    #[test]
    fn settings_paths_must_be_absolute_and_plain() {
        // C17 gate: build each case from `..Default::default()` (the base commit's
        // field-reassignment form is a Clippy finding; same assertions, no behaviour change).
        let with_dir = |dir: &str| Settings {
            snapshot_dir: Some(dir.to_string()),
            ..Settings::default()
        };
        assert_eq!(
            validate_settings_shape(&with_dir("relative/dir")),
            Err(IpcError::invalid("settings.snapshotDir", "not_absolute"))
        );
        assert!(validate_settings_shape(&with_dir("C:\\snap\u{0000}shots")).is_err());
        assert!(validate_settings_shape(&with_dir("C:\\snapshots")).is_ok());
    }

    #[test]
    fn unknown_settings_fields_are_rejected() {
        let payload = json!({
            "settings": {
                "locale": "zh_cn",
                "theme": "dark",
                "defaultMuted": true,
                "rememberLayout": true,
                "autoLayout": true,
                "zoomPercent": 100,
                "snapshotDir": null,
                "recordingDir": null,
                "deviceOrder": [],
                "unexpected": 1
            }
        });
        let map = payload.as_object().unwrap();
        assert_eq!(
            required_typed::<Settings>(map, "settings"),
            Err(IpcError::invalid("settings", "unknown_field"))
        );
    }

    #[test]
    fn empty_argument_commands_reject_payloads() {
        assert!(expect_no_args(&json!({})).is_ok());
        assert!(expect_no_args(&json!(null)).is_ok());
        assert_eq!(
            expect_no_args(&json!({"refresh": true})),
            Err(IpcError::invalid("payload", "expected_empty"))
        );
        assert_eq!(
            expect_no_args(&json!([1])),
            Err(IpcError::invalid("payload", "expected_empty"))
        );
    }

    #[test]
    fn error_serializes_with_code_and_detail() {
        let error =
            IpcError::unavailable(Component::DeviceService, UnavailableReason::NotIntegrated);
        let value = serde_json::to_value(&error).expect("serialize");
        assert_eq!(
            value,
            json!({
                "code": "unavailable",
                "detail": {"component": "device_service", "reason": "not_integrated"}
            })
        );
    }

    #[test]
    fn engine_ready_requires_port() {
        let status = EngineStatus {
            state: EngineState::Ready,
            reason: None,
            port: None,
        };
        assert!(validate_engine_status(&status).is_err());
        let status = EngineStatus {
            state: EngineState::Ready,
            reason: None,
            port: Some(19840),
        };
        assert!(validate_engine_status(&status).is_ok());
    }

    #[test]
    fn capability_grant_debug_never_contains_the_token() {
        let grant = CapabilityGrant {
            stream_id: "demo-cam-01".to_string(),
            scope: CapabilityScope::Playback,
            token: "c1.secret-token-value.secret-mac".to_string(),
            expires_at_ms: 1_765_000_060_000,
        };
        let debug = format!("{grant:?}");
        assert!(!debug.contains("secret-token-value"), "{debug}");
        assert!(!debug.contains("c1."), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
        // The serialized grant is the one intended exposure (media header construction).
        let value = serde_json::to_value(&grant).expect("serialize");
        assert_eq!(value["token"], "c1.secret-token-value.secret-mac");
    }

    #[test]
    fn playback_transport_webrtc_wire_value_is_webrtc_not_web_rtc() {
        // Guards the C07 TS contract: serde's default snake_case for `WebRtc` would emit
        // `web_rtc`, which the renderer rejects as a schema violation.
        assert_eq!(
            serde_json::to_string(&PlaybackTransport::WebRtc).expect("serialize"),
            "\"webrtc\""
        );
        assert_eq!(
            serde_json::to_string(&PlaybackTransport::Mse).expect("serialize"),
            "\"mse\""
        );
    }

    #[test]
    fn sd_playback_status_wire_shape_is_camel_case_and_speed_is_closed() {
        // C24: the read-only status result has one closed wire shape. `positionOffsetMs` is the
        // bounded time since the engine's playback start (the accepted seek target, not the
        // recording file's start); absolute recording times never appear.
        let status = SdPlaybackStatusDto {
            stream_id: "demo-cam-01".to_string(),
            active: true,
            playback: true,
            seeking: false,
            speed: 4,
            position_offset_ms: Some(32_000),
        };
        assert_eq!(
            serde_json::to_value(&status).expect("serialize"),
            json!({
                "streamId": "demo-cam-01",
                "active": true,
                "playback": true,
                "seeking": false,
                "speed": 4,
                "positionOffsetMs": 32_000u64
            })
        );
        assert!(validate_sd_playback_status(&status).is_ok());

        // Unknown speed (0), and no position, are both valid shapes.
        let unknown = SdPlaybackStatusDto {
            speed: 0,
            position_offset_ms: None,
            ..status.clone()
        };
        assert!(validate_sd_playback_status(&unknown).is_ok());
        assert_eq!(
            serde_json::to_value(&unknown).expect("serialize")["positionOffsetMs"],
            Value::Null
        );

        // The speed vocabulary is closed to 0 (unknown) | 1 | 4 | 16.
        for speed in [2, 3, 8, 30, u8::MAX] {
            let invalid = SdPlaybackStatusDto { speed, ..status.clone() };
            assert_eq!(
                validate_sd_playback_status(&invalid),
                Err(IpcError::invalid("speed", "unsupported")),
                "speed {speed}"
            );
        }
        // The inclusive position bound matches the renderer (C24-R01): the maximum is a valid
        // value and only maximum + 1 is refused.
        let maximum = SdPlaybackStatusDto {
            position_offset_ms: Some(MAX_SD_POSITION_OFFSET_MS),
            ..status.clone()
        };
        assert!(validate_sd_playback_status(&maximum).is_ok());
        let implausible = SdPlaybackStatusDto {
            position_offset_ms: Some(MAX_SD_POSITION_OFFSET_MS + 1),
            ..status.clone()
        };
        assert_eq!(
            validate_sd_playback_status(&implausible),
            Err(IpcError::invalid("positionOffsetMs", "out_of_range"))
        );
        // A position is only meaningful while playback is confirmed (C24, lead's engine probe:
        // while seeking the engine's ts-start_time is 0 and may be populated without frames).
        for unconfirmed in [
            SdPlaybackStatusDto { seeking: true, ..status.clone() },
            SdPlaybackStatusDto { playback: false, ..status.clone() },
            SdPlaybackStatusDto { active: false, ..status.clone() },
        ] {
            assert_eq!(
                validate_sd_playback_status(&unconfirmed),
                Err(IpcError::invalid("positionOffsetMs", "unconfirmed"))
            );
        }
    }

    #[test]
    fn ids_are_bounded_and_ascii() {
        assert!(validate_id("id", "demo-cam-01").is_ok());
        assert!(validate_id("id", "摄像头").is_err());
        assert!(validate_id("id", "").is_err());
        assert!(validate_id("id", &"a".repeat(MAX_ID_LEN)).is_ok());
        assert!(validate_id("id", &"a".repeat(MAX_ID_LEN + 1)).is_err());
    }
}
