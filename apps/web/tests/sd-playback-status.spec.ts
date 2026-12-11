/**
 * C24 (task/sd-playback-status): the drawer must name the failure the camera actually had.
 *
 * Owner's real-camera run 2026-12-11 11:19: three seeks to mid-file offsets were acknowledged by
 * the engine (`sd seek accepted=true`), but the camera delivered no recording frames — the
 * deferred probes stayed `playback=true seeking=true position_offset_s=0`, no `miss: seek
 * keyframe` line appeared, and the renderer's picture swap timed out. The drawer then said
 * "跳转已生效，但画面切换失败" ("the seek was applied, but the picture swap failed"), which is
 * wrong twice: the seek was only written, not applied, and the camera (not the picture swap) is
 * what failed. Seeks to a file start work on the same camera.
 *
 * Contract under test:
 *  * after a failed picture swap following an acknowledged seek, exactly one read-only
 *    `sd_playback_status` query decides the message;
 *  * `playback=false` or `seeking=true` → `sd.playbackNotStarted`, the confirmed position is
 *    cleared and closing still sends the (idempotent) `sd_live`;
 *  * `playback=true, seeking=false` → the existing `sd.replaceFailed`;
 *  * a failed query, a response for another stream, or contradictory flags →
 *    `sd.playbackUnknown`: the drawer says the state is unconfirmed rather than claiming either
 *    outcome, and clears the confirmed position/playhead;
 *  * `refused` keeps `sd.replaceBusy` and never queries;
 *  * a retried seek is classified again (the conclusion is never reused);
 *  * the live-return path from PR #44 never queries and is unchanged.
 *
 * The controller is the same minimal scriptable surface as `sd-live-return.spec.ts`.
 */
import { afterEach, describe, expect, it } from "vitest";

import { IpcFailure } from "../src/ipc/client";
import { translate } from "../src/i18n/locales";
import type { SessionReplacementOutcome } from "../src/player/controller";
import { fixtureDevices, fixtureSettings } from "./fixtures";
import { createFakeIpc, mountApp, settle, type MountedApp } from "./helpers";

const SD_DEVICE = "fixture-cam-a";
const BASE = new Date(2023, 10, 14, 10, 0, 0).getTime();
/** The accepted seek position the fake engine reports (file start 120 s + 3 s). */
const ACCEPTED_MS = BASE + 123_000;

interface PlaybackStatus {
  active: boolean;
  playback: boolean;
  seeking: boolean;
  speed: number;
  positionOffsetMs: number | null;
}

type FakeController = {
  /** Scripted replacement outcomes consumed in order. */
  outcomes: SessionReplacementOutcome[];
  replacements: number;
  controller: unknown;
};

/** Minimal controller surface the store uses, with scriptable replacement outcomes. */
function fakeController(): FakeController {
  const state: FakeController = {
    outcomes: [],
    replacements: 0,
    controller: {
      isClosed: () => false,
      isTerminated: () => false,
      diagnostics: () => ({ streamId: SD_DEVICE }),
      videoElement: () => document.createElement("video"),
      replaceSession: () => {
        state.replacements += 1;
        const scripted = state.outcomes.shift();
        return Promise.resolve(scripted ?? "swapped");
      },
      cancelReplacement: () => undefined,
      close: async () => undefined,
      setMuted: () => undefined,
      refreshCapability: () => Promise.resolve(),
    },
  };
  return state;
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
  await settle(20);
  return { ipc, store, wrapper, slot };
}

/** Runs one accepted seek whose picture replacement fails, and returns the mounted app. */
async function seekWithFailedSwap(
  status: PlaybackStatus,
  outcome: SessionReplacementOutcome = "failed",
): Promise<MountedApp & { slot: number; fake: FakeController }> {
  const mounted = await mountWithSd();
  mounted.ipc.state.sd.playbackStatus = status;
  const fake = fakeController();
  fake.outcomes.push(outcome);
  mounted.store.attachController(mounted.slot, fake.controller as never);
  await mounted.store.sdSeek(ACCEPTED_MS);
  await settle(20);
  return { ...mounted, fake };
}

const LIVE_STATUS: PlaybackStatus = {
  active: true,
  playback: false,
  seeking: false,
  speed: 1,
  positionOffsetMs: null,
};

afterEach(() => {
  document.body.innerHTML = "";
});

describe("C24: a failed seek's picture swap is classified by the camera's real state", () => {
  it("reports 'playback did not start' when the engine is still seeking, clears the position and still returns to live on close", async () => {
    const { ipc, store, wrapper, slot, fake } = await seekWithFailedSwap({
      active: true,
      playback: true,
      seeking: true,
      speed: 1,
      positionOffsetMs: null,
    });
    try {
      // The acknowledged seek is not evidence that playback started: the engine is still waiting
      // for the first recording keyframe, which is exactly the owner's camera.
      expect(store.state.sd.error).toBe("sd.playbackNotStarted");
      expect(store.state.sd.positionMs).toBeNull();
      expect(store.state.sd.needsLive).toBe(true);
      // Exactly one bounded read-only query, for this stream.
      expect(ipc.callsFor("sd_playback_status")).toHaveLength(1);
      expect(ipc.callsFor("sd_playback_status")[0]).toEqual({ streamId: SD_DEVICE });

      const message = wrapper.find('[data-testid="sd-message"]');
      expect(message.exists()).toBe(true);
      expect(message.text()).toContain(translate("zh_cn", "sd.playbackNotStarted"));
      expect(message.text()).not.toContain(translate("zh_cn", "sd.replaceFailed"));
      // The status line must not claim "playing back <time>" while playback never started, and
      // it must not fall back to "live" either: the explicit state is "playback not started".
      expect(wrapper.find('[data-testid="sd-status"]').text()).not.toContain("回放中");
      expect(wrapper.find('[data-testid="sd-status"]').text()).toBe(
        translate("zh_cn", "sd.state.playbackNotStarted"),
      );
      expect(wrapper.find('[data-testid="sd-status"]').text()).not.toBe(
        translate("zh_cn", "sd.state.live"),
      );
      // No confirmed timestamp or playhead survives an unconfirmed/failed playback start.
      expect(wrapper.find('[data-testid="sd-playhead"]').exists()).toBe(false);
      expect(wrapper.find('[data-testid="sd-accepted"]').text()).toBe("—");
      // Retry (seek again), return-to-live and close stay available.
      expect(wrapper.find('[data-testid="sd-seek"]').exists()).toBe(true);
      expect(wrapper.find('[data-testid="sd-live"]').exists()).toBe(true);
      expect(wrapper.find('[data-testid="sd-close"]').exists()).toBe(true);

      // Closing still returns the (idempotent) engine stream to live exactly once.
      await wrapper.find('[data-testid="sd-close"]').trigger("click");
      await settle(20);
      expect(ipc.callsFor("sd_live")).toHaveLength(1);
      expect(ipc.callsFor("sd_live")[0]).toEqual({ streamId: SD_DEVICE });
      expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
    } finally {
      store.detachController(slot, fake.controller as never);
      wrapper.unmount();
    }
  });

  it("withholds the accepted position and playhead while the status query is held", async () => {
    const mounted = await mountWithSd();
    const fake = fakeController();
    fake.outcomes.push("failed");
    mounted.store.attachController(mounted.slot, fake.controller as never);
    try {
      mounted.ipc.state.sd.playbackStatus = {
        active: true,
        playback: true,
        seeking: false,
        speed: 1,
        positionOffsetMs: 0,
      };
      const gate = mounted.ipc.hold("sd_playback_status");
      const pending = mounted.store.sdSeek(ACCEPTED_MS);
      await settle(20);
      // The seek is acknowledged and the replacement failed, but the status is still held: the
      // accepted position must not be published as confirmed yet.
      expect(mounted.ipc.callsFor("sd_playback_status")).toHaveLength(1);
      expect(mounted.store.state.sd.positionMs).toBeNull();
      expect(mounted.store.state.sd.seeking).toBe(true);
      expect(mounted.wrapper.find('[data-testid="sd-playhead"]').exists()).toBe(false);
      expect(mounted.wrapper.find('[data-testid="sd-accepted"]').text()).toBe("—");
      expect(mounted.wrapper.find('[data-testid="sd-status"]').text()).toBe(
        translate("zh_cn", "sd.state.seeking"),
      );
      expect(mounted.wrapper.find('[data-testid="sd-status"]').text()).not.toContain("回放中");

      gate.release();
      await pending;
      await settle(20);
      // Only the confirming status makes the accepted position (and its playhead) publishable.
      expect(mounted.store.state.sd.error).toBe("sd.replaceFailed");
      expect(mounted.store.state.sd.positionMs).toBe(ACCEPTED_MS);
      expect(mounted.wrapper.find('[data-testid="sd-playhead"]').exists()).toBe(true);
      expect(mounted.wrapper.find('[data-testid="sd-accepted"]').text()).not.toBe("—");
      expect(mounted.wrapper.find('[data-testid="sd-status"]').text()).toContain("回放中");
    } finally {
      mounted.store.detachController(mounted.slot, fake.controller as never);
      mounted.wrapper.unmount();
    }
  });

  it("never claims live when a failed return-to-live overwrites a C24 classification", async () => {
    const mounted = await mountWithSd();
    const fake = fakeController();
    fake.outcomes.push("failed");
    mounted.store.attachController(mounted.slot, fake.controller as never);
    try {
      mounted.ipc.state.sd.playbackStatus = {
        active: true,
        playback: true,
        seeking: true,
        speed: 1,
        positionOffsetMs: null,
      };
      await mounted.store.sdSeek(ACCEPTED_MS);
      await settle(20);
      expect(mounted.store.state.sd.error).toBe("sd.playbackNotStarted");
      expect(mounted.store.state.sd.positionMs).toBeNull();

      // `finishSd` overwrites the C24 message with `sd.liveFailed`; the row must degrade to
      // "unconfirmed", never fall through to "live" just because positionMs is null.
      mounted.ipc.state.sd.liveAccepted = false;
      await mounted.wrapper.find('[data-testid="sd-close"]').trigger("click");
      await settle(20);
      expect(mounted.store.state.sd.error).toBe("sd.liveFailed");
      expect(mounted.store.state.sd.needsLive).toBe(true);
      expect(mounted.store.state.sd.closing).toBe(false);
      const status = mounted.wrapper.find('[data-testid="sd-status"]').text();
      expect(status).toBe(translate("zh_cn", "sd.state.playbackUnknown"));
      expect(status).not.toBe(translate("zh_cn", "sd.state.live"));
      // The engine was never confirmed live, so return-to-live stays available for a retry.
      expect(mounted.wrapper.find('[data-testid="sd-live"]').exists()).toBe(true);
    } finally {
      mounted.ipc.state.sd.liveAccepted = true;
      mounted.store.detachController(mounted.slot, fake.controller as never);
      mounted.wrapper.unmount();
    }
  });

  it("says the state is unconfirmed when the engine reports current live", async () => {
    // The camera could have briefly played and stopped before this read; `playback=false`
    // alone does not prove the recording never started.
    const { store, wrapper, slot, fake } = await seekWithFailedSwap(LIVE_STATUS);
    try {
      expect(store.state.sd.error).toBe("sd.playbackUnknown");
      expect(store.state.sd.positionMs).toBeNull();
      expect(wrapper.find('[data-testid="sd-message"]').text()).toContain(
        translate("zh_cn", "sd.playbackUnknown"),
      );
      expect(wrapper.find('[data-testid="sd-status"]').text()).toBe(
        translate("zh_cn", "sd.state.playbackUnknown"),
      );
    } finally {
      store.detachController(slot, fake.controller as never);
      wrapper.unmount();
    }
  });

  it("keeps the swap-failure wording when the recording really is playing", async () => {
    const { store, wrapper, slot, fake } = await seekWithFailedSwap({
      active: true,
      playback: true,
      seeking: false,
      speed: 1,
      positionOffsetMs: 3_000,
    });
    try {
      // playback=true and seeking=false: the recording is playing, only the swap failed, so the
      // confirmed position and the existing copy stay.
      expect(store.state.sd.error).toBe("sd.replaceFailed");
      expect(store.state.sd.positionMs).toBe(ACCEPTED_MS);
      expect(wrapper.find('[data-testid="sd-message"]').text()).toContain(
        translate("zh_cn", "sd.replaceFailed"),
      );
    } finally {
      store.detachController(slot, fake.controller as never);
      wrapper.unmount();
    }
  });

  it("says the state is unconfirmed when the status query itself fails", async () => {
    const mounted = await mountWithSd();
    const fake = fakeController();
    fake.outcomes.push("failed");
    mounted.store.attachController(mounted.slot, fake.controller as never);
    try {
      mounted.ipc.failNext(
        "sd_playback_status",
        IpcFailure.fromUnknown({
          code: "unavailable",
          detail: { component: "engine_supervisor", reason: "unreachable" },
        }),
      );
      await mounted.store.sdSeek(ACCEPTED_MS);
      await settle(20);
      expect(mounted.store.state.sd.error).toBe("sd.playbackUnknown");
      // The seek was acknowledged but playback was not observed: no confirmed timestamp or
      // playhead may survive, and the return-to-live path stays armed.
      expect(mounted.store.state.sd.positionMs).toBeNull();
      expect(mounted.store.state.sd.needsLive).toBe(true);
      expect(mounted.ipc.callsFor("sd_playback_status")).toHaveLength(1);
      expect(mounted.wrapper.find('[data-testid="sd-message"]').text()).toContain(
        translate("zh_cn", "sd.playbackUnknown"),
      );
      expect(mounted.wrapper.find('[data-testid="sd-message"]').text()).not.toContain(
        translate("zh_cn", "sd.replaceFailed"),
      );
      expect(mounted.wrapper.find('[data-testid="sd-status"]').text()).toBe(
        translate("zh_cn", "sd.state.playbackUnknown"),
      );
      expect(mounted.wrapper.find('[data-testid="sd-playhead"]').exists()).toBe(false);
      expect(mounted.wrapper.find('[data-testid="sd-accepted"]').text()).toBe("—");
      expect(mounted.wrapper.find('[data-testid="sd-live"]').exists()).toBe(true);
      // Closing still unwinds the stream to live exactly once.
      await mounted.wrapper.find('[data-testid="sd-close"]').trigger("click");
      await settle(20);
      expect(mounted.ipc.callsFor("sd_live")).toHaveLength(1);
    } finally {
      mounted.store.detachController(mounted.slot, fake.controller as never);
      mounted.wrapper.unmount();
    }
  });

  it("says the state is unconfirmed when the status describes a different stream", async () => {
    const mounted = await mountWithSd();
    const fake = fakeController();
    fake.outcomes.push("failed");
    mounted.store.attachController(mounted.slot, fake.controller as never);
    try {
      mounted.ipc.state.sd.playbackStatus = {
        active: true,
        playback: true,
        seeking: false,
        speed: 1,
        positionOffsetMs: 3_000,
      };
      // A payload for another stream proves nothing about the stream this seek targeted.
      mounted.ipc.state.sd.playbackStatusStreamId = "fixture-cam-b";
      await mounted.store.sdSeek(ACCEPTED_MS);
      await settle(20);
      expect(mounted.store.state.sd.error).toBe("sd.playbackUnknown");
      expect(mounted.store.state.sd.positionMs).toBeNull();
      expect(mounted.wrapper.find('[data-testid="sd-message"]').text()).toContain(
        translate("zh_cn", "sd.playbackUnknown"),
      );
      expect(mounted.wrapper.find('[data-testid="sd-status"]').text()).toBe(
        translate("zh_cn", "sd.state.playbackUnknown"),
      );
      expect(mounted.ipc.callsFor("sd_playback_status")).toHaveLength(1);
    } finally {
      mounted.store.detachController(mounted.slot, fake.controller as never);
      mounted.wrapper.unmount();
    }
  });

  it("does not claim 'not started' from contradictory inactive-but-playing flags", async () => {
    const { store, wrapper, slot, fake } = await seekWithFailedSwap({
      active: false,
      playback: true,
      seeking: false,
      speed: 1,
      positionOffsetMs: null,
    });
    try {
      expect(store.state.sd.error).toBe("sd.playbackUnknown");
      expect(store.state.sd.positionMs).toBeNull();
      expect(wrapper.find('[data-testid="sd-status"]').text()).toBe(
        translate("zh_cn", "sd.state.playbackUnknown"),
      );
    } finally {
      store.detachController(slot, fake.controller as never);
      wrapper.unmount();
    }
  });

  it("says the state is unconfirmed when the producer has disappeared", async () => {
    // A producer that exists no longer could have played and stopped before the read; only an
    // active producer still seeking proves the recording never began.
    const { store, wrapper, slot, fake } = await seekWithFailedSwap({
      active: false,
      playback: false,
      seeking: false,
      speed: 1,
      positionOffsetMs: null,
    });
    try {
      expect(store.state.sd.error).toBe("sd.playbackUnknown");
      expect(store.state.sd.positionMs).toBeNull();
      expect(wrapper.find('[data-testid="sd-status"]').text()).toBe(
        translate("zh_cn", "sd.state.playbackUnknown"),
      );
    } finally {
      store.detachController(slot, fake.controller as never);
      wrapper.unmount();
    }
  });

  it("keeps 'swap busy' for a refused replacement and never queries the camera", async () => {
    const { ipc, store, wrapper, slot, fake } = await seekWithFailedSwap(LIVE_STATUS, "refused");
    try {
      expect(store.state.sd.error).toBe("sd.replaceBusy");
      // The seek was acknowledged but nothing was observed; the position stays unconfirmed.
      expect(store.state.sd.positionMs).toBeNull();
      expect(ipc.callsFor("sd_playback_status")).toHaveLength(0);
      // Nothing was observed about the camera, so no status claim is made in the drawer.
      expect(wrapper.find('[data-testid="sd-message"]').text()).toContain(
        translate("zh_cn", "sd.replaceBusy"),
      );
    } finally {
      store.detachController(slot, fake.controller as never);
      wrapper.unmount();
    }
  });

  it("re-classifies a retried seek instead of reusing the first conclusion", async () => {
    const mounted = await mountWithSd();
    const fake = fakeController();
    fake.outcomes.push("failed", "failed");
    mounted.store.attachController(mounted.slot, fake.controller as never);
    try {
      mounted.ipc.state.sd.playbackStatus = {
        active: true,
        playback: true,
        seeking: true,
        speed: 1,
        positionOffsetMs: null,
      };
      await mounted.store.sdSeek(ACCEPTED_MS);
      await settle(20);
      expect(mounted.store.state.sd.error).toBe("sd.playbackNotStarted");

      // The owner retries after the camera finally started playing: the classification must be
      // re-derived, not replayed from the first attempt.
      mounted.ipc.state.sd.playbackStatus = {
        active: true,
        playback: true,
        seeking: false,
        speed: 1,
        positionOffsetMs: 3_000,
      };
      await mounted.store.sdSeek(ACCEPTED_MS);
      await settle(20);
      expect(mounted.store.state.sd.error).toBe("sd.replaceFailed");
      expect(mounted.store.state.sd.positionMs).toBe(ACCEPTED_MS);
      expect(mounted.ipc.callsFor("sd_playback_status")).toHaveLength(2);
    } finally {
      mounted.store.detachController(mounted.slot, fake.controller as never);
      mounted.wrapper.unmount();
    }
  });

  it("never queries the status on the return-to-live path (PR #44 unchanged)", async () => {
    const mounted = await mountWithSd();
    const fake = fakeController();
    fake.outcomes.push("swapped");
    mounted.store.attachController(mounted.slot, fake.controller as never);
    try {
      mounted.ipc.state.sd.playbackStatus = {
        active: true,
        playback: true,
        seeking: true,
        speed: 1,
        positionOffsetMs: 0,
      };
      await mounted.store.sdSeek(ACCEPTED_MS);
      await settle(20);
      expect(mounted.store.state.sd.error).toBeNull();
      // A playing, ready tile: the drawer closes the moment `sd_live` is acknowledged and the
      // live-path copy never mentions the seek classification.
      expect(await mounted.store.closeSd()).toBe(true);
      await settle(20);
      expect(mounted.store.state.sd.open).toBe(false);
      expect(mounted.store.state.sd.error).toBeNull();
      expect(mounted.ipc.callsFor("sd_live")).toHaveLength(1);
      expect(mounted.ipc.callsFor("sd_playback_status")).toHaveLength(0);
    } finally {
      mounted.store.detachController(mounted.slot, fake.controller as never);
      mounted.wrapper.unmount();
    }
  });
});
