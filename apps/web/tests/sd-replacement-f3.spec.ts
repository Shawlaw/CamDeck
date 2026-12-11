/**
 * C20-F3 regression (review round 1): an acknowledged return to live must never keep claiming
 * playback in the drawer, and its retry re-runs only the failed picture swap.
 *
 * On the reviewed head `ddc3fb5`, after `sd_live` succeeded and the follow-up swap failed the
 * drawer kept `positionMs`/`needsLive`, so the status said "Playing back from HH:MM:SS" and the
 * playhead resumed although the engine was live. This test fails on `ddc3fb5`.
 *
 * The same file covers the reviewer residual "engine restart/logout during a replacement" at the
 * store level: invalidation must cancel the in-flight replacement instead of leaving the tile
 * reserved.
 */
import { afterEach, describe, expect, it } from "vitest";

import { translate } from "../src/i18n/locales";
import type { SessionReplacementOutcome } from "../src/player/controller";
import type { AppStore } from "../src/stores/app";
import { fixtureDevices, fixtureSettings } from "./fixtures";
import { createFakeIpc, mountApp, settle, type MountedApp } from "./helpers";

const SD_DEVICE = "fixture-cam-a";
const BASE = new Date(2023, 10, 14, 10, 0, 0).getTime();

/**
 * C23 (task/sd-live-return) split the return-to-live contract: with a playing, ready tile the
 * drawer now closes the moment `sd_live` is acknowledged and the decoder swap is best-effort
 * (see `sd-live-return.spec.ts`). The C20-F3 drawer contract tested here is the remaining case
 * it was written for — the engine acknowledged live but the tile is **not** showing a ready
 * picture — so the swap is still awaited and its failure must be surfaced with a retry. Moving
 * the tile out of `playing`/`ready` keeps every C20-F3 assertion meaningful on the new head.
 */
function withoutLivePicture(store: AppStore, slot: number): void {
  store.setTilePlayback(slot, { playing: false, phase: "reconnecting" });
}

async function mountWithSd(): Promise<MountedApp & { slot: number }> {
  const ipc = createFakeIpc({ devices: fixtureDevices, settings: { ...fixtureSettings, autoLayout: true } });
  const { store, wrapper } = await mountApp(ipc);
  ipc.state.sd.days = ["2023-11-14"];
  ipc.state.sd.segments = [
    { startMs: BASE, endMs: BASE + 60_000, durationMs: 60_000, kind: 1 },
    { startMs: BASE + 120_000, endMs: BASE + 180_000, durationMs: 60_000, kind: 1 },
  ];
  ipc.state.sd.seekFileStartMs = BASE + 120_000;
  ipc.state.sd.seekOffsetMs = 3_000;
  for (let slot = 0; slot < store.state.tiles.length; slot += 1) {
    if (store.state.tiles[slot]?.deviceId) {
      store.setTilePlayback(slot, { phase: "ready", playing: true });
    }
  }
  const slot = store.state.layout.slots.indexOf(SD_DEVICE);
  expect(slot).toBeGreaterThanOrEqual(0);
  await settle();
  await wrapper.find(`[data-testid="tile-sd-${slot}"]`).trigger("click");
  await settle();
  return { ipc, store, wrapper, slot };
}

type FakeController = {
  outcomes: SessionReplacementOutcome[];
  pending: Array<(outcome: SessionReplacementOutcome) => void>;
  cancelCalls: number;
  closed: boolean;
  controller: unknown;
};

/** Minimal controller surface the store uses, with scriptable replacement outcomes. */
function fakeController(): FakeController {
  const state: FakeController = {
    outcomes: [],
    pending: [],
    cancelCalls: 0,
    closed: false,
    controller: null,
  };
  state.controller = {
    isClosed: () => state.closed,
    isTerminated: () => false,
    diagnostics: () => ({ streamId: SD_DEVICE }),
    videoElement: () => document.createElement("video"),
    replaceSession: () => {
      const scripted = state.outcomes.shift();
      if (scripted !== undefined) return Promise.resolve(scripted);
      return new Promise<SessionReplacementOutcome>((resolve) => state.pending.push(resolve));
    },
    cancelReplacement: () => {
      state.cancelCalls += 1;
      const pending = state.pending.splice(0);
      for (const resolve of pending) resolve("skipped");
    },
    close: async () => {
      state.closed = true;
    },
    setMuted: () => undefined,
    refreshCapability: () => Promise.resolve(),
  };
  return state;
}

afterEach(() => {
  document.body.innerHTML = "";
});

describe("C20-F3: an acknowledged return to live never claims playback", () => {
  it("live + failed swap shows live status, stops the playhead, and retries only the swap", async () => {
    const { ipc, store, wrapper, slot } = await mountWithSd();
    const fake = fakeController();
    // Seek swap succeeds; the return-to-live swap fails; the retry succeeds.
    fake.outcomes.push("swapped", "failed", "swapped");
    store.attachController(slot, fake.controller as never);

    await wrapper.find('[data-testid="sd-segment-1"]').trigger("click");
    await settle(20);
    expect(store.state.sd.positionMs).toBe(BASE + 123_000);
    expect(wrapper.find('[data-testid="sd-playhead"]').exists()).toBe(true);

    // C23 R1: with a playing, ready tile the drawer would close at once; this test covers the
    // no-live-picture case (R3), see `withoutLivePicture`.
    withoutLivePicture(store, slot);
    await wrapper.find('[data-testid="sd-close"]').trigger("click");
    await settle(20);

    // The engine acknowledged `sd_live`: the drawer must say live from here on.
    expect(store.state.sd.liveReturned).toBe(true);
    expect(store.state.sd.needsLive).toBe(false);
    expect(store.state.sd.positionMs).toBeNull();
    expect(store.state.sd.error).toBe("sd.liveReplaceFailed");
    expect(wrapper.find('[data-testid="sd-status"]').text()).toContain(
      translate("zh_cn", "sd.state.live"),
    );
    expect(wrapper.find('[data-testid="sd-status"]').text()).not.toContain("回放中");
    expect(wrapper.find('[data-testid="sd-playhead"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="sd-retry-swap"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="sd-live"]').exists()).toBe(false);
    const liveCalls = ipc.callsFor("sd_live").length;
    expect(liveCalls).toBe(1);

    await wrapper.find('[data-testid="sd-retry-swap"]').trigger("click");
    await settle(20);
    expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
    // The retry re-ran only the picture swap, never another `sd_live`.
    expect(ipc.callsFor("sd_live")).toHaveLength(liveCalls);
    store.detachController(slot, fake.controller as never);
    wrapper.unmount();
  });

  it.each(["close", "stop", "reconnect"] as const)(
    "allows %s after the camera is live even if its picture swap keeps failing",
    async (action) => {
      const { ipc, store, wrapper, slot } = await mountWithSd();
      const fake = fakeController();
      fake.outcomes.push("swapped", "failed", "failed");
      store.attachController(slot, fake.controller as never);
      try {
        await store.sdSeek(BASE + 123_000);
        // C23 R1: the playing tile would close the drawer at once; keep the C20-F3 contract by
        // returning without a live picture (R3).
        withoutLivePicture(store, slot);
        await wrapper.find('[data-testid="sd-live"]').trigger("click");
        await settle(20);
        expect(store.state.sd.error).toBe("sd.liveReplaceFailed");
        expect(store.state.sd.liveReturned).toBe(true);

        if (action === "close") {
          await wrapper.find('[data-testid="sd-close"]').trigger("click");
        } else if (action === "stop") {
          await store.stopTile(slot);
          expect(store.state.tiles[slot]?.phase).toBe("stopped");
        } else {
          await store.retryTile(slot);
        }
        await settle();
        expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
        expect(ipc.callsFor("sd_live")).toHaveLength(1);
        expect(fake.outcomes).toEqual(["failed"]);
        expect(fake.closed).toBe(action !== "close");
      } finally {
        store.detachController(slot, fake.controller as never);
        wrapper.unmount();
      }
    },
  );
});

describe("residual: engine restart/logout during a replacement", () => {
  it("invalidating the drawer cancels the in-flight replacement, releasing the tile", async () => {
    const { store, wrapper, slot } = await mountWithSd();
    const fake = fakeController();
    fake.outcomes.push("swapped");
    store.attachController(slot, fake.controller as never);
    await wrapper.find('[data-testid="sd-segment-1"]').trigger("click");
    await settle(20);

    // The next replacement is held open, then the session is revoked (engine restart/logout).
    const seek = store.sdSeek(BASE + 130_000);
    await settle();
    expect(fake.pending.length).toBe(1);
    await store.logout();
    await settle(20);
    expect(fake.cancelCalls).toBeGreaterThan(0);
    expect(store.state.sd.open).toBe(false);
    await seek;
    store.detachController(slot, fake.controller as never);
    wrapper.unmount();
  });
});
