/**
 * Wire types for the desktop IPC layer.
 *
 * This file is the TypeScript half of the contract with
 * `apps/desktop/src-tauri/src/ipc/types.rs`. The Rust test
 * `apps/desktop/src-tauri/tests/ipc_contract.rs` writes/checks
 * `apps/web/tests/fixtures/ipc_contract.json`, and `tests/ipc-contract.spec.ts`
 * validates that fixture against the schemas in `validate.ts`, so the two sides
 * cannot drift without a failing test.
 *
 * Conventions: object fields camelCase, enum values snake_case, commands take exactly
 * one `payload` object.
 */

export type GridSize = "one" | "four" | "nine" | "sixteen";
export type CameraState = "loading" | "online" | "offline" | "error";
export type AuthState = "valid" | "expired" | "signed_out";
export type Region = "cn" | "de" | "i2" | "i3" | "ru" | "sg" | "tw" | "us";
export type DataSource = "mock" | "live";
export type Theme = "dark" | "light";
export type Locale = "zh_cn" | "en_us";
export type EngineState = "stopped" | "starting" | "ready" | "error" | "unavailable";
export type EngineReason = "not_started" | "supervisor_not_integrated" | "unreachable" | "crashed";
export type OriginAllocation = "ephemeral" | "fixed_env";
export type PickKind = "snapshot" | "recording";

export interface Capabilities {
  ptz: boolean;
  dualLens: boolean;
  sdPlayback: boolean;
  audio: boolean;
  talk: boolean;
  h265: boolean;
  snapshot: boolean;
  recording: boolean;
}

export interface Device {
  id: string;
  /** Current account's opaque physical control target. Omitted for read-only slots. */
  controlId?: string;
  name: string;
  model: string;
  state: CameraState;
  capabilities: Capabilities;
  lensCount: number;
  shared: boolean;
}

export interface Account {
  accountId: string;
  displayName: string;
  region: Region;
  sharedDeviceCount: number;
  authState: AuthState;
}

export interface DeviceList {
  devices: Device[];
  account: Account;
  fetchedAtMs: number;
  source: DataSource;
}

export interface Layout {
  grid: GridSize;
  slots: (string | null)[];
  fullscreenSlot: number | null;
}

/**
 * C25: the shell's bound for the remembered camera order (`MAX_DEVICE_ORDER` in Rust).
 * A longer effective order is shown for the session but is never sent to `settings_set`.
 */
export const MAX_DEVICE_ORDER = 64;

export interface Settings {
  locale: Locale;
  theme: Theme;
  defaultMuted: boolean;
  rememberLayout: boolean;
  autoLayout: boolean;
  zoomPercent: number;
  snapshotDir: string | null;
  recordingDir: string | null;
  /**
   * C25: the camera order the user sees, by device id. The renderer remembers the first
   * order it received and lets the user reorder it; the cloud's per-launch order is never
   * authoritative once this list exists. Ids are opaque and unique, at most 64 entries.
   */
  deviceOrder: string[];
}

export interface EngineStatus {
  state: EngineState;
  reason: EngineReason | null;
  port: number | null;
}

export interface AppOrigin {
  origin: string;
  scheme: string;
  host: string;
  port: number;
  allocation: OriginAllocation;
}

export interface PickedDir {
  path: string;
  kind: PickKind;
}

export interface WindowState {
  fullscreen: boolean;
}

/** Shutdown acknowledgement (engine/player resources released; process exits on close). */
export interface ShutdownState {
  accepted: boolean;
}

export type CapabilityScope = "playback" | "audio";

/**
 * One-stream capability for the player module (C08). The token is short-lived, minimally
 * scoped, and must never be put in a URL, log, toast or persisted store.
 */
export interface CapabilityGrant {
  streamId: string;
  scope: CapabilityScope;
  token: string;
  expiresAtMs: number;
}

export type PlaybackTransport = "mse" | "webrtc";
export type PlayerAudioState = "muted" | "playing" | "unavailable";

/**
 * Bounded playback statistics sample reported to the local core (C14 input).
 *
 * C17 adds the tile/phase/stall fields: the sample is now attributable to a tile, says which
 * renderer phase it was taken in, whether the controller detected a stalled picture and for
 * how many seconds frames have not advanced, and how many reader reopens the session did.
 * The shell persists those transitions to `player-diagnostics.log` and exposes the latest
 * sample per tile through `player_diagnostics`.
 */
export interface PlayerStats {
  /** Grid tile this sample belongs to (C17). */
  tile: number;
  /** Renderer phase at sample time (closed vocabulary, C17). */
  phase:
    | "idle"
    | "connecting"
    | "ready"
    | "reconnecting"
    | "stalled"
    | "error"
    | "stopped"
    | "unsupported";
  /** Last typed player error/reason code (C17). */
  errorCode: string | null;
  /** HTTP reader reopens inside one MSE session (C17). */
  readerReopens: number;
  /** The controller currently reports a stalled picture (C17). */
  stalled: boolean;
  /** Seconds since the last presented frame while stalled (C17). */
  stallSeconds: number | null;
  transport: PlaybackTransport | null;
  firstFrameMs: number | null;
  presentedFrames: number;
  decodedFrames: number;
  droppedFrames: number;
  width: number;
  height: number;
  /**
   * Natural width of the renderer's `<video>` element (`videoWidth`), 0 before the first
   * decoded frame (C20, additive).
   *
   * The core logs a `video_size` event when it changes: an in-place SD seek hands different
   * content to the already-connected decoder, so the natural size is the diagnostic that
   * shows whether the picture was repainted at the recording's resolution.
   */
  videoWidth: number;
  /** Natural height of the renderer's `<video>` element (`videoHeight`), 0 when unknown. */
  videoHeight: number;
  audioState: PlayerAudioState;
  audioEnergy: number;
  capabilityExpiresAtMs: number | null;
  fallbackCount: number;
  /**
   * Make-before-break media-session replacements this tile completed (C21, additive): an
   * accepted SD seek and an acknowledged return to live each restart the decoder.
   */
  replacements: number;
  /**
   * Increments once per replacement attempt, swapped or not (C21, additive).
   *
   * The core records the attempt's outcome when this counter advances, so a seek whose
   * picture never swapped leaves a record although the tile's phase did not change.
   */
  replacementSeq: number;
  /** Outcome of the most recent replacement attempt, `null` before the first (C21). */
  replacementResult: "swapped" | "failed" | "refused" | "skipped" | null;
  /** Closed snake_case reason the most recent attempt did not swap (C21). */
  replacementReason: string | null;
}

export interface StatsAccepted {
  accepted: boolean;
}

/**
 * C17: read side of the player telemetry.
 *
 * The latest accepted statistics sample per tile plus the redacted tail of the
 * player/engine diagnostics log. Carries no token, URL, device id or account id by
 * construction (the log holds names, numbers and a hashed stream id).
 */
export interface PlayerDiagnostics {
  /** Diagnostics file name (never a full path). */
  logFile: string;
  /** Redacted, bounded tail lines (oldest first, at most 200). */
  lines: string[];
  /** Latest sample per tile, ordered by tile index. */
  stats: PlayerStats[];
}

// -------------------------------------------------- C08 player lifecycle extension

/**
 * The codec the core measured for one stream (C16g).
 *
 * MSE requires `addSourceBuffer(mime)` **before** any media byte arrives, so the codec cannot
 * be discovered by trial: the core asks the engine once (`GET /api/stream.mp4`, aborted after
 * the response head) and reports what its `Content-Type` announced.
 */
export interface StreamCodec {
  /** Closed vocabulary: `h264` | `h265` | `unknown`. */
  family: "h264" | "h265" | "unknown";
  /** The exact `codecs="…"` parameter the engine announced (null when unmeasured). */
  codecString: string | null;
  /** The `MediaSource` MIME the renderer must open for this stream. */
  mseMime: string;
  /**
   * Whether the probe ran and answered.
   *
   * `false` means "not measured" (the engine was not reachable yet) and `mseMime` is then the
   * historical H.264 default — the renderer must not treat a default as a measurement.
   */
  probed: boolean;
}

/** Result of `stream_open`: the core registered the tile session. */
export interface StreamOpened {
  streamId: string;
  tile: number;
  transport: PlaybackTransport;
  accepted: boolean;
  /** C16g (additive): the measured codec for this stream. */
  codec: StreamCodec;
}

/** Result of `stream_close`. */
export interface StreamClosed {
  tile: number;
  accepted: boolean;
}

/** Result of `stream_reconnect`: the core's bounded backoff plan. */
export interface StreamReconnect {
  tile: number;
  attempt: number;
  delayMs: number;
  terminal: boolean;
  accepted: boolean;
}

/** Result of `snapshot_take` (file written inside the picked snapshot directory). */
export interface SnapshotTaken {
  streamId: string;
  path: string;
  bytes: number;
  takenAtMs: number;
}

// --------------------------------------------- C09b recording / SD playback extension

/** Why a recording stopped (stable wire vocabulary, mirrors the sidecar). */
export type RecordingStopReason =
  | "clean_stop"
  | "tile_closed"
  | "app_exit"
  | "engine_crash"
  | "size_limit"
  | "duration_limit"
  | "disk_full"
  | "write_error"
  | "interrupted"
  | "shutdown";

/** Result of `recording_start` (also declares the enforced consumer budget). */
export interface RecordingStarted {
  streamId: string;
  tile: number;
  startedAtMs: number;
  maxConcurrent: number;
}

/** One active recording in `recording_status`. */
export interface RecordingActive {
  streamId: string;
  tile: number;
  startedAtMs: number;
  bytes: number;
}

/** One finalized recording (result of `recording_stop` and `recording_status.last`). */
export interface RecordingResult {
  streamId: string;
  tile: number;
  path: string;
  bytes: number;
  durationMs: number;
  complete: boolean;
  reason: RecordingStopReason;
}

/** `recording_status` response: the declared budget plus the live ledger. */
export interface RecordingStatus {
  maxConcurrent: number;
  active: RecordingActive[];
  last: RecordingResult | null;
}

/** One recorded run on the device SD card (merged contiguous segments). */
export interface SdSegment {
  startMs: number;
  endMs: number;
  durationMs: number;
  kind: number;
}

/** `sd_timeline` response. */
export interface SdTimeline {
  streamId: string;
  segments: SdSegment[];
  days: string[];
}

/** `sd_seek` response: the engine acknowledged a recorded position/speed. */
export interface SdPlayback {
  streamId: string;
  timestampMs: number;
  speed: number;
  fileStartMs: number;
  offsetMs: number;
  accepted: boolean;
}

/** `sd_live` response: playback returned to live. */
export interface SdLive {
  streamId: string;
  accepted: boolean;
}

/**
 * `sd_playback_status` response (C24): what the engine's playback producer is really doing.
 *
 * Read-only counterpart of `sd_seek`/`sd_live`. `positionOffsetMs` is the bounded time since
 * the engine's playback start (the accepted seek target, `fileStartMs + offsetMs` — not the
 * recording file's start), and is null unless `active && playback && !seeking`: while still
 * seeking the engine may carry a timestamp without having received a recording frame. `speed`
 * is the closed vocabulary `0` (unknown) | `1` | `4` | `16`. Absolute recording times are never
 * part of this shape.
 */
export interface SdPlaybackStatus {
  streamId: string;
  active: boolean;
  playback: boolean;
  seeking: boolean;
  speed: number;
  positionOffsetMs: number | null;
}

/** Physical power acknowledgement, independent of the device's online state. */
export interface CameraPowerSet {
  accepted: boolean;
}

/**
 * Typed camera-control failure class (#36). No upstream payload is carried: the renderer
 * localizes the class and never shows raw engine/cloud response text.
 */
export type CameraControlFailure =
  | "busy"
  | "rejected"
  | "unconfirmed"
  | "refresh_required";

/** Result of `ptz_move`. */
export interface PtzMoved {
  streamId: string;
  accepted: boolean;
}

/** Result of `dual_lens_switch`. */
export interface DualLensSwitched {
  streamId: string;
  activeStreamId: string;
  lens: number;
  accepted: boolean;
}

export type EventKind = "engine-status" | "player-directive" | "session-revoked";

/** `engine-status` payload (nested under `payload`, never flattened). */
export interface EngineStatusEventPayload {
  state: "starting" | "ready" | "restarting" | "failed";
  reason?: string;
  engineVersion?: string;
}

/** `player-directive` payload. */
export interface PlayerDirectiveEventPayload {
  tile: number;
  op: "close" | "set_muted" | "refresh_capability";
  muted?: boolean;
  reason?: string;
}

/** `session-revoked` payload. */
export interface SessionRevokedEventPayload {
  reason: "logout" | "account_switched";
}

/**
 * One core→renderer event: the frozen ADR-0004 §5.1 shape `{seq, kind, payload}`. The
 * payload is **nested**; a flattened field is a contract break and fails validation.
 */
export type PollEvent =
  | { seq: number; kind: "engine-status"; payload: EngineStatusEventPayload }
  | { seq: number; kind: "player-directive"; payload: PlayerDirectiveEventPayload }
  | { seq: number; kind: "session-revoked"; payload: SessionRevokedEventPayload };

/** `events_poll` response (the only core→renderer directive channel). */
export interface EventsPoll {
  events: PollEvent[];
  nextSeq: number;
  resyncRequired: boolean;
  oldestSeq: number | null;
}

export interface UpstreamPins {
  repository: string;
  tag: string;
  commit: string;
  recordedAt: string;
}

export interface EnginePins {
  repository: string;
  baseCommit: string;
  baseCommitFile: string;
  baseCommitMatchesLock: boolean;
  patchPath: string;
  patchSha256: string;
  patchLockSha256: string;
  patchHashMatchesLock: boolean;
  license: string;
}

export interface FeatureSummary {
  total: number;
  implemented: number;
  absent: number;
  deferred: number;
  required: number;
  notApplicable: number;
  gridSixteenForkOnly: boolean;
}

export interface PlayerPolicy {
  primary: string;
  fallback: string;
  audio: string;
  nativeBackend: boolean;
  adr: string;
  integratedBy: string;
}

export interface AboutInfo {
  appName: string;
  appVersion: string;
  appChannel: string;
  upstream: UpstreamPins;
  engine: EnginePins;
  features: FeatureSummary;
  player: PlayerPolicy;
  dataSource: DataSource;
}

export type IpcErrorCode =
  | "invalid_argument"
  | "not_picked"
  | "cancelled"
  | "unavailable"
  | "persistence"
  | "cloud"
  | "camera"
  | "internal";

export type ComponentName = "device_service" | "engine_supervisor" | "file_picker" | "ui_server";

/** C16: typed cloud failure classes (never server text). */
export type CloudFailure =
  | "network"
  | "timeout"
  | "auth_expired"
  | "rejected"
  | "rate_limited"
  | "upstream"
  | "protocol"
  | "secret_store"
  | "not_configured"
  | "auth_required";

/** C16: observable QR login state. */
export type QrLoginState = "pending" | "scanned" | "confirmed" | "expired" | "failed";

/** C16: typed reason for a failed QR login. */
export type QrFailureReason =
  | "network"
  | "timeout"
  | "rejected"
  | "rate_limited"
  | "upstream"
  | "protocol"
  | "secret_store"
  | "not_configured";

/** C16: `account_qr_start` response. `qrPngUrl` is same-origin (`img-src 'self'`). */
export interface AccountQrStart {
  sessionId: string;
  qrPngUrl: string;
  expiresAtMs: number;
}

/** C16c: `account_qr_poll` response. */
export interface AccountQrPoll {
  state: QrLoginState;
  failure: QrFailureReason | null;
  /**
   * C16c: redacted, names-only confirm-payload detail when `state === "failed"`.
   * Allowlisted field/parameter/cookie names only — no token, cookie value or user id.
   */
  detail: string | null;
  account: Account | null;
}

/** C16: `account_session_status` response. */
export interface AccountSessionStatus {
  signedIn: boolean;
  account: Account | null;
  region: Region | null;
}
export type UnavailableReason = "not_integrated" | "unreachable" | "auth_required";
export type PersistOperation = "load_settings" | "save_settings" | "load_layout" | "save_layout";

export type IpcErrorPayload =
  | { code: "invalid_argument"; detail: { field: string; reason: string } }
  | { code: "not_picked"; detail: { kind: PickKind } }
  | { code: "cancelled"; detail: { kind: PickKind } }
  | {
      code: "unavailable";
      detail: { component: ComponentName; reason: UnavailableReason };
    }
  | { code: "persistence"; detail: { operation: PersistOperation } }
  | { code: "camera"; detail: { reason: CameraControlFailure } }
  | {
      code: "cloud";
      detail: {
        reason: CloudFailure;
        /**
         * C16d: the fine-grained cloud class.
         *
         * `reason` is coarse — a business refusal, a rejected stored token, a 403 and a
         * plain 4xx all arrive as `rejected`. This keeps them distinguishable so the UI can
         * offer the action that helps. Closed vocabulary (`crates/micloud` `ErrorClass`).
         */
        cloudClass?: string;
        /**
         * C16d: the Xiaomi business code for a business rejection.
         *
         * Absent for transport/timeout/status failures, which have no business code. The
         * value is what makes the failure actionable: without it every refusal looked like
         * the same generic `rejected`.
         */
        cloudCode?: number;
        /** C16d: bounded, sanitized server message for that rejection (absent if none). */
        message?: string;
        /**
         * C16e: names/codes-only summary of the bounded authentication recovery.
         *
         * `70016` with an empty message cannot say whether the client already refreshed the
         * token, which source that token came from, or whether replaying the request changed
         * anything. When the single-shot recovery ran, those answers arrive here so the UI can
         * tell "a fresh token was refused too" (report it) from "we never refreshed" (retry).
         *
         * Shape: `class=… code=… refresh=… refresh_class=… token_source=… replay=…`.
         * Never a token, `ssecurity`, cookie or account id.
         */
        authRecovery?: string;
      };
    }
  | { code: "internal"; detail: { reason: string } };

/**
 * Command table: name, argument payload and result type. Keeping arguments and results
 * in one map lets the client be typed end to end without per-call generics.
 */
export interface IpcCommands {
  app_origin: { args: Record<string, never>; result: AppOrigin };
  about_info: { args: Record<string, never>; result: AboutInfo };
  device_list: { args: { refresh?: boolean }; result: DeviceList };
  device_reconnect: { args: { deviceId: string }; result: Device };
  account_switch: { args: { accountId: string }; result: Account };
  account_logout: { args: Record<string, never>; result: Account };
  // C16 account/login extension (same control API, same envelope).
  account_qr_start: { args: Record<string, never>; result: AccountQrStart };
  account_qr_poll: { args: { sessionId: string }; result: AccountQrPoll };
  account_session_status: { args: Record<string, never>; result: AccountSessionStatus };
  engine_status: { args: Record<string, never>; result: EngineStatus };
  layout_get: { args: Record<string, never>; result: Layout };
  layout_set: { args: { layout: Layout }; result: Layout };
  settings_get: { args: Record<string, never>; result: Settings };
  settings_set: { args: { settings: Settings }; result: Settings };
  snapshot_dir_pick: { args: { kind: PickKind }; result: PickedDir };
  window_set_fullscreen: { args: { enabled: boolean }; result: WindowState };
  shutdown: { args: Record<string, never>; result: ShutdownState };
  issue_capability: {
    args: { streamId: string; scope: CapabilityScope };
    result: CapabilityGrant;
  };
  report_player_stats: { args: { stats: PlayerStats }; result: StatsAccepted };
  // C17 recorded inventory extension reading the telemetry back (same control API/envelope).
  player_diagnostics: { args: Record<string, never>; result: PlayerDiagnostics };
  // C08 recorded inventory extension (same control API, same envelope).
  engine_start: { args: Record<string, never>; result: EngineStatus };
  engine_stop: { args: Record<string, never>; result: EngineStatus };
  stream_open: {
    args: { streamId: string; tile: number; transport?: PlaybackTransport; muted?: boolean };
    result: StreamOpened;
  };
  stream_close: { args: { tile: number }; result: StreamClosed };
  stream_reconnect: { args: { tile: number }; result: StreamReconnect };
  snapshot_take: { args: { streamId: string }; result: SnapshotTaken };
  // C09b recording / SD playback extension (same control API, same envelope).
  recording_start: { args: { streamId: string; tile: number }; result: RecordingStarted };
  recording_stop: { args: { streamId: string }; result: RecordingResult };
  recording_status: { args: Record<string, never>; result: RecordingStatus };
  sd_timeline: { args: { streamId: string }; result: SdTimeline };
  sd_seek: { args: { streamId: string; timestampMs: number; speed: number }; result: SdPlayback };
  sd_live: { args: { streamId: string }; result: SdLive };
  // C24 recorded inventory extension: read-only playback state for the drawer. It is the
  // evidence behind "the camera never started playback" vs "the picture swap failed".
  sd_playback_status: { args: { streamId: string }; result: SdPlaybackStatus };
  ptz_move: { args: { streamId: string; pan: number; tilt: number; zoom: number }; result: PtzMoved };
  // Camera controls #36: physical power on the same control API (`ptz_move` keeps its
  // legacy wire shape). The `deviceId` is the opaque control id, never a Xiaomi DID.
  camera_power_set: { args: { deviceId: string; on: boolean }; result: CameraPowerSet };
  dual_lens_switch: { args: { streamId: string; lens: number }; result: DualLensSwitched };
  events_poll: { args: { afterSeq: number }; result: EventsPoll };
}

export type CommandName = keyof IpcCommands;
export type CommandArgs<K extends CommandName> = IpcCommands[K]["args"];
export type CommandResult<K extends CommandName> = IpcCommands[K]["result"];

/** All command names, in the same order as the Rust `COMMANDS` list. */
export const COMMAND_NAMES: readonly CommandName[] = [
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
  // Camera-controls inventory extension (#36). Same order as the Rust `COMMANDS` list.
  "camera_power_set",
] as const;

export const GRID_CAPACITY: Record<GridSize, number> = {
  one: 1,
  four: 4,
  nine: 9,
  sixteen: 16,
};

export const GRID_ORDER: readonly GridSize[] = ["one", "four", "nine", "sixteen"] as const;

export const GRID_LABEL: Record<GridSize, string> = {
  one: "1",
  four: "4",
  nine: "9",
  sixteen: "16",
};
