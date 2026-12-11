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
 *  * R2 — a seek issued while any background swap is still attaching waits for the whole queue
 *    instead of being refused with `sd.replaceBusy` (`sd.replaceBusy`/`sd.busy` never appear).
 *    The renderer's replacement reservation is **per engine origin, not per tile** (C23-R01), so
 *    the wait is global and a second return-to-live is chained behind the first, never refused
 *    (C23-R02: the single tracker must never be overwritten);
 *  * R3 — no live picture → the C20-F3 behaviour is unchanged (awaits the swap; on failure
 *    `sd.liveReplaceFailed` with the swap-only retry);
 *  * R4 — invalidating the drawer (logout/engine restart) cancels the replacement of every
 *    tracked controller exactly once.
 *
 * The controller is the same minimal scriptable surface as `sd-replacement-f3.spec.ts`: it keeps
 * the pending replacement resolvable so a test can prove the store did (not) wait for it.
 */
import { afterEach, describe, expect, it } from "vitest";

import { translate } from "../src/i18n/locales";
import type { SessionReplacementOutcome } from "../src/player/controller";
import type { AppStore } from "../src/stores/app";
import { fixtureDevices, fixtureSettings } from "./fixtures";
import { createFakeIpc, mountApp, settle, type MountedApp } from "./helpers";

const SD_DEVICE = "fixture-cam-a";
const BASE = new Date(2023, 10, 14, 10, 0, 0).getTime();

/** Fixture devices with a second SD-capable camera (`fixture-cam-b`) for cross-tile tests. */
const TWO_SD_DEVICES = fixtureDevices.map((device) =>
  device.id === "fixture-cam-b"
    ? { ...device, capabilities: { ...device.capabilities, sdPlayback: true } }
    : device,
);

async function mountWithSd(devices = TWO_SD_DEVICES): Promise<MountedApp & { slot: number }> {
  const ipc = createFakeIpc({ devices, settings: { ...fixtureSettings, autoLayout: true } });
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

/** Mounts the nine-up wall and returns the slots of the two SD-capable fixtures. */
async function mountWithTwoSdTiles(): Promise<MountedApp & { slotA: number; slotB: number }> {
  const ipc = createFakeIpc({ devices: TWO_SD_DEVICES, settings: { ...fixtureSettings, autoLayout: true } });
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
  const slotA = store.state.layout.slots.indexOf("fixture-cam-a");
  const slotB = store.state.layout.slots.indexOf("fixture-cam-b");
  expect(slotA).toBeGreaterThanOrEqual(0);
  expect(slotB).toBeGreaterThanOrEqual(0);
  expect(slotB).not.toBe(slotA);
  await settle();
  return { ipc, store, wrapper, slotA, slotB };
}

/** Opens the SD drawer for one tile (the store owns a single drawer at a time). */
async function openDrawer(wrapper: MountedApp["wrapper"], slot: number): Promise<void> {
  await wrapper.find(`[data-testid="tile-sd-${slot}"]`).trigger("click");
  await settle(20);
}

/**
 * Puts the drawer into the state the UI reaches after an accepted seek on `slot`.
 *
 * C23-R02: the "two tracked swaps" window (A's refresh still attaching while another drawer
 * returns its own playback tile to live) cannot be reached through the fixed public path — the
 * fixed seek now waits for A — but the reviewed head produced it through an accepted seek whose
 * swap was refused. Injecting the drawer state exercises the tracker invariant directly.
 */
function injectPlaybackDrawer(store: AppStore, slot: number, streamId: string): void {
  store.state.sd = {
    open: true,
    slot,
    streamId,
    phase: "ready",
    segments: [],
    days: [],
    positionMs: BASE + 123_000,
    needsLive: true,
    seeking: false,
    closing: false,
    replacing: false,
    liveReturned: false,
    error: null,
  };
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

type FakeControllerOptions = {
  /**
   * Models the renderer's **global** above-budget replacement reservation: while it returns
   * true, `replaceSession()` resolves `refused` immediately (the C23-R01 race).
   */
  blocked?: () => boolean;
};

/** Minimal controller surface the store uses, with scriptable/held replacement outcomes. */
function fakeController(options: FakeControllerOptions = {}): FakeController {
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
      if (options.blocked?.()) return Promise.resolve("refused");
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
      // The real controller's `close()` cancels its in-flight replacement too.
      const pending = state.pending.splice(0);
      for (const resolve of pending) resolve("skipped");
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

describe("C23-R01/R02: the background swap queue is global (one reservation per engine origin)", () => {
  it("a seek on another tile waits for the closed drawer's swap instead of racing into sd.replaceBusy", async () => {
    const { ipc, store, wrapper, slotA, slotB } = await mountWithTwoSdTiles();
    const fakeA = fakeController();
    // B models the renderer's global above-budget reservation: while A's swap is attaching, a
    // replacement attempt is refused immediately (the C23-R01 race the reviewer reproduced).
    const fakeB = fakeController({ blocked: () => fakeA.pending.length > 0 });
    fakeA.outcomes.push("swapped");
    fakeB.outcomes.push("swapped");
    store.attachController(slotA, fakeA.controller as never);
    store.attachController(slotB, fakeB.controller as never);
    try {
      // A plays back, then returns to live while its picture is showing (R1): the drawer closes
      // at once and A's decoder refresh holds the single global replacement reservation.
      await openDrawer(wrapper, slotA);
      await store.sdSeek(BASE + 123_000);
      await settle();
      expect(fakeA.pending).toHaveLength(0);
      expect(await store.closeSd()).toBe(true);
      await settle();
      expect(fakeA.pending).toHaveLength(1);
      const seeksBefore = ipc.callsFor("sd_seek").length;

      // B opens its drawer and seeks while A's swap is still attaching. Because the reservation
      // is per engine origin, B must wait (no `sd_seek` yet, no busy error) instead of sending a
      // seek whose replacement the global budget would immediately refuse.
      await openDrawer(wrapper, slotB);
      const seek = store.sdSeek(BASE + 130_000);
      await settle(20);
      expect(store.state.sd.error).toBeNull();
      expect(store.state.sd.seeking).toBe(true);
      expect(ipc.callsFor("sd_seek")).toHaveLength(seeksBefore);
      expect(fakeB.replacements).toBe(0);

      // A's swap settles: B may now send exactly one seek, and its replacement runs afterwards.
      settleHeldReplacements(fakeA, "failed");
      await settle(30);
      expect(ipc.callsFor("sd_seek")).toHaveLength(seeksBefore + 1);
      expect(store.state.sd.error).toBeNull();
      expect(fakeB.replacements).toBe(1);
      await seek;
      await settle();
      expect(store.state.sd.seeking).toBe(false);
      expect(store.state.sd.error).toBeNull();
      expect(store.state.sd.positionMs).toBe(BASE + 123_000);
    } finally {
      store.detachController(slotA, fakeA.controller as never);
      store.detachController(slotB, fakeB.controller as never);
      wrapper.unmount();
    }
  });

  it("a second return-to-live queues behind the pending swap, is never refused, and the next seek waits for the chain", async () => {
    const { ipc, store, wrapper, slotA, slotB } = await mountWithTwoSdTiles();
    const fakeB = fakeController();
    const fakeA = fakeController({ blocked: () => fakeB.pending.length > 0 });
    fakeB.outcomes.push("swapped");
    fakeA.outcomes.push("swapped");
    store.attachController(slotA, fakeA.controller as never);
    store.attachController(slotB, fakeB.controller as never);
    try {
      // B plays back with its drawer open.
      await openDrawer(wrapper, slotB);
      await store.sdSeek(BASE + 123_000);
      await settle();
      // Opening A's drawer first returns B to live: B's tile is showing video, so its drawer
      // closes at once and B's decoder refresh is tracked in the background (held pending).
      await openDrawer(wrapper, slotA);
      await settle(20);
      expect(store.state.sd.open).toBe(true);
      expect(store.state.sd.slot).toBe(slotA);
      expect(fakeB.pending).toHaveLength(1);

      // A's seek waits for B's pending swap (global reservation): neither a `sd_seek` nor a
      // replacement attempt is allowed yet. On the reviewed head the tracker was overwritten by
      // the newer return-to-live and A's replacement got `sd.replaceBusy`.
      const seeksBefore = ipc.callsFor("sd_seek").length;
      const seek = store.sdSeek(BASE + 130_000);
      await settle(20);
      expect(ipc.callsFor("sd_seek")).toHaveLength(seeksBefore);
      expect(store.state.sd.error).toBeNull();
      expect(fakeA.replacements).toBe(0);

      settleHeldReplacements(fakeB, "failed");
      await settle(30);
      expect(ipc.callsFor("sd_seek")).toHaveLength(seeksBefore + 1);
      expect(fakeA.replacements).toBe(1);
      await seek;
      await settle();
      expect(store.state.sd.error).toBeNull();
      expect(store.state.sd.positionMs).toBe(BASE + 123_000);
    } finally {
      store.detachController(slotA, fakeA.controller as never);
      store.detachController(slotB, fakeB.controller as never);
      wrapper.unmount();
    }
  });

  it("invalidateSd cancels a tracked background controller exactly once (drawer + tracker deduped)", async () => {
    const { store, wrapper, slotA } = await mountWithTwoSdTiles();
    const fake = fakeController();
    fake.outcomes.push("swapped");
    store.attachController(slotA, fake.controller as never);
    try {
      await openDrawer(wrapper, slotA);
      await store.sdSeek(BASE + 123_000);
      await settle();
      expect(await store.closeSd()).toBe(true);
      await settle();
      expect(fake.pending).toHaveLength(1);
      const replacements = fake.replacements;

      // Reopen the same tile's drawer while its background swap is attaching: the SAME
      // controller is both the open drawer's tile and the tracked swap target.
      await openDrawer(wrapper, slotA);
      const seek = store.sdSeek(BASE + 130_000);
      await settle(20);
      expect(fake.replacements).toBe(replacements);

      await expect(store.logout()).resolves.toBeUndefined();
      await settle(20);
      expect(fake.cancelCalls).toBe(1); // deduped: drawer slot and tracker are one controller
      await seek; // the waiting seek aborts cleanly instead of rejecting
      expect(fake.replacements).toBe(replacements);
      expect(store.state.sd.open).toBe(false);
    } finally {
      store.detachController(slotA, fake.controller as never);
      wrapper.unmount();
    }
  });

  it("a tracked swap whose tile is stopped resolves harmlessly and releases the queue", async () => {
    const { ipc, store, wrapper, slotA, slotB } = await mountWithTwoSdTiles();
    const fakeA = fakeController();
    const fakeB = fakeController();
    fakeA.outcomes.push("swapped");
    fakeB.outcomes.push("swapped");
    store.attachController(slotA, fakeA.controller as never);
    store.attachController(slotB, fakeB.controller as never);
    try {
      await openDrawer(wrapper, slotA);
      await store.sdSeek(BASE + 123_000);
      await settle();
      expect(await store.closeSd()).toBe(true);
      await settle();
      expect(fakeA.pending).toHaveLength(1);
      const trackedReplacements = fakeA.replacements;

      // The tile is stopped while its background swap is still attaching: `close()` cancels the
      // replacement and the tracked promise settles as `skipped` without throwing.
      await store.stopTile(slotA);
      await settle(20);
      expect(fakeA.closed).toBe(true);
      expect(fakeA.pending).toHaveLength(0);

      // The queue is empty now: B's next seek is not delayed by A's closed swap.
      await openDrawer(wrapper, slotB);
      const seeksBefore = ipc.callsFor("sd_seek").length;
      await store.sdSeek(BASE + 130_000);
      await settle();
      expect(ipc.callsFor("sd_seek")).toHaveLength(seeksBefore + 1);
      expect(store.state.sd.error).toBeNull();
      expect(fakeB.replacements).toBe(1);
      expect(store.state.sd.positionMs).toBe(BASE + 123_000);
      expect(fakeA.replacements).toBe(trackedReplacements);
    } finally {
      store.detachController(slotA, fakeA.controller as never);
      store.detachController(slotB, fakeB.controller as never);
      wrapper.unmount();
    }
  });

  it("closing a drawer whose seek is still waiting for a background swap abandons the unsent seek (R06)", async () => {
    const { ipc, store, wrapper, slotA, slotB } = await mountWithTwoSdTiles();
    const fakeA = fakeController();
    const fakeB = fakeController();
    fakeA.outcomes.push("swapped"); // A's seek replacement; A's live swap is held below
    store.attachController(slotA, fakeA.controller as never);
    store.attachController(slotB, fakeB.controller as never);
    try {
      await openDrawer(wrapper, slotA);
      await store.sdSeek(BASE + 123_000);
      await settle();
      expect(await store.closeSd()).toBe(true);
      await settle();
      expect(fakeA.pending).toHaveLength(1); // A's return-to-live swap is still attaching

      // B's drawer seeks while A's swap holds the shared reservation: the seek waits unsent.
      await openDrawer(wrapper, slotB);
      const seeksBefore = ipc.callsFor("sd_seek").length;
      const livesBefore = ipc.callsFor("sd_live").length;
      const seek = store.sdSeek(BASE + 130_000);
      await settle(20);
      expect(ipc.callsFor("sd_seek")).toHaveLength(seeksBefore);
      expect(store.state.sd.seeking).toBe(true);

      // Closing now must not wait for A's swap: the owner no longer wants the seek, so it is
      // abandoned (never sent) and the drawer closes at once. B's tile never left live, so the
      // close sends no `sd_live` either.
      let closed = false;
      const close = store.closeSd().then((result) => {
        closed = true;
        return result;
      });
      await settle(20);
      expect(closed).toBe(true);
      expect(await close).toBe(true);
      expect(store.state.sd.open).toBe(false);
      expect(store.state.sd.error).toBeNull();
      expect(fakeA.pending).toHaveLength(1); // A's swap is untouched and still tracked

      // When A's swap finally settles, the abandoned seek sends nothing and throws nothing.
      settleHeldReplacements(fakeA, "failed");
      await seek;
      await settle(20);
      expect(ipc.callsFor("sd_seek")).toHaveLength(seeksBefore);
      expect(ipc.callsFor("sd_live")).toHaveLength(livesBefore);
      expect(fakeB.replacements).toBe(0);
      expect(store.state.sd.open).toBe(false);
    } finally {
      store.detachController(slotA, fakeA.controller as never);
      store.detachController(slotB, fakeB.controller as never);
      wrapper.unmount();
    }
  });

  it("a newer queued refresh that is refused at its turn cannot evict the older pending swap (R02)", async () => {
    const { ipc, store, wrapper, slotA, slotB } = await mountWithTwoSdTiles();
    const fakeA = fakeController();
    const fakeB = fakeController();
    fakeA.outcomes.push("swapped"); // A's seek replacement
    fakeB.outcomes.push("refused"); // B's refresh: refused immediately when its turn comes
    store.attachController(slotA, fakeA.controller as never);
    store.attachController(slotB, fakeB.controller as never);
    try {
      // A's background swap is tracked and held pending.
      await openDrawer(wrapper, slotA);
      await store.sdSeek(BASE + 123_000);
      await settle();
      expect(await store.closeSd()).toBe(true);
      await settle();
      expect(fakeA.pending).toHaveLength(1);

      // A second drawer returns its playing tile to live while A's swap is attaching: the
      // refresh is queued behind A (its replacement is not attempted yet, so it cannot be
      // refused now) and A's pending tracker is kept alongside it.
      injectPlaybackDrawer(store, slotB, "fixture-cam-b");
      expect(await store.closeSd()).toBe(true);
      await settle(20);
      expect(store.state.sd.open).toBe(false);
      expect(fakeB.replacements).toBe(0);

      // A is still tracked: a seek on A waits for the whole chain (A's swap, then B's queued
      // refresh), not just its own slot.
      fakeA.outcomes.push("swapped"); // A's new seek replacement
      await openDrawer(wrapper, slotA);
      const seeksBefore = ipc.callsFor("sd_seek").length;
      const seek = store.sdSeek(BASE + 130_000);
      await settle(20);
      expect(ipc.callsFor("sd_seek")).toHaveLength(seeksBefore);
      expect(store.state.sd.error).toBeNull();

      // A settles; B's queued refresh runs and is refused immediately at its turn. A refused
      // background swap is diagnostics only: it never reaches (or reopens) the drawer.
      settleHeldReplacements(fakeA, "failed");
      await settle(30);
      expect(fakeB.replacements).toBe(1);
      expect(fakeB.outcomes).toHaveLength(0);
      expect(store.state.sd.error).toBeNull();
      expect(ipc.callsFor("sd_seek")).toHaveLength(seeksBefore + 1);
      await seek;
      await settle();
      expect(store.state.sd.error).toBeNull();
      expect(store.state.sd.positionMs).toBe(BASE + 123_000);
    } finally {
      store.detachController(slotA, fakeA.controller as never);
      store.detachController(slotB, fakeB.controller as never);
      wrapper.unmount();
    }
  });

  it("invalidateSd cancels every tracked background controller exactly once and a queued swap never starts (two tracked swaps)", async () => {
    const { store, wrapper, slotA, slotB } = await mountWithTwoSdTiles();
    const fakeA = fakeController();
    const fakeB = fakeController();
    fakeA.outcomes.push("swapped");
    store.attachController(slotA, fakeA.controller as never);
    store.attachController(slotB, fakeB.controller as never);
    try {
      await openDrawer(wrapper, slotA);
      await store.sdSeek(BASE + 123_000);
      await settle();
      expect(await store.closeSd()).toBe(true);
      await settle();
      expect(fakeA.pending).toHaveLength(1);
      injectPlaybackDrawer(store, slotB, "fixture-cam-b");
      expect(await store.closeSd()).toBe(true);
      await settle(20);
      expect(fakeB.replacements).toBe(0); // queued behind A, not attempted yet

      // Logout invalidates both tracked swaps: one cancel per controller (A's held swap and
      // B's queued one), never twice, and both promises settle without throwing.
      await expect(store.logout()).resolves.toBeUndefined();
      await settle(30);
      expect(fakeA.cancelCalls).toBe(1);
      expect(fakeB.cancelCalls).toBe(1);
      expect(fakeA.pending).toHaveLength(0);
      expect(store.state.sd.open).toBe(false);
      expect(store.state.sd.error).toBeNull();
      // C23-R03: `cancelReplacement()` cannot reach a swap that has not started, so the queued
      // entry must be retired by the queue itself — B's controller stays open (engine-status
      // invalidation / slow logout), yet no replacement may start on it after invalidation.
      expect(fakeB.closed).toBe(false);
      expect(fakeB.replacements).toBe(0);
    } finally {
      store.detachController(slotA, fakeA.controller as never);
      store.detachController(slotB, fakeB.controller as never);
      wrapper.unmount();
    }
  });
});
