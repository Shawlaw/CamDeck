/**
 * C23 (task/sd-live-return): an acknowledged return to live must not report a decoder-swap
 * failure as a failed return when the tile is already showing video.
 *
 * Owner's real-camera run 2026-12-11 09:17: `sd live accepted`, the camera sent no media on the
 * current connection, the engine re-dialled and live came back through the **old** decoder —
 * while the renderer's make-before-break replacement waited 10 s for a first frame that never
 * arrived and failed with `start_timeout`. The drawer then said "已返回实时，但画面切换失败"
 * although the picture was already live, and the user had waited 10 s for a swap that was not
 * needed.
 *
 * Contract under test:
 *  * R1 — live acknowledged + tile playing/ready → the drawer closes at once with the success
 *    toast; the swap runs in the background and its failure is diagnostics only;
 *  * R2 — a seek issued while that background swap is still attaching waits for it instead of
 *    being refused with `sd.replaceBusy` (`sd.replaceBusy`/`sd.busy` never appear);
 *  * R3 — no live picture → the C20-F3 behaviour is unchanged (awaits the swap; on failure
 *    `sd.liveReplaceFailed` with the swap-only retry);
 *  * R4 — invalidating the drawer (logout/engine restart) still cancels the replacement.
 *
 * The controller is the same minimal scriptable surface as `sd-replacement-f3.spec.ts`: it keeps
 * the pending replacement resolvable so a test can prove the store did (not) wait for it.
 */
import { afterEach, describe, expect, it } from "vitest";

import { translate } from "../src/i18n/locales";
import type { SessionReplacementOutcome } from "../src/player/controller";
import { fixtureDevices, fixtureSettings } from "./fixtures";
import { createFakeIpc, mountApp, settle, type MountedApp } from "./helpers";

const SD_DEVICE = "fixture-cam-a";
const BASE = new Date(2023, 10, 14, 10, 0, 0).getTime();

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
  /** Scripted outcomes consumed in order; an empty list makes `replaceSession` stay pending. */
  outcomes: SessionReplacementOutcome[];
  pending: Array<(outcome: SessionReplacementOutcome) => void>;
  /** Number of `replaceSession()` calls, so ordering can be asserted. */
  replacements: number;
  cancelCalls: number;
  closed: boolean;
  controller: unknown;
};

/** Minimal controller surface the store uses, with scriptable/held replacement outcomes. */
function fakeController(): FakeController {
  const state: FakeController = {
    outcomes: [],
    pending: [],
    replacements: 0,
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
      state.replacements += 1;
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

/** Resolves the held replacement(s) in order (used to let a background swap finish). */
function settleHeldReplacements(fake: FakeController, outcome: SessionReplacementOutcome): void {
  for (const resolve of fake.pending.splice(0)) resolve(outcome);
}

afterEach(() => {
  document.body.innerHTML = "";
});

describe("C23 R1: a live picture makes the return-to-live swap best-effort", () => {
  it("closes the drawer as soon as live is acknowledged and never reports the background failure", async () => {
    const { ipc, store, wrapper, slot } = await mountWithSd();
    const fake = fakeController();
    fake.outcomes.push("swapped"); // the seek's own replacement
    store.attachController(slot, fake.controller as never);
    try {
      await store.sdSeek(BASE + 123_000);
      await settle();
      expect(fake.pending).toHaveLength(0);

      // From here the live swap is held pending: the drawer must not wait for it.
      let closed = false;
      const close = store.closeSd().then((result) => {
        closed = true;
        return result;
      });
      await settle(20);
      expect(closed).toBe(true);
      expect(await close).toBe(true);
      expect(store.state.sd.open).toBe(false);
      expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
      expect(store.state.sd.error).toBeNull();
      // Exactly one `sd_live`; the pending decoder swap is still attaching.
      expect(ipc.callsFor("sd_live")).toHaveLength(1);
      expect(fake.pending).toHaveLength(1);
      // The existing success toast, not an error.
      expect(
        store.state.toasts.some(
          (toast) => toast.kind === "success" && toast.message === translate("zh_cn", "toast.sdLive"),
        ),
      ).toBe(true);

      // The background swap fails: the drawer must stay clean (the outcome belongs to the
      // `player replacement` diagnostics line, never to `sd.liveReplaceFailed`).
      settleHeldReplacements(fake, "failed");
      await settle(20);
      expect(store.state.sd.open).toBe(false);
      expect(store.state.sd.error).toBeNull();
      expect(ipc.callsFor("sd_live")).toHaveLength(1);

      // Reopening the same tile's drawer shows a clean live drawer, no error and no retry.
      await store.openSd(slot);
      await settle();
      expect(store.state.sd.open).toBe(true);
      expect(store.state.sd.error).toBeNull();
      expect(store.state.sd.liveReturned).toBe(false);
      expect(wrapper.find('[data-testid="sd-message"]').exists()).toBe(false);
      expect(wrapper.find('[data-testid="sd-retry-swap"]').exists()).toBe(false);
    } finally {
      store.detachController(slot, fake.controller as never);
      wrapper.unmount();
    }
  });

  it("a seek issued while the background swap is pending waits for it, then sends exactly one sd_seek", async () => {
    const { ipc, store, wrapper, slot } = await mountWithSd();
    const fake = fakeController();
    fake.outcomes.push("swapped"); // the first seek's replacement
    store.attachController(slot, fake.controller as never);
    try {
      await store.sdSeek(BASE + 123_000);
      await settle();
      const seeksBefore = ipc.callsFor("sd_seek").length;

      expect(await store.closeSd()).toBe(true);
      await settle();
      expect(fake.pending).toHaveLength(1); // the return-to-live swap is still attaching
      const replacementsBefore = fake.replacements;

      // The owner can reopen the drawer and seek again while that swap is in flight.
      await store.openSd(slot);
      await settle();
      const seek = store.sdSeek(BASE + 130_000);
      await settle(20);
      // Waiting, not refusing: no `sd_seek` yet and no busy error (`sd.replaceBusy`/`sd.busy`).
      expect(ipc.callsFor("sd_seek")).toHaveLength(seeksBefore);
      expect(store.state.sd.error).toBeNull();
      expect(store.state.sd.seeking).toBe(true);
      expect(fake.replacements).toBe(replacementsBefore);

      // Let the background swap settle: the queued seek then runs exactly once, and only then
      // starts its own replacement.
      settleHeldReplacements(fake, "failed");
      await settle(30);
      expect(ipc.callsFor("sd_seek")).toHaveLength(seeksBefore + 1);
      expect(store.state.sd.error).toBeNull();
      expect(fake.replacements).toBe(replacementsBefore + 1);
      expect(fake.pending).toHaveLength(1);

      settleHeldReplacements(fake, "swapped");
      await seek;
      await settle();
      expect(store.state.sd.seeking).toBe(false);
      expect(store.state.sd.error).toBeNull();
      expect(store.state.sd.positionMs).toBe(BASE + 123_000);
    } finally {
      store.detachController(slot, fake.controller as never);
      wrapper.unmount();
    }
  });

  it("without a live picture the return still awaits the swap and offers the swap-only retry (R3)", async () => {
    const { ipc, store, wrapper, slot } = await mountWithSd();
    const fake = fakeController();
    fake.outcomes.push("swapped"); // the seek's replacement; the live swap is held below
    store.attachController(slot, fake.controller as never);
    try {
      await store.sdSeek(BASE + 123_000);
      await settle();
      // No trustworthy live picture when `sd_live` is acknowledged. The tile still reports
      // `playing` (stalled) and matches the drawer's stream, i.e. `sdHasVideo` is true, but its
      // phase is not `ready` — so the drawer keeps the C20-F3 contract instead of closing
      // optimistically on a frozen picture.
      store.setTilePlayback(slot, { playing: true, phase: "stalled" });
      expect(store.sdHasVideo.value).toBe(true);
      expect(store.state.tiles[slot]?.phase).toBe("stalled");

      let closed = false;
      const close = store.closeSd().then((result) => {
        closed = true;
        return result;
      });
      await settle(20);
      expect(closed).toBe(false); // the store is waiting for the held swap
      expect(store.state.sd.open).toBe(true);
      expect(store.state.sd.closing).toBe(true);
      expect(store.state.sd.needsLive).toBe(false); // the engine already acknowledged live
      expect(fake.pending).toHaveLength(1);

      settleHeldReplacements(fake, "failed");
      expect(await close).toBe(false);
      await settle();
      expect(store.state.sd.error).toBe("sd.liveReplaceFailed");
      expect(store.state.sd.liveReturned).toBe(true);
      expect(store.state.sd.positionMs).toBeNull();
      expect(wrapper.find('[data-testid="sd-retry-swap"]').exists()).toBe(true);
      expect(wrapper.find('[data-testid="sd-status"]').text()).toContain(
        translate("zh_cn", "sd.state.live"),
      );
      expect(wrapper.find('[data-testid="sd-status"]').text()).not.toContain("回放中");
      const liveCalls = ipc.callsFor("sd_live").length;
      expect(liveCalls).toBe(1);

      // The retry re-runs only the picture swap and never another `sd_live`.
      fake.outcomes.push("swapped");
      await wrapper.find('[data-testid="sd-retry-swap"]').trigger("click");
      await settle(20);
      expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
      expect(ipc.callsFor("sd_live")).toHaveLength(liveCalls);
    } finally {
      store.detachController(slot, fake.controller as never);
      wrapper.unmount();
    }
  });

  it("invalidating the drawer during the background swap cancels it and nothing throws (R4)", async () => {
    const { store, wrapper, slot } = await mountWithSd();
    const fake = fakeController();
    fake.outcomes.push("swapped");
    store.attachController(slot, fake.controller as never);
    try {
      await store.sdSeek(BASE + 123_000);
      await settle();
      expect(await store.closeSd()).toBe(true);
      await settle();
      expect(fake.pending).toHaveLength(1);

      // Logout is the public path to `invalidateSd()` (engine restart/session revoke use it too).
      await expect(store.logout()).resolves.toBeUndefined();
      await settle(20);
      expect(fake.cancelCalls).toBeGreaterThan(0);
      expect(fake.pending).toHaveLength(0);
      expect(store.state.sd.open).toBe(false);
    } finally {
      store.detachController(slot, fake.controller as never);
      wrapper.unmount();
    }
  });
});
