// Synthetic loopback mock backend for the CamDeck web UI.
//
// This is the browser-side counterpart of the Rust shell's same-origin control API. It
// serves `POST /api/ipc` with the exact typed command surface, so the real UI code path
// (client.ts → LoopbackTransport) runs unchanged in Vite dev, in vitest integration tests
// and in the headless-Edge screenshot harness. No account, token, network or real camera
// data is involved: every device is a demo fixture and the About SHAs are read from the
// repository pins (see pins.mjs).
//
// Node-only file (uses node:fs via pins.mjs); never bundled into the app.

import { readPins } from "./pins.mjs";

export const DEMO_DEVICES = [
  {
    id: "demo-cam-01",
    name: "Demo camera A",
    model: "demo.camera.h264",
    state: "online",
    capabilities: {
      ptz: true,
      dualLens: false,
      sdPlayback: true,
      audio: true,
      talk: false,
      h265: false,
      snapshot: true,
      recording: true,
    },
    lensCount: 1,
    shared: false,
  },
  {
    id: "demo-cam-02",
    name: "Demo camera B",
    model: "demo.camera.dual",
    state: "online",
    capabilities: {
      ptz: false,
      dualLens: true,
      sdPlayback: false,
      audio: true,
      talk: false,
      h265: false,
      snapshot: true,
      recording: false,
    },
    lensCount: 2,
    shared: false,
  },
  {
    id: "demo-cam-03",
    name: "Demo camera C",
    model: "demo.camera.h264",
    state: "offline",
    capabilities: {
      ptz: true,
      dualLens: false,
      sdPlayback: false,
      audio: true,
      talk: false,
      h265: false,
      snapshot: false,
      recording: false,
    },
    lensCount: 1,
    shared: false,
  },
  {
    id: "demo-cam-04",
    name: "Demo camera D",
    model: "demo.camera.h264",
    state: "error",
    capabilities: {
      ptz: false,
      dualLens: false,
      sdPlayback: false,
      audio: true,
      talk: false,
      h265: false,
      snapshot: true,
      recording: false,
    },
    lensCount: 1,
    shared: false,
  },
  {
    id: "demo-cam-05",
    name: "Demo camera E (H.265)",
    model: "demo.camera.h265",
    state: "online",
    capabilities: {
      ptz: false,
      dualLens: false,
      sdPlayback: true,
      audio: true,
      talk: false,
      h265: true,
      snapshot: true,
      recording: false,
    },
    lensCount: 1,
    shared: false,
  },
  {
    id: "demo-cam-06",
    name: "Demo doorbell F",
    model: "demo.doorbell",
    state: "online",
    capabilities: {
      ptz: false,
      dualLens: false,
      sdPlayback: false,
      audio: true,
      talk: false,
      h265: false,
      snapshot: true,
      recording: false,
    },
    lensCount: 1,
    shared: true,
  },
  {
    id: "demo-cam-07",
    name: "Demo camera G",
    model: "demo.camera.h264",
    state: "online",
    capabilities: {
      ptz: true,
      dualLens: false,
      sdPlayback: true,
      audio: true,
      talk: false,
      h265: false,
      snapshot: true,
      recording: true,
    },
    lensCount: 1,
    shared: false,
  },
];

const GRID_CAPACITY = { one: 1, four: 4, nine: 9, sixteen: 16 };
const SCENARIOS = new Set([
  "ready",
  "loading",
  "engine_down",
  "auth_expired",
  "empty",
  "signed_out",
  // C16d: a live-shaped cloud refusal (business code + message), so the UI harness can
  // render the styled error state the owner saw as a generic `rejected`.
  "cloud_rejected",
]);
const ID_PATTERN = /^[A-Za-z0-9._:-]{1,128}$/;

export function demoAccount(authState = "valid") {
  return {
    accountId: "demo-account-01",
    displayName: "Demo account",
    region: "cn",
    sharedDeviceCount: 1,
    authState,
  };
}

const DEFAULT_SETTINGS = {
  locale: "zh_cn",
  theme: "dark",
  defaultMuted: true,
  rememberLayout: true,
  autoLayout: true,
  zoomPercent: 100,
  snapshotDir: null,
  recordingDir: null,
  // C25: the persisted camera order. Empty on a fresh mock profile, like the real shell.
  deviceOrder: [],
};

const DEFAULT_LAYOUT = {
  grid: "four",
  slots: [null, null, null, null],
  fullscreenSlot: null,
};

const clone = (value) => JSON.parse(JSON.stringify(value));

function invalid(field, reason) {
  return { ok: false, error: { code: "invalid_argument", detail: { field, reason } } };
}

function notPicked(kind) {
  return { ok: false, error: { code: "not_picked", detail: { kind } } };
}

function validateId(field, value) {
  if (typeof value !== "string" || !ID_PATTERN.test(value)) {
    return invalid(field, "invalid_characters");
  }
  return null;
}

function validateLayout(layout) {
  if (!layout || typeof layout !== "object" || Array.isArray(layout)) return invalid("layout", "invalid_shape");
  const capacity = GRID_CAPACITY[layout.grid];
  if (!capacity) return invalid("layout.grid", "unknown_variant");
  if (!Array.isArray(layout.slots) || layout.slots.length !== capacity) {
    return invalid("layout.slots", "capacity_mismatch");
  }
  for (const [index, slot] of layout.slots.entries()) {
    if (slot === null) continue;
    const failure = validateId(`layout.slots[${index}]`, slot);
    if (failure) return failure;
  }
  if (layout.fullscreenSlot !== null) {
    if (!Number.isInteger(layout.fullscreenSlot) || layout.fullscreenSlot >= capacity) {
      return invalid("layout.fullscreenSlot", "out_of_range");
    }
    if (layout.slots[layout.fullscreenSlot] === null) {
      return invalid("layout.fullscreenSlot", "empty_slot");
    }
  }
  return null;
}

function validateSettings(settings, pickedDirs, current) {
  if (!settings || typeof settings !== "object" || Array.isArray(settings)) {
    return invalid("settings", "invalid_shape");
  }
  if (!["zh_cn", "en_us"].includes(settings.locale)) return invalid("settings.locale", "unknown_variant");
  if (!["dark", "light"].includes(settings.theme)) return invalid("settings.theme", "unknown_variant");
  for (const key of ["defaultMuted", "rememberLayout", "autoLayout"]) {
    if (typeof settings[key] !== "boolean") return invalid(`settings.${key}`, "expected_boolean");
  }
  if (!Number.isInteger(settings.zoomPercent) || settings.zoomPercent < 80 || settings.zoomPercent > 140) {
    return invalid("settings.zoomPercent", "out_of_range");
  }
  // C25: same closed shape as Rust — opaque ids, unique, at most 64 entries. The reason
  // strings mirror the shell (`invalid` / `duplicate` / `too_many`).
  if (!Array.isArray(settings.deviceOrder)) {
    return invalid("settings.deviceOrder", "invalid_shape");
  }
  if (settings.deviceOrder.length > 64) {
    return invalid("settings.deviceOrder", "too_many");
  }
  const seenOrder = new Set();
  for (const id of settings.deviceOrder) {
    if (validateId("settings.deviceOrder", id)) return invalid("settings.deviceOrder", "invalid");
    if (seenOrder.has(id)) return invalid("settings.deviceOrder", "duplicate");
    seenOrder.add(id);
  }
  for (const [key, kind] of [
    ["snapshotDir", "snapshot"],
    ["recordingDir", "recording"],
  ]) {
    const value = settings[key];
    if (value === null) continue;
    if (typeof value !== "string" || value.length === 0 || value.length > 1024) {
      return invalid(`settings.${key}`, "invalid_shape");
    }
    if (!/^[A-Za-z]:[\\/]/.test(value) && !value.startsWith("/")) {
      return invalid(`settings.${key}`, "not_absolute");
    }
    if (value !== current[key] && !pickedDirs.has(value)) return notPicked(kind);
  }
  return null;
}

/**
 * Creates the mock backend.
 *
 * @param {{scenario?: string, origin?: string}} [options]
 */
export function createMockBackend(options = {}) {
  const pins = options.pins ?? readPins();
  let scenario = SCENARIOS.has(options.scenario) ? options.scenario : "ready";
  let origin = options.origin ?? "http://127.0.0.1:4317";
  const state = {
    devices: clone(DEMO_DEVICES),
    account: demoAccount(),
    layout: clone(DEFAULT_LAYOUT),
    settings: clone(DEFAULT_SETTINGS),
    pickedDirs: new Set(),
    fullscreen: false,
    shutdownCalls: 0,
    statsSamples: 0,
    qrPolls: 0,
    // C09b: active recordings by stream id, plus the last finalized result.
    recordings: new Map(),
    lastRecording: null,
    sdSeeks: 0,
    // C25: a scripted typed failure the next `sd_seek` calls answer until it is cleared. The
    // harness uses it to model the engine's definite two-step-seek statuses without changing
    // the normal path.
    sdSeekFailure: null,
    // C24: the read-only playback state `sd_playback_status` reports. The drawer queries it
    // after a failed picture swap; a scenario/test can script it to model a camera that
    // accepted a seek but never started the recording (`playback:false`/`seeking:true`).
    sdPlaybackStatus: { active: true, playback: false, seeking: false, speed: 1, positionOffsetMs: null },
  };

  function applyScenario(name) {
    scenario = name;
    if (name === "empty" || name === "cloud_rejected") {
      state.devices = [];
    } else {
      state.devices = clone(DEMO_DEVICES);
    }
    if (name === "auth_expired") {
      state.account = demoAccount("expired");
    } else if (name === "signed_out") {
      state.account = { ...demoAccount("signed_out"), displayName: "" };
      state.devices = [];
    } else if (name !== "empty" && name !== "cloud_rejected") {
      state.account = demoAccount("valid");
    }
  }

  applyScenario(scenario);

  function deviceList() {
    return {
      devices: state.devices.map(projectDevice),
      account: clone(state.account),
      fetchedAtMs: 1_765_000_000_000,
      source: "mock",
    };
  }

  // Camera-controls #36: the opaque, session-scoped physical control target. The mock
  // derives it the same way the UI treats it (an opaque string, never the playback stream
  // id) and never exposes it for shared (read-only) devices. The Rust core additionally
  // rotates it per login session; the synthetic preview does not need that.
  function demoControlId(device) {
    return `demo-control-${device.id}`;
  }

  function projectDevice(device) {
    const copy = clone(device);
    if (copy.shared) {
      delete copy.controlId;
    } else {
      copy.controlId = demoControlId(copy);
    }
    return copy;
  }

  function controlDevice(field, id) {
    if (!state.account || state.account.authState !== "valid") {
      return {
        ok: false,
        error: {
          code: "cloud",
          detail: {
            reason: state.account?.authState === "expired" ? "auth_expired" : "auth_required",
          },
        },
      };
    }
    const device = state.devices.find((entry) => !entry.shared && demoControlId(entry) === id);
    if (!device) {
      return {
        ok: false,
        error: { code: "invalid_argument", detail: { field, reason: "unknown_control_target" } },
      };
    }
    return { device };
  }

  /**
   * C16d R1: make the next N `device_list` calls fail without changing the loaded data.
   *
   * The refresh-failure path is the one that must NOT tear the wall down, so the harness needs
   * a way to fail a refresh while the grid is already up — switching to a scenario would
   * replace the device list and defeat the test.
   */
  let deviceListFailures = 0;

  function takeDeviceListFailure() {
    if (deviceListFailures <= 0) return null;
    deviceListFailures -= 1;
    return {
      ok: false,
      error: {
        code: "cloud",
        detail: { reason: "network", cloudClass: "network" },
      },
    };
  }

  function engineStatus() {
    if (scenario === "engine_down") {
      return { state: "error", reason: "unreachable", port: null };
    }
    return { state: "ready", reason: null, port: 39201 };
  }

  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

  // Closed request shapes: exact same allowlist as the Rust `expect_closed_object`
  // checks, so mock and shell reject unknown top-level fields identically.
  const payloadFields = {
    device_list: ["refresh"],
    device_reconnect: ["deviceId"],
    account_switch: ["accountId"],
    account_qr_poll: ["sessionId"],
    layout_set: ["layout"],
    settings_set: ["settings"],
    snapshot_dir_pick: ["kind"],
    window_set_fullscreen: ["enabled"],
    issue_capability: ["streamId", "scope"],
    report_player_stats: ["stats"],
    stream_open: ["streamId", "tile", "transport", "muted"],
    stream_close: ["tile"],
    stream_reconnect: ["tile"],
    snapshot_take: ["streamId"],
    recording_start: ["streamId", "tile"],
    recording_stop: ["streamId"],
    sd_timeline: ["streamId"],
    sd_seek: ["streamId", "timestampMs", "speed"],
    sd_live: ["streamId"],
    sd_playback_status: ["streamId"],
    ptz_move: ["streamId", "pan", "tilt", "zoom"],
    camera_power_set: ["deviceId", "on"],
    dual_lens_switch: ["streamId", "lens"],
    events_poll: ["afterSeq"],
  };
  const noArgCommands = new Set([
    "app_origin",
    "about_info",
    "account_logout",
    "account_qr_start",
    "account_session_status",
    "engine_status",
    "engine_start",
    "engine_stop",
    "layout_get",
    "settings_get",
    "recording_status",
    "player_diagnostics",
    "shutdown",
  ]);

  async function handle(command, payload = {}) {
    const isPlainObject = payload !== null && typeof payload === "object" && !Array.isArray(payload);
    if (noArgCommands.has(command)) {
      if (!isPlainObject || Object.keys(payload).length > 0) return invalid("payload", "unknown_field");
    } else if (payloadFields[command]) {
      const allowed = payloadFields[command];
      const keys = isPlainObject ? Object.keys(payload) : [];
      if (keys.some((key) => !allowed.includes(key))) return invalid("payload", "unknown_field");
    }
    switch (command) {
      case "app_origin": {
        const url = new URL(origin);
        return {
          ok: true,
          data: {
            origin,
            scheme: url.protocol.replace(":", ""),
            host: url.hostname,
            port: Number(url.port || 80),
            allocation: "ephemeral",
          },
        };
      }
      case "about_info":
        return { ok: true, data: { ...clone(pins), dataSource: scenario === "empty" ? "mock" : "mock" } };
      case "account_session_status":
        return {
          ok: true,
          data: {
            signedIn: state.account?.authState === "valid",
            account: state.account?.authState === "valid" ? clone(state.account) : null,
            region: "cn",
          },
        };
      case "account_qr_start":
        state.qrPolls = 0;
        return {
          ok: true,
          data: {
            sessionId: "mock-qr-session-0001",
            qrPngUrl: "/api/qr/mock-qr-session-0001.png",
            expiresAtMs: Date.now() + 240000,
          },
        };
      case "account_qr_poll": {
        if (payload?.sessionId !== "mock-qr-session-0001") return invalid("sessionId", "unknown");
        state.qrPolls += 1;
        if (state.qrPolls === 1) {
          return { ok: true, data: { state: "pending", failure: null, detail: null, account: null } };
        }
        state.account = demoAccount("valid");
        state.devices = clone(DEMO_DEVICES);
        return {
          ok: true,
          data: { state: "confirmed", failure: null, detail: null, account: clone(state.account) },
        };
      }
      case "device_list": {
        if (scenario === "loading") await sleep(1500);
        // C16d R1: a scripted *refresh* failure that leaves the loaded list intact.
        const injected = takeDeviceListFailure();
        if (injected) return injected;
        // C16d: a refused list is a typed cloud error with the Xiaomi business code, never
        // a silent empty list. Synthetic code/message only.
        if (scenario === "cloud_rejected") {
          return {
            ok: false,
            error: {
              code: "cloud",
              detail: {
                reason: "rejected",
                cloudCode: 70016,
                message: "rejected by risk control",
              },
            },
          };
        }
        return { ok: true, data: deviceList() };
      }
      case "device_reconnect": {
        const failure = validateId("deviceId", payload?.deviceId);
        if (failure) return failure;
        const device = state.devices.find((entry) => entry.id === payload.deviceId);
        if (!device) return invalid("deviceId", "unknown");
        device.state = "online";
        return { ok: true, data: projectDevice(device) };
      }
      case "account_switch": {
        const failure = validateId("accountId", payload?.accountId);
        if (failure) return failure;
        if (!["demo-account-01", "demo-account-02"].includes(payload.accountId)) {
          return invalid("accountId", "unknown");
        }
        state.account =
          payload.accountId === "demo-account-01"
            ? demoAccount("valid")
            : { ...demoAccount("valid"), accountId: "demo-account-02", displayName: "Demo account 2", region: "sg", sharedDeviceCount: 0 };
        state.devices =
          payload.accountId === "demo-account-01"
            ? clone(DEMO_DEVICES)
            : clone(DEMO_DEVICES.filter((device) => device.id === "demo-cam-05"));
        if (scenario === "auth_expired" || scenario === "signed_out") scenario = "ready";
        return { ok: true, data: clone(state.account) };
      }
      case "account_logout": {
        state.account = { ...demoAccount("signed_out"), displayName: "" };
        state.devices = [];
        return { ok: true, data: clone(state.account) };
      }
      case "engine_status":
        return { ok: true, data: engineStatus() };
      case "layout_get":
        return { ok: true, data: clone(state.layout) };
      case "layout_set": {
        const failure = validateLayout(payload?.layout);
        if (failure) return failure;
        state.layout = clone(payload.layout);
        return { ok: true, data: clone(state.layout) };
      }
      case "settings_get":
        return { ok: true, data: clone(state.settings) };
      case "settings_set": {
        const failure = validateSettings(payload?.settings, state.pickedDirs, state.settings);
        if (failure) return failure;
        state.settings = clone(payload.settings);
        return { ok: true, data: clone(state.settings) };
      }
      case "snapshot_dir_pick": {
        const kind = payload?.kind;
        if (!["snapshot", "recording"].includes(kind)) return invalid("kind", "unknown_variant");
        const path =
          kind === "snapshot"
            ? "C:\\CamDeckDemo\\snapshots"
            : "C:\\CamDeckDemo\\recordings";
        state.pickedDirs.add(path);
        return { ok: true, data: { path, kind } };
      }
      case "window_set_fullscreen": {
        if (typeof payload?.enabled !== "boolean") return invalid("enabled", "expected_boolean");
        state.fullscreen = payload.enabled;
        return { ok: true, data: { fullscreen: state.fullscreen } };
      }
      case "shutdown": {
        state.shutdownCalls += 1;
        return { ok: true, data: { accepted: true } };
      }
      case "issue_capability": {
        const failure = validateId("streamId", payload?.streamId);
        if (failure) return failure;
        if (!["playback", "audio"].includes(payload?.scope)) {
          return invalid("scope", "unknown_variant");
        }
        return {
          ok: true,
          data: {
            streamId: payload.streamId,
            scope: payload.scope,
            token: `mock-capability-${payload.scope}-${payload.streamId}`,
            expiresAtMs: 1_765_000_060_000,
          },
        };
      }
      case "engine_start":
      case "engine_stop":
        return { ok: true, data: engineStatus() };
      case "stream_open": {
        const failure = validateId("streamId", payload?.streamId);
        if (failure) return failure;
        if (!Number.isInteger(payload?.tile) || payload.tile < 0 || payload.tile > 15) {
          return invalid("tile", "out_of_range");
        }
        const transport = payload?.transport ?? "mse";
        if (!["mse", "webrtc"].includes(transport)) return invalid("transport", "unknown_variant");
        // C16g: the core measures the codec from the engine; the mock backend has no engine,
        // so it reports the honest "not measured" default (H.264 baseline), which is what the
        // demo devices actually are. It never claims H.265.
        const demo = DEMO_DEVICES.find((device) => device.id === payload.streamId) ?? null;
        const codec = demo?.capabilities?.h265
          ? {
              family: "h265",
              codecString: "hvc1.1.6.L153.B0",
              mseMime: 'video/mp4; codecs="hvc1.1.6.L153.B0"',
              probed: true,
            }
          : {
              family: "h264",
              codecString: "avc1.42E01E",
              mseMime: 'video/mp4; codecs="avc1.42E01E"',
              probed: true,
            };
        return {
          ok: true,
          data: {
            streamId: payload.streamId,
            tile: payload.tile,
            transport,
            accepted: true,
            codec,
          },
        };
      }
      case "stream_close": {
        if (!Number.isInteger(payload?.tile)) return invalid("tile", "expected_integer");
        // Mirror the core: tile close finalizes the tile's recording even without a player
        // session (C09B-R04), releasing the budget slot.
        const entry = [...state.recordings.entries()].find(([, value]) => value.tile === payload.tile);
        if (entry) {
          const [streamId, active] = entry;
          state.recordings.delete(streamId);
          state.lastRecording = {
            streamId,
            tile: payload.tile,
            path: `C:\\CamDeckDemo\\recordings\\mock-${streamId}.mp4`,
            bytes: 262144,
            durationMs: 5000,
            complete: true,
            reason: "tile_closed",
          };
          void active;
        }
        return { ok: true, data: { tile: payload.tile, accepted: true } };
      }
      case "stream_reconnect":
        if (!Number.isInteger(payload?.tile)) return invalid("tile", "expected_integer");
        return {
          ok: true,
          data: { tile: payload.tile, attempt: 1, delayMs: 500, terminal: false, accepted: true },
        };
      case "snapshot_take": {
        const failure = validateId("streamId", payload?.streamId);
        if (failure) return failure;
        const dir =
          state.settings.snapshotDir ??
          [...state.pickedDirs].find((entry) => entry.toLowerCase().includes("snapshot")) ??
          null;
        if (!dir) return { ok: false, error: { code: "not_picked", detail: { kind: "snapshot" } } };
        return {
          ok: true,
          data: {
            streamId: payload.streamId,
            path: `${dir}\\\\mock-${payload.streamId}.jpg`,
            bytes: 24576,
            takenAtMs: 1_765_000_000_000,
          },
        };
      }
      case "recording_start": {
        const failure = validateId("streamId", payload?.streamId);
        if (failure) return failure;
        if (!Number.isInteger(payload?.tile) || payload.tile < 0 || payload.tile > 15) {
          return invalid("tile", "out_of_range");
        }
        const dir =
          state.settings.recordingDir ??
          [...state.pickedDirs].find((entry) => entry.toLowerCase().includes("recording")) ??
          // The synthetic preview has no native picker; use a clearly synthetic default.
          "C:\\CamDeckDemo\\recordings";
        if (state.recordings.has(payload.streamId)) return invalid("streamId", "already_recording");
        if ([...state.recordings.values()].some((entry) => entry.tile === payload.tile)) {
          return invalid("tile", "already_recording");
        }
        if (state.recordings.size >= 2) return invalid("recording", "budget_exhausted");
        state.recordings.set(payload.streamId, {
          tile: payload.tile,
          startedAtMs: 1_765_000_000_000,
          bytes: 0,
        });
        return {
          ok: true,
          data: {
            streamId: payload.streamId,
            tile: payload.tile,
            startedAtMs: 1_765_000_000_000,
            maxConcurrent: 2,
          },
        };
      }
      case "recording_stop": {
        const failure = validateId("streamId", payload?.streamId);
        if (failure) return failure;
        const active = state.recordings.get(payload.streamId);
        if (!active) return invalid("streamId", "not_recording");
        state.recordings.delete(payload.streamId);
        const dir =
          state.settings.recordingDir ??
          [...state.pickedDirs].find((entry) => entry.toLowerCase().includes("recording")) ??
          "C:\\\\Fixture\\\\recordings";
        state.lastRecording = {
          streamId: payload.streamId,
          tile: active.tile,
          path: `${dir}\\\\mock-${payload.streamId}.mp4`,
          bytes: 262144,
          durationMs: 5000,
          complete: true,
          reason: "clean_stop",
        };
        return { ok: true, data: clone(state.lastRecording) };
      }
      case "recording_status": {
        const active = [...state.recordings.entries()].map(([streamId, entry]) => ({
          streamId,
          tile: entry.tile,
          startedAtMs: entry.startedAtMs,
          bytes: entry.bytes,
        }));
        return {
          ok: true,
          data: { maxConcurrent: 2, active, last: state.lastRecording ? clone(state.lastRecording) : null },
        };
      }
      case "sd_timeline": {
        const failure = validateId("streamId", payload?.streamId);
        if (failure) return failure;
        return {
          ok: true,
          data: {
            streamId: payload.streamId,
            days: ["2023-11-14"],
            segments: [
              { startMs: 1_700_000_000_000, endMs: 1_700_000_060_000, durationMs: 60_000, kind: 1 },
              { startMs: 1_700_000_120_000, endMs: 1_700_000_180_000, durationMs: 60_000, kind: 1 },
            ],
          },
        };
      }
      case "sd_seek": {
        const failure = validateId("streamId", payload?.streamId);
        if (failure) return failure;
        if (![1, 4, 16].includes(payload?.speed)) return invalid("speed", "unsupported");
        if (!Number.isInteger(payload?.timestampMs) || payload.timestampMs <= 0) {
          return invalid("timestampMs", "out_of_range");
        }
        // C25: the harness can script the engine's definite two-step-seek failure. It answers
        // every seek until cleared; the normal acknowledgement is unchanged when null.
        if (state.sdSeekFailure) return { ok: false, error: clone(state.sdSeekFailure) };
        state.sdSeeks += 1;
        return {
          ok: true,
          data: {
            streamId: payload.streamId,
            timestampMs: payload.timestampMs,
            speed: payload.speed,
            fileStartMs: 1_700_000_000_000,
            offsetMs: 1200,
            accepted: true,
          },
        };
      }
      case "sd_live": {
        const failure = validateId("streamId", payload?.streamId);
        if (failure) return failure;
        return { ok: true, data: { streamId: payload.streamId, accepted: true } };
      }
      case "sd_playback_status": {
        const failure = validateId("streamId", payload?.streamId);
        if (failure) return failure;
        return {
          ok: true,
          data: { streamId: payload.streamId, ...clone(state.sdPlaybackStatus) },
        };
      }
      case "ptz_move": {
        // Camera-controls #36: the id is the opaque control target, and only one finite
        // single axis is a direction (mirrors the Rust core, which refuses it again).
        const control = controlDevice("streamId", payload?.streamId);
        if (!control.device) return control;
        for (const field of ["pan", "tilt", "zoom"]) {
          if (typeof payload?.[field] !== "number" || payload[field] < -1 || payload[field] > 1) {
            return invalid(field, "out_of_range");
          }
        }
        if (payload.zoom !== 0) return invalid("zoom", "unsupported_control");
        if (payload.pan !== 0 && payload.tilt !== 0) {
          return invalid("pan", "single_axis_required");
        }
        if (!control.device.capabilities.ptz) return invalid("streamId", "unsupported_control");
        return { ok: true, data: { streamId: payload.streamId, accepted: true } };
      }
      case "camera_power_set": {
        const control = controlDevice("deviceId", payload?.deviceId);
        if (!control.device) return control;
        if (typeof payload?.on !== "boolean") return invalid("on", "expected_boolean");
        // An acknowledgement only: the mock never claims the camera is now on/off.
        return { ok: true, data: { accepted: true } };
      }
      case "dual_lens_switch": {
        const failure = validateId("streamId", payload?.streamId);
        if (failure) return failure;
        if (payload?.lens !== 0 && payload?.lens !== 1) return invalid("lens", "out_of_range");
        return {
          ok: true,
          data: {
            streamId: payload.streamId,
            activeStreamId: payload.lens === 1 ? `${payload.streamId}-lens1` : payload.streamId,
            lens: payload.lens,
            accepted: true,
          },
        };
      }
      case "events_poll":
        if (!Number.isInteger(payload?.afterSeq) || payload.afterSeq < 0) {
          return invalid("afterSeq", "expected_integer");
        }
        return {
          ok: true,
          data: { events: [], nextSeq: payload.afterSeq, resyncRequired: false, oldestSeq: null },
        };
      case "player_diagnostics": {
        // C17: the mock backend keeps the read-side contract intact (empty tail, no
        // samples) instead of inventing diagnostics evidence.
        return { ok: true, data: { logFile: "player-diagnostics.log", lines: [], stats: [] } };
      }
      case "report_player_stats": {
        const stats = payload?.stats;
        if (!stats || typeof stats !== "object" || Array.isArray(stats)) {
          return invalid("stats", "invalid_shape");
        }
        const counters = ["presentedFrames", "decodedFrames", "droppedFrames", "width", "height", "videoWidth", "videoHeight", "fallbackCount", "replacements", "replacementSeq"];
        for (const key of counters) {
          if (!Number.isInteger(stats[key]) || stats[key] < 0) {
            return invalid(`stats.${key}`, "expected_integer");
          }
        }
        if (stats.fallbackCount > 1) return invalid("stats.fallbackCount", "out_of_range");
        for (const key of ["replacements", "replacementSeq"]) {
          if (stats[key] > 1000000) return invalid(`stats.${key}`, "out_of_range");
        }
        if (stats.replacementResult !== null && !["swapped", "failed", "refused", "skipped"].includes(stats.replacementResult)) {
          return invalid("stats.replacementResult", "unknown_variant");
        }
        if (stats.replacementReason !== null && !(typeof stats.replacementReason === "string" && /^[a-z][a-z_]{0,31}$/.test(stats.replacementReason))) {
          return invalid("stats.replacementReason", "invalid_characters");
        }
        if (typeof stats.audioEnergy !== "number" || !(stats.audioEnergy >= 0 && stats.audioEnergy <= 1)) {
          return invalid("stats.audioEnergy", "out_of_range");
        }
        state.statsSamples += 1;
        return { ok: true, data: { accepted: true } };
      }
      default:
        return invalid("command", "unknown");
    }
  }

  return {
    handle,
    setScenario(name) {
      if (!SCENARIOS.has(name)) throw new Error(`unknown mock scenario ${name}`);
      applyScenario(name);
    },
    /** C16d R1 harness hook: fail the next `count` device-list calls, keeping the data. */
    failNextDeviceLists(count = 1) {
      deviceListFailures = Math.max(0, count);
    },
    /**
     * C25 harness hook: answer `device_list` in a different order (the cloud's ordering
     * changes on every launch). Unknown ids are ignored and unlisted devices keep their
     * relative position after the scripted ones.
     */
    setDeviceOrder(ids = []) {
      const byId = new Map(state.devices.map((device) => [device.id, device]));
      const ordered = [];
      for (const id of ids) {
        const device = byId.get(id);
        if (!device) continue;
        ordered.push(device);
        byId.delete(id);
      }
      for (const device of state.devices) {
        if (byId.has(device.id)) ordered.push(device);
      }
      state.devices = ordered;
    },
    /** C24 harness hook: script what `sd_playback_status` reports (a partial update). */
    setSdPlaybackStatus(next = {}) {
      state.sdPlaybackStatus = { ...state.sdPlaybackStatus, ...next };
    },
    /**
     * C25 harness hook: answer every `sd_seek` with this typed failure until cleared.
     * Pass a `{ code, detail }` object (the IPC error payload) or `null` to clear it.
     */
    setSdSeekFailure(failure = null) {
      state.sdSeekFailure = failure ? clone(failure) : null;
    },
    getScenario() {
      return scenario;
    },
    setOrigin(next) {
      origin = next;
    },
    origin() {
      return origin;
    },
    snapshot() {
      return {
        scenario,
        origin,
        account: clone(state.account),
        devices: clone(state.devices),
        layout: clone(state.layout),
        settings: clone(state.settings),
        pickedDirs: [...state.pickedDirs],
        fullscreen: state.fullscreen,
        shutdownCalls: state.shutdownCalls,
        statsSamples: state.statsSamples,
        sdPlaybackStatus: clone(state.sdPlaybackStatus),
        sdSeekFailure: clone(state.sdSeekFailure),
      };
    },
  };
}

// ------------------------------------------------------------------ HTTP glue

function sendJson(res, status, value) {
  const body = JSON.stringify(value);
  res.writeHead(status, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": Buffer.byteLength(body),
    "Cache-Control": "no-store",
    "X-Content-Type-Options": "nosniff",
  });
  res.end(body);
}

function readBody(req, limit = 64 * 1024) {
  return new Promise((resolve, reject) => {
    let size = 0;
    const chunks = [];
    req.on("data", (chunk) => {
      size += chunk.length;
      if (size > limit) {
        reject(Object.assign(new Error("payload too large"), { status: 413 }));
        req.destroy();
        return;
      }
      chunks.push(chunk);
    });
    req.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
    req.on("error", reject);
  });
}

/**
 * Handles one mock HTTP request (`/api/ipc`, `/mock/scenario`, `/mock/state`).
 * Returns true when handled, false when the caller should continue with its own routes.
 */
export async function serveMockRequest(backend, req, res) {
  const url = new URL(req.url ?? "/", "http://127.0.0.1");
  if (url.pathname === "/mock/scenario" && req.method === "POST") {
    try {
      const body = JSON.parse(await readBody(req));
      backend.setScenario(String(body.scenario));
      sendJson(res, 200, { ok: true, scenario: backend.getScenario() });
    } catch (error) {
      sendJson(res, 400, { ok: false, error: { message: String(error) } });
    }
    return true;
  }
  if (url.pathname === "/mock/state" && req.method === "GET") {
    sendJson(res, 200, backend.snapshot());
    return true;
  }
  if (url.pathname !== "/api/ipc") return false;
  if (req.method !== "POST") {
    sendJson(res, 405, { ok: false, error: { code: "invalid_argument", detail: { field: "method", reason: "post_required" } } });
    return true;
  }
  backend.setOrigin(`http://${req.headers.host ?? "127.0.0.1"}`);
  let envelope;
  try {
    const text = await readBody(req);
    const body = JSON.parse(text);
    if (typeof body?.command !== "string" || body.payload === undefined) {
      sendJson(res, 400, invalid("payload", "expected_command_envelope"));
      return true;
    }
    envelope = await backend.handle(body.command, body.payload);
  } catch (error) {
    const status = error?.status ?? 400;
    sendJson(res, status, invalid("payload", status === 413 ? "too_large" : "malformed_request"));
    return true;
  }
  sendJson(res, 200, envelope);
  return true;
}

/** Connect-style middleware for the Vite dev/preview server. */
export function mockMiddleware(backend) {
  return (req, res, next) => {
    serveMockRequest(backend, req, res)
      .then((handled) => {
        if (!handled) next();
      })
      .catch((error) => {
        sendJson(res, 500, { ok: false, error: { code: "internal", detail: { reason: String(error) } } });
      });
  };
}
