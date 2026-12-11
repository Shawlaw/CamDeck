/**
 * C25 — stable camera order with manual reordering.
 *
 * The cloud's `device_list_page` returns the cameras in a different order at every launch.
 * The renderer must remember the first order it saw, let the user change it, and always
 * prefer the locally saved order over the cloud's. These tests prove the ordering rule, the
 * persistence (and its failure behaviour) and the two reorder paths in the device rail.
 */
import { afterEach, describe, expect, it } from "vitest";

import { IpcFailure } from "../src/ipc/client";
import type { Settings } from "../src/ipc/types";
import { fixtureDevices, fixtureSettings } from "./fixtures";
import { createFakeIpc, mountApp, settle } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
});

const idsOf = (devices: { id: string }[]): string[] => devices.map((device) => device.id);

type SettingsCall = { settings: Settings };

function lastSavedOrder(ipc: ReturnType<typeof createFakeIpc>): string[] {
  const calls = ipc.callsFor("settings_set") as SettingsCall[];
  return calls.at(-1)?.settings.deviceOrder ?? [];
}

describe("device order (store)", () => {
  it("adopts and persists the received order on a first load with no saved order", async () => {
    const ipc = createFakeIpc();
    const { store } = await mountApp(ipc, { bootstrap: false });
    expect(store.state.settings.deviceOrder).toEqual([]);
    await store.bootstrap();
    await settle();

    const received = idsOf(fixtureDevices);
    expect(idsOf(store.state.devices)).toEqual(received);
    expect(store.state.settings.deviceOrder).toEqual(received);
    // The order crossed the real IPC path (`settings_set`), not just the store.
    expect(lastSavedOrder(ipc)).toEqual(received);
    expect(ipc.state.settings.deviceOrder).toEqual(received);
  });

  it("keeps the saved order when a later cloud order is different", async () => {
    const saved = [
      "fixture-cam-c",
      "fixture-cam-a",
      "fixture-cam-e",
      "fixture-cam-b",
      "fixture-cam-f",
      "fixture-cam-d",
    ];
    const ipc = createFakeIpc({ settings: { ...fixtureSettings, deviceOrder: saved } });
    const { store } = await mountApp(ipc);
    expect(idsOf(store.state.devices)).toEqual(saved);
    // The saved order already covered every camera, so no rewrite was needed.
    expect(ipc.callsFor("settings_set")).toHaveLength(0);

    // A refresh returns the cloud order shuffled: the saved order still wins.
    ipc.state.devices = [...ipc.state.devices].reverse();
    await store.refreshDevices();
    await settle();
    expect(idsOf(store.state.devices)).toEqual(saved);
    expect(ipc.callsFor("settings_set")).toHaveLength(0);
    expect(ipc.state.settings.deviceOrder).toEqual(saved);
  });

  it("appends a camera the saved order does not know and persists it", async () => {
    const [a, b, c] = fixtureDevices;
    const ipc = createFakeIpc({
      devices: [a, b, c],
      settings: { ...fixtureSettings, deviceOrder: ["fixture-cam-c", "fixture-cam-a"] },
    });
    const { store } = await mountApp(ipc);
    expect(idsOf(store.state.devices)).toEqual(["fixture-cam-c", "fixture-cam-a", "fixture-cam-b"]);
    expect(ipc.state.settings.deviceOrder).toEqual([
      "fixture-cam-c",
      "fixture-cam-a",
      "fixture-cam-b",
    ]);

    // A new camera from the core is appended after the saved cameras, then persisted.
    ipc.state.devices = [...ipc.state.devices, fixtureDevices[3]];
    await store.refreshDevices();
    await settle();
    expect(idsOf(store.state.devices)).toEqual([
      "fixture-cam-c",
      "fixture-cam-a",
      "fixture-cam-b",
      "fixture-cam-d",
    ]);
    expect(lastSavedOrder(ipc)).toEqual([
      "fixture-cam-c",
      "fixture-cam-a",
      "fixture-cam-b",
      "fixture-cam-d",
    ]);
  });

  it("drops a removed camera from the saved order and persists the remainder", async () => {
    const [a, b, c] = fixtureDevices;
    const ipc = createFakeIpc({
      devices: [a, b, c],
      settings: {
        ...fixtureSettings,
        deviceOrder: ["fixture-cam-c", "fixture-cam-b", "fixture-cam-a", "fixture-cam-gone"],
      },
    });
    const { store } = await mountApp(ipc);
    expect(idsOf(store.state.devices)).toEqual(["fixture-cam-c", "fixture-cam-b", "fixture-cam-a"]);
    expect(ipc.state.settings.deviceOrder).toEqual([
      "fixture-cam-c",
      "fixture-cam-b",
      "fixture-cam-a",
    ]);

    // The account no longer has camera B.
    ipc.state.devices = [a, c];
    await store.refreshDevices();
    await settle();
    expect(idsOf(store.state.devices)).toEqual(["fixture-cam-c", "fixture-cam-a"]);
    expect(lastSavedOrder(ipc)).toEqual(["fixture-cam-c", "fixture-cam-a"]);
  });

  it("does not overwrite the saved order when a successful device_list is empty", async () => {
    // C25/R1: a temporarily empty account (or an empty successful list) must not erase the
    // remembered order — otherwise the next non-empty list is adopted in the cloud's order.
    const saved = ["fixture-cam-c", "fixture-cam-a", "fixture-cam-b"];
    const ipc = createFakeIpc({ settings: { ...fixtureSettings, deviceOrder: saved } });
    const { store } = await mountApp(ipc);
    const persisted = [...saved, "fixture-cam-d", "fixture-cam-e", "fixture-cam-f"];
    expect(store.state.settings.deviceOrder).toEqual(persisted);
    const savesBefore = ipc.callsFor("settings_set").length;

    ipc.state.devices = [];
    await store.refreshDevices();
    await settle();
    expect(store.state.devices).toEqual([]);
    expect(store.state.settings.deviceOrder).toEqual(persisted);
    expect(ipc.callsFor("settings_set")).toHaveLength(savesBefore);

    // The list comes back in a different cloud order: the preserved order still wins.
    ipc.state.devices = [...fixtureDevices].reverse();
    await store.refreshDevices();
    await settle();
    expect(idsOf(store.state.devices)).toEqual(persisted);
    expect(store.state.settings.deviceOrder).toEqual(persisted);
    expect(ipc.callsFor("settings_set")).toHaveLength(savesBefore);
  });

  it("shows more than 64 cameras but never attempts to persist that order", async () => {
    // C25/O3: the shell's bound stays 64; a larger account keeps its session order and no
    // save is attempted (so no permanent failure toast on every device_list).
    const many = Array.from({ length: 65 }, (_, index) => ({
      ...fixtureDevices[index % fixtureDevices.length]!,
      id: `fixture-many-${index}`,
      name: `Fixture camera ${index}`,
    }));
    const ipc = createFakeIpc({
      devices: many,
      settings: { ...fixtureSettings, deviceOrder: [] },
    });
    const { store } = await mountApp(ipc);
    expect(idsOf(store.state.devices)).toEqual(idsOf(many));
    expect(store.state.settings.deviceOrder).toEqual([]);
    expect(ipc.callsFor("settings_set")).toHaveLength(0);
    expect(store.state.toasts).toHaveLength(0);

    // A manual move in the oversized session stays visible, silently session-only.
    expect(await store.moveDevice("fixture-many-0", 3)).toBe(true);
    expect(idsOf(store.state.devices)[3]).toBe("fixture-many-0");
    expect(ipc.callsFor("settings_set")).toHaveLength(0);
    expect(store.state.toasts).toHaveLength(0);
  });

  it("keeps the in-memory order, leaves the stored order alone and toasts when the save fails", async () => {
    const received = idsOf(fixtureDevices);
    const ipc = createFakeIpc();
    ipc.failNext(
      "settings_set",
      IpcFailure.fromUnknown({
        code: "persistence",
        detail: { operation: "save_settings" },
      }),
    );
    const { store } = await mountApp(ipc);
    // The session still shows the order it received...
    expect(idsOf(store.state.devices)).toEqual(received);
    // ...but nothing was persisted: the store keeps the (empty) saved order.
    expect(store.state.settings.deviceOrder).toEqual([]);
    expect(ipc.state.settings.deviceOrder).toEqual([]);
    expect(store.state.toasts.at(-1)?.message).toBe(
      "摄像头顺序保存失败，当前排序仅本次有效",
    );
  });

  it("moveDevice reorders optimistically, persists, survives a reload and keeps the tile layout", async () => {
    const ipc = createFakeIpc();
    const first = await mountApp(ipc);
    const before = idsOf(first.store.state.devices);
    const layoutBefore = JSON.stringify(first.store.state.layout);
    expect(before[0]).toBe("fixture-cam-a");

    expect(await first.store.moveDevice("fixture-cam-f", 0)).toBe(true);
    await settle();    const moved = ["fixture-cam-f", "fixture-cam-a", "fixture-cam-b", "fixture-cam-c", "fixture-cam-d", "fixture-cam-e"];
    expect(idsOf(first.store.state.devices)).toEqual(moved);
    expect(first.store.state.settings.deviceOrder).toEqual(moved);
    expect(ipc.state.settings.deviceOrder).toEqual(moved);
    // Manual reordering is a list operation: the slots keep their cameras.
    expect(JSON.stringify(first.store.state.layout)).toBe(layoutBefore);
    first.wrapper.unmount();

    // Reload: a fresh renderer boots from the same persisted state.
    const second = await mountApp(ipc);
    expect(idsOf(second.store.state.devices)).toEqual(moved);
    expect(JSON.stringify(second.store.state.layout)).toBe(layoutBefore);
    second.wrapper.unmount();
  });

  it("moveDevice reverts the order and toasts when the save fails", async () => {
    const ipc = createFakeIpc();
    const { store } = await mountApp(ipc);
    const before = idsOf(store.state.devices);
    ipc.failNext(
      "settings_set",
      IpcFailure.fromUnknown({
        code: "persistence",
        detail: { operation: "save_settings" },
      }),
    );
    expect(await store.moveDevice("fixture-cam-a", 3)).toBe(false);
    await settle();
    expect(idsOf(store.state.devices)).toEqual(before);
    expect(store.state.settings.deviceOrder).toEqual(before);
    expect(ipc.state.settings.deviceOrder).toEqual(before);
    expect(store.state.toasts.at(-1)?.message).toBe("摄像头顺序保存失败，已恢复原顺序");
  });

  it("serializes two reorders: the second save waits and the final order wins", async () => {
    // C25/R2(a): keyboard auto-repeat issues several moves before the first save settles.
    const ipc = createFakeIpc({
      settings: { ...fixtureSettings, deviceOrder: idsOf(fixtureDevices) },
    });
    const { store } = await mountApp(ipc);
    expect(ipc.callsFor("settings_set")).toHaveLength(0);
    const gate = ipc.hold("settings_set");
    const first = store.moveDevice("fixture-cam-a", 2);
    const second = store.moveDevice("fixture-cam-f", 0);
    await settle();

    // The second save must not reach the core while the first one is in flight.
    expect(ipc.callsFor("settings_set")).toHaveLength(1);
    gate.release();
    const [firstKept, secondKept] = await Promise.all([first, second]);
    await settle();
    expect(ipc.callsFor("settings_set")).toHaveLength(2);
    // A superseded move is not reported as kept (so it is not announced).
    expect(firstKept).toBe(false);
    expect(secondKept).toBe(true);

    const final = [
      "fixture-cam-f",
      "fixture-cam-b",
      "fixture-cam-c",
      "fixture-cam-a",
      "fixture-cam-d",
      "fixture-cam-e",
    ];
    expect(idsOf(store.state.devices)).toEqual(final);
    expect(store.state.settings.deviceOrder).toEqual(final);
    expect(ipc.state.settings.deviceOrder).toEqual(final);

    // A later cloud order in a different order must not bounce the list back.
    ipc.state.devices = [...ipc.state.devices].reverse();
    await store.refreshDevices();
    await settle();
    expect(idsOf(store.state.devices)).toEqual(final);
    expect(store.state.settings.deviceOrder).toEqual(final);
  });

  it("rolls two failed reorders back to the core-confirmed order with one toast", async () => {
    // C25/R2(b): both saves fail; the rollback target is the last confirmed order, never the
    // previous optimistic order.
    const ipc = createFakeIpc();
    const { store } = await mountApp(ipc);
    const confirmed = idsOf(store.state.devices);
    expect(ipc.state.settings.deviceOrder).toEqual(confirmed);
    const failure = () =>
      IpcFailure.fromUnknown({
        code: "persistence",
        detail: { operation: "save_settings" },
      });
    ipc.failNext("settings_set", failure());
    ipc.failNext("settings_set", failure());

    const first = store.moveDevice("fixture-cam-a", 2);
    const second = store.moveDevice("fixture-cam-f", 0);
    const [firstKept, secondKept] = await Promise.all([first, second]);
    await settle();
    expect(firstKept).toBe(false);
    expect(secondKept).toBe(false);
    expect(idsOf(store.state.devices)).toEqual(confirmed);
    expect(store.state.settings.deviceOrder).toEqual(confirmed);
    expect(ipc.state.settings.deviceOrder).toEqual(confirmed);
    // Only the newest failed reorder reports; the superseded failure stays silent.
    const errors = store.state.toasts.filter((toast) => toast.kind === "error");
    expect(errors).toHaveLength(1);
    expect(errors[0]?.message).toBe("摄像头顺序保存失败，已恢复原顺序");
  });

  it("serializes a settings change behind an in-flight reorder and keeps the later order", async () => {
    // C25/O1: persistSettings used to run outside the order chain and write an older
    // deviceOrder back, so the next device_list silently bounced the rail.
    const ipc = createFakeIpc({
      settings: { ...fixtureSettings, deviceOrder: idsOf(fixtureDevices) },
    });
    const { store } = await mountApp(ipc);
    const gate = ipc.hold("settings_set");
    const move1 = store.moveDevice("fixture-cam-a", 2);
    const settingsChange = store.updateSettings({ theme: "light" });
    const move2 = store.moveDevice("fixture-cam-f", 0);
    await settle();
    expect(ipc.callsFor("settings_set")).toHaveLength(1);
    gate.release();
    const [firstKept, , secondKept] = await Promise.all([move1, settingsChange, move2]);
    await settle();
    expect(ipc.callsFor("settings_set")).toHaveLength(3);
    expect(firstKept).toBe(false);
    expect(secondKept).toBe(true);

    const final = [
      "fixture-cam-f",
      "fixture-cam-b",
      "fixture-cam-c",
      "fixture-cam-a",
      "fixture-cam-d",
      "fixture-cam-e",
    ];
    expect(idsOf(store.state.devices)).toEqual(final);
    expect(store.state.settings.deviceOrder).toEqual(final);
    expect(ipc.state.settings.deviceOrder).toEqual(final);
    // The non-order part of the settings change still landed.
    expect(store.state.settings.theme).toBe("light");
    expect(ipc.state.settings.theme).toBe("light");

    ipc.state.devices = [...ipc.state.devices].reverse();
    await store.refreshDevices();
    await settle();
    expect(idsOf(store.state.devices)).toEqual(final);
  });

  it("rolls back to the first confirmed order when only the second save fails", async () => {
    // C25/O5(c): the first move is confirmed, so the failed second move returns to it —
    // not to a previous optimistic order.
    const ipc = createFakeIpc({
      settings: { ...fixtureSettings, deviceOrder: idsOf(fixtureDevices) },
    });
    const { store } = await mountApp(ipc);
    expect(await store.moveDevice("fixture-cam-a", 2)).toBe(true);
    const confirmed = idsOf(store.state.devices);
    expect(ipc.state.settings.deviceOrder).toEqual(confirmed);
    ipc.failNext(
      "settings_set",
      IpcFailure.fromUnknown({
        code: "persistence",
        detail: { operation: "save_settings" },
      }),
    );
    expect(await store.moveDevice("fixture-cam-f", 0)).toBe(false);
    await settle();
    expect(idsOf(store.state.devices)).toEqual(confirmed);
    expect(store.state.settings.deviceOrder).toEqual(confirmed);
    expect(ipc.state.settings.deviceOrder).toEqual(confirmed);
    expect(store.state.toasts.at(-1)?.message).toBe("摄像头顺序保存失败，已恢复原顺序");
  });

  it("recovers when a failed reorder is followed by a successful one", async () => {
    // C25/O5(c): the failed move rolls back, then the next move saves normally.
    const ipc = createFakeIpc({
      settings: { ...fixtureSettings, deviceOrder: idsOf(fixtureDevices) },
    });
    const { store } = await mountApp(ipc);
    ipc.failNext(
      "settings_set",
      IpcFailure.fromUnknown({
        code: "persistence",
        detail: { operation: "save_settings" },
      }),
    );
    expect(await store.moveDevice("fixture-cam-a", 2)).toBe(false);
    await settle();
    expect(idsOf(store.state.devices)).toEqual(idsOf(fixtureDevices));
    expect(await store.moveDevice("fixture-cam-f", 0)).toBe(true);
    await settle();
    const final = [
      "fixture-cam-f",
      "fixture-cam-a",
      "fixture-cam-b",
      "fixture-cam-c",
      "fixture-cam-d",
      "fixture-cam-e",
    ];
    expect(idsOf(store.state.devices)).toEqual(final);
    expect(store.state.settings.deviceOrder).toEqual(final);
    expect(ipc.state.settings.deviceOrder).toEqual(final);
  });
});

/** Dispatches a drag event carrying a minimal DataTransfer (jsdom has no constructor). */
function dragEventOptions() {
  const written: string[] = [];
  return {
    written,
    dataTransfer: {
      effectAllowed: "none",
      dropEffect: "none",
      setData: (_format: string, value: string) => {
        written.push(value);
      },
      // C25/O8: the drop path must use the in-page drag id, never the external payload.
      getData: (): string => {
        throw new Error("drop must not read external drag data");
      },
    },
  };
}

describe("device order (rail)", () => {
  it("gives every row a labelled drag handle, a hint and a polite live region", async () => {
    const { wrapper } = await mountApp();
    for (const device of fixtureDevices) {
      const handle = wrapper.find(`[data-testid="device-drag-${device.id}"]`);
      expect(handle.exists(), device.id).toBe(true);
      expect(handle.attributes("aria-label")).toBe("调整顺序");
      // The handle is a real button and is not nested inside the row's action button.
      expect(handle.element.tagName).toBe("BUTTON");
      expect(handle.element.closest(`[data-testid="device-row-${device.id}"]`)).toBeNull();
    }
    expect(wrapper.find('[data-testid="device-reorder-hint"]').text()).toContain(
      "拖动摄像头或聚焦抓手后按上下方向键可调整列表顺序，顺序会保存。",
    );
    const live = wrapper.find('[data-testid="device-order-announcement"]');
    expect(live.attributes("aria-live")).toBe("polite");
    wrapper.unmount();
  });

  it("moves a row with ArrowDown and announces the new position without touching the layout", async () => {
    const { wrapper, store, ipc } = await mountApp();
    const layoutBefore = JSON.stringify(store.state.layout);
    const handle = wrapper.find('[data-testid="device-drag-fixture-cam-a"]');
    await handle.trigger("keydown", { key: "ArrowDown" });
    await settle();

    expect(idsOf(store.state.devices).slice(0, 3)).toEqual([
      "fixture-cam-b",
      "fixture-cam-a",
      "fixture-cam-c",
    ]);
    expect(ipc.state.settings.deviceOrder.slice(0, 3)).toEqual([
      "fixture-cam-b",
      "fixture-cam-a",
      "fixture-cam-c",
    ]);
    expect(wrapper.find('[data-testid="device-order-announcement"]').text()).toBe(
      "已移到第 2 位，共 6 个",
    );
    expect(JSON.stringify(store.state.layout)).toBe(layoutBefore);
    wrapper.unmount();
  });

  it("does not announce a reorder that was rolled back", async () => {
    // C25/R4: moveDevice reports whether the new position stuck; only then is it announced.
    const ipc = createFakeIpc();
    const { wrapper, store } = await mountApp(ipc);
    const before = idsOf(store.state.devices);
    ipc.failNext(
      "settings_set",
      IpcFailure.fromUnknown({
        code: "persistence",
        detail: { operation: "save_settings" },
      }),
    );
    await wrapper.find('[data-testid="device-drag-fixture-cam-a"]').trigger("keydown", {
      key: "ArrowDown",
    });
    await settle();
    expect(idsOf(store.state.devices)).toEqual(before);
    expect(wrapper.find('[data-testid="device-order-announcement"]').text()).toBe("");
    expect(store.state.toasts.at(-1)?.message).toBe("摄像头顺序保存失败，已恢复原顺序");
    wrapper.unmount();
  });

  it("moves a row with ArrowUp and keeps the handle focusable", async () => {
    const { wrapper, store } = await mountApp();
    const handle = wrapper.find('[data-testid="device-drag-fixture-cam-b"]');
    (handle.element as HTMLElement).focus();
    expect(document.activeElement).toBe(handle.element);
    await handle.trigger("keydown", { key: "ArrowUp" });
    await settle();
    expect(idsOf(store.state.devices).slice(0, 2)).toEqual(["fixture-cam-b", "fixture-cam-a"]);
    expect(wrapper.find('[data-testid="device-order-announcement"]').text()).toBe(
      "已移到第 1 位，共 6 个",
    );
    // The keyed row moves in the DOM; focus stays on the handle of the moved row.
    expect(document.activeElement).toBe(handle.element);
    wrapper.unmount();
  });

  it("reorders with HTML5 drag and drop and persists the new order", async () => {
    const { wrapper, store, ipc } = await mountApp();
    const options = dragEventOptions();
    const cards = wrapper.findAll(".device");
    expect(cards).toHaveLength(fixtureDevices.length);

    await cards[0]!.trigger("dragstart", options);
    await cards[2]!.trigger("dragover", options);
    await cards[2]!.trigger("drop", options);
    await settle();

    // C25/O8: the system drag payload is a marker, never the device id.
    expect(options.written).toEqual(["camdeck-device"]);

    expect(idsOf(store.state.devices).slice(0, 3)).toEqual([
      "fixture-cam-b",
      "fixture-cam-c",
      "fixture-cam-a",
    ]);
    expect(ipc.state.settings.deviceOrder.slice(0, 3)).toEqual([
      "fixture-cam-b",
      "fixture-cam-c",
      "fixture-cam-a",
    ]);
    expect(wrapper.find('[data-testid="device-order-announcement"]').text()).toBe(
      "已移到第 3 位，共 6 个",
    );
    wrapper.unmount();
  });

  it("keeps the row usable with a single camera", async () => {
    const ipc = createFakeIpc({
      devices: [fixtureDevices[0]],
      settings: { ...fixtureSettings, deviceOrder: ["fixture-cam-a"] },
    });
    const { wrapper, store } = await mountApp(ipc);
    expect(wrapper.find('[data-testid="device-drag-fixture-cam-a"]').exists()).toBe(true);
    const handle = wrapper.find('[data-testid="device-drag-fixture-cam-a"]');
    await handle.trigger("keydown", { key: "ArrowUp" });
    await handle.trigger("keydown", { key: "ArrowDown" });
    await settle();
    expect(idsOf(store.state.devices)).toEqual(["fixture-cam-a"]);
    expect(store.state.toasts).toHaveLength(0);
    // The row action still works (the first-run grid already holds the only camera, so the
    // first click removes it and the second adds it back).
    expect(store.inGrid.value.has("fixture-cam-a")).toBe(true);
    await wrapper.find('[data-testid="device-row-fixture-cam-a"]').trigger("click");
    await settle();
    expect(store.inGrid.value.has("fixture-cam-a")).toBe(false);
    await wrapper.find('[data-testid="device-row-fixture-cam-a"]').trigger("click");
    await settle();
    expect(store.inGrid.value.has("fixture-cam-a")).toBe(true);
    wrapper.unmount();
  });
});
