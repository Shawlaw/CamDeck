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
import { createFakeIpc, mountApp, settle, type FakeIpc } from "./helpers";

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

/**
 * The core's answer when its bounded codec probe timed out (C22).
 *
 * This is the owner's real shape: the MISS login took ~10 s, the 2 s probe answered nothing, so
 * `stream_open.codec` is `unknown` / `probed: false` and `mseMime` is only the historical
 * default. The stream's own `Content-Type` must decide the SourceBuffer.
 */
function unmeasuredCodecIpc(streamId: string): FakeIpc {
  const ipc = createFakeIpc();
  ipc.state.codecs.set(streamId, {
    family: "unknown",
    codecString: null,
    mseMime: 'video/mp4; codecs="avc1.42E01E"',
    probed: false,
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
  /** C22: the `Content-Type` the synthetic engine's media response announces. */
  contentType?: string | null;
}): Harness {
  const ipc = options.ipc ?? createFakeIpc();
  const patches: TilePlaybackPatch[] = [];
  const terminals: string[] = [];
  const { video, audio } = mediaElements();
  const stream = controllableStream();
  // The engine's `/api/stream.mp4` answers with its own `Content-Type`; the session opens the
  // SourceBuffer with exactly that string (C22), so the fake fetch must announce one.
  const contentType = options.contentType === undefined ? H264_MIME : options.contentType;
  const fetchMock = vi.fn(async () => {
    const headers = new Headers();
    if (contentType !== null) headers.set("Content-Type", contentType);
    return new Response(stream.stream, { headers });
  });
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
      contentType: OWNER_H265_MIME,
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
    const harness = makeHarness({
      streamId: "fixture-cam-e",
      tileIndex: 4,
      ipc: h265FixtureIpc(),
      contentType: OWNER_H265_MIME,
    });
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

describe("codec from the stream response (C22)", () => {
  it("an unmeasured stream opens the hvc1 MIME the response announces and reaches first_frame", async () => {
    // The owner's shape: the 2 s codec probe timed out behind a ~10 s MISS login, so
    // `stream_open.codec` is unknown/probed=false and `mseMime` is only the H.264 default.
    const harness = makeHarness({
      streamId: "fixture-cam-c22",
      tileIndex: 4,
      ipc: unmeasuredCodecIpc("fixture-cam-c22"),
      contentType: OWNER_H265_MIME,
    });
    await harness.controller.open();
    await flush();

    const ipcCodec = harness.ipc.state.codecs.get("fixture-cam-c22");
    expect(ipcCodec).toMatchObject({ family: "unknown", probed: false });
    // …and the session adopts the stream's announced codec as this tile's measurement (C22).
    expect(harness.controller.negotiatedCodec()).toBe("h265");
    expect(harness.controller.diagnostics().codecProbed).toBe(true);
    // No early terminal decision was taken from the unmeasured default …
    expect(harness.controller.isTerminated()).toBe(false);
    expect(harness.patches.some((patch) => patch.phase === "unsupported")).toBe(false);

    // … the stream's own `Content-Type` opened the SourceBuffer, not the H.264 default.
    const source = FakeMediaSource.instances[0];
    expect(source).toBeDefined();
    expect(source?.sourceBuffers[0]?.openedWith).toBe(OWNER_H265_MIME);
    expect(source?.sourceBuffers[0]?.openedWith).not.toBe(H264_MIME);
    expect(harness.controller.negotiatedMime()).toBe(OWNER_H265_MIME);
    expect(harness.controller.diagnostics().mseMime).toBe(OWNER_H265_MIME);
    // No H.265-specific terminal state: this machine can decode it.
    expect(harness.controller.codecUnsupported()).toBe(false);

    // The synthetic fMP4 segment reaches that buffer and a presented frame is first_frame.
    harness.stream.write(syntheticHevcSegment());
    await flush();
    expect(source?.sourceBuffers[0]?.appended.length).toBeGreaterThanOrEqual(1);
    presentFrame(document.querySelector("video") as HTMLVideoElement);
    await flush();
    expect(harness.controller.diagnostics().firstFrameMs).not.toBeNull();
    expect(harness.patches.some((patch) => patch.phase === "ready" && patch.playing === true)).toBe(
      true,
    );
    expect(harness.terminals).toEqual([]);
    await harness.controller.close();
  });

  it("an hvc1 Content-Type this runtime cannot decode is terminal with the H.265 message", async () => {
    // The core could not measure the codec, but the stream itself says hvc1 and this runtime
    // has no HEVC decoder: the terminal message must still name H.265 (C16g vocabulary).
    const harness = makeHarness({
      streamId: "fixture-cam-c22",
      tileIndex: 4,
      ipc: unmeasuredCodecIpc("fixture-cam-c22"),
      contentType: OWNER_H265_MIME,
      supportedMimes: [H264_MIME],
    });
    await harness.controller.open();
    await flush();

    expect(harness.controller.isTerminated()).toBe(true);
    expect(harness.controller.codecUnsupported()).toBe(true);
    const unsupported = harness.patches.find((patch) => patch.phase === "unsupported");
    expect(unsupported).toBeDefined();
    expect(unsupported?.errorCode).toBe("codec_unsupported_h265");
    expect(unsupported?.codec).toBe("h265");
    expect(harness.terminals).toEqual(["codec_unsupported_h265"]);
    // The response *was* read (its header named the codec), but no MediaSource was created and
    // the tile never entered the reconnect loop.
    expect(harness.fetchMock).toHaveBeenCalledTimes(1);
    expect(FakeMediaSource.instances).toHaveLength(0);
    expect(harness.ipc.callsFor("stream_open").length).toBe(1);
    expect(harness.ipc.callsFor("stream_close").length).toBe(1);
    await harness.controller.close();
  });

  it("a measured-and-unsupported codec still terminates before any media request", async () => {
    // C22 must not weaken C16g: when the core *did* measure an undecodable codec, the tile goes
    // terminal before the fetch — the fetch-first path is for unmeasured streams only.
    const harness = makeHarness({
      streamId: "fixture-cam-e",
      tileIndex: 4,
      ipc: h265FixtureIpc(),
      supportedMimes: [H264_MIME],
    });
    await harness.controller.open();
    await flush();

    expect(harness.controller.isTerminated()).toBe(true);
    expect(harness.controller.codecUnsupported()).toBe(true);
    expect(harness.terminals).toEqual(["codec_unsupported_h265"]);
    expect(harness.fetchMock).not.toHaveBeenCalled();
    expect(FakeMediaSource.instances).toHaveLength(0);
    expect(harness.ipc.callsFor("stream_open").length).toBe(1);
    await harness.controller.close();
  });

  it("adopts the announced codec and keeps an H.265 failure off the WebRTC fallback", async () => {
    const harness = makeHarness({
      streamId: "fixture-cam-adopt",
      tileIndex: 5,
      ipc: unmeasuredCodecIpc("fixture-cam-adopt"),
      contentType: OWNER_H265_MIME,
    });
    const stream = controllableStream();
    let fetches = 0;
    harness.fetchMock.mockImplementation(async () => {
      fetches += 1;
      if (fetches === 1) {
        return new Response(stream.stream, { headers: { "Content-Type": OWNER_H265_MIME } });
      }
      // The reader reopen after the response ends is refused by the engine: a `request` error on
      // a session that is now known to carry H.265.
      return new Response("engine busy", { status: 503 });
    });
    await harness.controller.open();
    await flush();

    // The stream's own header is a measurement: the tile reports measured H.265, probed.
    const adopted = harness.controller.diagnostics();
    expect(adopted.codec).toBe("h265");
    expect(adopted.codecProbed).toBe(true);
    expect(adopted.mseMime).toBe(OWNER_H265_MIME);
    expect(harness.controller.negotiatedCodec()).toBe("h265");
    expect(adopted.fallbackCount).toBe(0);

    // The live response ends and the reader reopen is answered with 503.
    stream.end();
    await new Promise((resolve) => setTimeout(resolve, 320));
    await flush();

    // C16g behaviour for a measured H.265 stream: bounded reconnect, never the useless WebRTC
    // fallback (the WebRTC receiver offers no H.265 and the engine does not transcode).
    const after = harness.controller.diagnostics();
    expect(after.fallbackCount).toBe(0);
    expect(after.mseFailures).toBe(1);
    expect(harness.patches.some((patch) => patch.transport === "webrtc")).toBe(false);
    expect(harness.patches.some((patch) => patch.phase === "reconnecting")).toBe(true);
    await harness.controller.close();
  });

  it("a slow response head does not consume the first-frame budget", async () => {
    vi.useFakeTimers();
    const harness = makeHarness({
      streamId: "fixture-cam-slow",
      tileIndex: 1,
      contentType: OWNER_H265_MIME,
    });
    const stream = controllableStream();
    harness.fetchMock.mockImplementation(
      () =>
        new Promise<Response>((resolve) => {
          // The engine answers only once its producer is up: 25 s, past the old pre-fetch 20 s
          // first-frame timer, but inside the dedicated start budget.
          setTimeout(
            () =>
              resolve(
                new Response(stream.stream, {
                  headers: { "Content-Type": OWNER_H265_MIME },
                }),
              ),
            25_000,
          );
        }),
    );
    const opening = harness.controller.open();
    // Still waiting for the response head: the first-frame budget has not started and nothing
    // may be declared a media failure yet.
    await vi.advanceTimersByTimeAsync(21_000);
    expect(harness.controller.diagnostics().mseFailures).toBe(0);
    expect(
      harness.patches.some((patch) => patch.phase === "error" || patch.phase === "reconnecting"),
    ).toBe(false);

    // Headers arrive: the session starts and bytes can flow.
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    await opening;
    expect(harness.controller.diagnostics().mseFailures).toBe(0);

    presentFrame(document.querySelector("video") as HTMLVideoElement);
    await flush();
    expect(harness.controller.diagnostics().firstFrameMs).not.toBeNull();
    expect(harness.patches.some((patch) => patch.phase === "ready" && patch.playing === true)).toBe(
      true,
    );

    // The re-armed first-frame watchdog never fires into a healthy session.
    await vi.advanceTimersByTimeAsync(30_000);
    await flush();
    expect(harness.controller.isTerminated()).toBe(false);
    expect(harness.controller.diagnostics().mseFailures).toBe(0);
    await harness.controller.close();
  });

  it("a live session that never presents a frame still times out 20 s after it started", async () => {
    vi.useFakeTimers();
    const harness = makeHarness({ streamId: "fixture-cam-silent", tileIndex: 2 });
    void harness.controller.open();
    await flush();
    expect(harness.controller.diagnostics().mseFailures).toBe(0);
    // The first-frame clock runs from the live session, so 19 s after start is still healthy…
    await vi.advanceTimersByTimeAsync(19_000);
    await flush();
    expect(harness.controller.diagnostics().mseFailures).toBe(0);
    // …and 20 s after start the watchdog fires (the pre-start budget was only 30 s).
    await vi.advanceTimersByTimeAsync(1_100);
    await flush();
    expect(harness.controller.diagnostics().mseFailures).toBe(1);
    expect(
      harness.patches.some((patch) => patch.phase === "reconnecting" || patch.phase === "error"),
    ).toBe(true);
    await harness.controller.close();
  });
});

describe("a response without a Content-Type (C22-R08)", () => {
  it("publishes no codec and the mounted tile says the stream carried none", async () => {
    // The reviewer's real path: a 200 media response with NO Content-Type. Nothing was announced
    // and nothing was measured. The terminal used to publish codec "h264" (the `MseSession.mime`
    // default fallback) and the tile claimed the PC cannot decode H.264 — a codec the stream
    // never claimed. Now the tile publishes no codec and shows the honest no-codec hint.
    const harness = makeHarness({
      streamId: "fixture-cam-noct",
      tileIndex: 2,
      ipc: unmeasuredCodecIpc("fixture-cam-noct"),
      contentType: null,
      supportedMimes: [H264_MIME],
    });
    await harness.controller.open();
    await flush();

    expect(harness.controller.isTerminated()).toBe(true);
    const unsupported = harness.patches.find((patch) => patch.phase === "unsupported");
    expect(unsupported).toBeDefined();
    expect(unsupported?.errorCode).toBe("codec_unsupported");
    // Neither the H.264 default nor the "unknown" placeholder is published as a codec.
    expect(unsupported?.codec ?? null).toBeNull();
    expect(harness.terminals).toEqual(["codec_unsupported"]);
    // The response head itself was the failure: no MediaSource, one request, no reconnect.
    expect(FakeMediaSource.instances).toHaveLength(0);
    expect(harness.fetchMock).toHaveBeenCalledTimes(1);
    expect(harness.ipc.callsFor("stream_open")).toHaveLength(1);
    await harness.controller.close();

    // A mounted CameraTile renders the honest hint for exactly that published patch.
    const { wrapper, store } = await mountApp();
    store.setTilePlayback(2, {
      phase: "unsupported",
      codec: unsupported?.codec ?? null,
      errorCode: unsupported?.errorCode ?? "codec_unsupported",
      playing: false,
    });
    await settle();
    const hint = wrapper.find('[data-testid="tile-unsupported-hint-2"]').text();
    expect(hint).toContain("Content-Type");
    expect(hint).toContain("播放诊断");
    expect(hint).not.toContain("H.264");
    wrapper.unmount();
  });
});

describe("early codec adoption from the response head (C22-R05)", () => {
  it("a synchronous first-append failure on an unmeasured hvc1 stream stays on MSE", async () => {
    const harness = makeHarness({
      streamId: "fixture-cam-r05a",
      tileIndex: 6,
      ipc: unmeasuredCodecIpc("fixture-cam-r05a"),
      contentType: OWNER_H265_MIME,
    });
    // A first append that throws synchronously: the error fires before `start()` resolves.
    const originalAppend = FakeSourceBuffer.prototype.appendBuffer;
    FakeSourceBuffer.prototype.appendBuffer = function (): void {
      throw new Error("synthetic first append failure");
    };
    try {
      harness.stream.write(syntheticHevcSegment());
      await harness.controller.open();
      await flush();
    } finally {
      FakeSourceBuffer.prototype.appendBuffer = originalAppend;
    }

    // C22-R05: the response's header was already adopted as the measurement, so the failure is
    // classified as H.265 and takes the bounded reconnect — never the WebRTC fallback.
    expect(harness.controller.diagnostics().codec).toBe("h265");
    expect(harness.controller.diagnostics().fallbackCount).toBe(0);
    expect(harness.patches.some((patch) => patch.transport === "webrtc")).toBe(false);
    expect(harness.controller.diagnostics().mseFailures).toBe(1);
    expect(harness.controller.diagnostics().lastError).toBe("mse_append");
    expect(harness.patches.some((patch) => patch.phase === "reconnecting")).toBe(true);
    await harness.controller.close();
  });

  it("a conflicting stream_open measurement does not beat the response announcement", async () => {
    // The core's probe says H.264 (`probed: true`), but the media response itself announces hvc1.
    const harness = makeHarness({ streamId: "fixture-cam-r05b", tileIndex: 7 });
    const stream = controllableStream();
    let fetches = 0;
    harness.fetchMock.mockImplementation(async () => {
      fetches += 1;
      if (fetches === 1) {
        return new Response(stream.stream, { headers: { "Content-Type": OWNER_H265_MIME } });
      }
      return new Response("engine busy", { status: 503 });
    });
    await harness.controller.open();
    await flush();

    const adopted = harness.controller.diagnostics();
    expect(adopted.codec).toBe("h265");
    expect(adopted.codecProbed).toBe(true);
    expect(adopted.mseMime).toBe(OWNER_H265_MIME);

    // A later `request` failure on this session must stay on MSE (H.265 reconnect).
    stream.end();
    await new Promise((resolve) => setTimeout(resolve, 320));
    await flush();
    expect(harness.controller.diagnostics().fallbackCount).toBe(0);
    expect(harness.patches.some((patch) => patch.transport === "webrtc")).toBe(false);
    expect(harness.controller.diagnostics().mseFailures).toBe(1);
    expect(harness.patches.some((patch) => patch.phase === "reconnecting")).toBe(true);
    await harness.controller.close();
  });

  it("adopts a promoted replacement's codec when it differs from the live session", async () => {
    const harness = makeHarness({ streamId: "fixture-cam-r05c", tileIndex: 8 });
    const live = controllableStream();
    const candidate = controllableStream();
    let fetches = 0;
    harness.fetchMock.mockImplementation(async () => {
      fetches += 1;
      const stream = fetches === 1 ? live : candidate;
      return new Response(stream.stream, {
        headers: { "Content-Type": fetches === 1 ? H264_MIME : OWNER_H265_MIME },
      });
    });
    // Every `<video>` (including the internal replacement staging element) can present a frame.
    const frameCallbacks = new WeakMap<
      HTMLVideoElement,
      (now: number, metadata: { presentedFrames: number }) => void
    >();
    const prototype = HTMLVideoElement.prototype as unknown as {
      requestVideoFrameCallback?: unknown;
    };
    const original = prototype.requestVideoFrameCallback;
    prototype.requestVideoFrameCallback = function (
      this: HTMLVideoElement,
      callback: (now: number, metadata: { presentedFrames: number }) => void,
    ): number {
      frameCallbacks.set(this, callback);
      return 1;
    };
    try {
      await harness.controller.open();
      await flush();
      expect(harness.controller.diagnostics().codec).toBe("h264");
      expect(harness.controller.diagnostics().mseMime).toBe(H264_MIME);

      const replacing = harness.controller.replaceSession();
      await flush(12);
      const staging = document.querySelector(
        "video.tile__video--replacement",
      ) as HTMLVideoElement | null;
      expect(staging).toBeTruthy();
      frameCallbacks.get(staging as HTMLVideoElement)?.(0, { presentedFrames: 1 });
      const outcome = await replacing;
      await flush();
      expect(outcome).toBe("swapped");
      // The promoted session announces hvc1: that is this tile's measurement now.
      expect(harness.controller.diagnostics().codec).toBe("h265");
      expect(harness.controller.diagnostics().codecProbed).toBe(true);
      expect(harness.controller.diagnostics().mseMime).toBe(OWNER_H265_MIME);
    } finally {
      prototype.requestVideoFrameCallback = original;
    }
    await harness.controller.close();
  });
});

describe("watchdog lifecycle per attempt (C22-R04)", () => {
  it("a later attempt whose headers never arrive times out instead of staying connecting", async () => {
    vi.useFakeTimers();
    const harness = makeHarness({
      streamId: "fixture-cam-e",
      tileIndex: 3,
      ipc: h265FixtureIpc(),
      contentType: OWNER_H265_MIME,
    });
    const first = controllableStream();
    let fetches = 0;
    harness.fetchMock.mockImplementation((_url: string, init: RequestInit) => {
      fetches += 1;
      if (fetches === 1) {
        return Promise.resolve(
          new Response(first.stream, { headers: { "Content-Type": OWNER_H265_MIME } }),
        );
      }
      // The later attempt's engine accepts the request and never answers headers.
      return new Promise<Response>((_resolve, reject) => {
        const signal = init.signal as AbortSignal;
        signal.addEventListener("abort", () =>
          reject(new DOMException("aborted", "AbortError")),
        );
      });
    });
    void harness.controller.open();
    await flush();
    presentFrame(document.querySelector("video") as HTMLVideoElement);
    await flush();
    expect(harness.controller.diagnostics().firstFrameMs).not.toBeNull();

    // A reconnect starts a fresh attempt whose response head never arrives.
    void harness.controller.reconnect().catch(() => undefined);
    await vi.advanceTimersByTimeAsync(700);
    await flush();
    expect(harness.controller.isTerminated()).toBe(false);
    expect(harness.controller.diagnostics().mseFailures).toBe(0);

    // 29 s into the attempt: the per-attempt start budget (30 s) has not expired.
    await vi.advanceTimersByTimeAsync(29_000);
    await flush();
    expect(harness.controller.diagnostics().mseFailures).toBe(0);

    // C22-R04: the tile already saw a frame in its *first* session, but this attempt has not —
    // the watchdog must still fire and hand the tile back to recovery.
    await vi.advanceTimersByTimeAsync(1_500);
    await flush();
    expect(harness.controller.diagnostics().mseFailures).toBe(1);
    expect(harness.controller.diagnostics().lastError).toBe("mse_first_frame_timeout");
    // It went through the bounded reconnect (a new attempt), never stuck `connecting` forever.
    expect(harness.patches.some((patch) => patch.phase === "reconnecting")).toBe(true);
    expect(harness.controller.diagnostics().opens).toBeGreaterThanOrEqual(2);
    expect(harness.controller.isTerminated()).toBe(false);
    await harness.controller.close();
  });

  it("close() during the start phase leaves no timer, no stats interval and no error", async () => {
    vi.useFakeTimers();
    const harness = makeHarness({ streamId: "fixture-cam-r04b", tileIndex: 1 });
    harness.fetchMock.mockImplementation(
      (_url: string, init: RequestInit) =>
        new Promise<Response>((_resolve, reject) => {
          const signal = init.signal as AbortSignal;
          signal.addEventListener("abort", () =>
            reject(new DOMException("aborted", "AbortError")),
          );
        }),
    );
    const opening = harness.controller.open();
    await flush(2);
    expect(harness.controller.diagnostics().phase).toBe("connecting");

    await harness.controller.close();
    await opening;
    await flush(2);

    // C22-R04: the start watchdog and the statistics intervals must not outlive the tile.
    expect(vi.getTimerCount()).toBe(0);
    expect(harness.terminals).toEqual([]);
    expect(harness.patches.some((patch) => patch.phase === "error")).toBe(false);
  });

  it("a terminal during the start phase leaves no timer and no stats interval", async () => {
    vi.useFakeTimers();
    // Unmeasured stream whose response announces hvc1 on a runtime without HEVC: the session
    // reports `codec` while `start()` is still in flight, so the tile terminates mid-start.
    const harness = makeHarness({
      streamId: "fixture-cam-r04c",
      tileIndex: 2,
      ipc: unmeasuredCodecIpc("fixture-cam-r04c"),
      contentType: OWNER_H265_MIME,
      supportedMimes: [H264_MIME],
    });
    void harness.controller.open();
    await flush(4);

    expect(harness.controller.isTerminated()).toBe(true);
    expect(harness.controller.diagnostics().phase).toBe("unsupported");
    expect(harness.terminals).toEqual(["codec_unsupported_h265"]);
    expect(vi.getTimerCount()).toBe(0);
    expect(harness.ipc.callsFor("stream_close")).toHaveLength(1);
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
      vi.fn(
        async () =>
          new Response(new ReadableStream<Uint8Array>({ start() {} }), {
            // The session reads its MIME from this header (C22).
            headers: { "Content-Type": H264_MIME },
          }),
      ),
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
