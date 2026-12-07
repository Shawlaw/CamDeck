/**
 * C08-R10 ownership invariants: diagnostics are lifecycle-owned (a closed controller is
 * gone from the registry) and the store has a single owner per tile that rebinds instead of
 * replacing a live session when only the element changed.
 */
import { describe, expect, it, vi } from "vitest";

import { createAppStore } from "../src/stores/app";
import { TileController, type ControllerOptions } from "../src/player/controller";
import { createFakeIpc } from "./helpers";

type DiagnosticsScope = { __CAMDECK_E2E__?: Record<number, unknown> };

function mediaElement(): HTMLVideoElement {
  const video = document.createElement("video");
  document.body.appendChild(video);
  return video;
}

describe("player lifecycle ownership (C08 repair round 3)", () => {
  it("removes a controller's diagnostics entry when it closes", async () => {
    const ipc = createFakeIpc();
    const video = mediaElement();
    const audio = document.createElement("audio");
    const controller = new TileController({
      ipc: ipc.client,
      streamId: "fixture-cam-a",
      tileIndex: 5,
      engineOrigin: () => null,
      muted: true,
      video,
      audio,
      onUpdate: () => undefined,
      onTerminal: () => undefined,
    } as unknown as ControllerOptions);
    controller.diagnostics();
    const registry = (globalThis as DiagnosticsScope).__CAMDECK_E2E__ ?? {};
    expect(registry[5]).toBeDefined();
    await controller.close();
    expect(registry[5]).toBeUndefined();
  });

  it("keeps one owner per tile and rebinds it when the element changed", () => {
    const store = createAppStore({
      ipc: createFakeIpc().client,
      tileDelayMs: 0,
      enginePollMs: 100000,
      toastMs: 0,
    });
    const videoA = mediaElement();
    const videoB = mediaElement();
    const makeController = (video: HTMLVideoElement) => {
      const controller = {
        isClosed: () => false,
        diagnostics: () => ({ tile: 0, streamId: "fixture-cam-a" }),
        videoElement: () => video,
        rebindVideo: vi.fn(),
        close: vi.fn(),
      };
      return controller as unknown as TileController;
    };
    const first = makeController(videoA);
    const replacement = makeController(videoB);
    store.attachController(0, first);
    store.attachController(0, replacement);
    expect(store.getController(0)).toBe(first);
    expect((first as unknown as { rebindVideo: ReturnType<typeof vi.fn> }).rebindVideo).toHaveBeenCalledWith(videoB);
    expect((replacement as unknown as { close: ReturnType<typeof vi.fn> }).close).toHaveBeenCalled();
  });
});
