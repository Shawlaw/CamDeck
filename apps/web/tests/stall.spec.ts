/**
 * C17: a camera stream that **freezes** while every API still says "healthy" is detected,
 * published as its own `stalled` phase, and reported once with the seconds since the last
 * frame — instead of leaving the tile in `ready` with no event and no affordance.
 *
 * These tests drive the real `TileController` and the real `MseSession` over a fake MSE stack
 * (the same shape as `h265-playback.spec.ts`) with synthetic fMP4 bytes and synthesized
 * frames. No camera, account or token is involved.
 *
 * Sensitivity (proven by the recorded revert run): removing `checkStall()` from the 500 ms
 * sample — or raising the threshold above the advanced window — makes
 * `a frozen picture becomes an explicit stalled tile` fail, because no `stalled` patch and
 * no stalled statistics sample are ever produced.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { H264_BASELINE_MIME } from "../src/player/capabilities";
import {
  STALL_AFTER_MS,
  TileController,
  type TilePlaybackPatch,
} from "../src/player/controller";
import type { PlayerStats } from "../src/ipc/types";
import { createFakeIpc, type FakeIpc } from "./helpers";

// --------------------------------------------------------------------- fake MSE stack

class FakeSourceBuffer extends EventTarget {
  mode = "segments";
  updating = false;
  constructor(readonly openedWith: string) {
    super();
  }
  appendBuffer(): void {
    this.updating = true;
    queueMicrotask(() => {
      this.updating = false;
      this.dispatchEvent(new Event("updateend"));
    });
  }
  remove(): void {
    /* not used */
  }
  get buffered(): TimeRanges {
    return { length: 0, start: () => 0, end: () => 0 } as unknown as TimeRanges;
  }
}

class FakeMediaSource extends EventTarget {
  static supportedMimes: string[] = [];
  readyState: "closed" | "open" = "closed";
  constructor() {
    super();
    queueMicrotask(() => {
      this.readyState = "open";
      this.dispatchEvent(new Event("sourceopen"));
    });
  }
  static isTypeSupported(type: string): boolean {
    return FakeMediaSource.supportedMimes.includes(type);
  }
  addSourceBuffer(mime: string): FakeSourceBuffer {
    if (!FakeMediaSource.supportedMimes.includes(mime)) {
      throw new DOMException(`unsupported ${mime}`, "NotSupportedError");
    }
    return new FakeSourceBuffer(mime);
  }
  removeSourceBuffer(): void {
    /* not used */
  }
  endOfStream(): void {
    /* not used */
  }
}

function controllableStream(): { stream: ReadableStream<Uint8Array>; write: (bytes: Uint8Array) => void } {
  let controller: ReadableStreamDefaultController<Uint8Array> | null = null;
  const stream = new ReadableStream<Uint8Array>({
    start(inner) {
      controller = inner;
    },
  });
  return { stream, write: (bytes) => controller?.enqueue(bytes) };
}

async function flush(times = 8): Promise<void> {
  for (let index = 0; index < times; index += 1) {
    if (vi.isFakeTimers()) await vi.advanceTimersByTimeAsync(0);
    else await new Promise((resolve) => setTimeout(resolve, 0));
  }
  await Promise.resolve();
}

type FrameVideo = HTMLVideoElement & {
  __frameCallback?: (now: number, metadata: { presentedFrames: number }) => void;
};

function mediaElements(): { video: FrameVideo; audio: HTMLAudioElement } {
  const video = document.createElement("video") as FrameVideo;
  const audio = document.createElement("audio");
  document.body.append(video, audio);
  // jsdom has no rVFC: capture the callback so a test "presents" a frame deterministically.
  (video as unknown as { requestVideoFrameCallback: unknown }).requestVideoFrameCallback = (
    callback: (now: number, metadata: { presentedFrames: number }) => void,
  ): number => {
    video.__frameCallback = callback;
    return 1;
  };
  return { video, audio };
}

function presentFrame(video: FrameVideo, presentedFrames: number): void {
  video.__frameCallback?.(0, { presentedFrames });
}

type Harness = {
  ipc: FakeIpc;
  controller: TileController;
  patches: TilePlaybackPatch[];
  video: FrameVideo;
};

function makeHarness(): Harness {
  const ipc = createFakeIpc();
  const patches: TilePlaybackPatch[] = [];
  const { video, audio } = mediaElements();
  const body = controllableStream();
  // The session reads its MIME from the media response's `Content-Type` (C22), so the fake
  // engine announces the exact H.264 type this fake runtime supports.
  vi.stubGlobal(
    "fetch",
    vi.fn(
      async () =>
        new Response(body.stream, { headers: { "Content-Type": H264_BASELINE_MIME } }),
    ),
  );
  FakeMediaSource.supportedMimes = [H264_BASELINE_MIME];
  const controller = new TileController({
    ipc: ipc.client,
    streamId: "fixture-cam-stall",
    tileIndex: 0,
    engineOrigin: () => "http://127.0.0.1:39201",
    muted: true,
    video,
    audio,
    onUpdate: (patch) => patches.push(patch),
    onTerminal: () => undefined,
  });
  return { ipc, controller, patches, video };
}

function statsSamples(ipc: FakeIpc): PlayerStats[] {
  return ipc.callsFor("report_player_stats").map(
    (args) => (args as { stats: PlayerStats }).stats,
  );
}

beforeEach(() => {
  vi.stubGlobal("MediaSource", FakeMediaSource);
  vi.stubGlobal(
    "URL",
    Object.assign(URL, {
      createObjectURL: () => "blob:camdeck-stall",
      revokeObjectURL: () => undefined,
    }),
  );
  vi.spyOn(HTMLMediaElement.prototype, "play").mockImplementation(() => Promise.resolve());
  vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => undefined);
  vi.spyOn(HTMLMediaElement.prototype, "load").mockImplementation(() => undefined);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

describe("C17 stall detection", () => {
  it("a frozen picture becomes an explicit stalled tile, not a healthy 'ready'", async () => {
    vi.useFakeTimers();
    const { ipc, controller, patches, video } = makeHarness();
    void controller.open();
    await flush();
    // The stream starts delivering: one decoded frame makes the tile ready.
    presentFrame(video, 1);
    await flush();
    expect(patches.some((patch) => patch.phase === "ready")).toBe(true);

    // The picture freezes: no further frame callback. Well past the threshold.
    await vi.advanceTimersByTimeAsync(STALL_AFTER_MS + 1000);

    const stalledPatch = patches.find((patch) => patch.phase === "stalled");
    expect(stalledPatch, JSON.stringify(patches)).toBeDefined();
    // The frozen frame must stay visible (C18 layout: `.tile--playing` shows the stage).
    expect(stalledPatch?.playing).toBe(true);
    expect(stalledPatch?.stallSeconds).toBeGreaterThanOrEqual(12);
    const diagnostics = controller.diagnostics();
    expect(diagnostics.stalled).toBe(true);
    expect(diagnostics.phase).toBe("stalled");
    expect(diagnostics.stallSeconds).toBeGreaterThanOrEqual(12);

    // The shell receives the same fact and persists it: a stalled sample for *this* tile.
    const stalledSample = statsSamples(ipc)
      .filter((sample) => sample.stalled)
      .at(-1);
    expect(stalledSample, JSON.stringify(statsSamples(ipc))).toBeDefined();
    expect(stalledSample).toMatchObject({
      tile: 0,
      phase: "stalled",
      stalled: true,
    });
    expect(stalledSample?.stallSeconds).toBeGreaterThanOrEqual(12);
    expect(stalledSample?.presentedFrames).toBeGreaterThan(0);
    await controller.close();
  });

  it("frames resuming return the tile to ready and report the recovery", async () => {
    vi.useFakeTimers();
    const { ipc, controller, patches, video } = makeHarness();
    void controller.open();
    await flush();
    presentFrame(video, 1);
    await flush();
    await vi.advanceTimersByTimeAsync(STALL_AFTER_MS + 1000);
    expect(patches.some((patch) => patch.phase === "stalled")).toBe(true);

    // The stream recovers on its own: frames advance again.
    presentFrame(video, 2);
    await flush();
    await vi.advanceTimersByTimeAsync(1000);

    const lastPhasePatch = [...patches].reverse().find((patch) => patch.phase !== undefined);
    expect(lastPhasePatch?.phase).toBe("ready");
    expect(controller.diagnostics().stalled).toBe(false);
    const lastSample = statsSamples(ipc).at(-1);
    expect(lastSample).toMatchObject({ phase: "ready", stalled: false, stallSeconds: null });
    await controller.close();
  });

  it("a tile with no frame yet is connecting, never stalled", async () => {
    vi.useFakeTimers();
    const { controller, patches } = makeHarness();
    void controller.open();
    await flush();
    // No frame is ever presented: this is the first-frame watchdog's fault, not a stall.
    await vi.advanceTimersByTimeAsync(STALL_AFTER_MS + 10_000);
    expect(patches.some((patch) => patch.phase === "stalled")).toBe(false);
    expect(controller.diagnostics().stalled).toBe(false);
    await controller.close();
  });

  it("the exported threshold is the documented one", () => {
    expect(STALL_AFTER_MS).toBe(12_000);
  });
});
