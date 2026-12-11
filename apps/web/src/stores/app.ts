/**
 * Reactive application store.
 *
 * Framework-light (Vue `reactive`/`computed`, no Pinia) so it can be created per test and
 * injected. All IPC calls go through the typed `IpcClient`; every failure becomes a typed
 * `IpcFailure` and is surfaced as a localized toast/banner instead of an unhandled
 * rejection. Timers are explicit and cleared by `dispose()`.
 *
 * State model:
 *  * `devices`/`account` — last device list from the core (C06 seam);
 *  * `layout`/`tiles` — grid slots plus one tile state per slot. Tile lifecycle here is
 *    UI state only: C07 has no player, so `ready` means "player interface ready", never
 *    "live video";
 *  * `engine` — typed engine status from the supervisor seam;
 *  * `settings` — persisted shell settings (locale/theme/mute/layout/zoom/dirs);
 *  * `toasts`/banners — transient feedback.
 */

import { computed, reactive, type ComputedRef } from "vue";

import { IpcFailure, isTauriShell, type IpcClient } from "../ipc/client";
import {
  GRID_CAPACITY,
  MAX_DEVICE_ORDER,
  type AboutInfo,
  type AccountQrPoll,
  type AccountQrStart,
  type AppOrigin,
  type CommandArgs,
  type CommandName,
  type CommandResult,
  type Device,
  type DeviceList,
  type EngineStatus,
  type EventsPoll,
  type GridSize,
  type Layout,
  type PickedDir,
  type PickKind,
  type PlaybackTransport,
  type PollEvent,
  type QrFailureReason,
  type RecordingStatus,
  type SdSegment,
  type Settings,
} from "../ipc/types";
import { deferred16GridEnabled } from "../config/features";
import { translate, type MessageKey } from "../i18n/locales";
import {
  TileController,
  type SessionReplacementOutcome,
  type TilePlaybackPatch,
} from "../player/controller";

export type View = "live" | "settings" | "about";

export type TilePhase =
  | "idle"
  | "connecting"
  | "ready"
  | "reconnecting"
  /** C17: frames stopped advancing while the session claimed ready (frozen picture). */
  | "stalled"
  | "error"
  | "stopped"
  | "unsupported";

export type TileFailure = "device_offline" | "device_error" | null;

export interface TileState {
  slot: number;
  deviceId: string | null;
  phase: TilePhase;
  attempt: number;
  failure: TileFailure;
  muted: boolean;
  /** Transport actually serving this tile (C08; null until opened). */
  transport: PlaybackTransport | null;
  /** True once frames are being presented by the real player. */
  playing: boolean;
  /** Frames presented by `requestVideoFrameCallback` / WebRTC stats. */
  frames: number;
  /** First-frame latency, milliseconds. */
  firstFrameMs: number | null;
  /** Audio consumer state (muted by default). */
  audioState: "muted" | "playing" | "unavailable";
  /** Last typed player error code (fixed vocabulary, never a raw message). */
  errorCode: string | null;
  /** Transport fallbacks used by this tile (max 1). */
  fallbackCount: number;
  /** Engine stream the tile currently opens (lens-suffixed after a dual-lens switch). */
  activeStreamId: string | null;
  /** Selected dual-lens index (0 = main). */
  lens: number;
  /** C09b: this tile owns an active local recording (recording indicator). */
  recording: boolean;
  /** C09b: bytes written by the active recording (progress display). */
  recordingBytes: number;
  /**
   * C16g: the codec the core measured for this stream (h264 / h265 / unknown).
   *
   * Null until `stream_open` answers. It is what MIME negotiation used, so a terminal message
   * can name the real codec instead of guessing from the device model.
   */
  codec: string | null;
  /**
   * C17: seconds since the last presented frame while the picture is stalled.
   *
   * 0 while the tile is healthy. The stalled branch shows it so the owner can tell a slow
   * stream from a frozen one; reconnect re-opens the session.
   */
  stallSeconds: number;
}

export type ToastKind = "info" | "success" | "warning" | "error";

export interface ToastState {
  id: number;
  kind: ToastKind;
  message: string;
}

export interface BannerState {
  id: string;
  kind: "error" | "warning" | "info";
  title: string;
  message: string;
  action?: { label: string; action: "retry_engine" | "relogin" | "retry_devices" | "refresh_engine" };
  dismissible: boolean;
}

/** C16: QR login panel state. */
export interface LoginState {
  phase: "idle" | "starting" | "waiting" | "confirmed" | "error";
  sessionId: string | null;
  /** Same-origin relative URL (`/api/qr/<id>.png`); the CSP allows only `'self'`. */
  qrUrl: string | null;
  expiresAtMs: number | null;
  failure: QrFailureReason | null;
  /**
   * C16c: redacted, names-only confirm-payload detail shown under the failure text.
   * Allowlisted field names only (no token/user-id value); `null` when not applicable.
   */
  detail: string | null;
  errorCode: string | null;
}

/**
 * C16d: structured device-list failure.
 *
 * The owner saw `cloud/rejected` with no explanation. The backend now sends the Xiaomi
 * business code and a bounded message; keeping them structured (instead of only a formatted
 * string) lets the home view offer the right action (retry vs. sign in again) and lets the
 * user report the exact number.
 */
export interface DeviceFailure {
  /** IPC error code (`cloud`, `unavailable`, …). */
  code: string;
  /** Typed cloud failure class when `code === "cloud"`. */
  reason: string | null;
  /**
   * Fine-grained cloud class (C16d).
   *
   * `reason` is coarse: a business refusal, a rejected stored token, a 403 and a plain 4xx
   * all arrive as `rejected`. This value keeps them apart so the UI can offer the action
   * that actually helps ("sign in again" vs. "check the region" vs. "report the code").
   */
  cloudClass: string | null;
  /** Xiaomi business code for a business rejection (C16d), when the cloud sent one. */
  cloudCode: number | null;
  /** Bounded, sanitized server message for that rejection. */
  message: string | null;
}

/** C09b: one active recording joined to its grid tile. */
export interface RecordingUiState {
  streamId: string;
  tile: number;
  startedAtMs: number;
  bytes: number;
}

/** C09b: SD timeline drawer state. */
export interface SdUiState {
  open: boolean;
  slot: number | null;
  streamId: string | null;
  phase: "closed" | "loading" | "ready" | "error";
  segments: SdSegment[];
  days: string[];
  positionMs: number | null;
  needsLive: boolean;
  seeking: boolean;
  closing: boolean;
  /** C20: the accepted seek's replacement picture is being attached (still "seeking"). */
  replacing: boolean;
  /**
   * C20-F3: `sd_live` was acknowledged — the engine stream is live even if the picture swap
   * that follows has not succeeded yet. The status line and playhead must reflect live from
   * this moment on; a retry then re-runs only the swap, never another `sd_live`.
   */
  liveReturned: boolean;
  error: MessageKey | null;
}

function emptySd(): SdUiState {
  return {
    open: false,
    slot: null,
    streamId: null,
    phase: "closed",
    segments: [],
    days: [],
    positionMs: null,
    needsLive: false,
    seeking: false,
    closing: false,
    replacing: false,
    liveReturned: false,
    error: null,
  };
}

/**
 * The drawer copy for a typed SD failure, or null when the generic copy is the honest one.
 *
 * C25 adds the engine's two definite two-step-seek failures: `playback_start_timeout` (the
 * camera never started playback, not even at the recording's start) and
 * `playback_position_timeout` (playback started, but the chosen position never delivered a
 * frame). Both are engine-decided after it closed the camera client and restored the pre-seek
 * live flags, so they get their own message; every other reason keeps the C24 wording.
 */
export function sdFailure(error: IpcFailure): MessageKey | null {
  const reason = error.detail.reason;
  if (reason === "playback_start_timeout") return "sd.playbackStartTimeout";
  if (reason === "playback_position_timeout") return "sd.playbackPositionTimeout";
  if (reason === "auth_required" || reason === "auth_expired" || reason === "forbidden") return "sd.auth";
  if (reason === "sd_unavailable" || reason === "unknown_stream" || reason === "not_integrated") return "sd.unavailable";
  if (reason === "sd_timeout" || reason === "timeout") return "sd.timeout";
  if (reason === "no_active_stream") return "sd.noActive";
  if (reason === "device_unreachable") return "sd.deviceUnavailable";
  if (reason === "unreachable") return "sd.engineUnavailable";
  return null;
}

/** One discrete PTZ direction the camera-controls panel can request (#36). */
export type CameraDirection = "up" | "down" | "left" | "right" | "stop";

/**
 * Camera-controls panel state (#36).
 *
 * `slot` is the one tile whose panel is open (the toolbar has a single camera-controls
 * trigger per tile). `error` is the localized failure of the last control on that panel;
 * a power acknowledgement is never turned into a "camera is on/off" state.
 */
export interface CameraControlsUiState {
  slot: number | null;
  busy: boolean;
  error: string | null;
}

export interface AppStoreState {
  bootPhase: "loading" | "ready";
  view: View;
  immersive: boolean;
  shortcutsVisible: boolean;
  devices: Device[];
  devicePhase: "loading" | "ready" | "error";
  deviceError: string | null;
  /** C16d: structured form of `deviceError` (code + cloud code + message). */
  deviceFailure: DeviceFailure | null;
  /**
   * C16d R1: the refresh-failure banner was dismissed by the user.
   *
   * Only the banner is dismissible (the wall stays up); a *later* failure after a successful
   * refresh re-arms it, so a new problem is never silently hidden.
   */
  deviceBannerDismissed: boolean;
  account: DeviceList["account"] | null;
  layout: Layout;
  tiles: TileState[];
  settings: Settings;
  engine: EngineStatus;
  engineBannerDismissed: boolean;
  about: AboutInfo | null;
  origin: AppOrigin | null;
  appFullscreen: boolean;
  tileFullscreenSlot: number | null;
  toasts: ToastState[];
  transport: string;
  tauriShell: boolean;
  /** Real playback is available (desktop shell + a real engine origin, not the mock). */
  playbackEnabled: boolean;
  /** C16: QR login state (idle unless the user must sign in). */
  login: LoginState;
  /** C09b: active local recordings (bounded to the core's declared budget). */
  recordings: RecordingUiState[];
  /** C09b: SD timeline drawer. */
  sd: SdUiState;
  /** Camera controls (#36): one panel per wall, in-progress/error feedback. */
  cameraControls: CameraControlsUiState;
  /**
   * Monotonic counter bumped whenever the store wants every tile to (re)attach its player.
   * `CameraTile` watches it, so a recovery path can explicitly re-run the open sequence even
   * if no other reactive dependency changed (C08b-R01: deterministic post-reload recovery).
   */
  playbackEpoch: number;
}

export const DEFAULT_SETTINGS: Settings = {
  locale: "zh_cn",
  theme: "dark",
  defaultMuted: true,
  rememberLayout: true,
  autoLayout: true,
  zoomPercent: 100,
  snapshotDir: null,
  recordingDir: null,
  // C25: no remembered order yet; the first successful `device_list` is adopted as-is.
  deviceOrder: [],
};

export const DEFAULT_ENGINE: EngineStatus = {
  state: "unavailable",
  reason: "supervisor_not_integrated",
  port: null,
};

/** Synthetic mock-engine port; it is never dialed for media (see `playbackAvailable`). */
const MOCK_ENGINE_PORT = 39201;

const DEFAULT_LAYOUT: Layout = { grid: "four", slots: [null, null, null, null], fullscreenSlot: null };

export interface StoreOptions {
  ipc: IpcClient;
  /** Delay for the simulated per-tile connect transition (ms). */
  tileDelayMs?: number;
  /** Engine status poll interval (ms); 0 disables polling (tests). */
  enginePollMs?: number;
  /** Toast auto-dismiss delay (ms); 0 disables auto-dismiss (tests). */
  toastMs?: number;
  /** Recording ledger poll interval (ms); 0 disables polling (tests). */
  recordingPollMs?: number;
}

export function gridForCount(count: number, allowDeferred16 = deferred16GridEnabled()): GridSize {
  if (count <= 1) return "one";
  if (count <= 4) return "four";
  if (count <= 9) return "nine";
  // 16-up is deferred (ADR-0004 §3.6): a default build must never auto-select it.
  return allowDeferred16 ? "sixteen" : "nine";
}

/** Grid sizes exposed by this build: 1/4/9 by default, 16 only behind the flag. */
export function gridOrder(): GridSize[] {
  const base: GridSize[] = ["one", "four", "nine"];
  return deferred16GridEnabled() ? [...base, "sixteen"] : base;
}

function emptyTile(slot: number, muted: boolean): TileState {
  return {
    slot,
    deviceId: null,
    phase: "idle",
    attempt: 0,
    failure: null,
    muted,
    transport: null,
    playing: false,
    frames: 0,
    firstFrameMs: null,
    audioState: "muted",
    errorCode: null,
    fallbackCount: 0,
    activeStreamId: null,
    lens: 0,
    recording: false,
    recordingBytes: 0,
    codec: null,
    stallSeconds: 0,
  };
}

function resizeTiles(tiles: TileState[], capacity: number, defaultMuted: boolean): TileState[] {
  const next = tiles.slice(0, capacity);
  while (next.length < capacity) next.push(emptyTile(next.length, defaultMuted));
  return next;
}

export interface AppStore {
  state: AppStoreState;
  /** The typed IPC client (used by the component-owned tile player controllers). */
  ipc: IpcClient;
  slots: ComputedRef<(Device | null)[]>;
  occupiedCount: ComputedRef<number>;
  gridCapacity: ComputedRef<number>;
  inGrid: ComputedRef<Set<string>>;
  banners: ComputedRef<BannerState[]>;
  engineLabelKey: ComputedRef<MessageKey>;
  t: (key: MessageKey, params?: Record<string, string | number>) => string;
  bootstrap: () => Promise<void>;
  refreshDevices: () => Promise<void>;
  refreshEngine: () => Promise<void>;
  setView: (view: View) => void;
  toggleImmersive: () => void;
  toggleShortcuts: () => void;
  addDevice: (deviceId: string) => Promise<void>;
  removeDevice: (slot: number) => Promise<void>;
  /**
   * C25: move a camera in the device list to `targetIndex` (the final position). The tile
   * layout is untouched; the optimistic order is persisted and reverted on failure. Returns
   * whether the reorder was retained, so the rail only announces a position that stuck.
   */
  moveDevice: (deviceId: string, targetIndex: number) => Promise<boolean>;
  setGrid: (grid: GridSize) => Promise<void>;
  setAutoLayout: (enabled: boolean) => Promise<void>;
  setTileFullscreen: (slot: number | null) => void;
  toggleAppFullscreen: () => Promise<void>;
  retryTile: (slot: number) => Promise<void>;
  stopTile: (slot: number) => void;
  resumeTile: (slot: number) => void;
  toggleMute: (slot: number) => void;
  /** C08: attaches/detaches a tile player controller (component-owned lifecycle). */
  attachController: (slot: number, controller: TileController) => void;
  getController: (slot: number) => TileController | null;
  liveDiagnostics: () => ReturnType<TileController["diagnostics"]>[];
  detachController: (slot: number, controller: TileController) => void;
  setTilePlayback: (slot: number, patch: TilePlaybackPatch) => void;
  takeSnapshot: (slot: number) => Promise<void>;
  /** C09b: start/stop a local recording for one tile. */
  toggleRecording: (slot: number) => Promise<void>;
  /** C09b: release a tile's core session/recording (used by tile teardown). */
  releaseTile: (slot: number) => Promise<void>;
  /** C09b: refresh the recording ledger/budget from the core. */
  refreshRecordings: () => Promise<void>;
  /** C09b: open the SD timeline drawer for one tile. */
  openSd: (slot: number) => Promise<void>;
  /** Close the SD drawer after returning its stream to live. */
  closeSd: () => Promise<boolean>;
  /** C20-F3: retry only a failed return-to-live picture swap (the stream is already live). */
  retrySdSwap: () => Promise<boolean>;
  /** Whether the drawer's tile is presenting video and can request an SD seek. */
  sdHasVideo: ComputedRef<boolean>;
  /** Seek the SD timeline to a recorded position. */
  sdSeek: (timestampMs: number) => Promise<void>;
  /**
   * Camera controls (#36): open the single per-tile panel. It is available for any device
   * that has an opaque control target (PTZ and/or power), including power-only devices.
   */
  openCameraControls: (slot: number) => void;
  /** Closes the camera-controls panel (no effect on the camera). */
  closeCameraControls: () => void;
  /** Requests one bounded PTZ direction/stop for the tile's camera. */
  cameraPtz: (slot: number, direction: CameraDirection) => Promise<void>;
  /** Requests one physical power change; `on` is a strict boolean. */
  cameraPower: (slot: number, on: boolean) => Promise<void>;
  dualLensSwitch: (slot: number, lens: number) => Promise<void>;
  /** C16: true when the live build has no usable account session and the login panel must show. */
  loginRequired: ComputedRef<boolean>;
  /** C16d: explicit Live-view content state (never an empty grid that looks broken). */
  liveState: ComputedRef<"login" | "loading" | "error" | "empty" | "grid">;
  /** C16d R1: a device-list failure is a banner over a live grid (not a full-page panel). */
  deviceFailureIsBanner: ComputedRef<boolean>;
  /** C16: starts the QR login flow and polls until confirmed/expired. */
  startLogin: () => Promise<void>;
  /** C16: one poll step (also driven by the internal poll timer). */
  pollLogin: () => Promise<void>;
  /** C16: stops polling and clears the QR panel. */
  cancelLogin: () => void;
  deviceReconnect: (deviceId: string) => Promise<void>;
  switchAccount: (accountId: string) => Promise<void>;
  relogin: () => Promise<void>;
  logout: () => Promise<void>;
  updateSettings: (patch: Partial<Settings>) => Promise<void>;
  setLocale: (locale: Settings["locale"]) => Promise<void>;
  setTheme: (theme: Settings["theme"]) => Promise<void>;
  zoomBy: (delta: 10 | -10) => Promise<void>;
  resetZoom: () => Promise<void>;
  pickDir: (kind: PickKind) => Promise<void>;
  deferredFeature: (featureKey: MessageKey) => void;
  dismissBanner: (id: string) => void;
  dismissToast: (id: number) => void;
  describeFailure: (failure: unknown) => string;
  dispose: () => void;
}

export function createAppStore(options: StoreOptions): AppStore {
  const { ipc } = options;
  const tileDelayMs = options.tileDelayMs ?? 500;
  const enginePollMs = options.enginePollMs ?? 5000;
  const toastMs = options.toastMs ?? 4500;
  const recordingPollMs = options.recordingPollMs ?? 1000;

  const state = reactive<AppStoreState>({
    bootPhase: "loading",
    view: "live",
    immersive: false,
    shortcutsVisible: false,
    devices: [],
    devicePhase: "loading",
    deviceError: null,
    deviceFailure: null,
    deviceBannerDismissed: false,
    account: null,
    layout: { ...DEFAULT_LAYOUT, slots: [...DEFAULT_LAYOUT.slots] },
    tiles: [emptyTile(0, true), emptyTile(1, true), emptyTile(2, true), emptyTile(3, true)],
    settings: { ...DEFAULT_SETTINGS },
    engine: { ...DEFAULT_ENGINE },
    engineBannerDismissed: false,
    about: null,
    origin: null,
    appFullscreen: false,
    tileFullscreenSlot: null,
    toasts: [],
    transport: ipc.transport,
    tauriShell: isTauriShell(),
    // Real playback only exists in the desktop shell with a real engine origin. The
    // synthetic mock engine port is documented as "never dialed", so mock builds keep
    // the C07 placeholder states instead of trying to fetch from it.
    playbackEnabled: false,
    playbackEpoch: 0,
    login: {
      phase: "idle",
      sessionId: null,
      qrUrl: null,
      expiresAtMs: null,
      failure: null,
      detail: null,
      errorCode: null,
    },
    recordings: [],
    sd: emptySd(),
    cameraControls: {
      slot: null,
      busy: false,
      error: null,
    },
  });

  const tileTimers = new Map<number, ReturnType<typeof setTimeout>>();
  let knownDeviceCount = 0;
  const controllers = new Map<number, TileController>();
  let eventCursor = 0;
  let eventCursorLoaded = false;
  const toastTimers = new Map<number, ReturnType<typeof setTimeout>>();
  let enginePoll: ReturnType<typeof setInterval> | null = null;
  let recordingPoll: ReturnType<typeof setInterval> | null = null;
  let loginPoll: ReturnType<typeof setInterval> | null = null;
  let loginBusy = false;
  let toastSeq = 1;

  const slots = computed<(Device | null)[]>(() =>
    state.layout.slots.map((id) => (id ? state.devices.find((device) => device.id === id) ?? null : null)),
  );
  const occupiedCount = computed(() => state.layout.slots.filter((slot) => slot !== null).length);
  const gridCapacity = computed(() => GRID_CAPACITY[state.layout.grid]);
  const inGrid = computed(() => new Set(state.layout.slots.filter((slot): slot is string => slot !== null)));
  /**
   * C16: the live build needs a signed-in account before it can show cameras. The synthetic
   * mock build (`dataSource: "mock"`) is always signed in, so previews/tests never see the
   * login panel.
   */
  const loginRequired = computed(
    () => state.about?.dataSource === "live" && state.account?.authState !== "valid",
  );
  /**
   * C16d: what the Live view should show for its content area.
   *
   * The owner's home screen rendered an empty 4-up grid of placeholder tiles plus raw chrome
   * — it looked broken. The grid is only right when there is something to show, so the view
   * selects an explicit state instead:
   *
   *  * `login`   — no usable session (the QR panel, C16);
   *  * `loading` — the first device list is still in flight (nothing to show yet);
   *  * `error`   — nothing is on screen and the list failed (full-page explanation);
   *  * `empty`   — signed in, list succeeded, zero cameras (styled explanation + refresh);
   *  * `grid`    — at least one camera (or a wall that is already up).
   *
   * Two rules are load-bearing (R1/R2, C16d repair):
   *
   * 1. **A failed *refresh* must never tear down a working wall.** `CameraTile` closes its
   *    controller on unmount (`stream_close`), so unmounting the grid to show a full-page
   *    error blanks live cameras over a transient `network` blip. Therefore `error` only wins
   *    when there is **nothing loaded to protect**; otherwise the state stays `grid` and the
   *    failure is surfaced as a dismissible banner on top of it (see `banners`).
   * 2. **A failed load must not masquerade as "no cameras"** (the owner's confusion), so
   *    `error` still wins over `empty` when the list is empty.
   */
  const liveState = computed<"login" | "loading" | "error" | "empty" | "grid">(() => {
    if (loginRequired.value) return "login";
    // A wall that is already up stays up, whatever the last refresh did (rule 1).
    if (state.devices.length > 0) return "grid";
    // Nothing to protect from here on: pick the state that explains the empty screen.
    if (state.devicePhase === "loading") return "loading";
    if (state.devicePhase === "error") return "error";
    return "empty";
  });
  /**
   * C16d R1: whether the device list failure should be a banner over a live grid rather than
   * a full-page panel. True only when a wall is up — the failure of a *refresh*.
   */
  const deviceFailureIsBanner = computed(
    () => state.devicePhase === "error" && state.devices.length > 0,
  );
  const engineLabelKey = computed<MessageKey>(() => {
    switch (state.engine.state) {
      case "ready":
        return "engine.ready";
      case "starting":
        return "engine.stopped";
      case "stopped":
        return "engine.stopped";
      case "error":
        return "engine.error";
      default:
        return "engine.unavailable";
    }
  });
  const banners = computed<BannerState[]>(() => {
    const list: BannerState[] = [];
    if (!loginRequired.value && state.devicePhase === "error" && state.deviceError) {
      // C16d R1: with a wall already up, the failure is a *refresh* failure. It must not
      // take the grid down (see `liveState`), so it is announced in a banner that keeps the
      // retry action and can be dismissed once the user has seen it. With nothing on screen
      // the full-page panel owns the explanation, so no banner is duplicated there.
      if (deviceFailureIsBanner.value && !state.deviceBannerDismissed) {
        list.push({
          id: "devices",
          kind: "error",
          title: t("deviceList.refreshFailed"),
          message: t("deviceList.refreshFailedHint"),
          action: { label: t("action.retry"), action: "retry_devices" },
          dismissible: true,
        });
      }
    }
    if (!loginRequired.value && state.account?.authState === "expired") {
      list.push({
        id: "auth",
        kind: "warning",
        title: t("account.expired"),
        message: t("account.expiredHint"),
        action: { label: t("action.relogin"), action: "relogin" },
        dismissible: false,
      });
    }
    if (
      (state.engine.state === "error" || state.engine.state === "unavailable") &&
      !state.engineBannerDismissed
    ) {
      const reason = state.engine.reason ? t(`engine.reason.${state.engine.reason}` as MessageKey) : "";
      list.push({
        id: "engine",
        kind: state.engine.state === "error" ? "error" : "info",
        title: `${t("engine.title")} · ${t(engineLabelKey.value)}`,
        message:
          state.engine.state === "error"
            ? t("engine.errorHint")
            : `${t("engine.unavailableHint")}${reason ? ` (${reason})` : ""}`,
        action: {
          label: t("engine.retry"),
          action: state.engine.state === "error" ? "retry_engine" : "refresh_engine",
        },
        dismissible: true,
      });
    }
    return list;
  });

  function t(key: MessageKey, params?: Record<string, string | number>): string {
    return translate(state.settings.locale, key, params);
  }

  /**
   * C16d: structured view of a device-list failure.
   *
   * Keeps the cloud business code and message so the home view can explain the refusal and
   * offer the right next step. Values come from the typed IPC detail; `${code}` is a fixed
   * vocabulary, so nothing attacker-controlled reaches the DOM except the already-bounded,
   * control-free `message`.
   */
  function describeDeviceFailure(failure: IpcFailure): DeviceFailure {
    const detail = (failure.detail ?? {}) as {
      reason?: unknown;
      cloudClass?: unknown;
      cloudCode?: unknown;
      message?: unknown;
    };
    const cloudCode =
      typeof detail.cloudCode === "number" && Number.isFinite(detail.cloudCode)
        ? detail.cloudCode
        : null;
    const message =
      typeof detail.message === "string" && detail.message.length > 0 ? detail.message : null;
    const isCloud = failure.code === "cloud";
    return {
      code: failure.code,
      reason: isCloud && typeof detail.reason === "string" ? detail.reason : null,
      cloudClass: isCloud && typeof detail.cloudClass === "string" ? detail.cloudClass : null,
      cloudCode,
      message,
    };
  }

  function describeFailure(failure: unknown): string {    if (!(failure instanceof IpcFailure)) return t("error.internal");
    switch (failure.code) {
      case "invalid_argument":
        return t("error.invalid_argument");
      case "not_picked":
        return t("error.not_picked");
      case "cancelled":
        return t("error.cancelled");
      case "unavailable": {
        const component = String((failure.detail as { component?: string }).component ?? "");
        const reason = String((failure.detail as { reason?: string }).reason ?? "");
        const componentLabel = component ? t(`error.${component}` as MessageKey) : "";
        const reasonLabel = reason ? t(`error.${reason}` as MessageKey) : "";
        return [t("error.unavailable"), componentLabel, reasonLabel].filter(Boolean).join(" · ");
      }
      case "cloud": {
        const reason = String((failure.detail as { reason?: string }).reason ?? "internal");
        return t(`error.cloud_${reason}` as MessageKey);
      }
      case "persistence":
        return t("error.persistence");
      // Camera controls (#36): the class says what happened (busy / refused / outcome
      // unconfirmed / device list refresh needed). No raw engine or cloud text reaches here.
      case "camera": {
        const reason = String((failure.detail as { reason?: string }).reason ?? "rejected");
        return t(`error.camera_${reason}` as MessageKey);
      }
      default:
        return t("error.internal");
    }
  }

  async function safeCall<K extends CommandName>(
    command: K,
    args: CommandArgs<K>,
  ): Promise<{ ok: true; value: CommandResult<K> } | { ok: false; error: IpcFailure }> {
    try {
      return { ok: true, value: (await ipc.call(command, args)) as CommandResult<K> };
    } catch (error) {
      return { ok: false, error: IpcFailure.fromUnknown(error) };
    }
  }

  function pushToast(kind: ToastKind, message: string): void {
    const id = toastSeq++;
    state.toasts.push({ id, kind, message });
    if (toastMs > 0) {
      const timer = setTimeout(() => dismissToast(id), toastMs);
      toastTimers.set(id, timer);
    }
  }

  function dismissToast(id: number): void {
    const timer = toastTimers.get(id);
    if (timer) clearTimeout(timer);
    toastTimers.delete(id);
    state.toasts = state.toasts.filter((toast) => toast.id !== id);
  }

  function clearTileTimer(slot: number): void {
    const timer = tileTimers.get(slot);
    if (timer) clearTimeout(timer);
    tileTimers.delete(slot);
  }

  function deviceAtSlot(slot: number): Device | null {
    const id = state.layout.slots[slot];
    if (!id) return null;
    return state.devices.find((device) => device.id === id) ?? null;
  }

  function tileAt(slot: number): TileState {
    // Never create sparse arrays: a stale directive for a slot that is not in the currently
    // mounted grid must not extend `state.tiles` (a hole would crash the grid render).
    if (!hasSlot(slot)) return emptyTile(slot, state.settings.defaultMuted);
    if (!state.tiles[slot]) state.tiles[slot] = emptyTile(slot, state.settings.defaultMuted);
    return state.tiles[slot]!;
  }

  /** True when `slot` is inside the currently mounted grid (never create sparse arrays). */
  function hasSlot(slot: number): boolean {
    return Number.isInteger(slot) && slot >= 0 && slot < state.tiles.length;
  }

  function scheduleTile(slot: number, delayMs: number, apply: () => void): void {
    clearTileTimer(slot);
    const timer = setTimeout(() => {
      tileTimers.delete(slot);
      apply();
    }, delayMs);
    tileTimers.set(slot, timer);
  }

  /**
   * Starts (or restarts) the UI-side tile lifecycle for one slot.
   *
   * This is deliberately not a player: `ready` means the player interface is ready and C08
   * attaches the renderer.
   *
   * C16g: the `unsupported` phase is **not** decided here from `device.capabilities.h265`
   * any more. That flag is `DeviceProfile::codec`-derived, and `chuangmi.camera.81ac1` has no
   * profile, so it reads `false` even though the camera streams H.265 — which is exactly how a
   * tile fell through to an `avc1` MediaSource it could never satisfy. The honest unsupported
   * state is now produced by the *measured* codec inside the player controller (see
   * `terminalCodecUnsupported`), and only after the core has actually asked the engine.
   */
  function startTile(slot: number, phase: TilePhase = "connecting"): void {
    if (!hasSlot(slot)) return;
    const tile = tileAt(slot);
    const device = deviceAtSlot(slot);
    clearTileTimer(slot);
    if (!device) {
      tile.deviceId = null;
      tile.phase = "idle";
      tile.failure = null;
      tile.attempt = 0;
      return;
    }
    if (tile.deviceId !== device.id) {
      tile.activeStreamId = device.id;
      tile.lens = 0;
    }
    tile.deviceId = device.id;
    if (!tile.activeStreamId) tile.activeStreamId = device.id;
    tile.failure = null;
    tile.muted = state.settings.defaultMuted;
    if (device.state === "offline" || device.state === "error") {
      tile.phase = "error";
      tile.failure = device.state === "offline" ? "device_offline" : "device_error";
      return;
    }
    tile.phase = phase;
    scheduleTile(slot, tileDelayMs, () => {
      if (tile.deviceId === device.id && state.layout.slots[slot] === device.id) {
        tile.phase = "ready";
      }
    });
  }

  /**
   * Reconciles a grid's slots with the current device list.
   *
   * - unknown/stale device ids are dropped (e.g. a persisted layout from another account),
   * - every empty slot up to the grid capacity is filled with a device that is not already
   *   on screen, in device-list order,
   * - the array is sliced/padded to exactly the grid capacity.
   *
   * This is the root fix for the "only the first tile plays" bug: opening a larger grid must
   * assign every device, not just the first slot.
   */
  function reconcileSlots(
    grid: GridSize,
    slots: readonly (string | null)[],
    devices: Device[],
  ): (string | null)[] {
    const capacity = GRID_CAPACITY[grid];
    const out: (string | null)[] = slots.slice(0, capacity).map((id) => id ?? null);
    while (out.length < capacity) out.push(null);
    const known = new Set(devices.map((device) => device.id));
    for (let index = 0; index < out.length; index += 1) {
      if (out[index] !== null && !known.has(out[index] as string)) out[index] = null;
    }
    const used = new Set(out.filter((id): id is string => id !== null));
    let cursor = 0;
    for (let index = 0; index < out.length; index += 1) {
      if (out[index] !== null) continue;
      while (cursor < devices.length && used.has(devices[cursor].id)) cursor += 1;
      if (cursor >= devices.length) break;
      out[index] = devices[cursor].id;
      used.add(devices[cursor].id);
    }
    return out;
  }

  /** Applies a reconciled layout and rebuilds the per-tile UI state. */
  function applyLayout(grid: GridSize, slots: readonly (string | null)[]): void {
    const capacity = GRID_CAPACITY[grid];
    const fullscreenSlot =
      state.layout.fullscreenSlot !== null && state.layout.fullscreenSlot < capacity
        ? state.layout.fullscreenSlot
        : null;
    state.layout = { grid, slots: [...slots], fullscreenSlot };
    syncTiles();
  }

  function syncTiles(): void {
    const capacity = gridCapacity.value;
    const sdSlot = state.sd.slot;
    if (sdSlot !== null && (sdSlot >= capacity || deviceAtSlot(sdSlot)?.id !== state.tiles[sdSlot]?.deviceId)) {
      invalidateSd();
    }
    state.tiles = resizeTiles(state.tiles, capacity, state.settings.defaultMuted);
    for (let slot = 0; slot < capacity; slot += 1) {
      const device = deviceAtSlot(slot);
      if (!device) {
        clearTileTimer(slot);
        state.tiles[slot] = emptyTile(slot, state.settings.defaultMuted);
        continue;
      }
      const existing = state.tiles[slot];
      if (!existing || existing.deviceId !== device.id || existing.phase === "idle") {
        startTile(slot);
      }
    }
    if (state.tileFullscreenSlot !== null && state.tileFullscreenSlot >= capacity) {
      state.tileFullscreenSlot = null;
    }
  }

  function updateDevice(updated: Device): void {
    const index = state.devices.findIndex((device) => device.id === updated.id);
    if (index >= 0) state.devices[index] = updated;
    for (let slot = 0; slot < state.layout.slots.length; slot += 1) {
      if (state.layout.slots[slot] === updated.id) startTile(slot);
    }
  }

  async function persistLayout(next: Layout): Promise<void> {
    if (!state.settings.rememberLayout) return;
    const response = await safeCall("layout_set", { layout: next });
    if (response.ok) state.layout = response.value;
  }

  /**
   * Hydration/refresh path: reconcile the persisted (or current) layout with the current
   * device list. New devices fill empty slots; stale persisted ids are dropped. Deliberate
   * user removals are preserved because no refill happens while the device count does not
   * exceed the occupied slots.
   */
  function reconcileCurrentLayout(): void {
    const capacityMatches =
      state.layout.slots.length === GRID_CAPACITY[state.layout.grid] &&
      (state.layout.grid !== "sixteen" || deferred16GridEnabled());
    if (!capacityMatches) {
      knownDeviceCount = state.devices.length;
      autoFillGrid();
      return;
    }
    const grew = state.devices.length > knownDeviceCount;
    knownDeviceCount = state.devices.length;
    if (grew) {
      // A device list that grew fills the empty slots; auto-layout also grows the grid to
      // fit the new device count (never past the 9-up product bound in a default build).
      const grid: GridSize = state.settings.autoLayout
        ? gridForCount(Math.max(1, Math.min(state.devices.length, 16)))
        : state.layout.grid;
      applyLayout(grid, reconcileSlots(grid, state.layout.slots, state.devices));
      return;
    }
    // No growth: keep intentional empty slots empty, only drop ids the account no longer has.
    const kept = state.layout.slots.map((slot) =>
      slot && state.devices.some((device) => device.id === slot) ? slot : null,
    );
    applyLayout(state.layout.grid, kept);
  }

  function autoFillGrid(): void {
    const capacity: GridSize = gridForCount(Math.max(1, Math.min(state.devices.length, 16)));
    // Fill every slot the current grid can hold; a device list larger than the grid leaves
    // the remainder for the device rail, a smaller list leaves the remaining slots empty.
    const slots = reconcileSlots(capacity, [], state.devices);
    if (state.layout.fullscreenSlot !== null && state.layout.fullscreenSlot < GRID_CAPACITY[capacity]) {
      state.layout = { grid: capacity, slots, fullscreenSlot: state.layout.fullscreenSlot };
      syncTiles();
      return;
    }
    applyLayout(capacity, slots);
  }

  function sameIdOrder(left: readonly string[], right: readonly string[]): boolean {
    return left.length === right.length && left.every((id, index) => id === right[index]);
  }

  /**
   * C25/R2: the order the core last confirmed — the `settings_get` value loaded at bootstrap
   * or the result of the most recent successful `settings_set`. A failed reorder rolls back
   * to this order, never to an older optimistic one.
   */
  let confirmedDeviceOrder: string[] = [];
  /**
   * C25/R2: every change of the intended order (a manual move or an automatic list sync)
   * gets a new revision. Only the newest revision's save may write back to `state.settings`
   * or roll the list back; responses for older revisions are ignored.
   */
  let deviceOrderRevision = 0;
  /**
   * C25/P1: `persistSettings` calls are serialized but their optimistic values accumulate.
   * Only the newest call may write its whole response back or roll back a failure; older
   * calls were already carried by the newer payload.
   */
  let settingsSaveRevision = 0;
  /**
   * C25/R2: serializes camera-order saves. The next save only starts when the previous
   * `settings_set` has settled, so the core receives the user's order in UI order and the
   * last save carries the final order.
   */
  let orderSaveTail: Promise<void> = Promise.resolve();

  /**
   * C25: orders `received` by `saved`.
   *
   * The ids in `saved` come first, in that order, but only while the camera still exists;
   * cameras `saved` does not know (first run, a newly added camera) follow in the order the
   * core returned them. This is the whole ordering rule: the cloud's per-launch order can
   * never reshuffle a camera that is already in the saved list.
   */
  function orderDevicesById(
    received: Device[],
    saved: readonly string[],
  ): { devices: Device[]; effective: string[] } {
    const byId = new Map(received.map((device) => [device.id, device]));
    const effective: string[] = [];
    const seen = new Set<string>();
    for (const id of saved) {
      if (!byId.has(id) || seen.has(id)) continue;
      effective.push(id);
      seen.add(id);
    }
    for (const device of received) {
      if (seen.has(device.id)) continue;
      effective.push(device.id);
      seen.add(device.id);
    }
    return { devices: effective.map((id) => byId.get(id) as Device), effective };
  }

  function orderReceivedDevices(received: Device[]): { devices: Device[]; effective: string[] } {
    return orderDevicesById(received, state.settings.deviceOrder);
  }

  /**
   * C25/R2: queues one `settings_set` for the camera order and returns its outcome.
   *
   * The payload is read when the save actually runs, not when it was queued, so a queued
   * save always carries the latest intended order (the same order the rail shows). Only the
   * newest revision may write back to `state.settings`; an older response is ignored. A
   * successful response becomes the new confirmed order, regardless of revision, because
   * responses settle in send order.
   */
  function enqueueDeviceOrderSave(
    revision: number,
  ): Promise<{ revision: number; saved: boolean }> {
    const run = orderSaveTail.then(async () => {
      const response = await safeCall("settings_set", { settings: { ...state.settings } });
      if (!response.ok) return { revision, saved: false };
      confirmedDeviceOrder = [...response.value.deviceOrder];
      if (revision === deviceOrderRevision) {
        // Restore only the order field: writing the whole response back would overwrite a
        // settings change made while this save was in flight.
        state.settings = { ...state.settings, deviceOrder: [...confirmedDeviceOrder] };
      }
      return { revision, saved: true };
    });
    // Keep the chain alive even if a save rejects unexpectedly, so one failure cannot block
    // every later save.
    orderSaveTail = run.then(
      () => undefined,
      () => undefined,
    );
    return run;
  }

  /**
   * C25: persists the effective order after a `device_list`.
   *
   * On failure the in-memory order is kept (this session still shows what the list said),
   * the stored order returns to the last confirmed one and the session-only toast is shown.
   * A save superseded by a newer order change is ignored.
   */
  async function persistDeviceOrder(effective: string[]): Promise<boolean> {
    state.settings = { ...state.settings, deviceOrder: [...effective] };
    const revision = ++deviceOrderRevision;
    const result = await enqueueDeviceOrderSave(revision);
    if (result.revision !== deviceOrderRevision) return false;
    if (result.saved) return true;
    state.settings = { ...state.settings, deviceOrder: [...confirmedDeviceOrder] };
    pushToast("error", t("toast.deviceOrderSyncFailed"));
    return false;
  }

  /**
   * Sorts a fresh core list by the saved order and remembers any change (C25).
   *
   * C25/R1: a successful but empty list only clears the rail. Persisting the empty effective
   * order would erase the remembered order, and the next non-empty list would be adopted
   * again in the cloud's random order — exactly the shuffle this feature exists to prevent.
   * C25/O3: the shell refuses more than 64 ids. A larger account keeps that order for the
   * session but skips the save silently; trying anyway would only toast on every list.
   * C25/O4: the save is fire-and-forget so a slow write never delays the wall hydration;
   * the order is applied synchronously before this returns.
   */
  function applyReceivedDeviceOrder(received: Device[]): void {
    const ordered = orderReceivedDevices(received);
    state.devices = ordered.devices;
    if (received.length === 0) return;
    if (sameIdOrder(ordered.effective, state.settings.deviceOrder)) return;
    if (ordered.effective.length > MAX_DEVICE_ORDER) return;
    // C25/O4: never delay the wall on the write; C25/P4: a rejected future must not surface
    // as an unhandled rejection (the store itself already handles typed failures).
    void persistDeviceOrder(ordered.effective).catch(() => undefined);
  }

  async function loadDevices(refresh: boolean): Promise<void> {
    state.devicePhase = "loading";
    const response = await safeCall("device_list", { refresh });
    if (!response.ok) {
      state.devicePhase = "error";
      state.deviceError = describeFailure(response.error);
      state.deviceFailure = describeDeviceFailure(response.error);
      // C16d R1: keep `state.devices` exactly as it was. A failed load/refresh must never
      // empty the list — an emptied list would unmount the grid, which closes every tile
      // controller (`stream_close`) and blanks a working camera wall.
      return;
    }
    state.account = response.value.account;
    state.devicePhase = "ready";
    state.deviceError = null;
    state.deviceFailure = null;
    // A successful load re-arms the dismissible refresh-failure banner (a new problem must
    // never be hidden by a dismissal from an earlier one).
    state.deviceBannerDismissed = false;
    // C25: the saved order is applied before `syncTiles()`/slot filling see the list.
    applyReceivedDeviceOrder(response.value.devices);
    knownDeviceCount = state.devices.length;
    syncTiles();
  }

  async function refreshDevices(): Promise<void> {
    const response = await safeCall("device_list", { refresh: true });
    if (!response.ok) {
      state.devicePhase = "error";
      state.deviceError = describeFailure(response.error);
      state.deviceFailure = describeDeviceFailure(response.error);
      // C16d R1: deliberately no `state.devices = []` and no `syncTiles()`/`applyLayout()`
      // here. The wall stays mounted and its controllers stay open; the failure is reported
      // by the dismissible banner on top of the grid (see `banners`).
      return;
    }
    state.account = response.value.account;
    state.devicePhase = "ready";
    state.deviceError = null;
    state.deviceFailure = null;
    state.deviceBannerDismissed = false;
    // C25: sort before `reconcileCurrentLayout()` fills the slots.
    applyReceivedDeviceOrder(response.value.devices);
    reconcileCurrentLayout();
  }

  const lastEnginePortKey = "camdeck_engine_reload_port";
  const pendingReloadKey = "camdeck_engine_reload_pending";
  const cspReloadAttemptKey = "camdeck_engine_reload_attempt";
  const eventCursorKey = "camdeck_event_cursor";
  const CSP_RELOAD_MAX_ATTEMPTS = 4;

  function storageGet(key: string): string | null {
    try {
      return window.sessionStorage.getItem(key);
    } catch {
      return null;
    }
  }

  function storageSet(key: string, value: string): void {
    try {
      window.sessionStorage.setItem(key, value);
    } catch {
      /* storage unavailable: the in-memory state still works for this document */
    }
  }

  function storageRemove(key: string): void {
    try {
      window.sessionStorage.removeItem(key);
    } catch {
      /* ignore */
    }
  }

  function storeTrace(message: string): void {
    const scope = globalThis as unknown as { __CAMDECK_OPEN_LOG__?: string[] };
    if (!scope.__CAMDECK_OPEN_LOG__) scope.__CAMDECK_OPEN_LOG__ = [];
    if (scope.__CAMDECK_OPEN_LOG__.length < 80) scope.__CAMDECK_OPEN_LOG__.push(message);
  }

  /** True when the desktop shell has a real (non-mock) engine origin usable for media. */
  function playbackAvailable(status: EngineStatus): boolean {
    return (
      state.transport === "loopback" &&
      state.origin !== null &&
      status.state === "ready" &&
      typeof status.port === "number" &&
      status.port > 0 &&
      status.port !== MOCK_ENGINE_PORT
    );
  }

  function bumpPlaybackEpoch(): void {
    state.playbackEpoch += 1;
  }

  /**
   * Explicit open pass (C08b-R01): starts every assigned slot that has no live controller and
   * bumps the playback epoch so `CameraTile` re-attaches. Called by bootstrap, after a
   * self-reload for a new engine origin, on an engine-origin change and from the post-boot
   * watchdog. Idempotent: a healthy live controller/session is never touched.
   */
  function ensureTilesPlay(reason: string): void {
    if (!state.playbackEnabled) return;
    let started = 0;
    for (let slot = 0; slot < gridCapacity.value; slot += 1) {
      const device = deviceAtSlot(slot);
      if (!device) continue;
      const controller = controllers.get(slot);
      if (controller && !controller.isClosed() && !controller.isTerminated()) continue;
      if (controller) {
        controllers.delete(slot);
        void controller.close();
      }
      if (state.tiles[slot]) {
        startTile(slot, "connecting");
        started += 1;
      }
    }
    storeTrace(`ensure_tiles_play ${reason} started=${started} enabled=${state.playbackEnabled}`);
    bumpPlaybackEpoch();
  }

  /** Consumes the pending-reload marker for this exact engine port (bootstrap/first poll). */
  function consumePendingReload(readyPort: number | null): boolean {
    if (readyPort === null) return false;
    const pending = storageGet(pendingReloadKey);
    if (pending === null || pending !== String(readyPort)) return false;
    storageRemove(pendingReloadKey);
    storeTrace(`reload_adopted port=${readyPort}`);
    return true;
  }

  /** Whether the loaded document's CSP allows requests to the exact engine origin. */
  function documentCspHasEngineOrigin(port: number): boolean {
    try {
      const meta = document.querySelector('meta[http-equiv="Content-Security-Policy"]');
      const policy = meta?.getAttribute("content") ?? "";
      // No meta copy to inspect (or a mock document): nothing to reconcile here.
      if (!policy) return true;
      return policy.includes(`http://127.0.0.1:${port}`);
    } catch {
      return true;
    }
  }

  /**
   * C08b-R01: a self-reload only helps if the freshly served document actually carries the
   * current engine origin in its CSP. The policy is built per response from the server's
   * engine-origin holder, which can lag the restarted engine by one monitor tick; a document
   * loaded in that window has a CSP that can never reach the engine, and the port bookkeeping
   * (which already recorded the new port before reloading) would never reload again. Verify
   * the loaded policy and reload once more — bounded — until it matches.
   */
  function ensureDocumentCsp(readyPort: number | null): void {
    if (readyPort === null || !state.playbackEnabled || state.transport !== "loopback") return;
    if (documentCspHasEngineOrigin(readyPort)) {
      storageRemove(cspReloadAttemptKey);
      return;
    }
    if (storageGet(pendingReloadKey) === String(readyPort)) return;
    const attempt = Number(storageGet(cspReloadAttemptKey) ?? "0") + 1;
    if (attempt > CSP_RELOAD_MAX_ATTEMPTS) {
      storeTrace(`csp_reload_exhausted port=${readyPort} attempt=${attempt}`);
      state.playbackEnabled = false;
      return;
    }
    storageSet(cspReloadAttemptKey, String(attempt));
    storageSet(pendingReloadKey, String(readyPort));
    storeTrace(`csp_reload port=${readyPort} attempt=${attempt}`);
    // Give the engine monitor's origin holder a tick to catch up before asking for a document.
    window.setTimeout(() => window.location.reload(), 300 * attempt);
  }

  async function refreshEngine(): Promise<void> {
    const previous = state.engine;
    const response = await safeCall("engine_status", {});
    if (!response.ok) {
      state.engine = { state: "error", reason: "unreachable", port: null };
      state.playbackEnabled = false;
      return;
    }
    state.engine = response.value;
    if (previous.state === "ready" && (state.engine.state !== "ready" || previous.port !== state.engine.port)) {
      invalidateSd();
    }
    const readyPort =
      state.engine.state === "ready" && typeof state.engine.port === "number" && state.engine.port > 0
        ? state.engine.port
        : null;
    state.playbackEnabled = playbackAvailable(response.value);
    if (state.engine.state === "ready") state.engineBannerDismissed = false;
    const reloadAdopted = consumePendingReload(readyPort);
    // Engine restart: the supervisor reports a new ephemeral port. The CSP is enforced per
    // document, so a document that still carries the old engine origin blocks every request to
    // the new port; the renderer must reload exactly once per new engine origin to adopt the
    // regenerated exact-origin CSP (the source list is unchanged, only the runtime origin).
    //
    // The last port this document was loaded for is kept in sessionStorage instead of relying
    // on the previous poll: during a restart the monitor can observe a transient `not ready`
    // status (port null), and a previous-port comparison would then miss the change and leave
    // the page with a stale CSP forever.
    const seenPort = storageGet(lastEnginePortKey);
    const portChanged = readyPort !== null && seenPort !== null && seenPort !== String(readyPort);
    if (portChanged) {
      invalidateSd();
      storageSet(lastEnginePortKey, String(readyPort));
      // The reload itself is the recovery: record that a reload for this port is pending so
      // the fresh document runs its explicit bootstrap→open sequence instead of waiting for
      // the first status poll (C08b-R01).
      storageSet(pendingReloadKey, String(readyPort));
      if (state.transport === "loopback") {
        storeTrace(`reload_for_new_engine port=${readyPort}`);
        window.location.reload();
        return;
      }
    } else if (readyPort !== null) {
      storageSet(lastEnginePortKey, String(readyPort));
    }
    // A tile that ended up stopped/error because of the restart reopens with a fresh
    // capability on the new origin (the stale consumer must not be reused — ADR-0004 §5.3).
    const originChanged =
      readyPort !== null && (previous.state !== "ready" || previous.port !== readyPort);
    // A document whose CSP does not name the current engine origin can never load a frame,
    // no matter how the tiles are driven: reload it (bounded) instead of opening sessions
    // that are guaranteed to be CSP-blocked (C08b-R01).
    if (state.playbackEnabled && readyPort !== null && !documentCspHasEngineOrigin(readyPort)) {
      ensureDocumentCsp(readyPort);
      return;
    }
    if (state.playbackEnabled && readyPort !== null) storageRemove(cspReloadAttemptKey);
    if (originChanged || reloadAdopted) {
      ensureTilesPlay(reloadAdopted ? "reload-adopted" : "engine-origin-changed");
    }
  }

  /** Polls the frozen core→renderer event channel and applies its directives. */
  async function pollEvents(): Promise<void> {
    if (!eventCursorLoaded) {
      eventCursorLoaded = true;
      // A reload must not replay directives the previous document already handled: keep the
      // consumed cursor for this origin (sessionStorage) instead of restarting at 0.
      eventCursor = Number(storageGet(eventCursorKey) ?? "0") || 0;
    }
    // E2E-only seam: the harness asserts the frozen queue contract through the control API;
    // the renderer's own poll acknowledges (prunes) the shared queue, so pause it while the
    // harness runs those assertions. `e2e` is a build mode, so this is dead code in release.
    if (import.meta.env.MODE === "e2e" && pauseEventsRequested()) return;
    const response = await safeCall("events_poll", { afterSeq: eventCursor });
    if (!response.ok) return;
    const poll: EventsPoll = response.value;
    eventCursor = poll.nextSeq;
    storageSet(eventCursorKey, String(eventCursor));
    if (poll.resyncRequired) {
      // The cursor fell out of the retained window; jumping to the live edge plus a status
      // refresh resyncs state without replaying stale Close/RefreshCapability directives.
      eventCursor = poll.nextSeq;
      storageSet(eventCursorKey, String(eventCursor));
      await refreshEngine();
      await refreshDevices();
      return;
    }
    for (const event of poll.events) applyEvent(event);
  }

  /** E2E-only seam: the harness may pause the renderer consumer (see `pollEvents`). */
  function pauseEventsRequested(): boolean {
    try {
      return window.localStorage.getItem("__camdeck_pause_events") === "1";
    } catch {
      return false;
    }
  }

  function applyEvent(event: PollEvent): void {
    if (event.kind === "engine-status") {
      void refreshEngine();
      return;
    }
    if (event.kind === "session-revoked") {
      invalidateSd();
      void closeAllControllers();
      if (state.account) {
        state.account = { ...state.account, authState: "expired" };
      }
      return;
    }
    if (event.kind !== "player-directive") return;
    const slot = event.payload.tile;
    const controller = controllers.get(slot);
    switch (event.payload.op) {
      case "close":
        if (state.sd.slot === slot) invalidateSd();
        void controller?.close();
        controllers.delete(slot);
        // The core closes the old consumer on an engine restart; reopen with a fresh
        // capability. The engine port may not be published yet, so always re-arm the tile
        // (the tile's player waits for a real engine origin and its own reconnect budget).
        if (deviceAtSlot(slot)) startTile(slot, "connecting");
        break;
      case "set_muted": {
        const tile = tileAt(slot);
        const muted = event.payload.muted ?? true;
        tile.muted = muted;
        void controller?.setMuted(muted);
        break;
      }
      case "refresh_capability":
        void controller?.refreshCapability();
        break;
      default:
        break;
    }
  }

  async function persistSettings(patch: Partial<Settings>, notify: boolean): Promise<void> {
    const previous = state.settings;
    const optimistic: Settings = { ...previous, ...patch };
    state.settings = optimistic;
    // C25/O1: settings changes share the camera-order save chain. Otherwise this request
    // could overtake an in-flight reorder and its response/failure would write an older
    // `deviceOrder` back over the order the rail already shows.
    const orderRevision = deviceOrderRevision;
    const sequence = ++settingsSaveRevision;
    const run = orderSaveTail.then(async () => {
      // C25/P1: send this call's cumulative optimistic values, not the live settings (a
      // previous response may have written back already). The order field still follows the
      // order chain so a queued reorder is not overwritten by a stale order.
      const response = await safeCall("settings_set", {
        settings: { ...optimistic, deviceOrder: state.settings.deviceOrder },
      });
      if (!response.ok) return { ok: false as const, error: response.error };
      confirmedDeviceOrder = [...response.value.deviceOrder];
      return { ok: true as const, value: response.value };
    });
    orderSaveTail = run.then(
      () => undefined,
      () => undefined,
    );
    const result = await run;
    // C25/P1: a superseded call is silent — the newer call's payload already contains its
    // fields, so writing back or rolling back here would undo the newer optimistic state.
    if (sequence !== settingsSaveRevision) return;
    const orderUnchanged = orderRevision === deviceOrderRevision;
    if (!result.ok) {
      // C25/R2: when the order changed while this save was queued, keep the order field the
      // order chain owns and restore only the non-order settings.
      state.settings = orderUnchanged
        ? previous
        : { ...previous, deviceOrder: state.settings.deviceOrder };
      pushToast("error", describeFailure(result.error));
      return;
    }
    state.settings = orderUnchanged
      ? result.value
      : { ...result.value, deviceOrder: state.settings.deviceOrder };
    if (notify) pushToast("success", t("toast.settingsSaved"));
  }

  function startEnginePoll(): void {
    if (enginePollMs <= 0 || enginePoll) return;
    enginePoll = setInterval(() => {
      void refreshEngine();
      void pollEvents();
    }, enginePollMs);
  }

  async function closeAllControllers(): Promise<void> {
    const active = [...controllers.values()];
    controllers.clear();
    await Promise.all(active.map((controller) => controller.close().catch(() => undefined)));
    for (const tile of state.tiles) {
      tile.playing = false;
      tile.transport = null;
      tile.frames = 0;
      tile.phase = tile.deviceId ? "stopped" : "idle";
    }
  }

  function stopLoginPoll(): void {
    if (loginPoll) clearInterval(loginPoll);
    loginPoll = null;
  }

  function resetLogin(): void {
    stopLoginPoll();
    state.login = {
      phase: "idle",
      sessionId: null,
      qrUrl: null,
      expiresAtMs: null,
      failure: null,
      detail: null,
      errorCode: null,
    };
  }

  /**
   * C16: creates a QR session and starts polling. The QR image is loaded by the browser from
   * the same-origin `/api/qr/<id>.png` route (the CSP has no `data:` and no remote `img-src`).
   */
  async function startLogin(): Promise<void> {
    stopLoginPoll();
    state.login = {
      phase: "starting",
      sessionId: null,
      qrUrl: null,
      expiresAtMs: null,
      failure: null,
      detail: null,
      errorCode: null,
    };
    const response = await safeCall("account_qr_start", {});
    if (!response.ok) {
      state.login.phase = "error";
      state.login.errorCode = response.error.code;
      return;
    }
    const start: AccountQrStart = response.value;
    state.login = {
      phase: "waiting",
      sessionId: start.sessionId,
      qrUrl: start.qrPngUrl,
      expiresAtMs: start.expiresAtMs,
      failure: null,
      detail: null,
      errorCode: null,
    };
    // Poll immediately: the backend long-polls, so waiting one interval first only adds
    // latency before the first status is known.
    void pollLogin();
    loginPoll = setInterval(() => void pollLogin(), 1500);
  }

  async function pollLogin(): Promise<void> {
    if (loginBusy) return;
    const sessionId = state.login.sessionId;
    if (!sessionId) {
      stopLoginPoll();
      return;
    }
    loginBusy = true;
    try {
      await pollLoginOnce(sessionId);
    } finally {
      loginBusy = false;
    }
  }

  async function pollLoginOnce(sessionId: string): Promise<void> {
    if (state.login.expiresAtMs !== null && Date.now() > state.login.expiresAtMs) {
      stopLoginPoll();
      state.login.phase = "error";
      state.login.failure = "timeout";
      state.login.detail = null;
      return;
    }
    const response = await safeCall("account_qr_poll", { sessionId });
    if (!response.ok) {
      stopLoginPoll();
      state.login.phase = "error";
      state.login.errorCode = response.error.code;
      state.login.detail = null;
      return;
    }
    const poll: AccountQrPoll = response.value;
    if (poll.state === "confirmed") {
      stopLoginPoll();
      state.login.phase = "confirmed";
      state.login.qrUrl = null;
      state.login.detail = null;
      state.account = poll.account;
      await loadDevices(true);
      reconcileCurrentLayout();
      pushToast("success", t("toast.loginSuccess"));
      return;
    }
    if (poll.state === "expired" || poll.state === "failed") {
      stopLoginPoll();
      state.login.phase = "error";
      state.login.failure = poll.failure;
      state.login.detail = poll.detail;
      return;
    }
    state.login.failure = poll.failure;
    state.login.detail = poll.detail;
  }

  function cancelLogin(): void {
    resetLogin();
  }

  // ------------------------------------------------- C09b recording / SD playback state

  /** Engine stream a tile currently plays (lens-suffixed after a dual-lens switch). */
  function streamIdForTile(tile: TileState): string | null {
    return tile.activeStreamId ?? tile.deviceId;
  }

  function clearRecordingIndicators(): void {
    for (const tile of state.tiles) {
      tile.recording = false;
      tile.recordingBytes = 0;
    }
  }

  function stopRecordingPoll(): void {
    if (recordingPoll) clearInterval(recordingPoll);
    recordingPoll = null;
  }

  function applyRecordingStatus(status: RecordingStatus): void {
    const previous = new Set(state.recordings.map((recording) => recording.streamId));
    state.recordings = status.active.map((active) => ({
      streamId: active.streamId,
      tile: active.tile,
      startedAtMs: active.startedAtMs,
      bytes: active.bytes,
    }));
    clearRecordingIndicators();
    for (const recording of state.recordings) {
      if (recording.tile < 0 || recording.tile >= state.tiles.length) continue;
      const tile = tileAt(recording.tile);
      tile.recording = true;
      tile.recordingBytes = recording.bytes;
    }
    if (state.recordings.length === 0) stopRecordingPoll();
    // A recording that vanished without an explicit stop either followed a tile close
    // (finalized complete) or lost the engine (finalized incomplete). Surface only the
    // incomplete case, once, so a crash is never silent.
    for (const streamId of previous) {
      if (state.recordings.some((recording) => recording.streamId === streamId)) continue;
      const last = status.last;
      if (last && last.streamId === streamId && !last.complete) {
        pushToast("warning", t("toast.recordingFailed", { reason: last.reason }));
      }
    }
  }

  async function refreshRecordings(): Promise<void> {
    const response = await safeCall("recording_status", {});
    if (!response.ok) {
      if (response.error.code === "unavailable") {
        state.recordings = [];
        clearRecordingIndicators();
        stopRecordingPoll();
      }
      return;
    }
    applyRecordingStatus(response.value);
  }

  function startRecordingPoll(): void {
    if (recordingPollMs <= 0 || recordingPoll) return;
    recordingPoll = setInterval(() => {
      void refreshRecordings();
    }, recordingPollMs);
  }

  /**
   * Releases one tile's core session and finalizes its recording (C09B-R04).
   *
   * This must not depend on a live controller: a tile can be recording without a player
   * session (playback disabled/failed/terminal). `stream_close` is tile-addressed and
   * idempotent in the core.
   */
  async function releaseTile(slot: number): Promise<void> {
    if (state.sd.slot === slot) invalidateSd();
    if (!hasSlot(slot)) return;
    await safeCall("stream_close", { tile: slot });
    await refreshRecordings();
  }

  let sdOpenRequest = 0;
  let sdSeekPending: Promise<void> | null = null;
  /** C23-R06: whether the pending seek has already been sent to the engine. */
  let sdSeekSent = false;
  let sdClosePending: Promise<boolean> | null = null;
  /** One background return-to-live decoder swap, in start order (see `trackBackgroundLiveSwap`). */
  interface SdBackgroundSwap {
    slot: number | null;
    controller: TileController | null;
    /** Resolves when this swap's replacement has settled; never rejects. */
    settles: Promise<void>;
    /**
     * Set by `invalidateSd()`: a swap that has not started yet must never start afterwards.
     * `cancelReplacement()` is a no-op before a replacement starts, so cancelling the controller
     * alone cannot stop a QUEUED entry whose predecessor is cancelled (C23-R03).
     */
    cancelled: boolean;
  }
  /**
   * R1/R2: the best-effort decoder swaps that follow an acknowledged return to live while the
   * drawer's tile is already showing video.
   *
   * The drawer closes the moment the engine acknowledges the live switch, so these swaps are
   * only decoder refreshes: they run unawaited and their outcome belongs to the `player
   * replacement` diagnostics line, never to the drawer. The renderer's replacement reservation
   * is **per engine origin, not per tile** (`mse.ts` allows one above-budget session globally),
   * so the bookkeeping must be global: swaps are kept in start order and each new one is chained
   * after the current head (`await head; replaceSession()`). Any later SD operation waits for the
   * head, which transitively waits for every tracked swap, and `invalidateSd()` cancels the
   * replacement of every tracked controller. A swap whose controller was closed meanwhile simply
   * settles as `skipped`.
   */
  let sdBackgroundSwaps: SdBackgroundSwap[] = [];

  const sdHasVideo = computed(() => {
    const { slot, streamId } = state.sd;
    const tile = slot === null ? undefined : state.tiles[slot];
    return Boolean(tile?.playing && streamIdForTile(tile) === streamId);
  });

  /**
   * R1: the drawer's tile is showing a ready picture for the drawer's stream.
   *
   * Same notion as `sdHasVideo` (playing + same stream) plus the `ready` phase: a stalled,
   * reconnecting or stopped tile can still report `playing`, but it is not a trustworthy live
   * picture on which to skip the return-to-live swap.
   */
  function sdTileShowsLiveVideo(): boolean {
    const { slot, streamId } = state.sd;
    const tile = slot === null ? undefined : state.tiles[slot];
    return Boolean(tile?.playing && tile.phase === "ready" && streamIdForTile(tile) === streamId);
  }

  function resetSd(): void {
    state.sd = emptySd();
    sdSeekPending = null;
    sdClosePending = null;
    // `sdBackgroundSwaps` deliberately survives: it is not drawer state but controller work
    // that a later SD operation on any tile must still wait for (R2).
  }

  // Replaced engine/session or a gone tile: its former requests cannot update a new drawer.
  function invalidateSd(): void {
    // C20-F2: engine restart/logout during a replacement must abort and bound the candidate
    // instead of leaving the single above-budget reservation held forever. Background
    // return-to-live swaps survive `resetSd()`, so every tracked controller is cancelled (no
    // controller twice: the open drawer's tile may also own a tracked swap).
    const targets = new Set<TileController>();
    const drawerSlot = state.sd.slot;
    const drawerController = drawerSlot === null ? null : controllers.get(drawerSlot);
    if (drawerController) targets.add(drawerController);
    for (const swap of sdBackgroundSwaps) {
      // A queued entry has no replacement to cancel yet; it must simply never start.
      swap.cancelled = true;
      if (swap.controller) targets.add(swap.controller);
    }
    for (const controller of targets) controller.cancelReplacement();
    sdOpenRequest += 1;
    resetSd();
  }

  /**
   * C20: replaces the drawer tile's media session make-before-break.
   *
   * The engine switches the camera's already-connected session from live to a recording **in
   * place**, so the same MSE session/decoder suddenly receives different content (the owner's
   * "picture got enlarged"). After an accepted `sd_seek` (and after `sd_live` succeeds) the
   * tile attaches a fresh consumer while the old one is still attached, waits for its first
   * frame, then swaps and closes the old one. The engine tears the camera connection down when
   * the last consumer leaves, so this must never be close-then-open.
   *
   * A tile without a live MSE session (no controller, WebRTC, stopped) has nothing to replace:
   * `skipped` is not a failure and keeps the old UI behaviour.
   */
  async function replaceSdSession(): Promise<SessionReplacementOutcome> {
    const slot = state.sd.slot;
    const controller = slot === null ? null : controllers.get(slot);
    if (!controller || controller.isClosed() || controller.isTerminated()) return "skipped";
    return controller.replaceSession();
  }

  /**
   * R1: chains one best-effort return-to-live decoder swap after the current head and tracks it.
   *
   * The replacement reservation is global per engine origin, so the actual `replaceSession()` of
   * a later return-to-live may only run after every earlier one has settled; chaining here (not
   * at the SDK call site) is what keeps the drawer closing immediately while B waits for A. A
   * throw inside the swap must never become an unhandled rejection (nobody awaits it) and a
   * `refused`/`skipped` outcome is diagnostics-only — it must never reach the drawer. The entry
   * removes itself before its promise settles, so waiters never observe a stale tracker.
   */
  function trackBackgroundLiveSwap(slot: number | null, controller: TileController | null): void {
    const previous = sdBackgroundSwaps.at(-1)?.settles ?? null;
    const entry: SdBackgroundSwap = { slot, controller, settles: Promise.resolve(), cancelled: false };
    sdBackgroundSwaps.push(entry);
    entry.settles = (async () => {
      if (previous) await previous;
      try {
        // Skipped without a call when the queue was invalidated while this entry was waiting
        // behind another swap (its predecessor's cancellation cannot reach it), or when its
        // controller was closed meanwhile (that replacement is already cancelled).
        if (!entry.cancelled && controller && !controller.isClosed() && !controller.isTerminated()) {
          await controller.replaceSession();
        }
      } catch {
        /* diagnostics-only: the tile keeps its live picture either way */
      } finally {
        sdBackgroundSwaps = sdBackgroundSwaps.filter((candidate) => candidate !== entry);
      }
    })();
  }

  /**
   * R2: waits until every tracked background return-to-live swap has settled.
   *
   * The head is the newest swap and is chained after all earlier ones, so awaiting it covers the
   * whole queue regardless of tile — which is required because the replacement reservation is
   * per engine origin, not per tile. Looping also covers a swap queued while we were waiting.
   */
  async function waitForBackgroundLiveSwaps(): Promise<void> {
    for (let head = sdBackgroundSwaps.at(-1); head; head = sdBackgroundSwaps.at(-1)) {
      await head.settles;
    }
  }

  /**
   * C24: the honest message for a picture swap that failed after an accepted seek.
   *
   * The engine's `sd_seek` acknowledgement only proves the command was written. One bounded
   * read-only `sd_playback_status` query decides what actually happened:
   *  * a response for another stream, a failed query, or contradictory flags → the state is
   *    **unconfirmed** (`sd.playbackUnknown`); the drawer must not claim either outcome;
   *  * `active=true`, `playback=true` and `seeking=true` → the engine's playback producer is
   *    still waiting for the first recording keyframe, so playback did not start
   *    (`sd.playbackNotStarted`);
   *  * `active=true`, `playback=true` and `seeking=false` → the recording is playing and only
   *    the swap failed (`sd.replaceFailed`, the existing copy);
   *  * `active=false` or `playback=false` → **unconfirmed**, not "not started": the camera may
   *    have briefly played and stopped before this read, so the sample cannot prove the
   *    stronger claim.
   *
   * It never retries the query and never changes `needsLive`: closing must still send the
   * (idempotent) `sd_live`, and the retry/return-to-live controls stay available.
   */
  async function classifySdSeekFailure(streamId: string): Promise<MessageKey> {
    const status = await safeCall("sd_playback_status", { streamId });
    if (!status.ok) return "sd.playbackUnknown";
    const observed = status.value;
    // The read-only command answers about the requested id. A response for another stream
    // proves nothing about this seek, so it is neutral rather than a swap-vs-playback claim.
    if (observed.streamId !== streamId) return "sd.playbackUnknown";
    // Only a live, active producer still waiting for its first recording keyframe proves the
    // recording never began. A vanished producer or a current-live report may hide a playback
    // that came and went before this read, so neither is evidence for "not started".
    if (!observed.active || !observed.playback) return "sd.playbackUnknown";
    return observed.seeking ? "sd.playbackNotStarted" : "sd.replaceFailed";
  }

  async function seekSd(timestampMs: number): Promise<void> {
    const sd = state.sd;
    const { streamId } = sd;
    if (!streamId || sd.phase !== "ready" || sd.closing) return;
    // C20: a seek while the accepted seek's replacement picture is still attaching is
    // refused with a clear state instead of silently doing nothing (or racing two swaps).
    if (sd.seeking) {
      sd.error = "sd.busy";
      return;
    }
    if (!sdHasVideo.value) {
      sd.error = "sd.noActive";
      return;
    }
    sd.error = null;
    sd.seeking = true;
    sd.replacing = false;
    sdSeekSent = false;
    const seek = async () => {
      // R2: a return-to-live decoder swap may still be attaching on ANY tile. The replacement
      // reservation is global, so wait for the whole background queue instead of racing it into
      // `sd.replaceBusy`; the seek is then sent exactly once, after the head has settled.
      await waitForBackgroundLiveSwaps();
      if (state.sd !== sd) return;
      // C23-R06: the owner asked to close the drawer while this seek was still waiting for a
      // background swap. It was never sent, so abandon it instead of sending a seek the owner no
      // longer wants and making the close wait for its answer.
      if (sd.closing) {
        sd.seeking = false;
        return;
      }
      sdSeekSent = true;
      const response = await safeCall("sd_seek", { streamId, timestampMs: Math.floor(timestampMs / 1000) * 1000, speed: 1 });
      // A seek can take seconds (the camera's in-place switch): if the drawer was closed and
      // reopened meanwhile, its late acknowledgement must not drive a replacement on the new
      // drawer's tile (`replaceSdSession()` reads the CURRENT slot).
      if (state.sd !== sd) return;
      if (!response.ok) {
        const reason = String(response.error.detail.reason ?? "");
        // C25: the engine's bounded two-step seek decided this failure itself. It primed
        // playback at the recording's start and either could not start it (504) or could not
        // reach the chosen position (422); in both cases it closed the camera client and
        // restored the pre-seek live flags. go2rtc re-dials inside the same stream while the
        // consumer stays attached, so the tile keeps its frozen last frame until live frames
        // return. Starting a decoder replacement, querying the playback status or sending
        // `sd_live` on close would therefore be wrong (and would hide the definite reason behind
        // a second guess).
        const engineDecidedTimeout =
          response.error.code === "invalid_argument" &&
          response.error.detail.field === "sd" &&
          (reason === "playback_start_timeout" || reason === "playback_position_timeout");
        sd.error = sdFailure(response.error) ?? "sd.seekFailed";
        if (engineDecidedTimeout) {
          // No accepted position and no playhead: no recording frame was confirmed at the
          // chosen position. The slider, the seek retry and close stay usable.
          sd.positionMs = null;
          sd.needsLive = false;
          sd.liveReturned = false;
        } else {
          // A lost or malformed acknowledgement can follow a seek that actually applied.
          // Keep the previous confirmed position and try live on close in that case.
          const definiteRejection = response.error.code === "invalid_argument" &&
            ["no_active_stream", "seek_rejected", "sd_unavailable", "forbidden", "unknown_stream", "out_of_range"].includes(reason);
          if (!definiteRejection && sd.error !== "sd.auth") sd.needsLive = true;
        }
      } else if (!response.value.accepted) {
        // The core never acknowledges a seek it did not apply, but a `false` here would
        // still mean "unknown state": keep cleanup armed rather than assuming live.
        sd.error = "sd.seekFailed";
        sd.needsLive = true;
      } else {
        const actualMs = response.value.fileStartMs + response.value.offsetMs;
        const validPosition =
          response.value.streamId === streamId &&
          Number.isSafeInteger(actualMs) &&
          actualMs > 0 &&
          actualMs <= 8_640_000_000_000_000;
        const acceptedMs = validPosition ? actualMs : null;
        sd.needsLive = true;
        sd.liveReturned = false;
        // C24: the ACK only proves the command was written. Keep the accepted position local
        // and do not publish it (or its playhead) until the replacement is promoted, a legacy
        // replacement is skipped, or a failed replacement's status explicitly confirms playback.
        sd.positionMs = null;
        if (!validPosition) sd.error = "sd.seekFailed";
        // The seek is acknowledged; now give the decoder a clean restart on the same stream.
        // The visible "seeking" state lasts until this replacement has a picture (C20).
        sd.replacing = true;
        const outcome = await replaceSdSession();
        if (state.sd !== sd) return;
        sd.replacing = false;
        if (outcome === "refused") {
          sd.error = "sd.replaceBusy";
        } else if (outcome === "failed") {
          // Query once to find out whether the camera supplied recording frames.
          const classification = await classifySdSeekFailure(streamId);
          if (state.sd !== sd) return;
          sd.error = classification;
          sd.positionMs = classification === "sd.replaceFailed" ? acceptedMs : null;
        } else {
          // The swap succeeded or the stream uses the existing path without a replacement.
          sd.positionMs = acceptedMs;
        }
      }
      sd.seeking = false;
    };
    const pending = seek();
    sdSeekPending = pending;
    await pending;
    if (sdSeekPending === pending) sdSeekPending = null;
  }

  function finishSd(retryPicture = false): Promise<boolean> {
    const sd = state.sd;
    const { streamId } = sd;
    if (sdClosePending) return sdClosePending;
    if (!streamId || (!sd.needsLive && !sdSeekPending && !sd.liveReturned)) {
      resetSd();
      return Promise.resolve(true);
    }
    sd.closing = true;
    const finish = async () => {
      // A seek that is still WAITING (for a background swap) was never sent: closing abandons
      // it (it returns without sending once the queue clears), so the close must not wait for
      // it. A seek that was already sent is awaited: its definite result decides the cleanup.
      if (sdSeekSent) await sdSeekPending;
      if (state.sd !== sd) return true;
      // After a live acknowledgement, only the explicit picture retry needs another swap.
      // Closing the drawer must also let tile actions proceed if that swap keeps failing.
      const replacePicture = sd.needsLive || retryPicture;
      if (sd.needsLive) {
        const result = await safeCall("sd_live", { streamId });
        if (state.sd !== sd) return true;
        if (!result.ok || !result.value.accepted || result.value.streamId !== streamId) {
          sd.error = !result.ok ? sdFailure(result.error) ?? "sd.liveFailed" : "sd.liveFailed";
          sd.closing = false;
          return false;
        }
        // C20-F3: the engine is live now — stop claiming playback immediately. The picture swap
        // may still be pending or fail; the status line/playhead must never contradict the
        // acknowledged engine state.
        sd.needsLive = false;
        sd.positionMs = null;
        sd.liveReturned = true;
      }
      if (replacePicture && sd.liveReturned) {
        // R1: the engine switched the camera to live on the existing session and the tile is
        // already showing video, so the decoder swap is only a refresh — the user's return is
        // complete the moment `sd_live` is acknowledged. Close the drawer now; the swap keeps
        // running in the background and a failure is diagnostics only (`player replacement`),
        // never `sd.liveReplaceFailed`, because the picture is already live.
        if (!retryPicture && sdTileShowsLiveVideo()) {
          // Capture the drawer's controller and slot *before* `resetSd()`; the swap itself is
          // chained after the current background head (the reservation is global per engine
          // origin, so this refresh may only start after every earlier one has settled).
          const slot = sd.slot;
          const controller = slot === null ? null : controllers.get(slot) ?? null;
          if (controller) trackBackgroundLiveSwap(slot, controller);
          pushToast("success", t("toast.sdLive"));
          resetSd();
          return true;
        }
        // R2: never race an in-flight background swap on any tile; the replacement reservation
        // is global per engine origin (one above-budget session), not per tile.
        await waitForBackgroundLiveSwaps();
        if (state.sd !== sd) return true;
        // The live switch also needs a fresh decoder. An explicit retry refreshes the
        // picture using the live state already acknowledged by the engine.
        sd.replacing = true;
        const outcome = await replaceSdSession();
        if (state.sd !== sd) return true;
        sd.replacing = false;
        if (outcome === "failed" || outcome === "refused") {
          sd.error = outcome === "refused" ? "sd.replaceBusy" : "sd.liveReplaceFailed";
          sd.closing = false;
          return false;
        }
        pushToast("success", t("toast.sdLive"));
      }
      resetSd();
      return true;
    };
    const pending = finish();
    sdClosePending = pending;
    void pending.then(() => { if (sdClosePending === pending) sdClosePending = null; });
    return pending;
  }

  function closeSd(): Promise<boolean> {
    sdOpenRequest += 1;
    return finishSd();
  }

  /**
   * C20-F3: retry **only** the failed return-to-live picture swap.
   *
   * The engine is already live (`liveReturned`), so this must never send another `sd_live`; it
   * re-runs the bounded make-before-break replacement and closes the drawer on success.
   */
  function retrySdSwap(): Promise<boolean> {
    if (!state.sd.liveReturned || state.sd.closing) return Promise.resolve(false);
    return finishSd(true);
  }

  /**
   * Closes the drawer when a layout change would drop its slot.
   *
   * A drawer whose slot disappears cannot be returned to live by the user any more, so the
   * layout action waits for the close (including any in-flight seek) instead of silently
   * abandoning a camera in playback.
   */
  async function sdFitsCapacity(capacity: number): Promise<boolean> {
    const slot = state.sd.slot;
    if (slot !== null && slot >= capacity) return closeSd();
    return true;
  }

  /**
   * The tile's device when it has an opaque camera-control target (#36). The target is the
   * only id a control command ever carries: never the playback stream id, a Xiaomi DID or a
   * URL. Shared/read-only slots have no target and therefore no controls.
   */
  function cameraControlDevice(slot: number): (Device & { controlId: string }) | null {
    if (!hasSlot(slot)) return null;
    const device = deviceAtSlot(slot);
    if (!device?.controlId) return null;
    return device as Device & { controlId: string };
  }

  /** Maps one discrete direction to the legacy `ptz_move` fields (single finite axis). */
  function cameraDirectionArgs(direction: CameraDirection): {
    pan: number;
    tilt: number;
    zoom: number;
  } {
    switch (direction) {
      case "up":
        return { pan: 0, tilt: 1, zoom: 0 };
      case "down":
        return { pan: 0, tilt: -1, zoom: 0 };
      case "left":
        return { pan: -1, tilt: 0, zoom: 0 };
      case "right":
        return { pan: 1, tilt: 0, zoom: 0 };
      case "stop":
        return { pan: 0, tilt: 0, zoom: 0 };
    }
  }

  function openCameraControls(slot: number): void {
    if (!cameraControlDevice(slot)) return;
    state.cameraControls.slot = slot;
    state.cameraControls.busy = false;
    state.cameraControls.error = null;
  }

  function closeCameraControls(): void {
    state.cameraControls.slot = null;
    state.cameraControls.busy = false;
    state.cameraControls.error = null;
  }

  function cameraControlFailed(error: IpcFailure): void {
    const message = describeFailure(error);
    state.cameraControls.error = message;
    pushToast("error", message);
  }

  async function cameraPtz(slot: number, direction: CameraDirection): Promise<void> {
    const device = cameraControlDevice(slot);
    if (!device) return;
    if (state.cameraControls.busy) return;
    state.cameraControls.busy = true;
    state.cameraControls.error = null;
    const response = await safeCall("ptz_move", {
      streamId: device.controlId,
      ...cameraDirectionArgs(direction),
    });
    state.cameraControls.busy = false;
    if (!response.ok) cameraControlFailed(response.error);
  }

  async function cameraPower(slot: number, on: boolean): Promise<void> {
    const device = cameraControlDevice(slot);
    if (!device) return;
    if (state.cameraControls.busy) return;
    state.cameraControls.busy = true;
    state.cameraControls.error = null;
    const response = await safeCall("camera_power_set", {
      deviceId: device.controlId,
      on,
    });
    state.cameraControls.busy = false;
    if (!response.ok) {
      cameraControlFailed(response.error);
      return;
    }
    // An acknowledgement only: the core does not prove the new hardware state, so the UI
    // says "request accepted", never "camera is on/off".
    pushToast(
      "success",
      on ? t("toast.cameraPowerOnAcknowledged") : t("toast.cameraPowerOffAcknowledged"),
    );
  }

  const store: AppStore = {
    state,
    ipc,
    slots,
    occupiedCount,
    gridCapacity,
    inGrid,
    banners,
    engineLabelKey,
    t,
    loginRequired,
    liveState,
    deviceFailureIsBanner,
    startLogin,
    pollLogin,
    cancelLogin,
    async bootstrap() {
      state.bootPhase = "loading";
      try {
        const settings = await safeCall("settings_get", {});
        if (settings.ok) state.settings = settings.value;
        // C25/R2: the stored order is the baseline a failed reorder rolls back to.
        confirmedDeviceOrder = [...state.settings.deviceOrder];
        const [layoutResult, engineResult, originResult, aboutResult] = await Promise.all([
          safeCall("layout_get", {}),
          safeCall("engine_status", {}),
          safeCall("app_origin", {}),
          safeCall("about_info", {}),
        ]);
        if (layoutResult.ok) state.layout = layoutResult.value;
        // A persisted 16-grid from a flag-on build must degrade (not expose 16) in a
        // default build; slots beyond nine are dropped.
        if (state.layout.grid === "sixteen" && !deferred16GridEnabled()) {
          state.layout = {
            grid: "nine",
            slots: state.layout.slots.slice(0, 9),
            fullscreenSlot: null,
          };
        }
        if (engineResult.ok) state.engine = engineResult.value;
        if (originResult.ok) state.origin = originResult.value;
        if (aboutResult.ok) state.about = aboutResult.value;
        // C08b-R01: playback availability must be derived here, from the status this document
        // just loaded — not only from a later poll. A reloaded document whose first poll is
        // missed (or sees the engine mid-restart) must still open its sessions.
        state.playbackEnabled = playbackAvailable(state.engine);
        await loadDevices(false);
        // C16: a live build without a stored session opens the QR login automatically. The
        // synthetic mock build never reaches this branch (`dataSource: "mock"`).
        if (loginRequired.value) {
          window.setTimeout(() => {
            if (loginRequired.value && state.login.phase === "idle") void startLogin();
          }, 0);
        }

        const persistedOccupied = state.layout.slots.filter((slot) => slot !== null).length;
        const capacityMatches =
          state.layout.slots.length === GRID_CAPACITY[state.layout.grid] &&
          (state.layout.grid !== "sixteen" || deferred16GridEnabled());
        const respectPersisted =
          state.settings.rememberLayout && capacityMatches && (persistedOccupied > 0 || !state.settings.autoLayout);
        if (respectPersisted) {
          // Persisted-layout hydration must map the **current** device list into the slots:
          // keep valid assignments, drop stale ids, and fill every empty slot (a persisted
          // "one" grid from a previous session must still fill a 4/9 grid once devices exist).
          const preferredGrid: GridSize = state.settings.autoLayout
            ? gridForCount(
                Math.max(1, Math.min(Math.max(state.devices.length, persistedOccupied), 16)),
              )
            : state.layout.grid;
          const capacity = GRID_CAPACITY[preferredGrid];
          const base = state.layout.slots.slice(0, capacity);
          if (state.settings.autoLayout || persistedOccupied > 0) {
            applyLayout(preferredGrid, reconcileSlots(preferredGrid, base, state.devices));
          } else {
            // Manual mode with an empty persisted grid: keep it empty (the user adds cameras).
            applyLayout(preferredGrid, base);
          }
          if (state.settings.rememberLayout) {
            await persistLayout(state.layout);
          }
        } else {
          autoFillGrid();
          if (state.settings.rememberLayout) {
            await persistLayout(state.layout);
          }
        }
      } catch (error) {
        // Bootstrap must never leave an inert document: publish what we have and keep the
        // engine poll/open watchdog alive (C08b-R01).
        storeTrace(`bootstrap_error ${String(error)}`);
      } finally {
        state.bootPhase = "ready";
        startEnginePoll();
        // C09b: hydrate the recording indicator from the core ledger (a reload while a
        // recording is active must not hide it). Unsupported builds return an empty ledger.
        void refreshRecordings();
        const readyPort =
          state.engine.state === "ready" && typeof state.engine.port === "number" && state.engine.port > 0
            ? state.engine.port
            : null;
        consumePendingReload(readyPort);
        if (readyPort !== null && state.playbackEnabled && !documentCspHasEngineOrigin(readyPort)) {
          // The document we just loaded cannot reach the engine: reload it once the server
          // has caught up (bounded). Do not open sessions against a policy that blocks them.
          ensureDocumentCsp(readyPort);
        } else {
          // Explicit bootstrap→open sequence; no dependency on a later poll.
          ensureTilesPlay("bootstrap");
          // The engine may still be starting at boot (or the reload raced the restart): retry
          // the explicit open pass twice with a fresh status read.
          window.setTimeout(() => {
            if (!state.playbackEnabled) void refreshEngine();
            else ensureTilesPlay("bootstrap-watchdog-1");
          }, 2000);
          window.setTimeout(() => {
            if (!state.playbackEnabled) void refreshEngine();
            else ensureTilesPlay("bootstrap-watchdog-2");
          }, 7000);
        }
      }
    },
    refreshDevices,
    refreshEngine,
    async setView(view) {
      if (view !== "live" && state.sd.open && !(await closeSd())) return;
      state.view = view;
      state.immersive = false;
      if (view !== "live") state.tileFullscreenSlot = null;
    },
    toggleImmersive() {
      state.immersive = !state.immersive;
      if (state.immersive) state.view = "live";
    },
    toggleShortcuts() {
      state.shortcutsVisible = !state.shortcutsVisible;
    },
    async moveDevice(deviceId, targetIndex) {
      const from = state.devices.findIndex((device) => device.id === deviceId);
      if (from < 0 || !Number.isInteger(targetIndex)) return false;
      const target = Math.max(0, Math.min(targetIndex, state.devices.length - 1));
      if (target === from) return false;
      // Optimistic: the rail follows the pointer/keyboard immediately. The tile layout is
      // deliberately not touched — slots keep their cameras when the list is reordered.
      const next = [...state.devices];
      const [moved] = next.splice(from, 1);
      next.splice(target, 0, moved);
      state.devices = next;
      const order = next.map((device) => device.id);
      // C25/O3: the shell refuses more than 64 remembered ids. Keep the session order
      // visible, skip the impossible save and stay silent (the persisted order is unchanged).
      if (order.length > MAX_DEVICE_ORDER) return true;
      state.settings = { ...state.settings, deviceOrder: order };
      const revision = ++deviceOrderRevision;
      // C25/R2: serialized save; if a newer reorder happened while this one was in flight,
      // its response wins and this older move is not announced or rolled back.
      const result = await enqueueDeviceOrderSave(revision);
      if (result.revision !== deviceOrderRevision) return false;
      if (result.saved) return true;
      // Latest reorder failed: roll back to the core-confirmed order, not the optimistic
      // one, and restore only the order field (other settings may have changed meanwhile).
      state.settings = { ...state.settings, deviceOrder: [...confirmedDeviceOrder] };
      state.devices = orderDevicesById(state.devices, confirmedDeviceOrder).devices;
      pushToast("error", t("toast.deviceOrderSaveFailed"));
      return false;
    },
    async addDevice(deviceId) {
      if (inGrid.value.has(deviceId)) {
        pushToast("info", t("deviceList.added"));
        return;
      }
      let slots = [...state.layout.slots];
      let index = slots.indexOf(null);
      if (index < 0) {
        const order = gridOrder();
        const currentIndex = order.indexOf(state.layout.grid);
        const nextGrid = order[currentIndex + 1];
        if (!nextGrid) {
          pushToast("warning", t("deviceList.full"));
          return;
        }
        slots = slots.concat(Array(GRID_CAPACITY[nextGrid] - slots.length).fill(null));
        state.layout = { grid: nextGrid, slots, fullscreenSlot: null };
        index = slots.indexOf(null);
      }
      slots[index] = deviceId;
      const next: Layout = { grid: state.layout.grid, slots, fullscreenSlot: null };
      if (state.settings.autoLayout) {
        next.grid = gridForCount(slots.filter((slot) => slot !== null).length);
      }
      state.layout = next;
      syncTiles();
      await persistLayout(next);
    },
    async removeDevice(slot) {
      if (!state.layout.slots[slot]) return;
      if (state.sd.slot === slot && !(await closeSd())) return;
      clearTileTimer(slot);
      // C09B-R04: finalize a tile-owned recording before the slot disappears, even when the
      // tile has no live/terminal-ok player session (the core stops by tile id).
      const controller = controllers.get(slot);
      if (controller) {
        controllers.delete(slot);
        void controller.close();
      }
      await releaseTile(slot);
      const slots = [...state.layout.slots];
      slots[slot] = null;
      const next: Layout = {
        grid: state.settings.autoLayout
          ? gridForCount(Math.max(1, slots.filter((entry) => entry !== null).length))
          : state.layout.grid,
        slots: slots.slice(0, state.settings.autoLayout ? GRID_CAPACITY[gridForCount(Math.max(1, slots.filter((entry) => entry !== null).length))] : slots.length),
        fullscreenSlot: null,
      };
      while (next.slots.length < GRID_CAPACITY[next.grid]) next.slots.push(null);
      state.layout = next;
      syncTiles();
      await persistLayout(next);
    },
    async setGrid(grid) {
      if (grid === "sixteen" && !deferred16GridEnabled()) {
        pushToast("info", t("grid.forkDisabled"));
        return;
      }
      // Growing the grid (1 → 4 → 9) must assign the remaining devices to the new empty
      // slots; otherwise only the slots carried over from the smaller grid would play.
      const slots = reconcileSlots(grid, state.layout.slots, state.devices);
      const sdSlot = state.sd.slot;
      if (sdSlot !== null && slots[sdSlot] !== state.layout.slots[sdSlot] && !(await closeSd())) return;
      const next: Layout = { grid, slots, fullscreenSlot: null };
      applyLayout(grid, slots);
      if (state.settings.autoLayout) {
        await store.updateSettings({ autoLayout: false });
      }
      await persistLayout(next);
    },
    async setAutoLayout(enabled) {
      await store.updateSettings({ autoLayout: enabled });
      if (enabled) {
        if (occupiedCount.value === 0) {
          autoFillGrid();
        } else {
          const grid = gridForCount(
            Math.max(1, Math.min(Math.max(occupiedCount.value, state.devices.length), 16)),
          );
          if (!(await sdFitsCapacity(GRID_CAPACITY[grid]))) return;
          applyLayout(grid, reconcileSlots(grid, state.layout.slots, state.devices));
          await persistLayout(state.layout);
        }
      }
    },
    setTileFullscreen(slot) {
      state.tileFullscreenSlot = slot;
    },
    async toggleAppFullscreen() {
      const response = await safeCall("window_set_fullscreen", { enabled: !state.appFullscreen });
      if (!response.ok) {
        pushToast("error", t("toast.fullscreenFailed"));
        return;
      }
      state.appFullscreen = response.value.fullscreen;
    },
    async retryTile(slot) {
      const device = deviceAtSlot(slot);
      const tile = tileAt(slot);
      if (!device) return;
      if (state.sd.slot === slot && !(await closeSd())) return;
      // C17: an explicit reconnect (tile toolbar, stalled banner) must replace the session.
      // A *stalled* controller is neither closed nor terminated — its transport is still
      // "healthy" as far as every API knows — so reusing it would keep showing the frozen
      // picture. Tear it down first; `CameraTile` then opens a fresh session and capability.
      const existing = controllers.get(slot);
      if (existing) {
        controllers.delete(slot);
        void existing.close();
      }
      tile.stallSeconds = 0;
      tile.attempt += 1;
      // An explicit retry always gets a fresh controller/session (a terminated controller
      // has already released its engine connection and must not be reused).
      bumpPlaybackEpoch();
      if (device.state === "online" && !device.capabilities.h265) {
        startTile(slot, "reconnecting");
        return;
      }
      tile.phase = "reconnecting";
      const response = await safeCall("device_reconnect", { deviceId: device.id });
      if (!response.ok) {
        tile.phase = "error";
        tile.failure = device.state === "offline" ? "device_offline" : "device_error";
        pushToast("error", describeFailure(response.error));
        return;
      }
      updateDevice(response.value);
      startTile(slot, "connecting");
      if (response.value.state === "online") pushToast("success", t("toast.deviceRecovered"));
    },
    async stopTile(slot) {
      const tile = tileAt(slot);
      if (!tile.deviceId) return;
      if (state.sd.slot === slot && !(await closeSd())) return;
      clearTileTimer(slot);
      tile.phase = "stopped";
      const controller = controllers.get(slot);
      controllers.delete(slot);
      void controller?.close();
    },
    resumeTile(slot) {
      startTile(slot);
    },
    toggleMute(slot) {
      const tile = tileAt(slot);
      tile.muted = !tile.muted;
      void controllers.get(slot)?.setMuted(tile.muted);
    },
    attachController(slot, controller) {
      const existing = controllers.get(slot);
      if (existing && existing !== controller) {
        const sameSession =
          !existing.isClosed() &&
          !existing.isTerminated() &&
          existing.diagnostics().streamId === controller.diagnostics().streamId;
        if (sameSession) {
          // Same logical tile/session, replacement element: rebind the existing controller
          // and discard the redundant one instead of tearing the session down.
          existing.rebindVideo(controller.videoElement());
          void controller.close();
          return;
        }
        // Genuine session replacement: close the old controller (its diagnostics entry is
        // removed by close()).
        void existing.close();
      }
      controllers.set(slot, controller);
    },

    getController(slot) {
      return controllers.get(slot) ?? null;
    },

    liveDiagnostics() {
      const out: ReturnType<TileController["diagnostics"]>[] = [];
      for (const controller of controllers.values()) {
        // A terminated controller has no live session (it released its engine connection);
        // it stays in the map only so the error tile can be inspected/retried.
        if (!controller.isClosed() && !controller.isTerminated()) out.push(controller.diagnostics());
      }
      return out;
    },
    detachController(slot, controller) {
      if (controllers.get(slot) === controller) controllers.delete(slot);
    },
    setTilePlayback(slot, patch) {
      // A controller may report after its tile was unmounted by a grid change; never let
      // that create a sparse array (the renderer would iterate holes).
      if (!hasSlot(slot)) return;
      const tile = tileAt(slot);
      if (patch.phase !== undefined) {
        // C16g: a codec terminal state outranks a generic error for the same tile.
        //
        // The controller publishes `unsupported` (the honest "this machine cannot decode
        // H.265" state, with its remedy) and then invokes `onTerminal` with the code. Any
        // caller that turns that into a plain `error` would replace the owner's only
        // actionable message with "video unavailable" — which is exactly how the H.265
        // failure stayed invisible. So once a tile is in a codec terminal state, only an
        // explicit restart (a non-error phase, e.g. `connecting`) may leave it.
        const codecTerminal = tile.phase === "unsupported" && tile.codec !== null;
        if (!(codecTerminal && patch.phase === "error")) tile.phase = patch.phase;
      }
      if (patch.transport !== undefined) tile.transport = patch.transport;
      if (patch.playing !== undefined) tile.playing = patch.playing;
      if (patch.frames !== undefined) tile.frames = patch.frames;
      if (patch.firstFrameMs !== undefined) tile.firstFrameMs = patch.firstFrameMs;
      if (patch.audioState !== undefined) tile.audioState = patch.audioState;
      if (patch.errorCode !== undefined) tile.errorCode = patch.errorCode;
      if (patch.fallbackCount !== undefined) tile.fallbackCount = patch.fallbackCount;
      // C16g: a measured codec, and the bounded reconnect attempt the tile is on.
      if (patch.codec !== undefined) tile.codec = patch.codec;
      if (patch.attempt !== undefined) tile.attempt = patch.attempt;
      // C17: seconds without a new frame while stalled; cleared as soon as frames resume.
      if (patch.stallSeconds !== undefined && patch.stallSeconds !== null) {
        tile.stallSeconds = patch.stallSeconds;
      }
    },
    async takeSnapshot(slot) {
      const device = deviceAtSlot(slot);
      if (!device) return;
      const response = await safeCall("snapshot_take", { streamId: device.id });
      if (!response.ok) {
        if (response.error.code === "not_picked") {
          pushToast("info", t("toast.snapshotNeedsDir"));
        } else {
          pushToast("error", describeFailure(response.error));
        }
        return;
      }
      pushToast("success", t("toast.snapshotSaved", { path: response.value.path }));
    },
    async toggleRecording(slot) {
      const device = deviceAtSlot(slot);
      if (!device) return;
      const streamId = streamIdForTile(tileAt(slot)) ?? device.id;
      const active = state.recordings.some((recording) => recording.streamId === streamId);
      if (active) {
        const response = await safeCall("recording_stop", { streamId });
        if (!response.ok) {
          pushToast("error", describeFailure(response.error));
          await refreshRecordings();
          return;
        }
        await refreshRecordings();
        if (response.value.complete) {
          pushToast("success", t("toast.recordingSaved", { path: response.value.path }));
        } else {
          pushToast("warning", t("toast.recordingIncomplete", { reason: response.value.reason }));
        }
        return;
      }
      const response = await safeCall("recording_start", { streamId, tile: slot });
      if (!response.ok) {
        if (response.error.code === "not_picked") {
          pushToast("info", t("toast.recordingNeedsDir"));
        } else if (
          response.error.code === "invalid_argument" &&
          String((response.error.detail as { reason?: string }).reason ?? "") === "budget_exhausted"
        ) {
          pushToast("warning", t("toast.recordingBudget"));
        } else {
          pushToast("error", describeFailure(response.error));
        }
        return;
      }
      await refreshRecordings();
      startRecordingPoll();
      pushToast("success", t("toast.recordingStarted"));
    },
    refreshRecordings,
    releaseTile,
    async openSd(slot) {
      const tile = state.tiles[slot];
      const streamId = tile && streamIdForTile(tile);
      if (!streamId || !state.devices.find((device) => device.id === streamId)?.capabilities.sdPlayback) return;
      const request = ++sdOpenRequest;
      const previous = state.sd;
      if (previous.slot === slot && previous.streamId === streamId && !previous.closing && previous.phase !== "error") return;
      if (previous.open && !(await finishSd())) return;
      if (request !== sdOpenRequest || state.tiles[slot] !== tile || streamIdForTile(tile) !== streamId) return;
      state.sd = { ...emptySd(), open: true, slot, streamId, phase: "loading" };
      const sd = state.sd;
      const response = await safeCall("sd_timeline", { streamId });
      if (state.sd !== sd) return;
      if (!response.ok || response.value.streamId !== streamId) {
        sd.phase = "error";
        sd.error = !response.ok ? sdFailure(response.error) ?? "sd.error" : "sd.error";
        return;
      }
      sd.segments = response.value.segments;
      sd.days = response.value.days;
      sd.phase = "ready";
    },
    closeSd,
    retrySdSwap,
    sdHasVideo,
    sdSeek: seekSd,
    openCameraControls,
    closeCameraControls,
    cameraPtz,
    cameraPower,
    async dualLensSwitch(slot, lens) {
      const device = deviceAtSlot(slot);
      if (!device) return;
      if (state.sd.slot === slot && !(await closeSd())) return;
      const response = await safeCall("dual_lens_switch", { streamId: device.id, lens });
      if (!response.ok) {
        pushToast("error", describeFailure(response.error));
        return;
      }
      const tile = tileAt(slot);
      // Open the lens stream the core selected (lens-suffixed engine id), not the main id.
      tile.activeStreamId = response.value.activeStreamId;
      tile.lens = response.value.lens;
      state.layout = { ...state.layout };
      if (tile.deviceId) {
        const controller = controllers.get(slot);
        if (controller) {
          void controller.close();
          controllers.delete(slot);
        }
        tile.phase = "idle";
        startTile(slot, "connecting");
      }
    },
    deviceReconnect: async (deviceId: string): Promise<void> => {
      const response = await safeCall("device_reconnect", { deviceId });
      if (!response.ok) {
        pushToast("error", describeFailure(response.error));
        return;
      }
      updateDevice(response.value);
      if (response.value.state === "online") pushToast("success", t("toast.deviceRecovered"));
    },
    async switchAccount(accountId) {
      // Control targets are session-scoped: the panel must not survive into another
      // account's id namespace.
      closeCameraControls();
      // The old account's sessions and engine registrations are revoked by the switch; a
      // drawer request that answers late must not update the new account's device.
      invalidateSd();
      const response = await safeCall("account_switch", { accountId });
      if (!response.ok) {
        pushToast("error", describeFailure(response.error));
        return;
      }
      state.account = response.value;
      await refreshDevices();
      pushToast("success", t("toast.accountSwitched"));
    },
    async relogin() {
      // C16: a QR session is the only real login path; `switchAccount` cannot mint one.
      await startLogin();
    },
    async logout() {
      resetLogin();
      closeCameraControls();
      // Logout revokes the engine registrations; drop the drawer before the reply arrives.
      invalidateSd();
      const response = await safeCall("account_logout", {});
      if (!response.ok) {
        pushToast("error", describeFailure(response.error));
        return;
      }
      state.account = response.value;
      state.devices = [];
      state.devicePhase = "ready";
      state.layout = { ...DEFAULT_LAYOUT, slots: [...DEFAULT_LAYOUT.slots] };
      syncTiles();
      pushToast("success", t("toast.loggedOut"));
    },
    async updateSettings(patch) {
      await persistSettings(patch, true);
    },
    async setLocale(locale) {
      await persistSettings({ locale }, true);
    },
    async setTheme(theme) {
      await persistSettings({ theme }, true);
    },
    async zoomBy(delta) {
      const next = state.settings.zoomPercent + delta;
      if (next > 140) {
        pushToast("info", t("toast.zoomLimit"));
        return;
      }
      if (next < 80) {
        pushToast("info", t("toast.zoomMin"));
        return;
      }
      await persistSettings({ zoomPercent: next }, false);
    },
    async resetZoom() {
      await persistSettings({ zoomPercent: 100 }, false);
    },
    async pickDir(kind) {
      const response = await safeCall("snapshot_dir_pick", { kind });
      if (!response.ok) {
        if (response.error.code !== "cancelled") pushToast("error", describeFailure(response.error));
        return;
      }
      const picked: PickedDir = response.value;
      await store.updateSettings(
        kind === "snapshot" ? { snapshotDir: picked.path } : { recordingDir: picked.path },
      );
    },
    deferredFeature(featureKey) {
      pushToast("info", t("toast.deferred", { feature: t(featureKey) }));
    },
    dismissBanner(id) {
      // C16d R1: dismiss only the banner the user closed. The engine notice keeps its
      // existing (id-less) contract; the refresh-failure banner is the new per-id case.
      if (id === "devices") state.deviceBannerDismissed = true;
      else state.engineBannerDismissed = true;
    },
    dismissToast,
    describeFailure,
    dispose() {
      for (const controller of controllers.values()) void controller.close();
      controllers.clear();
      for (const timer of tileTimers.values()) clearTimeout(timer);
      for (const timer of toastTimers.values()) clearTimeout(timer);
      tileTimers.clear();
      toastTimers.clear();
      if (enginePoll) clearInterval(enginePoll);
      enginePoll = null;
      stopRecordingPoll();
      stopLoginPoll();
    },
  };

  // E2E reads diagnostics through the live store controllers, never through a retained
  // registry: a closed controller cannot look decoded.
  (
    globalThis as unknown as { __CAMDECK_E2E_LIVE_DIAGNOSTICS__?: () => unknown }
  ).__CAMDECK_E2E_LIVE_DIAGNOSTICS__ = () => store.liveDiagnostics();

  return store;
}
