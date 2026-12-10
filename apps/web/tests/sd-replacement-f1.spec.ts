/**
 * C20-F1 regression (review round 1): element bookkeeping must survive repeated swaps.
 *
 * On the reviewed head `ddc3fb5`, a second replacement treats the first staging element as the
 * "primary", so after the ordinary seek→live path the Vue-owned `<video>` stays `display:none`
 * and stale staging elements accumulate. A later reconnect/stop-play decodes into a hidden
 * element: black tile while diagnostics say `ready`. These tests drive the real `TileController`
 * over a deterministic fake MSE stack (jsdom has no MediaSource) and fail on `ddc3fb5`.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import { STALL_AFTER_MS, TileController, type ControllerOptions, type TilePlaybackPatch } from "../src/player/controller";
import { mseReplacementSlotsInUse, mseSessionSlotsInUse } from "../src/player/mse";
import { createFakeIpc } from "./helpers";

type FakeBehavior = "ok" | "noFrame" | "frameThenError";

const mseMock = vi.hoisted(() => {
  const behaviors: FakeBehavior[] = [];
  const sessions: Array<{
    video: HTMLVideoElement;
    hooks: {
      onFirstFrame?: (elapsed: number) => void;
      onError?: (stage: string, status?: number) => void;
      onMediaSourceCreated?: () => void;
    };
    closed: boolean;
    present: () => void;
  }> = [];

  function ready(video: HTMLVideoElement, width: number, height: number): void {
    Object.defineProperty(video, "readyState", { configurable: true, value: 2 });
    Object.defineProperty(video, "videoWidth", { configurable: true, value: width });
    Object.defineProperty(video, "videoHeight", { configurable: true, value: height });
  }

  class FakeMseSession {
    static supported(): boolean {
      return true;
    }

    /** C22-R08: the fake session has no media response head to announce a MIME from. */
    announcedMime(): string | null {
      return null;
    }

    readonly video: HTMLVideoElement;
    readonly hooks: (typeof sessions)[number]["hooks"];
    readonly stats = { presentedFrames: 0, decodedFrames: 0, droppedFrames: 0, width: 480, height: 270, firstFrameMs: 0, bufferedSeconds: 0 };
    behavior: FakeBehavior;
    closed = false;
    readonly record: (typeof sessions)[number];

    constructor(video: HTMLVideoElement, hooks: (typeof sessions)[number]["hooks"]) {
      this.video = video;
      this.hooks = hooks;
      this.behavior = behaviors.shift() ?? "ok";
      this.record = {
        video,
        hooks,
        closed: false,
        present: () => {
          ready(video, 480, 270);
          this.stats.presentedFrames += 1;
          hooks.onFirstFrame?.(5);
        },
      };
      sessions.push(this.record);
    }

    async start(): Promise<void> {
      this.hooks.onMediaSourceCreated?.();
      if (this.behavior === "noFrame") return;
      this.record.present();
      if (this.behavior === "frameThenError") this.hooks.onError?.("append");
    }

    async rebind(): Promise<void> {}
    close(): void {
      this.closed = true;
      this.record.closed = true;
    }
  }

  return { FakeMseSession, behaviors, sessions };
});

vi.mock("../src/player/mse", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/player/mse")>();
  return { ...actual, MseSession: mseMock.FakeMseSession };
});

vi.mock("../src/player/webrtc", () => ({
  WebRtcSession: class {
    async start(): Promise<void> {}
    async stats(): Promise<null> { return null; }
    close(): void {}
  },
}));

let originSequence = 0;

async function waitFor(condition: () => boolean, timeoutMs = 5000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (condition()) return;
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  throw new Error("condition not reached");
}

function createController(overrides: Partial<ControllerOptions> & { video?: HTMLVideoElement } = {}): {
  controller: TileController;
  video: HTMLVideoElement;
  stage: HTMLDivElement;
  origin: string;
} {
  const video = overrides.video ?? (document.createElement("video") as HTMLVideoElement);
  video.setAttribute("data-testid", "tile-video-0");
  const stage = document.createElement("div");
  stage.className = "tile__stage";
  stage.appendChild(video);
  document.body.appendChild(stage);
  const audio = document.createElement("audio");
  document.body.appendChild(audio);
  const origin = `http://127.0.0.1:${64701 + originSequence++}`;
  const controller = new TileController({
    ipc: createFakeIpc().client,
    streamId: "fixture-cam-sd",
    tileIndex: 0,
    engineOrigin: () => origin,
    muted: true,
    video,
    audio,
    onUpdate: (_patch: TilePlaybackPatch) => {},
    onTerminal: () => {},
    ...overrides,
  });
  return { controller, video, stage, origin };
}

async function openController(overrides: Partial<ControllerOptions> = {}): Promise<ReturnType<typeof createController>> {
  const built = createController(overrides);
  void built.controller.open();
  await waitFor(() => built.controller.diagnostics().opensOk === 1);
  return built;
}

function visibleVideos(stage: HTMLElement): HTMLVideoElement[] {
  return [...stage.querySelectorAll("video")].filter(
    (video) => getComputedStyle(video).display !== "none",
  );
}

afterEach(() => {
  document.body.innerHTML = "";
  mseMock.behaviors.length = 0;
  mseMock.sessions.length = 0;
});

describe("C20-F1: element bookkeeping survives repeated swaps", () => {
  it("three swaps keep exactly one visible decode target and remove stale staging elements; reconnect and stop/play bind to the visible Vue element", async () => {
    const { controller, video, stage, origin } = await openController();

    for (let swap = 0; swap < 3; swap += 1) {
      expect(await controller.replaceSession()).toBe("swapped");
      expect(stage.querySelectorAll("video").length).toBeLessThanOrEqual(2);
    }
    expect(visibleVideos(stage)).toHaveLength(1);
    expect(stage.querySelectorAll('[data-testid="tile-video-0"]')).toHaveLength(1);
    expect(video.style.display).toBe("none");
    expect(controller.isReplacing()).toBe(false);
    expect(mseReplacementSlotsInUse(origin)).toBe(0);

    // Reconnect / stop-then-play: close the controller, then create a new one on the same
    // Vue-owned element (the exact CameraTile/store path). It must be visible and decode there.
    await controller.close();
    expect(stage.querySelectorAll("video")).toHaveLength(1);
    expect(video.style.display).toBe("");
    expect(video.getAttribute("data-testid")).toBe("tile-video-0");

    const next = createController({ video });
    void next.controller.open();
    await waitFor(() => next.controller.diagnostics().opensOk === 1);
    expect(next.controller.videoElement()).toBe(video);
    expect(getComputedStyle(video).display).not.toBe("none");
    expect(next.controller.diagnostics().phase).toBe("ready");
    expect(visibleVideos(next.stage)).toHaveLength(1);
    await next.controller.close();
  });

  it("a late error from a superseded session cannot drive the promoted tile", async () => {
    const { controller } = await openController();
    const oldSession = mseMock.sessions[0];
    expect(await controller.replaceSession()).toBe("swapped");
    const phaseBefore = controller.diagnostics().phase;
    oldSession?.hooks.onError?.("append");
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(controller.diagnostics().phase).toBe(phaseBefore);
    expect(controller.isClosed()).toBe(false);
    await controller.close();
  });
});

describe("MSE recovery across an SD session replacement", () => {
  it("reports every attempt's outcome to the core at once, successful or not", async () => {
    // C21: the outcome used to live only in controller memory, so a seek whose picture never
    // swapped left no record. Each attempt is reported as it finishes (not on the 2 s tick).
    const ipc = createFakeIpc();
    // The production bound is 10 s; the no-frame attempts below use the short test bound.
    const { controller } = await openController({ ipc: ipc.client, replacementTimeoutMs: 350 });
    try {
      const samples = (): Array<Record<string, unknown>> =>
        ipc.callsFor("report_player_stats").map((call) => (call as { stats: Record<string, unknown> }).stats);

      mseMock.behaviors.push("noFrame");
      expect(await controller.replaceSession()).toBe("failed");
      await waitFor(() => samples().at(-1)?.replacementSeq === 1);
      expect(samples().at(-1)).toMatchObject({
        replacementSeq: 1,
        replacements: 0,
        replacementResult: "failed",
        replacementReason: "no_frame",
      });

      expect(await controller.replaceSession()).toBe("swapped");
      await waitFor(() => samples().at(-1)?.replacementSeq === 2);
      expect(samples().at(-1)).toMatchObject({
        replacementSeq: 2,
        replacements: 1,
        replacementResult: "swapped",
        replacementReason: null,
      });

      // A refused attempt is an outcome the drawer shows (`sd.replaceBusy`), so it is reported too.
      mseMock.behaviors.push("noFrame");
      const pending = controller.replaceSession();
      await waitFor(() => controller.isReplacing());
      expect(await controller.replaceSession()).toBe("refused");
      expect(await pending).toBe("failed");
      await waitFor(() => samples().at(-1)?.replacementSeq === 4);
      const refused = samples().find((sample) => sample.replacementResult === "refused");
      expect(refused).toMatchObject({ replacementSeq: 3, replacementReason: "busy" });
      expect(samples().at(-1)).toMatchObject({ replacementSeq: 4, replacementResult: "failed" });
    } finally {
      await controller.close();
    }
  });

  it("clears the stalled phase when a replacement decodes a frame", async () => {
    vi.useFakeTimers();
    const patches: TilePlaybackPatch[] = [];
    const { controller } = createController({ onUpdate: (patch) => patches.push(patch) });
    try {
      await controller.open();
      await vi.advanceTimersByTimeAsync(STALL_AFTER_MS + 1000);
      expect(controller.diagnostics()).toMatchObject({ phase: "stalled", stalled: true });

      expect(await controller.replaceSession()).toBe("swapped");
      expect(controller.diagnostics()).toMatchObject({ phase: "ready", stalled: false, stallSeconds: 0 });
      expect(patches.at(-1)).toMatchObject({ phase: "ready", playing: true, stallSeconds: 0 });
    } finally {
      await controller.close();
      vi.useRealTimers();
    }
  });

  it("uses the same fallback and slot cleanup for an error from the promoted session", async () => {
    const { controller, origin } = await openController();
    try {
      expect(await controller.replaceSession()).toBe("swapped");
      expect(await controller.replaceSession()).toBe("swapped");
      const [, retired, active] = mseMock.sessions;
      retired.hooks.onError?.("append");
      expect(controller.diagnostics().mseFailures).toBe(0);

      active.hooks.onError?.("append");
      expect(controller.diagnostics()).toMatchObject({
        transport: "webrtc",
        mseFailures: 1,
        lastError: "mse_append",
      });
      expect(active.closed).toBe(true);
      expect(mseSessionSlotsInUse(origin)).toBe(0);
      await waitFor(() => controller.diagnostics().opensOk === 2);
    } finally {
      await controller.close();
    }
  });

  it("abandons a pending candidate when the active session falls back", async () => {
    const { controller, stage, origin } = await openController();
    try {
      mseMock.behaviors.push("noFrame");
      const pending = controller.replaceSession();
      await waitFor(() => mseMock.sessions.length === 2);
      const [active, candidate] = mseMock.sessions;

      // The failure starts WebRTC recovery while a late decoder callback becomes ready.
      active.hooks.onError?.("append");
      candidate.present();
      expect(await pending).toBe("failed");
      expect(candidate.closed).toBe(true);
      expect(controller.diagnostics()).toMatchObject({ transport: "webrtc", replacements: 0 });
      expect(stage.querySelectorAll("video")).toHaveLength(1);
      expect(mseReplacementSlotsInUse(origin)).toBe(0);
      expect(mseSessionSlotsInUse(origin)).toBe(0);
      await waitFor(() => controller.diagnostics().opensOk === 2);
    } finally {
      await controller.close();
    }
  });

  it("cancels a pending candidate while a measured H.265 session awaits its reconnect plan", async () => {
    const ipc = createFakeIpc();
    ipc.state.codecs.set("fixture-cam-sd", {
      family: "h265",
      codecString: "hvc1.1.6.L93.B0",
      mseMime: 'video/mp4; codecs="hvc1.1.6.L93.B0"',
      probed: true,
    });
    const { controller, origin } = await openController({ ipc: ipc.client });
    const plan = ipc.hold("stream_reconnect");
    try {
      mseMock.behaviors.push("noFrame");
      const pending = controller.replaceSession();
      await waitFor(() => mseMock.sessions.length === 2);
      const [active, candidate] = mseMock.sessions;

      active.hooks.onError?.("append");
      candidate.present();
      expect(await pending).toBe("failed");
      expect(candidate.closed).toBe(true);
      expect(mseSessionSlotsInUse(origin)).toBe(1);
      expect(await controller.replaceSession()).toBe("failed");
      expect(mseMock.sessions).toHaveLength(2);
      expect(ipc.callsFor("stream_reconnect")).toHaveLength(1);

      plan.release();
      await waitFor(() => controller.diagnostics().opensOk === 2);
      expect(active.closed).toBe(true);
      expect(controller.diagnostics()).toMatchObject({ transport: "mse", phase: "ready", replacements: 0 });
    } finally {
      plan.release();
      await controller.close();
    }
  });

  it("honours cancellation after the candidate's first frame is queued", async () => {
    const { controller, video, origin } = await openController();
    try {
      mseMock.behaviors.push("noFrame");
      const pending = controller.replaceSession();
      await waitFor(() => mseMock.sessions.length === 2);
      const [active, candidate] = mseMock.sessions;

      candidate.present();
      controller.cancelReplacement();
      expect(await pending).toBe("failed");
      expect(active.closed).toBe(false);
      expect(candidate.closed).toBe(true);
      expect(controller.videoElement()).toBe(video);
      expect(mseReplacementSlotsInUse(origin)).toBe(0);
      expect(mseSessionSlotsInUse(origin)).toBe(1);
    } finally {
      await controller.close();
    }
  });

  it("keeps the active session if a candidate fails after its first frame but before promotion", async () => {
    const { controller, video, stage, origin } = await openController();
    try {
      mseMock.behaviors.push("frameThenError");
      expect(await controller.replaceSession()).toBe("failed");
      const [active, candidate] = mseMock.sessions;
      expect(active.closed).toBe(false);
      expect(candidate.closed).toBe(true);
      expect(controller.videoElement()).toBe(video);
      expect(stage.querySelectorAll("video")).toHaveLength(1);
      expect(mseReplacementSlotsInUse(origin)).toBe(0);
      expect(mseSessionSlotsInUse(origin)).toBe(1);
    } finally {
      await controller.close();
    }
  });
});
