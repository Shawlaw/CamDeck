/**
 * C08b-R2-01: `opens` counts every `open()` attempt, but only a resolved session start may
 * create a MediaSource. A transient failure before `startMse()` (origin not published, mint or
 * stream_open rejected) must therefore not make `mediaSourceCreations === opens` a false
 * invariant: the tile reconnects and ends healthy with creations 1 / opensOk 1 / opens 2.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import { IpcFailure } from "../src/ipc/client";
import { TileController, type ControllerOptions, type TilePlaybackPatch } from "../src/player/controller";
import { mseSessionSlotsInUse } from "../src/player/mse";
import { createFakeIpc } from "./helpers";

/**
 * Fake MSE session used by the controller: it counts successful starts and emits exactly one
 * MediaSource-creation callback per start (the real `MseSession.start()` behaviour).
 */
const mocks = vi.hoisted(() => {
  const starts: number[] = [];
  class FakeMseSession {
    static supported(): boolean {
      return true;
    }

    /** C22-R08: this fake never receives a media response, so it never announced a MIME. */
    announcedMime(): string | null {
      return null;
    }

    stats = { presentedFrames: 0, width: 640, height: 360, bufferedSeconds: 0 };
    hooks: { onMediaSourceCreated?: () => void };

    constructor(_video: HTMLVideoElement, hooks: { onMediaSourceCreated?: () => void }) {
      this.hooks = hooks;
    }

    async start(): Promise<void> {
      starts.push(1);
      this.hooks.onMediaSourceCreated?.();
    }

    close(): void {
      /* fake */
    }
  }
  return { FakeMseSession, starts };
});

vi.mock("../src/player/mse", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/player/mse")>();
  return { ...actual, MseSession: mocks.FakeMseSession };
});

function mediaElement(tag: "video" | "audio"): HTMLElement {
  const element = document.createElement(tag);
  document.body.appendChild(element);
  return element;
}

async function waitFor(condition: () => boolean, timeoutMs = 5000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (condition()) return;
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error("condition not reached");
}

describe("open accounting after a transient failed attempt (C08b-R2-01)", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    mocks.starts.length = 0;
  });

  it("first attempt fails before startMse → reconnect → second attempt succeeds: creations 1 / opensOk 1 / opens 2", async () => {
    const origin = "http://127.0.0.1:65535";
    const ipc = createFakeIpc();
    // Fail the very first attempt at capability minting (before any MseSession exists).
    ipc.failNext(
      "issue_capability",
      new IpcFailure({
        code: "unavailable",
        detail: { component: "engine_supervisor", reason: "unreachable" },
      }),
    );
    const patches: TilePlaybackPatch[] = [];
    const controller = new TileController({
      ipc: ipc.client,
      streamId: "fixture-cam-reconnect",
      tileIndex: 3,
      engineOrigin: () => origin,
      muted: true,
      video: mediaElement("video") as HTMLVideoElement,
      audio: mediaElement("audio") as HTMLAudioElement,
      onUpdate: (patch: TilePlaybackPatch) => patches.push(patch),
      onTerminal: (code: string) => patches.push({ errorCode: code }),
    } as unknown as ControllerOptions);

    void controller.open();
    await waitFor(() => controller.diagnostics().opensOk === 1);

    const diagnostics = controller.diagnostics();
    expect(diagnostics.opens).toBe(2);
    expect(diagnostics.opensOk).toBe(1);
    expect(diagnostics.mediaSourceCreations).toBe(1);
    // The first attempt never reached startMse(); only the retry did.
    expect(diagnostics.mseAttempts).toBe(1);
    expect(mocks.starts).toHaveLength(1);
    expect(mseSessionSlotsInUse(origin)).toBe(1);
    expect(patches.some((patch) => patch.phase === "reconnecting")).toBe(true);

    await controller.close();
    expect(mseSessionSlotsInUse(origin)).toBe(0);
  });
});
