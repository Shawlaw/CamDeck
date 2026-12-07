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
export type Region = "cn" | "de" | "i2" | "ru" | "sg" | "us";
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

export interface Settings {
  locale: Locale;
  theme: Theme;
  defaultMuted: boolean;
  rememberLayout: boolean;
  autoLayout: boolean;
  zoomPercent: number;
  snapshotDir: string | null;
  recordingDir: string | null;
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

/** Bounded playback statistics sample reported to the local core (C14 input). */
export interface PlayerStats {
  transport: PlaybackTransport | null;
  firstFrameMs: number | null;
  presentedFrames: number;
  decodedFrames: number;
  droppedFrames: number;
  width: number;
  height: number;
  audioState: PlayerAudioState;
  audioEnergy: number;
  capabilityExpiresAtMs: number | null;
  fallbackCount: number;
}

export interface StatsAccepted {
  accepted: boolean;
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
  | "internal";

export type ComponentName = "device_service" | "engine_supervisor" | "file_picker" | "ui_server";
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
}

export type CommandName = keyof IpcCommands;
export type CommandArgs<K extends CommandName> = IpcCommands[K]["args"];
export type CommandResult<K extends CommandName> = IpcCommands[K]["result"];

/** All command names, in the same order as the Rust `COMMANDS` list. */
export const COMMAND_NAMES: readonly CommandName[] = [
  "account_logout",
  "account_switch",
  "app_origin",
  "about_info",
  "device_list",
  "device_reconnect",
  "engine_status",
  "issue_capability",
  "layout_get",
  "layout_set",
  "report_player_stats",
  "settings_get",
  "settings_set",
  "shutdown",
  "snapshot_dir_pick",
  "window_set_fullscreen",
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
