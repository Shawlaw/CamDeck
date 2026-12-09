/**
 * C16g: the real `TileController` negotiating and playing an H.265 stream, and the terminal
 * behaviour when it cannot.
 *
 * These run the actual controller (`apps/web/src/player/controller.ts`) against a fake MSE
 * stack that records the MIME each `SourceBuffer` was opened with, plus a **synthetic fMP4
 * byte stream** in the shape the engine serves (the `ftyp`/`moof` boxes the owner measured:
 * `00000064 6d6f6f66 00000010 6d666864`). No camera, account or token is involved.
 *
 * What each test is sensitive to:
 *  * reverting the negotiation to the hard-coded `avc1` constant fails the H.265 tests;
 *  * reverting the terminal state to a reconnect fails the "no unbounded reconnect" test;
 *  * reverting the timer disposal fails the teardown test;
 *  * making `RenderCapabilities` a constant fails `codec-negotiation.spec.ts`.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { TileController, type TilePlaybackPatch } from "../src/player/controller";
import { ReconnectBudget, TimerBag, reconnectDelay } from "../src/player/retry";
import { createFakeIpc, type FakeIpc } from "./helpers";

// --------------------------------------------------------------- synthetic fMP4 fixture

/**
 * The first bytes of the engine's real answer, as hex, measured by the owner:
 * `00000064 6d6f6f66 00000010 6d666864` — a `moof` box whose first child is `mfhd`.
 *
 * A real decode needs a whole segment; this fixture is a structurally valid fMP4 prefix so the
 * append pipeline, the reader loop and the codec plumbing are exercised end to end. What is
 * being proven here is the transport/MIME wiring, not the codec implementation (WebView2's
 * decoder is proven separately by the release first-frame evidence).
 */
export const SYNTHETIC_HEVC_FMP4_PREFIX = Uint8Array.from([
  0x00, 0x00, 0x00, 0x64, // moof box size = 100
  0x6d, 0x6f, 0x6f, 0x66, // "moof"
  0x00, 0x00, 0x00, 0x10, // mfhd box size = 16
  0x6d, 0x66, 0x68, 0x64, // "mfhd"
  0x00, 0x00, 0x00, 0x00, // version/flags
  0x00, 0x00, 0x00, 0x01, // sequence_number = 1
]);

/** A short synthetic HEVC fMP4 segment: `styp` + the measured `moof` prefix + `mdat`. */
export function syntheticHevcSegment(): Uint8Array {
  const head = Uint8Array.from([
    0x00, 0x00, 0x00, 0x18, 0x73, 0x74, 0x79, 0x70, // size 24, "styp"
    0x68, 0x76, 0x63, 0x31, 0x00, 0x00, 0x00, 0x00, // major brand "hvc1"
    0x68, 0x76, 0x63, 0x31, 0x6d, 0x73, 0x64, 0x68, // compatible "hvc1msdh"
  ]);
  const mdat = Uint8Array.from([
    0x00, 0x00, 0x00, 0x0c, 0x6d, 0x64, 0x61, 0x74, // size 12, "mdat"
    0xde, 0xad, 0xbe, 0xef,
  ]);
  const out = new Uint8Array(head.length + SYNTHETIC_HEVC_FMP4_PREFIX.length + mdat.length);
  out.set(head, 0);
  out.set(SYNTHETIC_HEVC_FMP4_PREFIX, head.length);
  out.set(mdat, head.length + SYNTHETIC_HEVC_FMP4_PREFIX.length);
  return out;
}

// --------------------------------------------------------------------- fake MSE stack

class FakeSourceBuffer extends EventTarget {
  mode = "segments";
  updating = false;
  appended: Uint8Array[] = [];
  constructor(readonly openedWith: string) {
    super();
  }
  appendBuffer(data: ArrayBufferView): void {
    this.appended.push(new Uint8Array((data as Uint8Array).slice()));
    this.updating = true;
    queueMicrotask(() => {
      this.updating = false;
      this.dispatchEvent(new Event("updateend"));
    });
  }
  remove(): void {
    /* not used by these tests */
  }
  get buffered(): TimeRanges {
    return { length: 0, start: () => 0, end: () => 0 } as unknown as TimeRanges;
  }
}

class FakeMediaSource extends EventTarget {
  static supportedMimes: string[] = [];
  static instances: FakeMediaSource[] = [];
  static isTypeSupported(type: string): boolean {
    return FakeMediaSource.supportedMimes.includes(type);
  }
  readyState: "closed" | "open" = "closed";
  sourceBuffers: FakeSourceBuffer[] = [];
  constructor() {
    super();
    FakeMediaSource.instances.push(this);
    queueMicrotask(() => {
      this.readyState = "open";
      this.dispatchEvent(new Event("sourceopen"));
    });
  }
  addSourceBuffer(mime: string): FakeSourceBuffer {
    // Real MSE throws NotSupportedError for a MIME it cannot decode.
    if (!FakeMediaSource.supportedMimes.includes(mime)) {
      throw new DOMException(`unsupported ${mime}`, "NotSupportedError");
    }
    const buffer = new FakeSourceBuffer(mime);
    this.sourceBuffers.push(buffer);
    return buffer;
  }
  removeSourceBuffer(buffer: FakeSourceBuffer): void {
    this.sourceBuffers = this.sourceBuffers.filter((entry) => entry !== buffer);
  }
  endOfStream(): void {
    /* not used */
  }
}

function controllableStream(): {
  stream: ReadableStream<Uint8Array>;
  write: (bytes: Uint8Array) => void;
  end: () => void;
} {
  let controller: ReadableStreamDefaultController<Uint8Array> | null = null;
  const stream = new ReadableStream<Uint8Array>({
    start(inner) {
      controller = inner;
    },
  });
  return {
    stream,
    write: (bytes) => controller?.enqueue(bytes),
    end: () => controller?.close(),
  };
}

async function flush(times = 8): Promise<void> {
  for (let index = 0; index < times; index += 1) {
    // `setTimeout` is faked in the backoff tests: advance the clock explicitly instead of
    // awaiting a real timer (which would never resolve under fake timers).
    if (vi.isFakeTimers()) {
      await vi.advanceTimersByTimeAsync(0);
    } else {
      await new Promise((resolve) => setTimeout(resolve, 0));
    }
  }
  await Promise.resolve();
}

/** Drives `requestVideoFrameCallback` once so the controller records a first frame. */
function presentFrame(video: HTMLVideoElement): void {
  const callback = (video as unknown as {
    __frameCallback?: (now: number, metadata: { presentedFrames: number }) => void;
  }).__frameCallback;
  callback?.(0, { presentedFrames: 1 });
}

function mediaElements(): { video: HTMLVideoElement; audio: HTMLAudioElement } {
  const video = document.createElement("video");
  const audio = document.createElement("audio");
  document.body.append(video, audio);
  // jsdom has no rVFC: install a capture so a test can "present" a frame deterministically.
  (video as unknown as { requestVideoFrameCallback: unknown }).requestVideoFrameCallback = (
    callback: (now: number, metadata: { presentedFrames: number }) => void,
  ): number => {
    (video as unknown as { __frameCallback?: unknown }).__frameCallback = callback;
    return 1;
  };
  return { video, audio };
}

function h265FixtureIpc(): FakeIpc {
  const ipc = createFakeIpc();
  ipc.state.codecs.set("fixture-cam-e", {
    family: "h265",
    codecString: "hvc1.1.6.L153.B0",
    mseMime: 'video/mp4; codecs="hvc1.1.6.L153.B0"',
    probed: true,
  });
  return ipc;
}

type Harness = {
  ipc: FakeIpc;
  controller: TileController;
  patches: TilePlaybackPatch[];
  terminals: string[];
  stream: ReturnType<typeof controllableStream>;
  fetchMock: ReturnType<typeof vi.fn>;
};

function makeHarness(options: {
  streamId: string;
  tileIndex: number;
  ipc?: FakeIpc;
  supportedMimes?: string[];
}): Harness {
  const ipc = options.ipc ?? createFakeIpc();
  const patches: TilePlaybackPatch[] = [];
  const terminals: string[] = [];
  const { video, audio } = mediaElements();
  const stream = controllableStream();
  const fetchMock = vi.fn(async () => new Response(stream.stream));
  vi.stubGlobal("fetch", fetchMock);
  const controller = new TileController({
    ipc: ipc.client,
    streamId: options.streamId,
    tileIndex: options.tileIndex,
    engineOrigin: () => "http://127.0.0.1:39201",
    muted: true,
    video,
    audio,
    onUpdate: (patch) => patches.push(patch),
    onTerminal: (code) => terminals.push(code),
  });
  FakeMediaSource.supportedMimes = options.supportedMimes ?? [
    'video/mp4; codecs="avc1.42E01E"',
    'video/mp4; codecs="hvc1.1.6.L153.B0"',
  ];
  return { ipc, controller, patches, terminals, stream, fetchMock };
}

const OWNER_H265_MIME = 'video/mp4; codecs="hvc1.1.6.L153.B0"';
const H264_MIME = 'video/mp4; codecs="avc1.42E01E"';

beforeEach(() => {
  FakeMediaSource.instances = [];
  FakeMediaSource.supportedMimes = [];
  vi.stubGlobal("MediaSource", FakeMediaSource);
  let counter = 0;
  (URL as unknown as { createObjectURL: unknown }).createObjectURL = () => `blob:camdeck-${(counter += 1)}`;
  (URL as unknown as { revokeObjectURL: unknown }).revokeObjectURL = () => undefined;
  vi.spyOn(HTMLMediaElement.prototype, "play").mockImplementation(() => Promise.resolve());
  vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => undefined);
  vi.spyOn(HTMLMediaElement.prototype, "load").mockImplementation(() => undefined);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  delete (URL as unknown as { createObjectURL?: unknown }).createObjectURL;
  delete (URL as unknown as { revokeObjectURL?: unknown }).revokeObjectURL;
  document.body.innerHTML = "";
});

// ------------------------------------------------------------------------------- tests

describe("H.265 playback through the real controller (C16g)", () => {
  it("opens the MediaSource with the engine-announced hvc1 MIME and reaches first_frame", async () => {
    const harness = makeHarness({
      streamId: "fixture-cam-e",
      tileIndex: 4,
      ipc: h265FixtureIpc(),
    });
    await harness.controller.open();
    await flush();

    // The whole point: the SourceBuffer was opened for HEVC, not for the H.264 constant.
    const source = FakeMediaSource.instances[0];
    expect(source).toBeDefined();
    expect(source?.sourceBuffers[0]?.openedWith).toBe(OWNER_H265_MIME);
    expect(harness.controller.negotiatedMime()).toBe(OWNER_H265_MIME);
    expect(harness.controller.negotiatedCodec()).toBe("h265");
    expect(harness.controller.codecUnsupported()).toBe(false);

    // The synthetic fMP4 segment is appended to that buffer (the pipeline is live).
    harness.stream.write(syntheticHevcSegment());
    await flush();
    const buffer = source?.sourceBuffers[0];
    expect(buffer?.appended.length).toBeGreaterThanOrEqual(1);
    // The bytes that reached the buffer are the engine-shaped moof fixture.
    expect(Array.from(buffer?.appended[0]?.slice(0, 8) ?? [])).toEqual([0, 0, 0, 0x18, 0x73, 0x74, 0x79, 0x70]);

    // A presented frame is the first_frame contract.
    presentFrame(
      document.querySelector("video") as HTMLVideoElement,
    );
    await flush();
    expect(harness.controller.diagnostics().firstFrameMs).not.toBeNull();
    expect(harness.patches.some((patch) => patch.phase === "ready" && patch.playing === true)).toBe(true);
    // A healthy H.265 tile must never be declared unsupported.
    expect(harness.patches.some((patch) => patch.phase === "unsupported")).toBe(false);
    await harness.controller.close();
  });

  it("keeps H.264 on the avc1 MIME (regression: the old behaviour is unchanged)", async () => {
    const harness = makeHarness({ streamId: "fixture-cam-a", tileIndex: 0 });
    await harness.controller.open();
    await flush();
    expect(FakeMediaSource.instances[0]?.sourceBuffers[0]?.openedWith).toBe(H264_MIME);
    expect(harness.controller.negotiatedCodec()).toBe("h264");
    harness.stream.write(syntheticHevcSegment());
    await flush();
    expect(FakeMediaSource.instances[0]?.sourceBuffers[0]?.appended.length).toBeGreaterThanOrEqual(1);
    await harness.controller.close();
  });

  it("an H.265 stream on a machine without the HEVC decoder goes terminal and never reconnects", async () => {
    // Only H.264 is decodable here: exactly the "no Microsoft HEVC Video Extension" case.
    const harness = makeHarness({
      streamId: "fixture-cam-e",
      tileIndex: 4,
      ipc: h265FixtureIpc(),
      supportedMimes: [H264_MIME],
    });
    await harness.controller.open();
    await flush();

    // Terminal, honest state — no MediaSource, no fetch, no reconnect.
    expect(harness.controller.isTerminated()).toBe(true);
    expect(harness.controller.codecUnsupported()).toBe(true);
    const unsupported = harness.patches.find((patch) => patch.phase === "unsupported");
    expect(unsupported).toBeDefined();
    expect(unsupported?.errorCode).toBe("codec_unsupported_h265");
    expect(unsupported?.codec).toBe("h265");
    expect(harness.terminals).toEqual(["codec_unsupported_h265"]);
    // No media request was ever issued: the MIME was rejected before any data was pulled.
    expect(harness.fetchMock).not.toHaveBeenCalled();
    expect(FakeMediaSource.instances).toHaveLength(0);
    // And the core's consumer was released so the tile holds no engine connection.
    expect(harness.ipc.callsFor("stream_close").length).toBe(1);
    await harness.controller.close();
  });

  it("an unsupported codec is terminal even if the runtime lies and then rejects addSourceBuffer", async () => {
    // `isTypeSupported` says yes but `addSourceBuffer` throws NotSupportedError: the session
    // reports the distinct `codec` stage, which the controller turns into the same terminal
    // state instead of a fallback/reconnect storm.
    const harness = makeHarness({ streamId: "fixture-cam-e", tileIndex: 4, ipc: h265FixtureIpc() });
    const original = FakeMediaSource.prototype.addSourceBuffer;
    FakeMediaSource.prototype.addSourceBuffer = function (mime: string) {
      if (mime.includes("hvc1")) throw new DOMException("nope", "NotSupportedError");
      return original.call(this, mime);
    };
    try {
      await harness.controller.open();
      await flush();
    } finally {
      FakeMediaSource.prototype.addSourceBuffer = original;
    }
    expect(harness.controller.isTerminated()).toBe(true);
    expect(harness.controller.codecUnsupported()).toBe(true);
    expect(harness.terminals).toEqual(["codec_unsupported_h265"]);
    // Only ever one attempt: the failure was not retried.
    expect(harness.ipc.callsFor("stream_open").length).toBe(1);
    await harness.controller.close();
  });
});

describe("bounded reconnect (C16g)", () => {
  it("terminates after the budget is spent and schedules nothing afterwards", async () => {
    vi.useFakeTimers();
    const { video, audio } = mediaElements();
    const ipc = createFakeIpc();
    const terminals: string[] = [];
    const patches: TilePlaybackPatch[] = [];
    const controller = new TileController({
      ipc: ipc.client,
      streamId: "fixture-cam-a",
      tileIndex: 0,
      engineOrigin: () => "http://127.0.0.1:39201",
      muted: true,
      video,
      audio,
      onUpdate: (patch) => patches.push(patch),
      onTerminal: (code) => terminals.push(code),
    });
    const reconnect = controller.reconnect();
    // The first reconnect happens after the first backoff delay (500 ms).
    await vi.advanceTimersByTimeAsync(600);
    await reconnect;
    // Drive the loop to exhaustion: each reconnect re-opens (which fails at the fetch), and
    // the next reconnect spends the next attempt.
    for (let index = 0; index < 20; index += 1) {
      await vi.advanceTimersByTimeAsync(9000);
      await flush(4);
      if (controller.isTerminated()) break;
    }
    expect(controller.isTerminated()).toBe(true);
    expect(terminals).toContain("reconnect_exhausted");
    // The budget is honest: it never spent more than the ceiling.
    expect(controller.diagnostics().reconnectAttempts).toBeLessThanOrEqual(8);
    // No terminal phase shows "reconnecting".
    const last = patches[patches.length - 1];
    expect(last?.phase).toBe("error");
    // After teardown nothing can fire: advancing time produces no further work.
    const callsAfterTerminal = ipc.calls.length;
    await vi.advanceTimersByTimeAsync(60_000);
    await flush(4);
    expect(ipc.calls.length).toBe(callsAfterTerminal);
    await controller.close();
  });

  it("a decoded frame refills the budget (a working stream is never killed)", () => {
    const budget = new ReconnectBudget(3);
    expect(budget.next()).toMatchObject({ kind: "retry", attempt: 1 });
    expect(budget.next()).toMatchObject({ kind: "retry", attempt: 2 });
    budget.onDecodedFrame();
    expect(budget.used).toBe(0);
    expect(budget.next()).toMatchObject({ kind: "retry", attempt: 1 });
  });

  it("exhausts deterministically and reports terminal once", () => {
    const budget = new ReconnectBudget(2);
    expect(budget.next().kind).toBe("retry");
    expect(budget.next().kind).toBe("retry");
    expect(budget.next()).toEqual({ kind: "terminal", attempt: 2, reason: "exhausted" });
    // Repeated calls stay terminal: there is no path back to `retry`.
    for (let index = 0; index < 5; index += 1) {
      expect(budget.next().kind).toBe("terminal");
    }
    expect(reconnectDelay(1)).toBe(500);
    expect(reconnectDelay(2)).toBe(1000);
    expect(reconnectDelay(3)).toBe(2000);
    expect(reconnectDelay(4)).toBe(4000);
    expect(reconnectDelay(5)).toBe(8000);
    expect(reconnectDelay(99)).toBe(8000);
  });
});

describe("diagnostics ownership across a tile restart (C16g)", () => {
  // C16G-R02: `close()` used to delete the tile's E2E diagnostics entry unconditionally. A
  // stopped-and-restarted tile has *two* controllers alive for a moment: the old one is still
  // awaiting `stream_close` while the new one has already published. The stale `close()` then
  // erased the live controller's snapshot, so the tile looked like it had no session at all —
  // which is exactly what made the C16g runtime harness read `diagnostics: null` after a restart
  // and made a real defect invisible to the committed suite.
  //
  // The fix tracks the published snapshot by identity and removes the entry only when it is still
  // ours. These tests pin both halves: a stale close must not delete, and an owner close must.
  function registry(): Record<string, unknown> {
    const scope = globalThis as unknown as { __CAMDECK_E2E__?: Record<string, unknown> };
    return scope.__CAMDECK_E2E__ ?? {};
  }

  /**
   * Serves a *fresh*, never-ending body per fetch.
   *
   * `makeHarness` hands every controller the same `Response` stream, which two concurrent
   * sessions cannot both read (one would lock the other). These tests only need the session to
   * open and publish, so each fetch gets its own quiet stream.
   */
  function freshBodiesPerFetch(): void {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response(new ReadableStream<Uint8Array>({ start() {} }))),
    );
  }

  it("a stale controller's close() does not delete the live controller's snapshot", async () => {
    const ipc = createFakeIpc();
    const stale = makeHarness({ streamId: "fixture-cam-e", tileIndex: 0, ipc });
    const live = makeHarness({ streamId: "fixture-cam-e", tileIndex: 0, ipc });
    freshBodiesPerFetch();

    // Both controllers publish into the same tile slot; the live one wins (it started last).
    void stale.controller.open().catch(() => undefined);
    void live.controller.open().catch(() => undefined);
    await flush();
    const liveSnapshot = registry()["0"];
    expect(liveSnapshot).toBeTruthy();

    // The stale controller finishes its teardown *after* the live one published.
    await stale.controller.close();
    expect(registry()["0"]).toBe(liveSnapshot);
    expect(registry()["0"]).toBeTruthy();

    // The owner's own close still removes the entry, so a stopped tile is not reported as live.
    await live.controller.close();
    expect(registry()["0"]).toBeUndefined();
  });

  it("close() removes only its own entry, never one published by a newer session", async () => {
    const ipc = createFakeIpc();
    const first = makeHarness({ streamId: "fixture-cam-e", tileIndex: 2, ipc });
    freshBodiesPerFetch();
    void first.controller.open().catch(() => undefined);
    await flush();
    const firstSnapshot = registry()["2"];
    expect(firstSnapshot).toBeTruthy();

    // A restart on the same slot: the new controller publishes its own snapshot.
    const second = makeHarness({ streamId: "fixture-cam-e", tileIndex: 2, ipc });
    freshBodiesPerFetch();
    void second.controller.open().catch(() => undefined);
    await flush();
    expect(registry()["2"]).not.toBe(firstSnapshot);

    // Closing the old session must leave the new snapshot intact.
    await first.controller.close();
    expect(registry()["2"]).toBeTruthy();
    expect(registry()["2"]).not.toBe(firstSnapshot);
    await second.controller.close();
  });

  it("a controller that never published publishes nothing to delete", async () => {
    const ipc = createFakeIpc();
    const ipcHarness = makeHarness({ streamId: "fixture-cam-e", tileIndex: 3, ipc });
    const neighbour = makeHarness({ streamId: "fixture-cam-e", tileIndex: 4, ipc });
    freshBodiesPerFetch();
    void neighbour.controller.open().catch(() => undefined);
    await flush();
    const neighbourSnapshot = registry()["4"];

    // `ipcHarness` was never opened, so it owns no entry; closing it must not disturb tile 4.
    await ipcHarness.controller.close();
    expect(registry()["4"]).toBe(neighbourSnapshot);
    await neighbour.controller.close();
  });
});

describe("teardown leaves no live timer (C16g)", () => {
  it("dispose cancels every scheduled wake-up and refuses new ones", async () => {
    vi.useFakeTimers();
    const bag = new TimerBag();
    let fired = 0;
    bag.schedule(() => (fired += 1), 100);
    bag.schedule(() => (fired += 1), 200);
    expect(bag.size).toBe(2);
    bag.dispose();
    expect(bag.size).toBe(0);
    expect(bag.isDisposed).toBe(true);
    await vi.advanceTimersByTimeAsync(1000);
    expect(fired).toBe(0);
    // A late schedule is a no-op, so a closed tile cannot be resurrected.
    bag.schedule(() => (fired += 1), 10);
    await vi.advanceTimersByTimeAsync(1000);
    expect(fired).toBe(0);
    bag.dispose();
  });

  it("close() during a backoff wait leaves no wake-up behind", async () => {
    vi.useFakeTimers();
    const { video, audio } = mediaElements();
    const ipc = createFakeIpc();
    const controller = new TileController({
      ipc: ipc.client,
      streamId: "fixture-cam-a",
      tileIndex: 0,
      engineOrigin: () => "http://127.0.0.1:39201",
      muted: true,
      video,
      audio,
      onUpdate: () => undefined,
      onTerminal: () => undefined,
    });
    const reconnect = controller.reconnect();
    await vi.advanceTimersByTimeAsync(100);
    // Teardown mid-backoff: the pending wake-up must be cancelled, not merely ignored.
    await controller.close();
    const callsAfterClose = ipc.calls.length;
    await vi.advanceTimersByTimeAsync(30_000);
    await reconnect;
    await flush(4);
    expect(ipc.calls.length).toBe(callsAfterClose);
    expect(controller.sessionOpen()).toBe(false);
  });
});
