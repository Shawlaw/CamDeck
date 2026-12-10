/**
 * C08b session-lifetime invariants for the MSE player.
 *
 * `apps/web` runs in jsdom, which has no MediaSource/SourceBuffer, so these tests cover the
 * lifecycle rules with a deterministic fake MSE stack:
 *
 *  * one session creates exactly one MediaSource and keeps it across reader reopens;
 *  * an element rebind re-uses the same MediaSource (only the object URL changes);
 *  * a QuotaExceededError trims buffered history and retries the same chunk;
 *  * `close()` is the only path that discards the session.
 *
 * The real WebView2 behaviour is proven by `scripts/integration/c08_e2e.mjs`
 * (`mediaSourceCreations` per tile), because jsdom cannot decode media.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { H264_BASELINE_MIME, H265_HVC1_MIME } from "../src/player/capabilities";
import { MseSession, MSE_MIME, type MseHooks } from "../src/player/mse";
import {
  MSE_MAX_SESSIONS_PER_ORIGIN,
  acquireMseReplacementSlot,
  acquireMseSessionSlot,
  mseReplacementSlotsInUse,
  mseSessionSlotsInUse,
  releaseMseReplacementSlot,
  releaseMseSessionSlot,
} from "../src/player/mse";

type FakeRange = { start: number; end: number };

class FakeTimeRanges implements TimeRanges {
  constructor(private readonly ranges: FakeRange[]) {}
  get length(): number {
    return this.ranges.length;
  }
  start(index: number): number {
    return this.ranges[index]?.start ?? 0;
  }
  end(index: number): number {
    return this.ranges[index]?.end ?? 0;
  }
}

class FakeSourceBuffer extends EventTarget {
  mode = "segments";
  updating = false;
  ranges: FakeRange[] = [];
  appended: Uint8Array[] = [];
  removed: Array<[number, number]> = [];
  failNext: Error | null = null;

  get buffered(): TimeRanges {
    return new FakeTimeRanges(this.ranges);
  }

  appendBuffer(data: ArrayBufferView): void {
    if (this.failNext) {
      const error = this.failNext;
      this.failNext = null;
      throw error;
    }
    this.appended.push(new Uint8Array((data as Uint8Array).slice()));
    this.updating = true;
    queueMicrotask(() => {
      this.updating = false;
      this.dispatchEvent(new Event("updateend"));
    });
  }

  remove(start: number, end: number): void {
    this.removed.push([start, end]);
    // Emulate the real MSE behaviour: removed data leaves the buffered range.
    this.ranges = this.ranges
      .map((range) => ({ start: Math.max(range.start, end), end: range.end }))
      .filter((range) => range.end > range.start);
    this.updating = true;
    queueMicrotask(() => {
      this.updating = false;
      this.dispatchEvent(new Event("updateend"));
    });
  }
}

class FakeMediaSource extends EventTarget {
  /** When set, exactly these MIME strings are reported decodable (null = everything). */
  static supportedTypes: string[] | null = null;
  static isTypeSupported(type: string): boolean {
    return FakeMediaSource.supportedTypes === null || FakeMediaSource.supportedTypes.includes(type);
  }
  readyState: "closed" | "open" = "closed";
  sourceBuffers: FakeSourceBuffer[] = [];
  /** The MIME each SourceBuffer was opened with (C22: must be the response's own string). */
  openedWith: string[] = [];
  duration = Number.NaN;
  appended: Uint8Array[] = [];

  constructor() {
    super();
    queueMicrotask(() => {
      this.readyState = "open";
      this.dispatchEvent(new Event("sourceopen"));
    });
  }

  addSourceBuffer(mime = ""): FakeSourceBuffer {
    this.openedWith.push(mime);
    const buffer = new FakeSourceBuffer();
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
  write: (bytes: number[]) => void;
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
    write: (bytes) => {
      controller?.enqueue(new Uint8Array(bytes));
    },
    end: () => {
      controller?.close();
    },
  };
}

/** Flushes microtasks and the zero-delay timers the append pipeline uses. */
async function flush(times = 6): Promise<void> {
  for (let index = 0; index < times; index += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
}

/** The historical default announcement: what a synthetic H.264 engine answers with. */
const H264_CONTENT_TYPE = H264_BASELINE_MIME;

/**
 * A media response in the engine's shape (C22).
 *
 * The session reads the codec from this response's `Content-Type`, so every fake fetch in this
 * file has to announce one exactly like `/api/stream.mp4` does.
 */
function mediaResponse(
  stream: ReadableStream<Uint8Array>,
  contentType: string | null = H264_CONTENT_TYPE,
): Response {
  const headers = new Headers();
  if (contentType !== null) headers.set("Content-Type", contentType);
  return new Response(stream, { headers });
}

function hooks(): MseHooks & { errors: Array<[string, number | undefined]>; firstFrames: number[] } {
  const errors: Array<[string, number | undefined]> = [];
  const firstFrames: number[] = [];
  return {
    errors,
    firstFrames,
    onFirstFrame: (elapsed) => firstFrames.push(elapsed),
    onError: (stage, status) => errors.push([stage, status]),
  };
}

describe("MSE session lifetime (C08b)", () => {
  let createdSources: FakeMediaSource[];
  let createObjectUrl: ReturnType<typeof vi.fn>;
  let revokeObjectUrl: ReturnType<typeof vi.fn>;
  let fetchMock: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    createdSources = [];
    FakeMediaSource.supportedTypes = null;
    class TrackingMediaSource extends FakeMediaSource {
      constructor() {
        super();
        createdSources.push(this);
      }
    }
    vi.stubGlobal("MediaSource", TrackingMediaSource);
    let objectUrlCounter = 0;
    createObjectUrl = vi.fn(() => `blob:camdeck-${(objectUrlCounter += 1)}`);
    revokeObjectUrl = vi.fn();
    (URL as unknown as { createObjectURL: unknown }).createObjectURL = createObjectUrl;
    (URL as unknown as { revokeObjectURL: unknown }).revokeObjectURL = revokeObjectUrl;
    fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    vi.spyOn(HTMLMediaElement.prototype, "play").mockImplementation(() => Promise.resolve());
    vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => undefined);
    vi.spyOn(HTMLMediaElement.prototype, "load").mockImplementation(() => undefined);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    delete (URL as unknown as { createObjectURL?: unknown }).createObjectURL;
    delete (URL as unknown as { revokeObjectURL?: unknown }).revokeObjectURL;
    document.body.innerHTML = "";
  });

  function mediaElement(): HTMLVideoElement {
    const video = document.createElement("video");
    document.body.appendChild(video);
    return video;
  }

  it("keeps one MediaSource while the reader is reopened and keeps appending", async () => {
    const first = controllableStream();
    const second = controllableStream();
    fetchMock.mockResolvedValueOnce(mediaResponse(first.stream)).mockResolvedValueOnce(mediaResponse(second.stream));
    const mint = vi.fn(async () => "capability-2");
    const sessionHooks = hooks();
    const session = new MseSession(mediaElement(), sessionHooks);

    await session.start({ engineOrigin: "http://127.0.0.1:9", streamId: "cam", token: "test-capability-token", mint });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const requestUrl = String(fetchMock.mock.calls[0]?.[0] ?? "");
    // The live session is one unbounded request: no per-segment `duration` parameter.
    expect(requestUrl).toContain("/api/stream.mp4?src=cam");
    expect(requestUrl).not.toContain("duration");
    expect(createdSources).toHaveLength(1);
    expect(session.mediaSourceCreations).toBe(1);

    first.write([1, 2, 3]);
    await flush();
    const buffer = createdSources[0]?.sourceBuffers[0];
    expect(buffer?.appended.length).toBeGreaterThanOrEqual(1);

    // The response ends (network stall / engine consumer end): only the reader reopens.
    first.end();
    await new Promise((resolve) => setTimeout(resolve, 320));
    await flush();
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(mint).toHaveBeenCalledTimes(1);
    expect(session.mediaSourceCreations).toBe(1);
    expect(session.readerReopens).toBe(1);
    expect(createdSources).toHaveLength(1);

    second.write([4, 5, 6]);
    await flush();
    const activeBuffer = createdSources[0]?.sourceBuffers[0];
    expect(activeBuffer?.appended.length).toBeGreaterThanOrEqual(1);
    expect(sessionHooks.errors).toEqual([]);

    session.close();
    expect(revokeObjectUrl).toHaveBeenCalled();
  });

  it("re-attaches a replacement element to the same MediaSource (new object URL only)", async () => {
    const stream = controllableStream();
    fetchMock.mockImplementation(async () => mediaResponse(controllableStream().stream));
    const videoA = mediaElement();
    const videoB = mediaElement();
    const sessionHooks = hooks();
    const session = new MseSession(videoA, sessionHooks);
    const mint = vi.fn(async () => "capability-2");

    await session.start({ engineOrigin: "http://127.0.0.1:9", streamId: "cam", token: "test-capability-token", mint });
    expect(createdSources).toHaveLength(1);
    const source = createdSources[0];

    await session.rebind(videoB);
    expect(createdSources).toHaveLength(1);
    expect(session.mediaSourceCreations).toBe(1);
    expect(createObjectUrl).toHaveBeenCalledTimes(2);
    expect(createObjectUrl.mock.calls[0]?.[0]).toBe(source);
    expect(createObjectUrl.mock.calls[1]?.[0]).toBe(source);
    expect(revokeObjectUrl).toHaveBeenCalledTimes(1);
    expect(videoB.src).toBe("blob:camdeck-2");
    expect(videoA.hasAttribute("src")).toBe(false);
    expect(sessionHooks.errors).toEqual([]);
    void stream;
    session.close();
  });

  it("trims buffered history on QuotaExceededError and retries the same chunk", async () => {
    const stream = controllableStream();
    fetchMock.mockImplementation(async () => mediaResponse(stream.stream));
    const video = mediaElement();
    Object.defineProperty(video, "currentTime", { value: 60, writable: true, configurable: true });
    const sessionHooks = hooks();
    const session = new MseSession(video, sessionHooks);
    await session.start({
      engineOrigin: "http://127.0.0.1:9",
      streamId: "cam",
      token: "test-capability-token",
      mint: async () => "capability-2",
    });
    const buffer = createdSources[0]?.sourceBuffers[0];
    expect(buffer).toBeDefined();
    if (!buffer) return;
    buffer.ranges = [{ start: 0, end: 100 }];
    buffer.failNext = new DOMException("quota", "QuotaExceededError");

    stream.write([9, 9, 9]);
    await flush(10);

    expect(buffer.removed).toEqual([[0, 35]]);
    expect(session.trimCount).toBe(1);
    expect(buffer.appended.some((chunk) => chunk.length === 3 && chunk[0] === 9)).toBe(true);
    expect(session.mediaSourceCreations).toBe(1);
    expect(sessionHooks.errors).toEqual([]);
    session.close();
  });

  it("close() ends the session: reader aborted, object URL revoked, no new MediaSource", async () => {
    const stream = controllableStream();
    fetchMock.mockImplementation(async () => mediaResponse(stream.stream));
    const video = mediaElement();
    const session = new MseSession(video, hooks());
    await session.start({
      engineOrigin: "http://127.0.0.1:9",
      streamId: "cam",
      token: "test-capability-token",
      mint: async () => "capability-2",
    });
    session.close();
    expect(revokeObjectUrl).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(session.mediaSourceCreations).toBe(1);
    expect(video.hasAttribute("src")).toBe(false);
  });

  describe("the MIME comes from the stream response (C22)", () => {
    /**
     * Starts one session against a fake fetch that answers with `contentType`.
     *
     * This is the shape the real engine serves: the media response's own `Content-Type` is the
     * codec of the bytes that follow, and it is the only source the session may trust.
     */
    async function startSession(
      contentType: string | null,
      options: { declaredMime?: string } = {},
    ): Promise<{
      session: MseSession;
      sessionHooks: ReturnType<typeof hooks>;
      stream: ReturnType<typeof controllableStream>;
    }> {
      const stream = controllableStream();
      fetchMock.mockResolvedValueOnce(
        contentType === null
          ? new Response(stream.stream)
          : mediaResponse(stream.stream, contentType),
      );
      const sessionHooks = hooks();
      const session = new MseSession(mediaElement(), sessionHooks);
      await session.start({
        engineOrigin: "http://127.0.0.1:9",
        streamId: "cam",
        token: "test-capability-token",
        mint: async () => "capability-2",
        mime: options.declaredMime,
      });
      return { session, sessionHooks, stream };
    }

    it("opens the SourceBuffer with the announced hvc1 Content-Type, not the default", async () => {
      const { session, sessionHooks, stream } = await startSession(H265_HVC1_MIME);
      expect(createdSources).toHaveLength(1);
      // The whole point of C22: the stream's own announcement wins over every default.
      expect(createdSources[0]?.openedWith).toEqual([H265_HVC1_MIME]);
      expect(createdSources[0]?.openedWith[0]).not.toBe(MSE_MIME);
      expect(session.mime).toBe(H265_HVC1_MIME);
      // And the body of that same response is appended to that buffer.
      stream.write([1, 2, 3]);
      await flush();
      expect(createdSources[0]?.sourceBuffers[0]?.appended.length).toBeGreaterThanOrEqual(1);
      expect(sessionHooks.errors).toEqual([]);
      expect(session.mediaSourceCreations).toBe(1);
      session.close();
    });

    it("opens the avc1 Content-Type the stream announced on an avc1-only runtime", async () => {
      // The runtime can only decode this exact H.264 string; the stream announces it.
      FakeMediaSource.supportedTypes = [H264_CONTENT_TYPE];
      const { session, sessionHooks } = await startSession(H264_CONTENT_TYPE, {
        declaredMime: H265_HVC1_MIME,
      });
      expect(createdSources[0]?.openedWith).toEqual([H264_CONTENT_TYPE]);
      expect(session.mime).toBe(H264_CONTENT_TYPE);
      expect(sessionHooks.errors).toEqual([]);
      session.close();
    });

    it("reports codec instead of guessing when the response announces no usable type", async () => {
      for (const contentType of [null, "text/plain", 'video/webm; codecs="vp09.00.10.08"']) {
        const before = createdSources.length;
        const { session, sessionHooks } = await startSession(contentType);
        expect(sessionHooks.errors, String(contentType)).toEqual([["codec", undefined]]);
        // No MediaSource was created for a MIME nobody announced: a guess would open a decoder
        // that cannot decode the payload, which is the reconnect storm C22 removes.
        expect(createdSources.length, String(contentType)).toBe(before);
        expect(session.mediaSourceCreations, String(contentType)).toBe(0);
        session.close();
      }
    });

    it("still reports request with the status for a non-2xx response", async () => {
      fetchMock.mockResolvedValueOnce(
        new Response("nope", {
          status: 503,
          headers: { "Content-Type": H264_CONTENT_TYPE },
        }),
      );
      const sessionHooks = hooks();
      const session = new MseSession(mediaElement(), sessionHooks);
      await session.start({
        engineOrigin: "http://127.0.0.1:9",
        streamId: "cam",
        token: "test-capability-token",
        mint: async () => "capability-2",
      });
      expect(sessionHooks.errors).toEqual([["request", 503]]);
      expect(createdSources).toHaveLength(0);
      session.close();
    });

    it("close() while waiting for the response headers aborts the request and reports nothing", async () => {
      const signals: AbortSignal[] = [];
      fetchMock.mockImplementation(
        (_url: string, init: RequestInit) =>
          new Promise<Response>((_resolve, reject) => {
            const signal = init.signal as AbortSignal;
            signals.push(signal);
            signal.addEventListener("abort", () =>
              reject(new DOMException("aborted", "AbortError")),
            );
          }),
      );
      const sessionHooks = hooks();
      const session = new MseSession(mediaElement(), sessionHooks);
      const starting = session.start({
        engineOrigin: "http://127.0.0.1:9",
        streamId: "cam",
        token: "test-capability-token",
        mint: async () => "capability-2",
      });
      await flush(2);
      expect(signals).toHaveLength(1);
      expect(signals[0]?.aborted).toBe(false);
      // Teardown while the engine has not sent its response head yet.
      session.close();
      await starting;
      expect(signals[0]?.aborted).toBe(true);
      // A deliberate teardown is not a playback error.
      expect(sessionHooks.errors).toEqual([]);
      expect(createdSources).toHaveLength(0);
    });
  });
});

describe("MSE connection budget (C08b)", () => {
  it("allows the measured WebView2 per-origin budget and frees slots on release", () => {
    const origin = "http://127.0.0.1:7788";
    for (let index = 0; index < MSE_MAX_SESSIONS_PER_ORIGIN; index += 1) {
      expect(acquireMseSessionSlot(origin)).toBe(true);
    }
    expect(mseSessionSlotsInUse(origin)).toBe(MSE_MAX_SESSIONS_PER_ORIGIN);
    // A 9-up grid cannot hold nine readers: the overflow tiles use WebRTC.
    expect(acquireMseSessionSlot(origin)).toBe(false);
    releaseMseSessionSlot(origin);
    expect(acquireMseSessionSlot(origin)).toBe(true);
    for (let index = 0; index < MSE_MAX_SESSIONS_PER_ORIGIN; index += 1) {
      releaseMseSessionSlot(origin);
    }
    expect(mseSessionSlotsInUse(origin)).toBe(0);
    // Over-release is harmless (idempotent teardown paths).
    releaseMseSessionSlot(origin);
    expect(mseSessionSlotsInUse(origin)).toBe(0);
  });
});

describe("MSE replacement budget exception (C20)", () => {
  it("allows exactly one make-before-break replacement for a tile that already holds a slot", () => {
    const origin = "http://127.0.0.1:7799";
    for (let index = 0; index < MSE_MAX_SESSIONS_PER_ORIGIN; index += 1) {
      expect(acquireMseSessionSlot(origin)).toBe(true);
    }
    expect(mseSessionSlotsInUse(origin)).toBe(MSE_MAX_SESSIONS_PER_ORIGIN);

    // A replacement for a slot the caller already holds is allowed as a short-lived
    // exception (make-before-break: old consumer stays attached until the new one has a frame).
    expect(acquireMseReplacementSlot(origin, true)).toBe(true);
    expect(mseSessionSlotsInUse(origin)).toBe(MSE_MAX_SESSIONS_PER_ORIGIN + 1);
    expect(mseReplacementSlotsInUse(origin)).toBe(1);

    // An unrelated *new* session is still refused at the raised count…
    expect(acquireMseSessionSlot(origin)).toBe(false);
    // …and a second replacement cannot stack a second exception.
    expect(acquireMseReplacementSlot(origin, true)).toBe(false);

    // After the swap the count returns to its baseline; the unrelated sixth session is
    // refused again, not merely deferred.
    releaseMseReplacementSlot(origin);
    expect(mseSessionSlotsInUse(origin)).toBe(MSE_MAX_SESSIONS_PER_ORIGIN);
    expect(mseReplacementSlotsInUse(origin)).toBe(0);
    expect(acquireMseSessionSlot(origin)).toBe(false);

    for (let index = 0; index < MSE_MAX_SESSIONS_PER_ORIGIN; index += 1) {
      releaseMseSessionSlot(origin);
    }
    expect(mseSessionSlotsInUse(origin)).toBe(0);
  });

  it("refuses a replacement from a caller that holds no session on that origin", () => {
    const origin = "http://127.0.0.1:7801";
    expect(acquireMseReplacementSlot(origin, false)).toBe(false);
    expect(mseSessionSlotsInUse(origin)).toBe(0);
    // Below the budget a replacement still works and returns the count to its baseline.
    expect(acquireMseSessionSlot(origin)).toBe(true);
    expect(acquireMseReplacementSlot(origin, true)).toBe(true);
    expect(mseSessionSlotsInUse(origin)).toBe(2);
    releaseMseReplacementSlot(origin);
    expect(mseSessionSlotsInUse(origin)).toBe(1);
    releaseMseSessionSlot(origin);
    expect(mseSessionSlotsInUse(origin)).toBe(0);
  });
});

