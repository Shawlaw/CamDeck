/**
 * Runtime schema validation for the IPC boundary.
 *
 * The renderer is the least trusted part of the app: even though the Rust side validates
 * every argument and returns typed errors, the client also validates (a) arguments before
 * sending, so an obvious UI bug fails fast with a typed error, and (b) every response, so
 * a malformed payload cannot poison the store. The same schemas validate the committed
 * Rust contract fixture in `tests/ipc-contract.spec.ts`.
 *
 * No third-party validation library is used: the schema language below is intentionally
 * tiny, synchronous and dependency-free (no remote resources, no eval).
 */

import {
  COMMAND_NAMES,
  GRID_CAPACITY,
  type AboutInfo,
  type Account,
  type AccountQrPoll,
  type AccountQrStart,
  type AccountSessionStatus,
  type AppOrigin,
  type CameraPowerSet,
  type Capabilities,
  type CapabilityGrant,
  type CommandName,
  type Device,
  type DeviceList,
  type DualLensSwitched,
  type EventsPoll,
  type PollEvent,
  type EnginePins,
  type EngineStatus,
  type FeatureSummary,
  type IpcErrorPayload,
  type Layout,
  type PickedDir,
  type PtzMoved,
  type PlayerDiagnostics,
  type PlayerPolicy,
  type PlayerStats,
  type RecordingActive,
  type RecordingResult,
  type RecordingStarted,
  type RecordingStatus,
  type SdLive,
  type SdPlayback,
  type SdPlaybackStatus,
  type SdSegment,
  type SdTimeline,
  type Settings,
  type ShutdownState,
  type SnapshotTaken,
  type StatsAccepted,
  type StreamClosed,
  type StreamCodec,
  type StreamOpened,
  type StreamReconnect,
  type UpstreamPins,
  type WindowState,
} from "./types";

export class ValidationError extends Error {
  readonly path: string;

  constructor(path: string, message: string) {
    super(`${path}: ${message}`);
    this.name = "ValidationError";
    this.path = path;
  }
}

export type Schema<T> = (value: unknown, path: string) => T;

function fail(path: string, message: string): never {
  throw new ValidationError(path, message);
}

export const string: Schema<string> = (value, path) =>
  typeof value === "string" ? value : fail(path, "expected string");

export const boolean: Schema<boolean> = (value, path) =>
  typeof value === "boolean" ? value : fail(path, "expected boolean");

export const integer: Schema<number> = (value, path) =>
  typeof value === "number" && Number.isInteger(value) ? value : fail(path, "expected integer");

export const nonNegativeInteger: Schema<number> = (value, path) => {
  const parsed = integer(value, path);
  return parsed >= 0 ? parsed : fail(path, "expected non-negative integer");
};

export const finiteNumber: Schema<number> = (value, path) =>
  typeof value === "number" && Number.isFinite(value) ? value : fail(path, "expected number");

export function oneOf<const T extends readonly string[]>(values: T): Schema<T[number]> {
  return (value, path) =>
    typeof value === "string" && (values as readonly string[]).includes(value)
      ? (value as T[number])
      : fail(path, `expected one of ${values.join("|")}`);
}

export function literal<const T extends string | number | boolean>(expected: T): Schema<T> {
  return (value, path) => (value === expected ? expected : fail(path, `expected ${String(expected)}`));
}

export function nullable<T>(inner: Schema<T>): Schema<T | null> {
  return (value, path) => (value === null ? null : inner(value, path));
}

export function optional<T>(inner: Schema<T>, fallback: T): Schema<T> {
  return (value, path) => (value === undefined || value === null ? fallback : inner(value, path));
}

export function maybe<T>(inner: Schema<T>): Schema<T | undefined> {
  return (value, path) => (value === undefined ? undefined : inner(value, path));
}

const anyValue: Schema<unknown> = (value) => value;

export function arrayOf<T>(item: Schema<T>, maxLength = 10_000): Schema<T[]> {
  return (value, path) => {
    if (!Array.isArray(value)) fail(path, "expected array");
    if (value.length > maxLength) fail(path, "array too long");
    return value.map((entry, index) => item(entry, `${path}[${index}]`));
  };
}

export type Shape = Record<string, Schema<unknown>>;

export function object<S extends Shape>(
  shape: S,
): Schema<{ [K in keyof S]: ReturnType<S[K]> }> {
  return (value, path) => {
    if (typeof value !== "object" || value === null || Array.isArray(value)) {
      fail(path, "expected object");
    }
    const record = value as Record<string, unknown>;
    for (const key of Object.keys(record)) {
      // Own properties only: `key in shape` would also accept `constructor` and
      // `__proto__`, silently stripping a field the contract never defined.
      if (!Object.hasOwn(shape, key)) fail(`${path}.${key}`, "unknown field");
    }
    const out: Record<string, unknown> = {};
    for (const [key, schema] of Object.entries(shape)) {
      out[key] = schema(record[key], `${path}.${key}`);
    }
    return out as { [K in keyof S]: ReturnType<S[K]> };
  };
}

export function looseObject<S extends Shape>(
  shape: S,
): Schema<{ [K in keyof S]: ReturnType<S[K]> }> {
  return (value, path) => {
    if (typeof value !== "object" || value === null || Array.isArray(value)) {
      fail(path, "expected object");
    }
    const record = value as Record<string, unknown>;
    const out: Record<string, unknown> = {};
    for (const [key, schema] of Object.entries(shape)) {
      out[key] = schema(record[key], `${path}.${key}`);
    }
    return out as { [K in keyof S]: ReturnType<S[K]> };
  };
}

export const ID_PATTERN = /^[A-Za-z0-9._:-]{1,128}$/;
/** C25: the shell's bound for the remembered camera order (`MAX_DEVICE_ORDER` in Rust). */
const MAX_DEVICE_ORDER = 64;

export const opaqueId: Schema<string> = (value, path) => {
  const parsed = string(value, path);
  return ID_PATTERN.test(parsed) ? parsed : fail(path, "invalid id characters");
};

export const hexSha256: Schema<string> = (value, path) => {
  const parsed = string(value, path);
  return /^[0-9a-f]{64}$/.test(parsed) ? parsed : fail(path, "expected sha256 hex");
};

/**
 * Bounded, control-free text (C16d).
 *
 * A cloud-supplied message reaches the UI only through this schema, so a hostile or buggy
 * endpoint cannot inject a line break into the rendered text or an unbounded string into the
 * store. The Rust side applies the same bound before sending.
 */
export function boundedText(maxChars: number): Schema<string> {
  return (value, path) => {
    const parsed = string(value, path);
    if ([...parsed].length > maxChars) {
      return fail(path, `expected at most ${maxChars} characters`);
    }
    if (
      [...parsed].some(
        (character) => character.charCodeAt(0) < 0x20 || character.charCodeAt(0) === 0x7f,
      )
    ) {
      return fail(path, "control characters are not allowed");
    }
    return parsed;
  };
}

export const hexSha1: Schema<string> = (value, path) => {
  const parsed = string(value, path);
  return /^[0-9a-f]{40}$/.test(parsed) ? parsed : fail(path, "expected commit sha");
};

// --------------------------------------------------------------------------- schemas

export const gridSize = oneOf(["one", "four", "nine", "sixteen"] as const);
export const cameraState = oneOf(["loading", "online", "offline", "error"] as const);
export const authState = oneOf(["valid", "expired", "signed_out"] as const);
export const region = oneOf(["cn", "de", "i2", "i3", "ru", "sg", "tw", "us"] as const);
export const dataSource = oneOf(["mock", "live"] as const);
export const theme = oneOf(["dark", "light"] as const);
export const locale = oneOf(["zh_cn", "en_us"] as const);
export const engineState = oneOf(["stopped", "starting", "ready", "error", "unavailable"] as const);
export const engineReason = oneOf([
  "not_started",
  "supervisor_not_integrated",
  "unreachable",
  "crashed",
] as const);
export const originAllocation = oneOf(["ephemeral", "fixed_env"] as const);
export const pickKind = oneOf(["snapshot", "recording"] as const);

export const capabilitiesSchema: Schema<Capabilities> = object({
  ptz: boolean,
  dualLens: boolean,
  sdPlayback: boolean,
  audio: boolean,
  talk: boolean,
  h265: boolean,
  snapshot: boolean,
  recording: boolean,
});

export const deviceSchema: Schema<Device> = object({
  id: opaqueId,
  // Camera-controls #36: an optional, session-scoped opaque target. Absent for read-only
  // (shared) slots and for services that have no physical control path.
  controlId: maybe(opaqueId),
  name: string,
  model: string,
  state: cameraState,
  capabilities: capabilitiesSchema,
  lensCount: nonNegativeInteger,
  shared: boolean,
});

export const accountSchema: Schema<Account> = object({
  accountId: opaqueId,
  displayName: string,
  region,
  sharedDeviceCount: nonNegativeInteger,
  authState,
});

export const deviceListSchema: Schema<DeviceList> = object({
  devices: arrayOf(deviceSchema, 200),
  account: accountSchema,
  fetchedAtMs: nonNegativeInteger,
  source: dataSource,
});

export const layoutSchema: Schema<Layout> = (value, path) => {
  const parsed = object({
    grid: gridSize,
    slots: arrayOf(nullable(opaqueId), 16),
    fullscreenSlot: nullable(nonNegativeInteger),
  })(value, path);
  const capacity = GRID_CAPACITY[parsed.grid];
  if (parsed.slots.length !== capacity) {
    fail(`${path}.slots`, `expected ${capacity} slots for grid ${parsed.grid}`);
  }
  if (parsed.fullscreenSlot !== null) {
    if (parsed.fullscreenSlot >= capacity) fail(`${path}.fullscreenSlot`, "out of range");
    if (parsed.slots[parsed.fullscreenSlot] === null) {
      fail(`${path}.fullscreenSlot`, "points at an empty slot");
    }
  }
  return parsed;
};

export const settingsSchema: Schema<Settings> = (value, path) => {
  const parsed = object({
    locale,
    theme,
    defaultMuted: boolean,
    rememberLayout: boolean,
    autoLayout: boolean,
    zoomPercent: integer,
    snapshotDir: nullable(string),
    recordingDir: nullable(string),
    // C25: the persisted camera order is a closed list of opaque device ids, not a
    // free-form array. The same rules as Rust: opaque id shape, no duplicates, at most 64.
    deviceOrder: arrayOf(opaqueId, MAX_DEVICE_ORDER),
  })(value, path);
  if (parsed.zoomPercent < 80 || parsed.zoomPercent > 140) {
    fail(`${path}.zoomPercent`, "out of range 80..140");
  }
  const seen = new Set<string>();
  for (const id of parsed.deviceOrder) {
    if (seen.has(id)) fail(`${path}.deviceOrder`, "duplicate device id");
    seen.add(id);
  }
  return parsed;
};

export const engineStatusSchema: Schema<EngineStatus> = (value, path) => {
  const parsed = object({
    state: engineState,
    reason: nullable(engineReason),
    port: nullable(integer),
  })(value, path);
  if (parsed.state === "ready" && (parsed.port === null || parsed.port === 0)) {
    fail(`${path}.port`, "ready engine needs a port");
  }
  return parsed;
};

export const appOriginSchema: Schema<AppOrigin> = object({
  origin: string,
  scheme: literal("http"),
  host: literal("127.0.0.1"),
  port: integer,
  allocation: originAllocation,
});

export const pickedDirSchema: Schema<PickedDir> = object({
  path: string,
  kind: pickKind,
});

export const windowStateSchema: Schema<WindowState> = object({ fullscreen: boolean });

export const shutdownStateSchema: Schema<ShutdownState> = object({ accepted: boolean });

export const capabilityScope = oneOf(["playback", "audio"] as const);

export const capabilityGrantSchema: Schema<CapabilityGrant> = object({
  streamId: opaqueId,
  scope: capabilityScope,
  token: string,
  expiresAtMs: nonNegativeInteger,
});

export const playbackTransport = oneOf(["mse", "webrtc"] as const);
export const playerAudioState = oneOf(["muted", "playing", "unavailable"] as const);

const MAX_FRAME_COUNT = 10_000_000_000;
const MAX_VIDEO_DIMENSION = 16_384;
/** C21: the core's sanity bound for the per-tile replacement counters. */
const MAX_REPLACEMENTS = 1_000_000;

/** Renderer phases a statistics sample may name (C17 closed vocabulary). */
export const playerPhase = oneOf([
  "idle",
  "connecting",
  "ready",
  "reconnecting",
  "stalled",
  "error",
  "stopped",
  "unsupported",
] as const);

/** Outcomes a statistics sample may report for a session replacement (C21 closed vocabulary). */
export const replacementResult = oneOf(["swapped", "failed", "refused", "skipped"] as const);

/** A closed snake_case replacement reason (`no_frame`, `start_timeout`, …), never text. */
const replacementReason: Schema<string | null> = (value, path) => {
  const parsed = nullable(boundedText(32))(value, path);
  if (parsed !== null && !/^[a-z][a-z_]*$/.test(parsed)) {
    fail(path, "expected a code, not text");
  }
  return parsed;
};

/** A bounded player error/reason code (`mse_fetch_503`, `reconnect_exhausted`, …). */
export const playerErrorCode: Schema<string | null> = (value, path) => {
  const parsed = nullable(boundedText(64))(value, path);
  if (parsed !== null && !/^[A-Za-z0-9_.:-]+$/.test(parsed)) {
    fail(path, "expected a code, not text");
  }
  return parsed;
};

export const playerStatsSchema: Schema<PlayerStats> = (value, path) => {
  const parsed = object({
    tile: nonNegativeInteger,
    phase: playerPhase,
    errorCode: playerErrorCode,
    readerReopens: nonNegativeInteger,
    stalled: boolean,
    stallSeconds: nullable(nonNegativeInteger),
    transport: nullable(playbackTransport),
    firstFrameMs: nullable(nonNegativeInteger),
    presentedFrames: nonNegativeInteger,
    decodedFrames: nonNegativeInteger,
    droppedFrames: nonNegativeInteger,
    width: nonNegativeInteger,
    height: nonNegativeInteger,
    videoWidth: nonNegativeInteger,
    videoHeight: nonNegativeInteger,
    audioState: playerAudioState,
    audioEnergy: finiteNumber,
    capabilityExpiresAtMs: nullable(nonNegativeInteger),
    fallbackCount: nonNegativeInteger,
    replacements: nonNegativeInteger,
    replacementSeq: nonNegativeInteger,
    replacementResult: nullable(replacementResult),
    replacementReason,
  })(value, path);
  if (parsed.tile > 15) fail(`${path}.tile`, "out of range");
  for (const key of ["presentedFrames", "decodedFrames", "droppedFrames"] as const) {
    if (parsed[key] > MAX_FRAME_COUNT) fail(`${path}.${key}`, "out of range");
  }
  if (parsed.readerReopens > MAX_FRAME_COUNT) fail(`${path}.readerReopens`, "out of range");
  if (parsed.stallSeconds !== null && parsed.stallSeconds > 86_400) {
    fail(`${path}.stallSeconds`, "out of range");
  }
  if (parsed.width > MAX_VIDEO_DIMENSION || parsed.height > MAX_VIDEO_DIMENSION) {
    fail(`${path}.width`, "out of range");
  }
  if (parsed.videoWidth > MAX_VIDEO_DIMENSION || parsed.videoHeight > MAX_VIDEO_DIMENSION) {
    fail(`${path}.videoWidth`, "out of range");
  }
  if (!(parsed.audioEnergy >= 0 && parsed.audioEnergy <= 1)) {
    fail(`${path}.audioEnergy`, "out of range 0..1");
  }
  if (parsed.fallbackCount > 1) fail(`${path}.fallbackCount`, "at most one fallback");
  // C21-R04: the same bound the core enforces, so a renderer bug cannot post a counter the
  // core would then refuse (and the sample would be dropped instead of recorded).
  for (const key of ["replacements", "replacementSeq"] as const) {
    if (parsed[key] > MAX_REPLACEMENTS) fail(`${path}.${key}`, "out of range");
  }
  return parsed;
};

export const statsAcceptedSchema: Schema<StatsAccepted> = object({ accepted: boolean });

/**
 * C17: read side of the player telemetry. The tail is bounded (200 lines × 512 chars) and
 * the stats list holds at most one sample per tile.
 */
export const playerDiagnosticsSchema: Schema<PlayerDiagnostics> = (value, path) => {
  const parsed = object({
    logFile: boundedText(64),
    lines: arrayOf(boundedText(512), 200),
    stats: arrayOf(playerStatsSchema, 16),
  })(value, path);
  if (!/^[A-Za-z0-9._-]+\.log$/.test(parsed.logFile)) {
    fail(`${path}.logFile`, "expected a log file name");
  }
  return parsed;
};

// ---------------------------------------------- C08 player lifecycle extension schemas


/**
 * The measured codec for one stream (C16g). The MIME is an opaque engine-announced value, so
 * it is bounded text rather than a closed enum: a future profile/level must not need a
 * renderer release.
 */
export const streamCodecSchema: Schema<StreamCodec> = object({
  family: oneOf(["h264", "h265", "unknown"] as const),
  codecString: nullable(boundedText(64)),
  mseMime: boundedText(160),
  probed: boolean,
});

export const streamOpenedSchema: Schema<StreamOpened> = object({
  streamId: opaqueId,
  tile: nonNegativeInteger,
  transport: playbackTransport,
  accepted: boolean,
  codec: streamCodecSchema,
});

export const streamClosedSchema: Schema<StreamClosed> = object({
  tile: nonNegativeInteger,
  accepted: boolean,
});

export const streamReconnectSchema: Schema<StreamReconnect> = object({
  tile: nonNegativeInteger,
  attempt: nonNegativeInteger,
  delayMs: nonNegativeInteger,
  terminal: boolean,
  accepted: boolean,
});

export const snapshotTakenSchema: Schema<SnapshotTaken> = object({
  streamId: opaqueId,
  path: string,
  bytes: nonNegativeInteger,
  takenAtMs: nonNegativeInteger,
});

// ------------------------------------------- C09b recording / SD playback extension schemas

export const recordingStopReason = oneOf([
  "clean_stop",
  "tile_closed",
  "app_exit",
  "engine_crash",
  "size_limit",
  "duration_limit",
  "disk_full",
  "write_error",
  "interrupted",
  "shutdown",
] as const);

export const tileIndex: Schema<number> = (value, path) => {
  const parsed = nonNegativeInteger(value, path);
  return parsed < 16 ? parsed : fail(path, "out of range");
};

export const recordingStartedSchema: Schema<RecordingStarted> = object({
  streamId: opaqueId,
  tile: tileIndex,
  startedAtMs: nonNegativeInteger,
  maxConcurrent: nonNegativeInteger,
});

export const recordingActiveSchema: Schema<RecordingActive> = object({
  streamId: opaqueId,
  tile: tileIndex,
  startedAtMs: nonNegativeInteger,
  bytes: nonNegativeInteger,
});

export const recordingResultSchema: Schema<RecordingResult> = object({
  streamId: opaqueId,
  tile: tileIndex,
  path: string,
  bytes: nonNegativeInteger,
  durationMs: nonNegativeInteger,
  complete: boolean,
  reason: recordingStopReason,
});

export const recordingStatusSchema: Schema<RecordingStatus> = (value, path) => {
  const parsed = object({
    maxConcurrent: nonNegativeInteger,
    active: arrayOf(recordingActiveSchema, 2),
    last: nullable(recordingResultSchema),
  })(value, path);
  if (parsed.active.length > parsed.maxConcurrent) {
    fail(`${path}.active`, "more active recordings than the declared budget");
  }
  return parsed;
};

/** Playback speeds the route accepts (1x is verified; 4x/16x are forwarded, deferred). */
export const playbackSpeed: Schema<number> = (value, path) => {
  const parsed = integer(value, path);
  return parsed === 1 || parsed === 4 || parsed === 16
    ? parsed
    : fail(path, "expected one of 1|4|16");
};

export const sdSegmentSchema: Schema<SdSegment> = (value, path) => {
  const parsed = object({
    startMs: nonNegativeInteger,
    endMs: nonNegativeInteger,
    durationMs: nonNegativeInteger,
    kind: nonNegativeInteger,
  })(value, path);
  if (parsed.endMs < parsed.startMs) fail(`${path}.endMs`, "before startMs");
  if (parsed.kind > 255) fail(`${path}.kind`, "out of range");
  return parsed;
};

export const sdTimelineSchema: Schema<SdTimeline> = object({
  streamId: opaqueId,
  segments: arrayOf(sdSegmentSchema, 100_000),
  days: arrayOf(string, 400),
});

export const sdPlaybackSchema: Schema<SdPlayback> = object({
  streamId: opaqueId,
  timestampMs: nonNegativeInteger,
  speed: playbackSpeed,
  fileStartMs: nonNegativeInteger,
  offsetMs: nonNegativeInteger,
  accepted: boolean,
});

export const sdLiveSchema: Schema<SdLive> = object({
  streamId: opaqueId,
  accepted: boolean,
});

/** C24: playback speeds the read-only status may report (`0` = unknown; 1/4/16 are the route). */
export const sdPlaybackStatusSpeed: Schema<number> = (value, path) => {
  const parsed = integer(value, path);
  return parsed === 0 || parsed === 1 || parsed === 4 || parsed === 16
    ? parsed
    : fail(path, "expected one of 0|1|4|16");
};

/**
 * C24: the position bound mirrors the Rust validator (`MAX_SD_POSITION_OFFSET_MS`,
 * 10,000,000 s): the maximum is valid and only a larger value is rejected here instead of
 * reaching the store.
 */
export const MAX_SD_POSITION_OFFSET_MS = 10_000_000_000;

const sdPositionOffsetMs: Schema<number | null> = (value, path) => {
  const parsed = nonNegativeInteger(value, path);
  return parsed <= MAX_SD_POSITION_OFFSET_MS
    ? parsed
    : fail(path, "out of range");
};

/**
 * C24: the read-only playback status. The shape is closed, so an absolute recording time
 * added to the response (for example `timestamp`) fails here instead of reaching the store.
 * `positionOffsetMs` is milliseconds since the engine's playback start (the accepted seek
 * target, not the recording file's start) and is only accepted while playback is confirmed:
 * while seeking (or inactive) the engine may populate `ts` without recording frames, and a
 * number must not be presented as a position the user can rely on.
 */
const sdPlaybackStatusBase: Schema<SdPlaybackStatus> = object({
  streamId: opaqueId,
  active: boolean,
  playback: boolean,
  seeking: boolean,
  speed: sdPlaybackStatusSpeed,
  positionOffsetMs: nullable(sdPositionOffsetMs),
});

export const sdPlaybackStatusSchema: Schema<SdPlaybackStatus> = (value, path) => {
  const parsed = sdPlaybackStatusBase(value, path);
  if (parsed.positionOffsetMs !== null && !(parsed.active && parsed.playback && !parsed.seeking)) {
    fail(`${path}.positionOffsetMs`, "unconfirmed");
  }
  return parsed;
};

export const ptzMovedSchema: Schema<PtzMoved> = object({
  streamId: opaqueId,
  accepted: boolean,
});

/** Camera-controls #36: an acknowledgement, not a presented power state. */
export const cameraPowerSetSchema: Schema<CameraPowerSet> = object({
  accepted: boolean,
});

export const cameraControlFailure = oneOf([
  "busy",
  "rejected",
  "unconfirmed",
  "refresh_required",
] as const);

export const dualLensSwitchedSchema: Schema<DualLensSwitched> = object({
  streamId: opaqueId,
  activeStreamId: opaqueId,
  lens: nonNegativeInteger,
  accepted: boolean,
});

/**
 * One core→renderer event, frozen ADR-0004 §5.1 shape `{seq, kind, payload}`.
 *
 * The outer object is closed (unknown fields rejected), so a payload field flattened into
 * the event object fails validation — this is the Rust↔TS drift guard for C08-R01. The
 * payload is then validated strictly for the declared kind.
 */
export const pollEventSchema: Schema<PollEvent> = (value, path) => {
  const outer = object({
    seq: nonNegativeInteger,
    kind: oneOf(["engine-status", "player-directive", "session-revoked"] as const),
    payload: anyValue,
  })(value, path);
  if (outer.kind === "engine-status") {
    const payload = object({
      state: oneOf(["starting", "ready", "restarting", "failed"] as const),
      reason: maybe(string),
      engineVersion: maybe(string),
    })(outer.payload, `${path}.payload`);
    return {
      seq: outer.seq,
      kind: "engine-status",
      payload: {
        state: payload.state,
        ...(payload.reason !== undefined ? { reason: payload.reason } : {}),
        ...(payload.engineVersion !== undefined ? { engineVersion: payload.engineVersion } : {}),
      },
    };
  }
  if (outer.kind === "player-directive") {
    const payload = object({
      tile: nonNegativeInteger,
      op: oneOf(["close", "set_muted", "refresh_capability"] as const),
      muted: maybe(boolean),
      reason: maybe(string),
    })(outer.payload, `${path}.payload`);
    return {
      seq: outer.seq,
      kind: "player-directive",
      payload: {
        tile: payload.tile,
        op: payload.op,
        ...(payload.muted !== undefined ? { muted: payload.muted } : {}),
        ...(payload.reason !== undefined ? { reason: payload.reason } : {}),
      },
    };
  }
  const payload = object({
    reason: oneOf(["logout", "account_switched"] as const),
  })(outer.payload, `${path}.payload`);
  return { seq: outer.seq, kind: "session-revoked", payload };
};

export const eventsPollSchema: Schema<EventsPoll> = (value, path) => {
  const parsed = object({
    events: arrayOf(pollEventSchema, 64),
    nextSeq: nonNegativeInteger,
    resyncRequired: boolean,
    oldestSeq: nullable(nonNegativeInteger),
  })(value, path);
  for (let index = 1; index < parsed.events.length; index += 1) {
    if (parsed.events[index].seq <= parsed.events[index - 1].seq) {
      fail(`${path}.events[${index}].seq`, "events must be strictly ascending");
    }
  }
  return parsed;
};

export const upstreamPinsSchema: Schema<UpstreamPins> = object({
  repository: string,
  tag: string,
  commit: hexSha1,
  recordedAt: string,
});

export const enginePinsSchema: Schema<EnginePins> = object({
  repository: string,
  baseCommit: hexSha1,
  baseCommitFile: hexSha1,
  baseCommitMatchesLock: boolean,
  patchPath: string,
  patchSha256: hexSha256,
  patchLockSha256: hexSha256,
  patchHashMatchesLock: boolean,
  license: string,
});

export const featureSummarySchema: Schema<FeatureSummary> = (value, path) => {
  const parsed = object({
    total: nonNegativeInteger,
    implemented: nonNegativeInteger,
    absent: nonNegativeInteger,
    deferred: nonNegativeInteger,
    required: nonNegativeInteger,
    notApplicable: nonNegativeInteger,
    gridSixteenForkOnly: boolean,
  })(value, path);
  if (parsed.implemented + parsed.absent !== parsed.total) {
    fail(`${path}.total`, "upstream state counts do not add up");
  }
  if (parsed.required + parsed.deferred + parsed.notApplicable !== parsed.total) {
    fail(`${path}.total`, "port target counts do not add up");
  }
  return parsed;
};

export const playerPolicySchema: Schema<PlayerPolicy> = object({
  primary: string,
  fallback: string,
  audio: string,
  nativeBackend: boolean,
  adr: string,
  integratedBy: string,
});

export const aboutInfoSchema: Schema<AboutInfo> = object({
  appName: string,
  appVersion: string,
  appChannel: string,
  upstream: upstreamPinsSchema,
  engine: enginePinsSchema,
  features: featureSummarySchema,
  player: playerPolicySchema,
  dataSource,
});

// --------------------------------------------------------------- C16 account/login schemas

export const qrLoginState = oneOf([
  "pending",
  "scanned",
  "confirmed",
  "expired",
  "failed",
] as const);

export const qrFailureReason = oneOf([
  "network",
  "timeout",
  "rejected",
  "rate_limited",
  "upstream",
  "protocol",
  "secret_store",
  "not_configured",
] as const);

export const cloudFailure = oneOf([
  "network",
  "timeout",
  "auth_expired",
  "rejected",
  "rate_limited",
  "upstream",
  "protocol",
  "secret_store",
  "not_configured",
  "auth_required",
] as const);

/** The QR PNG URL must be same-origin relative (`img-src 'self'`; no `data:`/remote URL). */
export const sameOriginQrUrl: Schema<string> = (value, path) => {
  const parsed = string(value, path);
  return /^\/api\/qr\/[A-Za-z0-9_-]{1,64}\.png$/.test(parsed)
    ? parsed
    : fail(path, "expected a same-origin /api/qr/<id>.png URL");
};

export const accountQrStartSchema: Schema<AccountQrStart> = object({
  sessionId: opaqueId,
  qrPngUrl: sameOriginQrUrl,
  expiresAtMs: nonNegativeInteger,
});

export const accountQrPollSchema: Schema<AccountQrPoll> = object({
  state: qrLoginState,
  failure: nullable(qrFailureReason),
  detail: nullable(string),
  account: nullable(accountSchema),
});

export const accountSessionStatusSchema: Schema<AccountSessionStatus> = object({
  signedIn: boolean,
  account: nullable(accountSchema),
  region: nullable(region),
});


const errorDetailSchemas: Record<IpcErrorPayload["code"], Schema<Record<string, unknown>>> = {
  invalid_argument: object({ field: string, reason: string }),
  not_picked: object({ kind: pickKind }),
  cancelled: object({ kind: pickKind }),
  unavailable: object({
    component: oneOf(["device_service", "engine_supervisor", "file_picker", "ui_server"] as const),
    reason: oneOf(["not_integrated", "unreachable", "auth_required"] as const),
  }),
  persistence: object({
    operation: oneOf(["load_settings", "save_settings", "load_layout", "save_layout"] as const),
  }),
  camera: object({ reason: cameraControlFailure }),
  cloud: object({
    reason: cloudFailure,
    // C16d: the fine-grained cloud class (closed vocabulary from the Rust `ErrorClass`) and,
    // for a business rejection, the Xiaomi code plus a bounded server message. All optional,
    // so a transport/timeout failure keeps exactly the old shape.
    cloudClass: maybe(
      oneOf([
        "network",
        "timeout",
        "tls",
        "auth_expired",
        "invalid_credentials",
        "permission_denied",
        "rate_limited",
        "server",
        "client",
        "protocol",
        "rejected",
        "captcha_required",
        "two_factor_required",
        "qr_expired",
        "not_configured",
      ] as const),
    ),
    cloudCode: maybe(integer),
    message: maybe(boundedText(200)),
    // C16e: the names/codes-only summary of the bounded authentication recovery. Present only
    // when the client ran its single-shot refresh-and-replay for an authentication-class
    // business rejection, so a failure that never recovered keeps exactly the C16d shape.
    // Closed, value-free vocabulary: `class=<ErrorClass> code=<n|-> refresh=<not-attempted|
    // succeeded|failed> refresh_class=<ErrorClass|-> token_source=<confirm-payload|refreshed|
    // persisted> replay=<changed|unchanged|not-run>`.
    authRecovery: maybe(boundedText(200)),
  }),
  internal: object({ reason: string }),
};

export function ipcErrorSchema(value: unknown, path = "$error"): IpcErrorPayload {
  const shape = object({ code: oneOf(Object.keys(errorDetailSchemas) as [string, ...string[]]), detail: looseObject({}) });
  const parsed = shape(value, path);
  const detailSchema = errorDetailSchemas[parsed.code as IpcErrorPayload["code"]];
  const detail = detailSchema((value as { detail: unknown }).detail, `${path}.detail`);
  return { code: parsed.code, detail } as IpcErrorPayload;
}

export const commandResultSchemas: Record<CommandName, Schema<unknown>> = {
  engine_start: engineStatusSchema,
  engine_stop: engineStatusSchema,
  stream_open: streamOpenedSchema,
  stream_close: streamClosedSchema,
  stream_reconnect: streamReconnectSchema,
  snapshot_take: snapshotTakenSchema,
  recording_start: recordingStartedSchema,
  recording_stop: recordingResultSchema,
  recording_status: recordingStatusSchema,
  sd_timeline: sdTimelineSchema,
  sd_seek: sdPlaybackSchema,
  sd_live: sdLiveSchema,
  sd_playback_status: sdPlaybackStatusSchema,
  ptz_move: ptzMovedSchema,
  camera_power_set: cameraPowerSetSchema,
  dual_lens_switch: dualLensSwitchedSchema,
  events_poll: eventsPollSchema,
  app_origin: appOriginSchema,
  about_info: aboutInfoSchema,
  device_list: deviceListSchema,
  device_reconnect: deviceSchema,
  account_switch: accountSchema,
  account_logout: accountSchema,
  account_qr_start: accountQrStartSchema,
  account_qr_poll: accountQrPollSchema,
  account_session_status: accountSessionStatusSchema,
  engine_status: engineStatusSchema,
  layout_get: layoutSchema,
  layout_set: layoutSchema,
  settings_get: settingsSchema,
  settings_set: settingsSchema,
  snapshot_dir_pick: pickedDirSchema,
  window_set_fullscreen: windowStateSchema,
  shutdown: shutdownStateSchema,
  issue_capability: capabilityGrantSchema,
  report_player_stats: statsAcceptedSchema,
  player_diagnostics: playerDiagnosticsSchema,
};

export const emptyArgs = object({});

export const commandArgSchemas: Record<CommandName, Schema<unknown>> = {
  engine_start: emptyArgs,
  engine_stop: emptyArgs,
  stream_open: object({
    streamId: opaqueId,
    tile: nonNegativeInteger,
    transport: optional(playbackTransport, "mse"),
    muted: optional(boolean, true),
  }),
  stream_close: object({ tile: nonNegativeInteger }),
  stream_reconnect: object({ tile: nonNegativeInteger }),
  snapshot_take: object({ streamId: opaqueId }),
  recording_start: object({ streamId: opaqueId, tile: tileIndex }),
  recording_stop: object({ streamId: opaqueId }),
  recording_status: emptyArgs,
  sd_timeline: object({ streamId: opaqueId }),
  sd_seek: object({
    streamId: opaqueId,
    timestampMs: nonNegativeInteger,
    speed: playbackSpeed,
  }),
  sd_live: object({ streamId: opaqueId }),
  sd_playback_status: object({ streamId: opaqueId }),
  // Camera controls #36: the legacy `ptz_move` shape is kept, but only one finite axis at
  // a time (or all zero = stop) is a direction. Zoom and diagonal input are refused here
  // before a command leaves the renderer; the core refuses them again.
  ptz_move: (value, path) => {
    const parsed = object({
      streamId: opaqueId,
      pan: finiteNumber,
      tilt: finiteNumber,
      zoom: finiteNumber,
    })(value, path);
    for (const field of ["pan", "tilt", "zoom"] as const) {
      if (parsed[field] < -1 || parsed[field] > 1) {
        fail(`${path}.${field}`, "out_of_range");
      }
    }
    if (parsed.zoom !== 0) fail(`${path}.zoom`, "unsupported_control");
    if (parsed.pan !== 0 && parsed.tilt !== 0) {
      fail(`${path}.pan`, "single_axis_required");
    }
    return parsed;
  },
  camera_power_set: object({ deviceId: opaqueId, on: boolean }),
  dual_lens_switch: object({ streamId: opaqueId, lens: nonNegativeInteger }),
  events_poll: object({ afterSeq: nonNegativeInteger }),
  app_origin: emptyArgs,
  about_info: emptyArgs,
  device_list: object({ refresh: optional(boolean, false) }),
  device_reconnect: object({ deviceId: opaqueId }),
  account_switch: object({ accountId: opaqueId }),
  account_logout: emptyArgs,
  account_qr_start: emptyArgs,
  account_qr_poll: object({ sessionId: opaqueId }),
  account_session_status: emptyArgs,
  engine_status: emptyArgs,
  layout_get: emptyArgs,
  layout_set: object({ layout: layoutSchema }),
  settings_get: emptyArgs,
  settings_set: object({ settings: settingsSchema }),
  snapshot_dir_pick: object({ kind: pickKind }),
  window_set_fullscreen: object({ enabled: boolean }),
  shutdown: emptyArgs,
  issue_capability: object({ streamId: opaqueId, scope: capabilityScope }),
  report_player_stats: object({ stats: playerStatsSchema }),
  player_diagnostics: emptyArgs,
};

function isCommandName(value: string): value is CommandName {
  return (COMMAND_NAMES as readonly string[]).includes(value);
}

/** Validates a result payload for `command`. */
export function validateCommandResult(command: string, value: unknown): unknown {
  if (!isCommandName(command)) fail("$command", `unknown command ${command}`);
  return commandResultSchemas[command](value, `$.${command}`);
}

/** Validates an argument payload for `command` (used before invoking). */
export function validateCommandArgs(command: string, value: unknown): unknown {
  if (!isCommandName(command)) fail("$command", `unknown command ${command}`);
  return commandArgSchemas[command](value, `$.${command}.args`);
}
