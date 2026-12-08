/**
 * C08b-R04: terminal-path accounting. A tile that reaches a terminal error must close its
 * transport session (engine consumer + MSE reader) and hand back its MSE connection slot, so
 * a terminal tile can never keep a sixth engine connection while its slot is free.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import { IpcFailure } from "../src/ipc/client";
import { TileController, type ControllerOptions, type TilePlaybackPatch } from "../src/player/controller";
import { mseSessionSlotsInUse } from "../src/player/mse";
import { createFakeIpc } from "./helpers";

function mediaElement(tag: "video" | "audio"): HTMLElement {
  const element = document.createElement(tag);
  document.body.appendChild(element);
  return element;
}

function makeController(
  ipc: ReturnType<typeof createFakeIpc>["client"],
  video: HTMLVideoElement,
  patches: TilePlaybackPatch[],
): TileController {
  return new TileController({
    ipc,
    streamId: "fixture-cam-terminal",
    tileIndex: 3,
    engineOrigin: () => "http://127.0.0.1:65535",
    muted: true,
    video,
    audio: mediaElement("audio") as HTMLAudioElement,
    onUpdate: (patch: TilePlaybackPatch) => patches.push(patch),
    onTerminal: (code: string) => patches.push({ errorCode: code }),
  } as unknown as ControllerOptions);
}

describe("terminal playback paths release engine resources (C08b-R04)", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    document.body.innerHTML = "";
  });

  it("closes the session, marks the controller terminated and frees its MSE slot", async () => {
    // Make MSE the primary transport even though jsdom has no MediaSource.
    vi.stubGlobal(
      "MediaSource",
      class {
        static isTypeSupported(): boolean {
          return true;
        }
      },
    );
    const origin = "http://127.0.0.1:65535";
    expect(mseSessionSlotsInUse(origin)).toBe(0);

    const ipc = createFakeIpc();
    // The session fails after the transport slot was reserved: this is the terminal path.
    ipc.failNext(
      "stream_open",
      new IpcFailure({ code: "invalid_argument", detail: { field: "tile", reason: "unknown" } }),
    );
    const patches: TilePlaybackPatch[] = [];
    const video = mediaElement("video") as HTMLVideoElement;
    const controller = makeController(ipc.client, video, patches);

    await controller.open();

    expect(controller.isTerminated()).toBe(true);
    // The pre-open accounting is restored: no live MSE connection reservation is leaked.
    expect(mseSessionSlotsInUse(origin)).toBe(0);
    expect(patches.some((patch) => patch.phase === "error")).toBe(true);

    // A terminal close keeps the error state instead of overwriting it with `stopped`.
    expect(controller.sessionOpen()).toBe(false);
    await controller.close();
    expect(patches.some((patch) => patch.phase === "stopped")).toBe(false);
  });
});
