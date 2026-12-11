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

    await first.store.moveDevice("fixture-cam-f", 0);
    await settle();
    const moved = ["fixture-cam-f", "fixture-cam-a", "fixture-cam-b", "fixture-cam-c", "fixture-cam-d", "fixture-cam-e"];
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
    await store.moveDevice("fixture-cam-a", 3);
    await settle();
    expect(idsOf(store.state.devices)).toEqual(before);
    expect(store.state.settings.deviceOrder).toEqual(before);
    expect(ipc.state.settings.deviceOrder).toEqual(before);
    expect(store.state.toasts.at(-1)?.message).toBe("摄像头顺序保存失败，已恢复原顺序");
  });
});
