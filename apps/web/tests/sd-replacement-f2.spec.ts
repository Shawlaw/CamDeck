/**
 * C20-F2 regression (review round 1): one absolute deadline bounds the whole replacement.
 *
 * On the reviewed head `ddc3fb5`, `replaceSession()` awaited `candidate.start()` with no bound
 * and armed the first-frame timer only afterwards. An engine that accepts the connection and
 * never sends response headers left `replacing` true forever, leaked the single above-budget
 * MSE reservation (later seeks answer `sd.replaceBusy`) and made the drawer unable to close.
 * These tests fail on `ddc3fb5`.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import { TileController, type ControllerOptions } from "../src/player/controller";
import { mseReplacementSlotsInUse, mseSessionSlotsInUse } from "../src/player/mse";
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
      this.record = { video, hooks, closed: false };
      sessions.push(this.record);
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

function createController(): {
  controller: TileController;
  video: HTMLVideoElement;
  origin: string;
} {
  const video = document.createElement("video") as HTMLVideoElement;
  video.setAttribute("data-testid", "tile-video-0");
  const stage = document.createElement("div");
  stage.className = "tile__stage";
  stage.appendChild(video);
  document.body.appendChild(stage);
  const audio = document.createElement("audio");
  document.body.appendChild(audio);
  const origin = `http://127.0.0.1:${64801 + originSequence++}`;
  const controller = new TileController({
    ipc: createFakeIpc().client,
    streamId: "fixture-cam-sd",
    tileIndex: 0,
    engineOrigin: () => origin,
    muted: true,
    video,
    audio,
    onUpdate: () => {},
    onTerminal: () => {},
    // Short bound for the regression: production uses the same code path with 10 s.
    replacementTimeoutMs: 350,
  } as unknown as ControllerOptions);
  return { controller, video, origin };
}

async function openController(): Promise<ReturnType<typeof createController>> {
  const built = createController();
  void built.controller.open();
  await waitFor(() => built.controller.diagnostics().opensOk === 1);
  return built;
}

afterEach(() => {
  document.body.innerHTML = "";
  mseMock.behaviors.length = 0;
  mseMock.sessions.length = 0;
});

describe("C20-F2: one absolute deadline bounds the whole replacement", () => {
  it("an engine that accepts and never answers headers resolves failed within the bound, keeps the old picture and returns the budget to baseline", async () => {
    const { controller, video, origin } = await openController();
    mseMock.behaviors.push("hangStart");
    const started = Date.now();
    expect(await controller.replaceSession()).toBe("failed");
    expect(Date.now() - started).toBeLessThan(1500);
    expect(controller.isReplacing()).toBe(false);
    expect(mseReplacementSlotsInUse(origin)).toBe(0);
    expect(mseSessionSlotsInUse(origin)).toBe(1);
    expect(controller.videoElement()).toBe(video);
    expect(getComputedStyle(video).display).not.toBe("none");

    // A later seek works again (the leaked reservation used to answer sd.replaceBusy).
    mseMock.behaviors.push("ok");
    expect(await controller.replaceSession()).toBe("swapped");
    expect(mseReplacementSlotsInUse(origin)).toBe(0);
    await controller.close();
    expect(mseSessionSlotsInUse(origin)).toBe(0);
  });

  it("a response head that never delivers a frame is bounded and cleans up the candidate", async () => {
    const { controller, video, origin } = await openController();
    mseMock.behaviors.push("noFrame");
    const started = Date.now();
    expect(await controller.replaceSession()).toBe("failed");
    expect(Date.now() - started).toBeLessThan(1500);
    expect(mseReplacementSlotsInUse(origin)).toBe(0);
    expect(mseSessionSlotsInUse(origin)).toBe(1);
    expect(document.querySelectorAll(".tile__video--replacement")).toHaveLength(0);
    expect(controller.videoElement()).toBe(video);
    await controller.close();
  });

  it("close() aborts a hung replacement immediately and releases its reservation", async () => {
    const { controller, origin } = await openController();
    mseMock.behaviors.push("hangStart");
    const pending = controller.replaceSession();
    await waitFor(() => controller.isReplacing());
    // Wait until the candidate session really exists (the staging element is in the DOM), so
    // close() is exercised against an in-flight *candidate*, not against the pre-mint window.
    await waitFor(() => document.querySelector(".tile__video--replacement") !== null);
    const started = Date.now();
    await controller.close();
    expect(Date.now() - started).toBeLessThan(1000);
    // The candidate session itself must be closed (its HTTP reader aborted), not just abandoned.
    expect(mseMock.sessions.at(-1)?.closed).toBe(true);
    expect(await pending).toBe("skipped");
    expect(mseReplacementSlotsInUse(origin)).toBe(0);
    expect(mseSessionSlotsInUse(origin)).toBe(0);
  });
});
