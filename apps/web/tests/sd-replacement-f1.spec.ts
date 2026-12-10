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

import { TileController, type ControllerOptions, type TilePlaybackPatch } from "../src/player/controller";
import { mseReplacementSlotsInUse } from "../src/player/mse";
import { createFakeIpc } from "./helpers";

type FakeBehavior = "ok" | "hangStart" | "noFrame";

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
      const record = { video, hooks, closed: false };
      this.record = record;
      sessions.push(record);
    }

    async start(): Promise<void> {
      this.hooks.onMediaSourceCreated?.();
      if (this.behavior === "hangStart") return new Promise<void>(() => {});
      await Promise.resolve();
      if (this.behavior === "ok") {
        ready(this.video, 480, 270);
        this.hooks.onFirstFrame?.(5);
      }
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

async function openController(): Promise<ReturnType<typeof createController>> {
  const built = createController();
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
