/**
 * Test helpers: a fake typed IPC client (mirrors the Rust command semantics) and an app
 * mount helper. The fake is stateful so layout/settings/account flows can be asserted end
 * to end without a Rust process.
 */
import { flushPromises, mount, type VueWrapper } from "@vue/test-utils";
import { nextTick } from "vue";
import { vi } from "vitest";

import App from "../src/App.vue";
import { IpcFailure, type IpcClient } from "../src/ipc/client";
import type {
  Account,
  AccountQrPoll,
  AccountQrStart,
  AccountSessionStatus,
  CommandArgs,
  CommandName,
  CommandResult,
  Device,
  DeviceList,
  Layout,
  PickedDir,
  SdPlaybackStatus,
  SdSegment,
  Settings,
  StreamCodec,
} from "../src/ipc/types";
import { createAppStore, type AppStore } from "../src/stores/app";
import { STORE_KEY } from "../src/stores/context";
import {
  fixtureAbout,
  fixtureAccount,
  fixtureDevices,
  fixtureEngine,
  fixtureLayout,
  fixtureOrigin,
  fixtureSettings,
} from "./fixtures";

export interface RecordedCall {
  command: CommandName;
  args: unknown;
}

export interface FakeIpcOptions {
  devices?: Device[];
  account?: Account;
  layout?: Layout;
  settings?: Settings;
  engine?: typeof fixtureEngine;
  about?: typeof fixtureAbout;
  /**
   * C16c: scripted `account_qr_poll` answers, consumed in order (the last one repeats).
   * Default: the historical confirmed answer.
   */
  qrPolls?: AccountQrPoll[];
  /** Inject a failure for the next N calls of a command. */
  failures?: Partial<Record<CommandName, IpcFailure[]>>;
  /**
   * C17: lines the fake `player_diagnostics` returns (the in-app copy path). Defaults to a
   * realistic redacted pair; no test may put a token/URL here.
   */
  diagnosticsLines?: string[];
}

export interface FakeIpc {
  client: IpcClient;
  calls: RecordedCall[];
  state: {
    devices: Device[];
    account: Account;
    layout: Layout;
    settings: Settings;
    engine: typeof fixtureEngine;
    pickedDirs: Set<string>;
    recordings: Map<string, { tile: number; startedAtMs: number; bytes: number }>;
    lastRecording: {
      streamId: string;
      tile: number;
      path: string;
      bytes: number;
      durationMs: number;
      complete: boolean;
      reason: string;
    } | null;
    /** C16g: per-stream codec answers (`stream_open.codec`); default H.264 baseline. */
    codecs: Map<string, StreamCodec>;
    /** C17: lines returned by the fake `player_diagnostics`. */
    diagnosticsLines: string[];
    /**
     * C09b: the SD answers the fake engine seam returns. Tests set the timeline days/segments
     * and the position the engine *accepted*, which differs from the requested position on
     * purpose so the UI can be held to the acknowledged value.
     */
    sd: {
      segments: SdSegment[];
      days: string[];
      seekFileStartMs: number;
      seekOffsetMs: number;
      liveAccepted: boolean;
      /**
       * C24: what `sd_playback_status` reports. Default is the engine in live state
       * (`playback=false`); a test sets this to model the camera's real behaviour after a
       * seek (for example `seeking=true`, or `playback=true, seeking=false`).
       */
      playbackStatus: {
        active: boolean;
        playback: boolean;
        seeking: boolean;
        speed: number;
        positionOffsetMs: number | null;
      };
      /** C24: return the status for this id instead of the requested one (mismatch probe). */
      playbackStatusStreamId: string | null;
    };
  };
  failNext: (command: CommandName, error: IpcFailure) => void;
  callsFor: (command: CommandName) => unknown[];
  /**
   * Holds the next call of `command` until the returned handle is released/failed.
   *
   * Holding two commands lets a test resolve the *second* request first, which is the only
   * way to prove the store drops a stale SD response instead of applying it.
   */
  hold: (command: CommandName) => { release: () => void; fail: (error: IpcFailure) => void };
}

interface HeldGate {
  promise: Promise<void>;
  release: () => void;
  fail: (error: IpcFailure) => void;
}


const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T;

export function createFakeIpc(options: FakeIpcOptions = {}): FakeIpc {
  const failures = new Map<CommandName, IpcFailure[]>();
  for (const [command, list] of Object.entries(options.failures ?? {})) {
    failures.set(command as CommandName, [...(list ?? [])]);
  }
  const state = {
    devices: clone(options.devices ?? fixtureDevices),
    account: clone(options.account ?? fixtureAccount),
    layout: clone(options.layout ?? fixtureLayout),
    settings: clone(options.settings ?? fixtureSettings),
    engine: clone(options.engine ?? fixtureEngine),
    pickedDirs: new Set<string>(),
    recordings: new Map<string, { tile: number; startedAtMs: number; bytes: number }>(),
    lastRecording: null as FakeIpc["state"]["lastRecording"],
    codecs: new Map<string, StreamCodec>(),
    diagnosticsLines: clone(
      options.diagnosticsLines ?? [
        "2026-12-09T12:00:00.000Z source=player event=stream_open tile=0 stream=deadbeef transport=mse codec=h264 probed=true codec_string=avc1.42E01E",
        "2026-12-09T12:00:15.000Z source=player event=stall tile=0 phase=stalled stall_seconds=13 presented_frames=900 decoded_frames=905 dropped_frames=0 width=640 height=360 code=-",
      ],
    ),
    sd: {
      segments: [
        { startMs: 1_700_000_000_000, endMs: 1_700_000_060_000, durationMs: 60_000, kind: 1 },
        { startMs: 1_700_000_120_000, endMs: 1_700_000_180_000, durationMs: 60_000, kind: 1 },
      ],
      days: ["2023-11-14"],
      // The engine snaps a seek to the recorded file start + in-file offset; deliberately
      // different from the requested position so a UI that echoes the request fails.
      seekFileStartMs: 1_700_000_120_000,
      seekOffsetMs: 3_000,
      liveAccepted: true,
      playbackStatus: {
        active: true,
        playback: false,
        seeking: false,
        speed: 1,
        positionOffsetMs: null,
      },
      playbackStatusStreamId: null,
    },
  };
  const calls: RecordedCall[] = [];
  const gates = new Map<CommandName, HeldGate[]>();

  function handler(command: CommandName, args: Record<string, unknown>): unknown {
    switch (command) {
      case "app_origin":
        return clone(fixtureOrigin);
      case "about_info":
        return clone(options.about ?? fixtureAbout);
      case "device_list":
        return {
          devices: clone(state.devices),
          account: clone(state.account),
          fetchedAtMs: 1_765_000_000_000,
          source: "mock",
        } satisfies DeviceList;
      case "device_reconnect": {
        const device = state.devices.find((entry) => entry.id === args.deviceId);
        if (!device) throw IpcFailure.fromUnknown({ code: "invalid_argument", detail: { field: "deviceId", reason: "unknown" } });
        device.state = "online";
        return clone(device);
      }
      case "account_switch": {
        const accountId = String(args.accountId);
        state.account = { ...state.account, accountId, displayName: `Fixture ${accountId}`, authState: "valid" };
        if (accountId === "fixture-account-02" || accountId === "demo-account-02") {
          state.devices = clone(fixtureDevices).filter((device) => device.id === "fixture-cam-e");
        }
        return clone(state.account);
      }
      case "account_logout":
        state.account = { ...state.account, authState: "signed_out", displayName: "" };
        state.devices = [];
        return clone(state.account);
      case "account_session_status":
        return {
          signedIn: state.account?.authState === "valid",
          account: state.account?.authState === "valid" ? clone(state.account) : null,
          region: "cn",
        } satisfies AccountSessionStatus;
      case "account_qr_start":
        return {
          sessionId: "fixture-qr-session",
          qrPngUrl: "/api/qr/fixture-qr-session.png",
          expiresAtMs: Date.now() + 240_000,
        } satisfies AccountQrStart;
      case "account_qr_poll": {
        const scripted = options.qrPolls?.length ? options.qrPolls : [];
        const answer: AccountQrPoll =
          scripted.length > 1
            ? scripted.shift()!
            : (scripted[0] ?? {
                state: "confirmed",
                failure: null,
                detail: null,
                account: clone(state.account),
              });
        if (answer.state === "confirmed") {
          state.account = { ...state.account, authState: "valid", displayName: "Fixture account" };
        }
        return {
          ...answer,
          account: answer.state === "confirmed" ? clone(state.account) : null,
        } satisfies AccountQrPoll;
      }
      case "engine_status":
        return clone(state.engine);
      case "layout_get":
        return clone(state.layout);
      case "layout_set": {
        const layout = args.layout as Layout;
        if (layout.slots.length !== { one: 1, four: 4, nine: 9, sixteen: 16 }[layout.grid]) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "layout.slots", reason: "capacity_mismatch" },
          });
        }
        state.layout = clone(layout);
        return clone(state.layout);
      }
      case "settings_get":
        return clone(state.settings);
      case "settings_set": {
        const settings = args.settings as Settings;
        if (settings.zoomPercent < 80 || settings.zoomPercent > 140) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "settings.zoomPercent", reason: "out_of_range" },
          });
        }
        for (const [key, kind] of [
          ["snapshotDir", "snapshot"],
          ["recordingDir", "recording"],
        ] as const) {
          const value = settings[key];
          if (value && value !== state.settings[key] && !state.pickedDirs.has(value)) {
            throw IpcFailure.fromUnknown({ code: "not_picked", detail: { kind } });
          }
        }
        state.settings = clone(settings);
        return clone(state.settings);
      }
      case "snapshot_dir_pick": {
        const kind = String(args.kind) as PickedDir["kind"];
        const path = kind === "snapshot" ? "C:\\Fixture\\snapshots" : "C:\\Fixture\\recordings";
        state.pickedDirs.add(path);
        return { path, kind } satisfies PickedDir;
      }
      case "window_set_fullscreen": {
        return { fullscreen: Boolean(args.enabled) };
      }
      case "shutdown":
        return { accepted: true };
      case "issue_capability": {
        const streamId = String(args.streamId);
        return {
          streamId,
          scope: String(args.scope),
          token: `fixture-capability-${streamId}`,
          expiresAtMs: 1_765_000_060_000,
        };
      }
      case "report_player_stats":
        return { accepted: true };
      case "player_diagnostics":
        return {
          logFile: "player-diagnostics.log",
          lines: [...state.diagnosticsLines],
          stats: [],
        };
      case "engine_start":
      case "engine_stop":
        return clone(state.engine);
      case "stream_open": {
        const streamId = String(args.streamId);
        const tile = Number(args.tile);
        const transport = (args.transport as "mse" | "webrtc" | undefined) ?? "mse";
        // C16g: the measured codec. The fake mirrors the core's shape; tests that care about
        // negotiation override it through `state.codecs`.
        const codec = state.codecs.get(streamId) ?? {
          family: "h264" as const,
          codecString: "avc1.42E01E",
          mseMime: 'video/mp4; codecs="avc1.42E01E"',
          probed: true,
        };
        return { streamId, tile, transport, accepted: true, codec };
      }
      case "stream_close": {
        const tile = Number(args.tile);
        // Mirror the core's tile-addressed finalization (C09B-R04).
        const entry = [...state.recordings.entries()].find(([, value]) => value.tile === tile);
        if (entry) {
          const [streamId] = entry;
          state.recordings.delete(streamId);
          state.lastRecording = {
            streamId,
            tile,
            path: `C:\\Fixture\\recordings\\fixture-${streamId}.mp4`,
            bytes: 1024,
            durationMs: 500,
            complete: true,
            reason: "tile_closed",
          };
        }
        return { tile, accepted: true };
      }
      case "stream_reconnect":
        return {
          tile: Number(args.tile),
          attempt: 1,
          delayMs: 500,
          terminal: false,
          accepted: true,
        };
      case "snapshot_take": {
        const snapshotDir = state.settings.snapshotDir;
        if (!snapshotDir) {
          throw IpcFailure.fromUnknown({ code: "not_picked", detail: { kind: "snapshot" } });
        }
        const streamId = String(args.streamId);
        return {
          streamId,
          path: `${snapshotDir}\\fixture-${streamId}.jpg`,
          bytes: 2048,
          takenAtMs: 1_765_000_000_000,
        };
      }
      case "recording_start": {
        const streamId = String(args.streamId);
        const tile = Number(args.tile);
        if (!state.settings.recordingDir) {
          throw IpcFailure.fromUnknown({ code: "not_picked", detail: { kind: "recording" } });
        }
        if (state.recordings.has(streamId)) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "streamId", reason: "already_recording" },
          });
        }
        if ([...state.recordings.values()].some((entry) => entry.tile === tile)) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "tile", reason: "already_recording" },
          });
        }
        if (state.recordings.size >= 2) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "recording", reason: "budget_exhausted" },
          });
        }
        state.recordings.set(streamId, { tile, startedAtMs: 1_765_000_000_000, bytes: 0 });
        return {
          streamId,
          tile,
          startedAtMs: 1_765_000_000_000,
          maxConcurrent: 2,
        };
      }
      case "recording_stop": {
        const streamId = String(args.streamId);
        const active = state.recordings.get(streamId);
        if (!active) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "streamId", reason: "not_recording" },
          });
        }
        state.recordings.delete(streamId);
        const dir = state.settings.recordingDir ?? "C:\\Fixture\\recordings";
        state.lastRecording = {
          streamId,
          tile: active.tile,
          path: `${dir}\\fixture-${streamId}.mp4`,
          bytes: 262144,
          durationMs: 5000,
          complete: true,
          reason: "clean_stop",
        };
        return { ...state.lastRecording };
      }
      case "recording_status": {
        const active = [...state.recordings.entries()].map(([streamId, entry]) => ({
          streamId,
          tile: entry.tile,
          startedAtMs: entry.startedAtMs,
          bytes: entry.bytes,
        }));
        return {
          maxConcurrent: 2,
          active,
          last: state.lastRecording ? { ...state.lastRecording } : null,
        };
      }
      case "sd_timeline":
        return {
          streamId: String(args.streamId),
          days: [...state.sd.days],
          segments: state.sd.segments.map((segment) => ({ ...segment })),
        };
      case "sd_seek": {
        const speed = Number(args.speed);
        if (speed !== 1 && speed !== 4 && speed !== 16) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "speed", reason: "unsupported" },
          });
        }
        const timestampMs = Number(args.timestampMs);
        // Mirror the core: the engine takes whole Unix seconds, so a sub-second target is
        // refused locally instead of being truncated.
        if (!Number.isInteger(timestampMs) || timestampMs % 1000 !== 0) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "timestampMs", reason: "not_whole_second" },
          });
        }
        return {
          streamId: String(args.streamId),
          timestampMs,
          speed,
          fileStartMs: state.sd.seekFileStartMs,
          offsetMs: state.sd.seekOffsetMs,
          accepted: true,
        };
      }
      case "sd_live":
        return { streamId: String(args.streamId), accepted: state.sd.liveAccepted };
      case "sd_playback_status":
        return {
          streamId: state.sd.playbackStatusStreamId ?? String(args.streamId),
          ...state.sd.playbackStatus,
        } satisfies SdPlaybackStatus;
      case "ptz_move": {
        // Camera controls (#36): the id is the opaque control target, never the playback
        // stream id, and only one finite single axis is a direction.
        const controlId = String(args.streamId);
        const device = state.devices.find((entry) => entry.controlId === controlId);
        if (!device) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "streamId", reason: "unknown_control_target" },
          });
        }
        if (!device.capabilities.ptz) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "streamId", reason: "unsupported_control" },
          });
        }
        if (Number(args.zoom) !== 0) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "zoom", reason: "unsupported_control" },
          });
        }
        if (Number(args.pan) !== 0 && Number(args.tilt) !== 0) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "pan", reason: "single_axis_required" },
          });
        }
        return { streamId: controlId, accepted: true };
      }
      case "camera_power_set": {
        const controlId = String(args.deviceId);
        const device = state.devices.find((entry) => entry.controlId === controlId);
        if (!device) {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "deviceId", reason: "unknown_control_target" },
          });
        }
        if (typeof args.on !== "boolean") {
          throw IpcFailure.fromUnknown({
            code: "invalid_argument",
            detail: { field: "on", reason: "expected_boolean" },
          });
        }
        // An acknowledgement only: the fake never turns it into a device state change.
        return { accepted: true };
      }
      case "dual_lens_switch": {
        const streamId = String(args.streamId);
        const lens = Number(args.lens);
        return {
          streamId,
          activeStreamId: lens === 1 ? `${streamId}-lens1` : streamId,
          lens,
          accepted: true,
        };
      }
      case "events_poll":
        return {
          events: [],
          nextSeq: Number(args.afterSeq ?? 0),
          resyncRequired: false,
          oldestSeq: null,
        };
      default:
        throw IpcFailure.internal("unhandled_command");
    }
  }

  function hold(command: CommandName): { release: () => void; fail: (error: IpcFailure) => void } {
    let release!: () => void;
    let fail!: (error: IpcFailure) => void;
    const promise = new Promise<void>((resolve, reject) => {
      release = resolve;
      fail = (error) => reject(error);
    });
    // A gate no call ever awaits must not surface as an unhandled rejection.
    promise.catch(() => undefined);
    const list = gates.get(command) ?? [];
    list.push({ promise, release, fail });
    gates.set(command, list);
    return { release, fail };
  }

  const client: IpcClient = {
    transport: "fake",
    async call<K extends CommandName>(command: K, args?: CommandArgs<K>): Promise<CommandResult<K>> {
      calls.push({ command, args: args ?? {} });
      const queued = failures.get(command);
      if (queued && queued.length > 0) {
        throw queued.shift();
      }
      const gate = gates.get(command)?.shift();
      if (gate) await gate.promise;
      return handler(command, (args ?? {}) as Record<string, unknown>) as CommandResult<K>;
    },
  };

  return {
    client,
    calls,
    state,
    failNext(command, error) {
      const list = failures.get(command) ?? [];
      list.push(error);
      failures.set(command, list);
    },
    callsFor(command) {
      return calls.filter((call) => call.command === command).map((call) => call.args);
    },
    hold,
  };
}

export interface MountOptions {
  bootstrap?: boolean;
  tileDelayMs?: number;
  enginePollMs?: number;
  toastMs?: number;
  recordingPollMs?: number;
}

export interface MountedApp {
  wrapper: VueWrapper;
  store: AppStore;
  ipc: FakeIpc;
}

/** Mounts the full app against a fake IPC client. */
export async function mountApp(
  ipc: FakeIpc = createFakeIpc(),
  options: MountOptions = {},
): Promise<MountedApp> {
  const store = createAppStore({
    ipc: ipc.client,
    tileDelayMs: options.tileDelayMs ?? 0,
    enginePollMs: options.enginePollMs ?? 0,
    toastMs: options.toastMs ?? 0,
    recordingPollMs: options.recordingPollMs ?? 0,
  });
  const wrapper = mount(App, {
    global: {
      provide: { [STORE_KEY as symbol]: store },
    },
    attachTo: document.body,
  });
  if (options.bootstrap !== false) {
    await store.bootstrap();
    await settle();
  }
  return { wrapper, store, ipc };
}

/** Flushes microtasks, Vue updates and zero-delay timers. */
export async function settle(ms = 5): Promise<void> {
  await flushPromises();
  await nextTick();
  await new Promise((resolve) => setTimeout(resolve, ms));
  await flushPromises();
  await nextTick();
}

/** Dispatches a window keydown event and flushes the resulting state. */
export async function press(
  init: KeyboardEventInit & { key: string },
  target: EventTarget = window,
): Promise<KeyboardEvent> {
  const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
  target.dispatchEvent(event);
  await settle();
  return event;
}

export { vi };
