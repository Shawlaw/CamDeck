/**
 * C20 SD scrubbing rules — the interaction a DVR user expects.
 *
 * Everything runs through the fake typed IPC client (synthetic timeline only). The contract
 * under test:
 *  * dragging only previews the target time and sends **no** request; release sends exactly
 *    one seek, then the drawer shows a seeking state until the ack (and replacement) finish;
 *  * a playhead sits at the accepted position and advances at 1x from a monotonic anchor;
 *  * keyboard steps are 10 s / 60 s, Home/End select the first/last recording, and repeat is
 *    coalesced into one seek;
 *  * a track click seeks inside a recording, otherwise jumps to the next recording's start and
 *    says so; a segment click still seeks to its start;
 *  * a seek while a previous one is in flight is refused with a clear message.
 */
import { afterEach, describe, expect, it } from "vitest";

import { translate } from "../src/i18n/locales";
import { fixtureDevices, fixtureSettings } from "./fixtures";
import { createFakeIpc, mountApp, settle, type MountedApp } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
});

const SD_DEVICE = "fixture-cam-a";
const BASE = new Date(2023, 10, 14, 10, 0, 0).getTime();

function pad(value: number): string {
  return String(value).padStart(2, "0");
}

function timeOf(ms: number): string {
  const date = new Date(ms);
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

async function mountWithSd(): Promise<MountedApp & { slot: number }> {
  const ipc = createFakeIpc({
    devices: fixtureDevices,
    settings: { ...fixtureSettings, autoLayout: true },
  });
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
  expect(slot, `${SD_DEVICE} must be in the grid`).toBeGreaterThanOrEqual(0);
  await settle();
  await wrapper.find(`[data-testid="tile-sd-${slot}"]`).trigger("click");
  await settle();
  return { ipc, store, wrapper, slot };
}

function lastSeekTimestamp(ipc: MountedApp["ipc"]): number | undefined {
  const call = ipc.callsFor("sd_seek").at(-1) as { timestampMs?: number } | undefined;
  return call?.timestampMs;
}

function slider(wrapper: MountedApp["wrapper"]) {
  return wrapper.find('[data-testid="sd-position"]');
}

/** Simulates a pointer drag step: only the input event fires (no change/commit). */
async function dragTo(wrapper: MountedApp["wrapper"], value: number): Promise<void> {
  const input = slider(wrapper);
  (input.element as HTMLInputElement).value = String(value);
  await input.trigger("input");
  await settle();
}

describe("C20 SD scrubbing preview and one-request-per-drag", () => {
  it("shows the target time while dragging and sends no request until release", async () => {
    const { ipc, wrapper } = await mountWithSd();
    const target = BASE + 130_000;

    await dragTo(wrapper, target);
    // The preview follows the thumb …
    const preview = wrapper.find('[data-testid="sd-preview-time"]');
    expect(preview.exists()).toBe(true);
    expect(preview.text()).toContain(timeOf(target));
    // … and nothing was requested yet.
    expect(ipc.callsFor("sd_seek")).toHaveLength(0);
    expect(wrapper.find('[data-testid="sd-status"]').text()).toContain(
      translate("zh_cn", "sd.state.live"),
    );

    // Release: exactly one request, and a visible seeking state while it is in flight.
    const gate = ipc.hold("sd_seek");
    await slider(wrapper).trigger("change");
    await settle();
    expect(ipc.callsFor("sd_seek")).toHaveLength(1);
    expect(ipc.callsFor("sd_seek")[0]).toEqual({
      streamId: SD_DEVICE,
      timestampMs: target,
      speed: 1,
    });
    expect(wrapper.find('[data-testid="sd-seeking"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="sd-status"]').text()).toContain(
      translate("zh_cn", "sd.state.seeking"),
    );

    gate.release();
    await settle(20);
    // The accepted position is the engine's snap, not the requested value.
    expect(wrapper.find('[data-testid="sd-accepted"]').text()).toContain(
      timeOf(BASE + 123_000),
    );
    expect(wrapper.find('[data-testid="sd-status"]').text()).toContain(
      translate("zh_cn", "sd.state.playing", { time: timeOf(BASE + 123_000) }),
    );
    wrapper.unmount();
  });

  it("advances the playhead at 1x on a monotonic anchor and re-anchors on the accepted seek", async () => {
    const { ipc, wrapper } = await mountWithSd();
    await dragTo(wrapper, BASE + 125_000);
    await slider(wrapper).trigger("change");
    await settle(20);
    expect(ipc.callsFor("sd_seek")).toHaveLength(1);

    const first = wrapper.find('[data-testid="sd-playhead"]');
    expect(first.exists()).toBe(true);
    const leftOf = (): number =>
      Number.parseFloat(
        /left:\s*([0-9.]+)%/.exec(first.attributes("style") ?? "")?.[1] ?? "-1",
      );
    const before = leftOf();
    expect(before).toBeGreaterThan(0);
    await new Promise((done) => setTimeout(done, 320));
    await settle();
    const after = leftOf();
    expect(after, "playhead must advance while in playback").toBeGreaterThan(before);
    wrapper.unmount();
  });

  it("coalesces repeated keyboard steps into one seek and jumps Home/End to runs", async () => {
    const { ipc, wrapper } = await mountWithSd();
    const input = slider(wrapper);
    // Three held ArrowRight steps (10 s each): still no request while the key is held.
    for (let step = 0; step < 3; step += 1) {
      await input.trigger("keydown", { key: "ArrowRight" });
    }
    await settle();
    expect(ipc.callsFor("sd_seek")).toHaveLength(0);
    await input.trigger("keyup", { key: "ArrowRight" });
    await settle(20);
    expect(ipc.callsFor("sd_seek")).toHaveLength(1);
    expect(lastSeekTimestamp(ipc)).toBe(BASE + 30_000);

    // Shift+← is a 60 s step from the accepted position (BASE + 123 s → BASE + 63 s);
    // End selects the last recording's start.
    await input.trigger("keydown", { key: "ArrowLeft", shiftKey: true });
    await input.trigger("keyup", { key: "ArrowLeft", shiftKey: true });
    await settle(20);
    expect(lastSeekTimestamp(ipc)).toBe(BASE + 63_000);

    await input.trigger("keydown", { key: "End" });
    await input.trigger("keyup", { key: "End" });
    await settle(20);
    expect(lastSeekTimestamp(ipc)).toBe(BASE + 120_000);

    await input.trigger("keydown", { key: "Home" });
    await input.trigger("keyup", { key: "Home" });
    await settle(20);
    expect(lastSeekTimestamp(ipc)).toBe(BASE);
    wrapper.unmount();
  });

  it("waits for key release even when the platform delays the first repeat", async () => {
    const { ipc, wrapper } = await mountWithSd();
    const input = slider(wrapper);
    try {
      await input.trigger("keydown", { key: "ArrowRight" });
      await settle(500);
      expect(ipc.callsFor("sd_seek")).toHaveLength(0);
      await input.trigger("keydown", { key: "ArrowRight", repeat: true });
      await input.trigger("keyup", { key: "ArrowRight" });
      await settle(20);
      expect(ipc.callsFor("sd_seek")).toHaveLength(1);
      expect(lastSeekTimestamp(ipc)).toBe(BASE + 20_000);

      await input.trigger("keydown", { key: "ArrowRight" });
      await input.trigger("blur");
      await input.trigger("keyup", { key: "ArrowRight" });
      await settle(20);
      expect(ipc.callsFor("sd_seek")).toHaveLength(1);
    } finally {
      wrapper.unmount();
    }
  });

  it("seeks inside a recording on a track click and to the next start outside one (and says so)", async () => {
    const { ipc, wrapper } = await mountWithSd();
    const track = wrapper.find('[data-testid="sd-track"]');
    track.element.getBoundingClientRect = () =>
      ({ left: 0, right: 1000, width: 1000, top: 0, bottom: 26, height: 26, x: 0, y: 0, toJSON: () => ({}) }) as DOMRect;
    const span = 180_000;

    // 10% of the day == BASE + 18 s, inside the first run.
    await track.trigger("click", { clientX: 100 });
    await settle(20);
    expect(lastSeekTimestamp(ipc)).toBe(BASE + 18_000);

    // 50% == BASE + 90 s, in the gap: the next recording starts at BASE + 120 s.
    await track.trigger("click", { clientX: 500 });
    await settle(20);
    expect(lastSeekTimestamp(ipc)).toBe(BASE + 120_000);
    expect(wrapper.find('[data-testid="sd-track-note"]').text()).toContain(
      translate("zh_cn", "sd.gapSeek"),
    );

    // A segment click still seeks to its own start.
    await wrapper.find('[data-testid="sd-segment-1"]').trigger("click");
    await settle(20);
    expect(lastSeekTimestamp(ipc)).toBe(BASE + 120_000);
    expect(span).toBe(180_000);
    wrapper.unmount();
  });

  it("refuses a seek while the previous one is still in flight, with a clear message", async () => {
    const { ipc, store, wrapper } = await mountWithSd();
    const gate = ipc.hold("sd_seek");
    await dragTo(wrapper, BASE + 30_000);
    await slider(wrapper).trigger("change");
    await settle();
    expect(store.state.sd.seeking).toBe(true);

    await store.sdSeek(BASE + 40_000);
    await settle();
    expect(store.state.sd.error).toBe("sd.busy");
    expect(wrapper.find('[data-testid="sd-message"]').text()).toContain(
      translate("zh_cn", "sd.busy"),
    );
    expect(ipc.callsFor("sd_seek")).toHaveLength(1);

    gate.release();
    await settle(20);
    wrapper.unmount();
  });

  it("labels returning to live while the close waits for the live acknowledgement", async () => {
    const { ipc, store, wrapper } = await mountWithSd();
    await dragTo(wrapper, BASE + 30_000);
    await slider(wrapper).trigger("change");
    await settle(20);
    expect(store.state.sd.needsLive).toBe(true);

    const gate = ipc.hold("sd_live");
    void wrapper.find('[data-testid="sd-close"]').trigger("click");
    await settle(20);
    expect(wrapper.find('[data-testid="sd-closing"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="sd-status"]').text()).toContain(
      translate("zh_cn", "sd.state.returning"),
    );
    gate.release();
    await settle(20);
    expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
    wrapper.unmount();
  });
});
