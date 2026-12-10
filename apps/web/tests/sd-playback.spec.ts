/**
 * C09b SD-card playback drawer, exercised through the typed IPC boundary.
 *
 * Everything here is synthetic: the fake IPC client answers the same closed wire shapes the
 * Rust core produces. The drawer may only render what the core accepted — the engine snaps a
 * seek to the recorded file start + offset, so the *requested* position is never the shown
 * confirmation.
 */
import { afterEach, describe, expect, it } from "vitest";

import { IpcFailure } from "../src/ipc/client";
import { translate } from "../src/i18n/locales";
import { fixtureDevices, fixtureSettings } from "./fixtures";
import { createFakeIpc, mountApp, settle, type MountedApp } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
});

/** Device that actually advertises SD playback (the production projection decides this). */
const SD_DEVICE = "fixture-cam-a";
const OTHER_SD_DEVICE = "fixture-cam-b";

async function mountWithSd(devices = fixtureDevices): Promise<MountedApp> {
  const ipc = createFakeIpc({
    devices,
    settings: { ...fixtureSettings, autoLayout: true },
  });
  const { store, wrapper } = await mountApp(ipc);
  // The fake engine reports `days` in host-local time (as the Go engine does), so the
  // default fixture runs are built from local midnight to stay on the listed day.
  const base = new Date(2023, 10, 14, 10, 0, 0).getTime();
  ipc.state.sd.days = ["2023-11-14"];
  ipc.state.sd.segments = [
    { startMs: base, endMs: base + 60_000, durationMs: 60_000, kind: 1 },
    { startMs: base + 120_000, endMs: base + 180_000, durationMs: 60_000, kind: 1 },
  ];
  ipc.state.sd.seekFileStartMs = base + 120_000;
  ipc.state.sd.seekOffsetMs = 3_000;
  // The fake transport is not the loopback player transport, so force the state the drawer
  // actually observes: a tile presenting frames. No player session is opened by doing this.
  for (let slot = 0; slot < store.state.tiles.length; slot += 1) {
    if (store.state.tiles[slot]?.deviceId) {
      store.setTilePlayback(slot, { phase: "ready", playing: true });
    }
  }
  await settle();
  return { ipc, store, wrapper };
}

function slotOf(store: MountedApp["store"], deviceId: string): number {
  const slot = store.state.layout.slots.indexOf(deviceId);
  expect(slot, `${deviceId} must be in the grid`).toBeGreaterThanOrEqual(0);
  return slot;
}

function pad(value: number): string {
  return String(value).padStart(2, "0");
}

function clock(ms: number): string {
  const date = new Date(ms);
  return `${date.toLocaleDateString()} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

async function openDrawer(wrapper: MountedApp["wrapper"], slot: number): Promise<void> {
  await wrapper.find(`[data-testid="tile-sd-${slot}"]`).trigger("click");
  await settle();
}

describe("C09b SD playback entry", () => {
  it("offers the SD entry only for a device whose projection exposes SD playback", async () => {
    const { store, wrapper } = await mountWithSd();
    const sdSlot = slotOf(store, SD_DEVICE);
    const plainSlot = slotOf(store, "fixture-cam-e"); // no SD capability in the projection
    expect(wrapper.find(`[data-testid="tile-sd-${sdSlot}"]`).exists()).toBe(true);
    expect(wrapper.find(`[data-testid="tile-sd-${plainSlot}"]`).exists()).toBe(false);
    wrapper.unmount();
  });

  it("shows the engine's day list and narrows the timeline to the selected day", async () => {
    const { ipc, store, wrapper } = await mountWithSd();
    const dayOne = new Date(2023, 10, 14, 10, 0, 0).getTime();
    const dayTwo = new Date(2023, 10, 15, 9, 0, 0).getTime();
    ipc.state.sd.days = ["2023-11-14", "2023-11-15"];
    ipc.state.sd.segments = [
      { startMs: dayOne, endMs: dayOne + 60_000, durationMs: 60_000, kind: 1 },
      { startMs: dayTwo, endMs: dayTwo + 60_000, durationMs: 60_000, kind: 1 },
      { startMs: dayTwo + 120_000, endMs: dayTwo + 180_000, durationMs: 60_000, kind: 1 },
    ];
    await openDrawer(wrapper, slotOf(store, SD_DEVICE));

    const daySelect = wrapper.find('[data-testid="sd-day"]');
    expect(daySelect.exists()).toBe(true);
    expect((daySelect.element as HTMLSelectElement).value).toBe("2023-11-14");
    expect(wrapper.findAll('[data-testid^="sd-segment-"]')).toHaveLength(1);

    await daySelect.setValue("2023-11-15");
    await settle();
    expect(wrapper.findAll('[data-testid^="sd-segment-"]')).toHaveLength(2);
    // The slider range now covers only the selected day, on whole seconds.
    const slider = wrapper.find('[data-testid="sd-position"]');
    expect((slider.element as HTMLInputElement).min).toBe(String(dayTwo));
    expect((slider.element as HTMLInputElement).max).toBe(String(dayTwo + 180_000));
    expect((slider.element as HTMLInputElement).step).toBe("1000");
    wrapper.unmount();
  });

  it("shows an explicitly empty card as 'no recordings', not as an error", async () => {
    const { ipc, store, wrapper } = await mountWithSd();
    ipc.state.sd.segments = [];
    ipc.state.sd.days = [];
    await openDrawer(wrapper, slotOf(store, SD_DEVICE));
    expect(wrapper.find('[data-testid="sd-empty"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="sd-error"]').exists()).toBe(false);
    expect(wrapper.text()).toContain(translate("zh_cn", "sd.empty"));
    wrapper.unmount();
  });
});

describe("C09b SD error states", () => {
  it("gives no-active-stream, expired auth, timeout and device failure distinct messages", async () => {
    const cases = [
      {
        failure: IpcFailure.fromUnknown({
          code: "invalid_argument",
          detail: { field: "sd", reason: "no_active_stream" },
        }),
        key: "sd.noActive" as const,
      },
      {
        failure: IpcFailure.fromUnknown({ code: "cloud", detail: { reason: "auth_expired" } }),
        key: "sd.auth" as const,
      },
      {
        failure: IpcFailure.fromUnknown({ code: "internal", detail: { reason: "sd_timeout" } }),
        key: "sd.timeout" as const,
      },
      {
        failure: IpcFailure.fromUnknown({
          code: "invalid_argument",
          detail: { field: "sd", reason: "device_unreachable" },
        }),
        key: "sd.deviceUnavailable" as const,
      },
    ];
    const { ipc, store, wrapper } = await mountWithSd();
    const slot = slotOf(store, SD_DEVICE);
    const seen = new Set<string>();
    for (const { failure, key } of cases) {
      ipc.failNext("sd_timeline", failure);
      await openDrawer(wrapper, slot);
      const error = wrapper.find('[data-testid="sd-error"]');
      expect(error.exists(), key).toBe(true);
      const message = translate("zh_cn", key);
      expect(error.text(), key).toContain(message);
      seen.add(message);
      await wrapper.find('[data-testid="sd-close"]').trigger("click");
      await settle();
    }
    expect(seen.size).toBe(cases.length);
    wrapper.unmount();
  });
});

describe("C09b SD seek and return to live", () => {
  it("shows the engine-accepted position instead of the requested one", async () => {
    const { ipc, store, wrapper } = await mountWithSd();
    const first = new Date(2023, 10, 14, 10, 0, 0).getTime();
    const second = new Date(2023, 10, 14, 10, 2, 0).getTime();
    ipc.state.sd.segments = [
      { startMs: first, endMs: first + 60_000, durationMs: 60_000, kind: 1 },
      { startMs: second, endMs: second + 60_000, durationMs: 60_000, kind: 1 },
    ];
    ipc.state.sd.seekFileStartMs = second;
    ipc.state.sd.seekOffsetMs = 3_000;
    await openDrawer(wrapper, slotOf(store, SD_DEVICE));

    await wrapper.find('[data-testid="sd-segment-1"]').trigger("click");
    await settle();

    expect(ipc.callsFor("sd_seek").at(-1)).toEqual({
      streamId: SD_DEVICE,
      timestampMs: second,
      speed: 1,
    });
    // The engine snapped to second + 3 s; the drawer must show that, not `second`.
    expect(store.state.sd.positionMs).toBe(second + 3_000);
    expect(wrapper.find('[data-testid="sd-accepted"]').text()).toContain(clock(second + 3_000));
    expect(wrapper.find('[data-testid="sd-accepted"]').text()).not.toContain(clock(second));
    wrapper.unmount();
  });

  it("returns the stream to live on close, after any in-flight seek", async () => {
    const { ipc, store, wrapper } = await mountWithSd();
    const slot = slotOf(store, SD_DEVICE);
    await openDrawer(wrapper, slot);
    const gate = ipc.hold("sd_seek");

    await wrapper.find('[data-testid="sd-segment-0"]').trigger("click");
    await settle();
    expect(store.state.sd.seeking).toBe(true);

    // Closing while the seek is in flight must wait for its definite result.
    await wrapper.find('[data-testid="sd-close"]').trigger("click");
    await settle();
    expect(ipc.callsFor("sd_live")).toHaveLength(0);

    gate.release();
    await settle(20);
    expect(ipc.callsFor("sd_live").at(-1)).toEqual({ streamId: SD_DEVICE });
    expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
    const seekIndex = ipc.calls.findIndex((call) => call.command === "sd_seek");
    const liveIndex = ipc.calls.findIndex((call) => call.command === "sd_live");
    expect(seekIndex).toBeGreaterThanOrEqual(0);
    expect(liveIndex).toBeGreaterThan(seekIndex);
    wrapper.unmount();
  });

  it("keeps a retryable drawer when returning to live fails", async () => {
    const { ipc, store, wrapper } = await mountWithSd();
    await openDrawer(wrapper, slotOf(store, SD_DEVICE));
    await wrapper.find('[data-testid="sd-segment-0"]').trigger("click");
    await settle();

    ipc.state.sd.liveAccepted = false;
    await wrapper.find('[data-testid="sd-close"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="sd-message"]').text()).toContain(
      translate("zh_cn", "sd.liveFailed"),
    );
    expect(wrapper.find('[data-testid="sd-live"]').exists()).toBe(true);

    // Retrying after the transient failure returns to live and closes the drawer.
    ipc.state.sd.liveAccepted = true;
    await wrapper.find('[data-testid="sd-live"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
    expect(ipc.callsFor("sd_live")).toHaveLength(2);
    wrapper.unmount();
  });

  it("does not open or close a video session when the drawer opens, seeks and closes", async () => {
    const { ipc, store, wrapper } = await mountWithSd();
    const before = {
      open: ipc.callsFor("stream_open").length,
      close: ipc.callsFor("stream_close").length,
    };
    await openDrawer(wrapper, slotOf(store, SD_DEVICE));
    await wrapper.find('[data-testid="sd-segment-0"]').trigger("click");
    await settle();
    await wrapper.find('[data-testid="sd-close"]').trigger("click");
    await settle();
    expect(ipc.callsFor("stream_open")).toHaveLength(before.open);
    expect(ipc.callsFor("stream_close")).toHaveLength(before.close);
    wrapper.unmount();
  });
});

describe("C09b SD device switching", () => {
  const twoSdDevices = fixtureDevices.map((device) =>
    device.id === OTHER_SD_DEVICE
      ? { ...device, capabilities: { ...device.capabilities, sdPlayback: true } }
      : device,
  );

  it("returns the first device to live before opening the second device's timeline", async () => {
    const { ipc, store, wrapper } = await mountWithSd(twoSdDevices);
    const firstSlot = slotOf(store, SD_DEVICE);
    const secondSlot = slotOf(store, OTHER_SD_DEVICE);

    await openDrawer(wrapper, firstSlot);
    await wrapper.find('[data-testid="sd-segment-0"]').trigger("click");
    await settle();
    expect(store.state.sd.streamId).toBe(SD_DEVICE);

    await openDrawer(wrapper, secondSlot);
    expect(ipc.callsFor("sd_live").at(-1)).toEqual({ streamId: SD_DEVICE });
    expect(ipc.callsFor("sd_timeline").at(-1)).toEqual({ streamId: OTHER_SD_DEVICE });
    expect(store.state.sd.streamId).toBe(OTHER_SD_DEVICE);
    // A fresh drawer starts with no confirmed position.
    expect(store.state.sd.positionMs).toBeNull();
    expect(wrapper.find('[data-testid="sd-accepted"]').text()).toContain("—");

    const liveIndex = ipc.calls.findIndex((call) => call.command === "sd_live");
    const timelines = ipc.calls
      .map((call, index) => ({ call, index }))
      .filter((entry) => entry.call.command === "sd_timeline");
    expect(timelines).toHaveLength(2);
    expect(timelines[1]!.index).toBeGreaterThan(liveIndex);
    wrapper.unmount();
  });

  it("drops an out-of-order timeline response from the previous device", async () => {
    const { ipc, store, wrapper } = await mountWithSd(twoSdDevices);
    const firstSlot = slotOf(store, SD_DEVICE);
    const secondSlot = slotOf(store, OTHER_SD_DEVICE);
    const firstGate = ipc.hold("sd_timeline");
    const secondGate = ipc.hold("sd_timeline");

    const firstOpen = store.openSd(firstSlot);
    await settle();
    const secondOpen = store.openSd(secondSlot);
    await settle();
    expect(ipc.callsFor("sd_timeline")).toHaveLength(2);

    // The second device answers first and becomes the drawer's stream.
    secondGate.release();
    await secondOpen;
    await settle();
    expect(store.state.sd.streamId).toBe(OTHER_SD_DEVICE);
    expect(store.state.sd.phase).toBe("ready");

    // The stale answer for the first device must not replace it.
    firstGate.release();
    await firstOpen;
    await settle();
    expect(store.state.sd.streamId).toBe(OTHER_SD_DEVICE);
    expect(store.state.sd.phase).toBe("ready");
    expect(store.state.sd.error).toBeNull();
    expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(true);
    wrapper.unmount();
  });
});
