/**
 * UI test fixtures (synthetic; no real account, device or camera data).
 *
 * These feed the fake IPC client used by component tests. They must satisfy the same
 * schemas the production client validates (`src/ipc/validate.ts`); the contract test also
 * validates the Rust-generated fixture, so the UI tests and the wire contract stay in
 * sync from both directions.
 */
import type {
  AboutInfo,
  Account,
  AppOrigin,
  Device,
  DeviceList,
  EngineStatus,
  Layout,
  Settings,
} from "../src/ipc/types";

function caps(overrides: Partial<Device["capabilities"]> = {}): Device["capabilities"] {
  return {
    ptz: false,
    dualLens: false,
    sdPlayback: false,
    audio: false,
    talk: false,
    h265: false,
    snapshot: false,
    recording: false,
    ...overrides,
  };
}

export const fixtureDevices: Device[] = [
  {
    id: "fixture-cam-a",
    // Camera controls (#36): opaque, session-scoped targets. The playback stream id is a
    // different value, so tests fail if the UI ever sends `device.id` by mistake.
    controlId: "fixture-control-a",
    name: "Fixture camera A",
    model: "fixture.camera.h264",
    state: "online",
    capabilities: caps({ ptz: true, audio: true, snapshot: true, recording: true, sdPlayback: true }),
    lensCount: 1,
    shared: false,
  },
  {
    id: "fixture-cam-b",
    // Dual lens, no PTZ: the same single trigger is the power-only control.
    controlId: "fixture-control-b",
    name: "Fixture camera B",
    model: "fixture.camera.dual",
    state: "online",
    capabilities: caps({ dualLens: true, audio: true, snapshot: true }),
    lensCount: 2,
    shared: false,
  },
  {
    id: "fixture-cam-c",
    controlId: "fixture-control-c",
    name: "Fixture camera C",
    model: "fixture.camera.h264",
    state: "offline",
    capabilities: caps({ ptz: true }),
    lensCount: 1,
    shared: false,
  },
  {
    id: "fixture-cam-d",
    controlId: "fixture-control-d",
    name: "Fixture camera D",
    model: "fixture.camera.h264",
    state: "error",
    capabilities: caps({ snapshot: true }),
    lensCount: 1,
    shared: false,
  },
  {
    id: "fixture-cam-e",
    controlId: "fixture-control-e",
    name: "Fixture camera E (H.265)",
    model: "fixture.camera.h265",
    state: "online",
    capabilities: caps({ h265: true, audio: true, snapshot: true }),
    lensCount: 1,
    shared: false,
  },
  {
    id: "fixture-cam-f",
    // Shared (read-only) slot: no control target, so no camera-controls trigger.
    name: "Fixture doorbell F",
    model: "fixture.doorbell",
    state: "online",
    capabilities: caps({ audio: true, snapshot: true }),
    lensCount: 1,
    shared: true,
  },
];

export const fixtureAccount: Account = {
  accountId: "fixture-account-01",
  displayName: "Fixture account",
  region: "cn",
  sharedDeviceCount: 1,
  authState: "valid",
};

export const fixtureDeviceList: DeviceList = {
  devices: fixtureDevices,
  account: fixtureAccount,
  fetchedAtMs: 1_765_000_000_000,
  source: "mock",
};

export const fixtureLayout: Layout = {
  grid: "four",
  slots: [null, null, null, null],
  fullscreenSlot: null,
};

export const fixtureSettings: Settings = {
  locale: "zh_cn",
  theme: "dark",
  defaultMuted: true,
  rememberLayout: true,
  autoLayout: true,
  zoomPercent: 100,
  snapshotDir: null,
  recordingDir: null,
  deviceOrder: [],
};

export const fixtureEngine: EngineStatus = {
  state: "ready",
  reason: null,
  port: 39201,
};

export const fixtureOrigin: AppOrigin = {
  origin: "http://127.0.0.1:4317",
  scheme: "http",
  host: "127.0.0.1",
  port: 4317,
  allocation: "ephemeral",
};

export const fixtureAbout: AboutInfo = {
  appName: "CamDeck Fork",
  appVersion: "0.1.0-dev.1",
  appChannel: "mock-preview",
  upstream: {
    repository: "fixture/upstream",
    tag: "v0.4.4",
    commit: "1".repeat(40),
    recordedAt: "2026-12-07T05:12:00Z",
  },
  engine: {
    repository: "fixture/engine",
    baseCommit: "2".repeat(40),
    baseCommitFile: "2".repeat(40),
    baseCommitMatchesLock: true,
    patchPath: "engine_patch/fixture.patch",
    patchSha256: "3".repeat(64),
    patchLockSha256: "3".repeat(64),
    patchHashMatchesLock: true,
    license: "MIT",
  },
  features: {
    total: 45,
    implemented: 41,
    absent: 4,
    deferred: 9,
    required: 33,
    notApplicable: 3,
    gridSixteenForkOnly: true,
  },
  player: {
    primary: "MSE H.264 (fMP4 fetch -> MediaSource)",
    fallback: "WebRTC H.264 (bounded, once per open)",
    audio: "WebRTC PCMA/PCMU audio-only consumer, muted by default",
    nativeBackend: false,
    adr: "docs/adr/0004-player-decision.md",
    integratedBy: "C08",
  },
  dataSource: "mock",
};
