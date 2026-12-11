/**
 * C25 (task/sd-seek-feedback): the engine's bounded two-step seek has two **definite** failures.
 *
 * The engine primes playback at the recording's start and only then seeks to the chosen position:
 *
 *  * `504` (`playback_start_timeout`): the camera did not start playback even at the start of
 *    the recording;
 *  * `422` (`playback_position_timeout`): playback started, but the chosen position never
 *    delivered a recording keyframe.
 *
 * In both cases the engine closes the camera client and then restores the pre-seek playback
 * flags. go2rtc re-dials the camera inside the same stream: the existing consumer's response
 * does not end, the sampled tail of the resumed stream carries only moof/mdat boxes, and the tile
 * keeps its frozen last frame (inferred from the engine evidence and the MSE reader code; not
 * observed in a browser) until live frames return. On the synthetic camera, live frames had
 * resumed within the 1.5 s sample after the failure; this is not measured on a real camera. The
 * drawer must show the specific message that says the picture may take a few seconds, start no
 * decoder replacement, make no `sd_playback_status` guess, publish no accepted position or
 * playhead, and close without sending another `sd_live`. The slider, the seek retry and close stay
 * usable.
 *
 * The controller is the same minimal scriptable surface as `sd-playback-status.spec.ts`.
 */
import { afterEach, describe, expect, it } from "vitest";

import { IpcFailure } from "../src/ipc/client";
import { translate } from "../src/i18n/locales";
import { sdFailure } from "../src/stores/app";
import { fixtureDevices, fixtureSettings } from "./fixtures";
import { createFakeIpc, mountApp, settle, type MountedApp } from "./helpers";

const SD_DEVICE = "fixture-cam-a";
const BASE = new Date(2023, 10, 14, 10, 0, 0).getTime();
/** The fake engine's accepted position for this target: file start 120 s + offset 3 s. */
const TARGET = BASE + 123_000;

const CASES = [
  {
    reason: "playback_start_timeout",
    key: "sd.playbackStartTimeout",
    message: "摄像头没有开始回放（即使从这段录像的开头）",
    recovery: "画面恢复可能需要几秒",
    other: "摄像头已从这段录像的开头开始回放",
  },
  {
    reason: "playback_position_timeout",
    key: "sd.playbackPositionTimeout",
    message: "摄像头已从这段录像的开头开始回放，但无法跳到所选位置",
    recovery: "画面恢复可能需要几秒",
    other: "摄像头没有开始回放（即使从这段录像的开头）",
  },
] as const;

type ReplacementOutcome = "swapped" | "failed" | "refused" | "skipped";

type FakeController = {
  replacements: number;
  /** Scripted replacement outcomes consumed in order; defaults to `swapped`. */
  outcomes: ReplacementOutcome[];
  controller: unknown;
};

/** Minimal controller surface the store uses, counting replacement attempts. */
function fakeController(): FakeController {
  const state: FakeController = {
    replacements: 0,
    outcomes: [],
    controller: {
      isClosed: () => false,
      isTerminated: () => false,
      diagnostics: () => ({ streamId: SD_DEVICE }),
      videoElement: () => document.createElement("video"),
      replaceSession: () => {
        state.replacements += 1;
        return Promise.resolve(state.outcomes.shift() ?? "swapped");
      },
      cancelReplacement: () => undefined,
      close: async () => undefined,
      setMuted: () => undefined,
      refreshCapability: () => Promise.resolve(),
    },
  };
  return state;
}

function failure(reason: string): IpcFailure {
  return IpcFailure.fromUnknown({
    code: "invalid_argument",
    detail: { field: "sd", reason },
  });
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

/** Moves the slider to `target` and releases it: exactly one seek request. */
async function seekWithSlider(wrapper: MountedApp["wrapper"], target = TARGET): Promise<void> {
  const slider = wrapper.find('[data-testid="sd-position"]');
  (slider.element as HTMLInputElement).value = String(target);
  await slider.trigger("input");
  await slider.trigger("change");
  await settle(20);
}

afterEach(() => {
  document.body.innerHTML = "";
});

describe("C25: sdFailure maps the engine's definite two-step-seek failures", () => {
  it("gives each reason its own message and leaves every C24 reason unchanged", () => {
    expect(sdFailure(failure("playback_start_timeout"))).toBe("sd.playbackStartTimeout");
    expect(sdFailure(failure("playback_position_timeout"))).toBe("sd.playbackPositionTimeout");
    const unchanged = [
      ["auth_required", "sd.auth"],
      ["sd_unavailable", "sd.unavailable"],
      ["sd_timeout", "sd.timeout"],
      ["no_active_stream", "sd.noActive"],
      ["device_unreachable", "sd.deviceUnavailable"],
      ["unreachable", "sd.engineUnavailable"],
    ] as const;
    for (const [reason, key] of unchanged) {
      expect(sdFailure(failure(reason)), reason).toBe(key);
    }
    // No C24 classification copy is replaced by the new reasons.
    expect(sdFailure(failure("seek_rejected"))).toBeNull();
  });
});

describe("C25: a definite two-step-seek failure is shown without a guess or a cleanup", () => {
  for (const { reason, key, message, recovery, other } of CASES) {
    it(`${reason}: specific message, no replacement, no status query, no position, no sd_live on close`, async () => {
      const { ipc, store, wrapper, slot } = await mountWithSd();
      const fake = fakeController();
      store.attachController(slot, fake.controller as never);
      try {
        ipc.failNext("sd_seek", failure(reason));
        await seekWithSlider(wrapper);

        // The engine decided this failure itself: the drawer names it instead of guessing.
        expect(store.state.sd.error).toBe(key);
        expect(store.state.sd.positionMs).toBeNull();
        expect(store.state.sd.needsLive).toBe(false);
        expect(store.state.sd.liveReturned).toBe(false);
        expect(store.state.sd.seeking).toBe(false);
        expect(store.state.sd.replacing).toBe(false);
        expect(ipc.callsFor("sd_seek")).toEqual([
          { streamId: SD_DEVICE, timestampMs: TARGET, speed: 1 },
        ]);

        // No decoder replacement and no read-only status guess: both would be second guesses
        // after the engine's definite answer.
        expect(fake.replacements).toBe(0);
        expect(ipc.callsFor("sd_playback_status")).toHaveLength(0);

        const shown = wrapper.find('[data-testid="sd-message"]');
        expect(shown.exists()).toBe(true);
        expect(shown.text()).toContain(translate("zh_cn", key));
        expect(shown.text()).toContain(message);
        expect(shown.text()).toContain(recovery);
        expect(shown.text()).not.toContain(other);
        // The status row neither claims playback nor shows a position; it says live because the
        // engine restored the live flags (the picture itself may still be re-dialling).
        const status = wrapper.find('[data-testid="sd-status"]').text();
        expect(status).toBe("实时");
        expect(status).not.toContain("回放中");
        expect(status).not.toContain("回放未开始");
        expect(wrapper.find('[data-testid="sd-accepted"]').text()).toBe("—");
        expect(wrapper.find('[data-testid="sd-playhead"]').exists()).toBe(false);
        // Slider, seek retry and close stay usable.
        expect((wrapper.find('[data-testid="sd-position"]').element as HTMLInputElement).disabled).toBe(false);
        expect((wrapper.find('[data-testid="sd-seek"]').element as HTMLButtonElement).disabled).toBe(false);
        expect((wrapper.find('[data-testid="sd-close"]').element as HTMLButtonElement).disabled).toBe(false);

        // Retry: exactly one more seek, with the same selected time. No status query.
        await wrapper.find('[data-testid="sd-seek"]').trigger("click");
        await settle(20);
        const seeks = ipc.callsFor("sd_seek");
        expect(seeks).toHaveLength(2);
        expect(seeks.at(-1)).toEqual({ streamId: SD_DEVICE, timestampMs: TARGET, speed: 1 });
        expect(ipc.callsFor("sd_playback_status")).toHaveLength(0);

        // Another definite failure then closing: the engine already restored the live flags and
        // closed the camera client, so the drawer must not send a cleanup `sd_live`.
        ipc.failNext("sd_seek", failure(reason));
        await wrapper.find('[data-testid="sd-seek"]').trigger("click");
        await settle(20);
        expect(store.state.sd.needsLive).toBe(false);
        await wrapper.find('[data-testid="sd-close"]').trigger("click");
        await settle(20);
        expect(ipc.callsFor("sd_live")).toHaveLength(0);
        expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
      } finally {
        store.detachController(slot, fake.controller as never);
        wrapper.unmount();
      }
    });
  }
});

describe("C25 (defensive): a confirmed playback position is cleared if a later seek is answered 504/422", () => {
  // Defensive, not reachable on the real engine: the engine answers 504/422 only from live.
  // A seek issued during playback takes the single-command path and answers 502 (mapped to
  // `device_unreachable`, which is a definite rejection). This keeps the store's failure branch
  // safe if that contract ever changes.
  for (const { reason, key, recovery } of CASES) {
    it(`${reason}: an accepted position A is cleared and no replacement or status query follows`, async () => {
      const { ipc, store, wrapper, slot } = await mountWithSd();
      const fake = fakeController();
      store.attachController(slot, fake.controller as never);
      try {
        // A: accepted, replaced and confirmed as position A.
        await seekWithSlider(wrapper);
        expect(store.state.sd.positionMs).toBe(TARGET);
        expect(store.state.sd.needsLive).toBe(true);
        expect(store.state.sd.liveReturned).toBe(false);
        expect(store.state.sd.replacing).toBe(false);
        expect(fake.replacements).toBe(1);
        expect(ipc.callsFor("sd_playback_status")).toHaveLength(0);

        // A second seek from that confirmed playback fails with the engine's definite reason.
        ipc.failNext("sd_seek", failure(reason));
        await seekWithSlider(wrapper, TARGET + 1_000);

        expect(store.state.sd.error).toBe(key);
        expect(store.state.sd.positionMs).toBeNull();
        expect(store.state.sd.needsLive).toBe(false);
        expect(store.state.sd.liveReturned).toBe(false);
        expect(store.state.sd.replacing).toBe(false);
        // Only A's earlier replacement happened; the failure starts none and asks no status.
        expect(fake.replacements).toBe(1);
        expect(ipc.callsFor("sd_playback_status")).toHaveLength(0);
        expect(wrapper.find('[data-testid="sd-status"]').text()).toBe("实时");
        expect(wrapper.find('[data-testid="sd-playhead"]').exists()).toBe(false);
        expect(wrapper.find('[data-testid="sd-message"]').text()).toContain(recovery);
        expect(wrapper.find('[data-testid="sd-accepted"]').text()).toBe("—");

        // Closing sends no cleanup `sd_live`: the engine already restored the live flags.
        await wrapper.find('[data-testid="sd-close"]').trigger("click");
        await settle(20);
        expect(ipc.callsFor("sd_live")).toHaveLength(0);
        expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
      } finally {
        store.detachController(slot, fake.controller as never);
        wrapper.unmount();
      }
    });
  }
});

describe("C25 (reachable): a seek after a failed live picture swap clears liveReturned", () => {
  for (const { reason, key } of CASES) {
    it(`${reason}: the swap-only retry disappears and closing sends no sd_live`, async () => {
      const { ipc, store, wrapper, slot } = await mountWithSd();
      const fake = fakeController();
      // The seek's replacement succeeds; the return-to-live picture swap fails.
      fake.outcomes.push("swapped", "failed");
      store.attachController(slot, fake.controller as never);
      try {
        // Reach a confirmed playback position first, then return to live with a failing picture
        // swap: `sd_live` is acknowledged (the engine is live and the slider stays usable) but the
        // drawer keeps `liveReturned=true` and offers the picture-only retry.
        await seekWithSlider(wrapper);
        expect(store.state.sd.positionMs).toBe(TARGET);
        expect(fake.replacements).toBe(1);
        store.setTilePlayback(slot, { phase: "stalled", playing: true });
        expect(await store.closeSd()).toBe(false);
        await settle(20);
        expect(store.state.sd.open).toBe(true);
        expect(store.state.sd.liveReturned).toBe(true);
        expect(store.state.sd.needsLive).toBe(false);
        expect(store.state.sd.error).toBe("sd.liveReplaceFailed");
        expect(wrapper.find('[data-testid="sd-retry-swap"]').exists()).toBe(true);
        expect((wrapper.find('[data-testid="sd-position"]').element as HTMLInputElement).disabled).toBe(false);
        const liveCalls = ipc.callsFor("sd_live").length;
        expect(liveCalls).toBe(1);
        expect(fake.replacements).toBe(2);

        // This is the reachable path for a 504/422: the engine is live and the drawer is open.
        ipc.failNext("sd_seek", failure(reason));
        await seekWithSlider(wrapper, TARGET + 1_000);

        expect(store.state.sd.error).toBe(key);
        expect(store.state.sd.needsLive).toBe(false);
        expect(store.state.sd.liveReturned).toBe(false);
        expect(store.state.sd.replacing).toBe(false);
        expect(store.state.sd.positionMs).toBeNull();
        // The engine is live, so the picture-swap retry must be gone.
        expect(wrapper.find('[data-testid="sd-retry-swap"]').exists()).toBe(false);
        expect(wrapper.find('[data-testid="sd-status"]').text()).toBe("实时");
        expect(wrapper.find('[data-testid="sd-playhead"]').exists()).toBe(false);
        expect(ipc.callsFor("sd_playback_status")).toHaveLength(0);
        expect(fake.replacements).toBe(2);

        // Closing after the definite failure sends no additional cleanup `sd_live`.
        await wrapper.find('[data-testid="sd-close"]').trigger("click");
        await settle(20);
        expect(ipc.callsFor("sd_live")).toHaveLength(liveCalls);
        expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
      } finally {
        store.detachController(slot, fake.controller as never);
        wrapper.unmount();
      }
    });
  }
});
