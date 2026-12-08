/**
 * C08 repair: grid slot assignment.
 *
 * Root-cause regression coverage for the "only the first tile plays" bug: opening a 4-up or
 * 9-up grid must assign every device to a slot (and therefore open a player session per
 * tile), persisted layouts must be hydrated against the current device list, growing the
 * grid must fill the new slots incrementally, and a deliberate removal must stay empty.
 */
import { afterEach, describe, expect, it } from "vitest";

import { createFakeIpc, mountApp, settle } from "./helpers";
import { fixtureDevices, fixtureLayout, fixtureSettings } from "./fixtures";
import type { Device, Layout, Settings } from "../src/ipc/types";

afterEach(() => {
  document.body.innerHTML = "";
});

function nineDevices(): Device[] {
  const base = JSON.parse(JSON.stringify(fixtureDevices[0])) as Device;
  return Array.from({ length: 9 }, (_, index) => ({
    ...base,
    id: `fixture-cam-${String(index + 1).padStart(2, "0")}`,
    name: `Fixture camera ${index + 1}`,
  }));
}

function settings(overrides: Partial<Settings> = {}): Settings {
  return { ...fixtureSettings, ...overrides };
}

describe("grid slot assignment (C08 repair)", () => {
  it("fresh 4-up fills every slot", async () => {
    const devices = nineDevices().slice(0, 4);
    const ipc = createFakeIpc({
      devices,
      settings: settings({ rememberLayout: false, autoLayout: false }),
      layout: { ...fixtureLayout, slots: [null, null, null, null] },
    });
    const { store, wrapper } = await mountApp(ipc);
    expect(store.state.layout.grid).toBe("four");
    expect(store.state.layout.slots).toHaveLength(4);
    expect(store.state.layout.slots.filter((slot) => slot !== null)).toHaveLength(4);
    expect(new Set(store.state.layout.slots).size).toBe(4);
    expect(wrapper.findAll(".tile")).toHaveLength(4);
    wrapper.unmount();
  });

  it("fresh 9-up fills every slot", async () => {
    const ipc = createFakeIpc({
      devices: nineDevices(),
      settings: settings({ rememberLayout: false, autoLayout: true }),
    });
    const { store, wrapper } = await mountApp(ipc);
    expect(store.state.layout.grid).toBe("nine");
    expect(store.state.layout.slots).toHaveLength(9);
    expect(store.state.layout.slots.filter((slot) => slot !== null)).toHaveLength(9);
    expect(wrapper.findAll(".tile")).toHaveLength(9);
    wrapper.unmount();
  });

  it("hydrates a persisted short/stale layout against the current device list", async () => {
    const devices = nineDevices();
    const persisted: Layout = {
      grid: "four",
      slots: ["fixture-cam-02", "stale-device", null, null],
      fullscreenSlot: null,
    };
    const ipc = createFakeIpc({
      devices,
      settings: settings({ rememberLayout: true, autoLayout: false }),
      layout: persisted,
    });
    const { store, wrapper } = await mountApp(ipc, { tileDelayMs: 0 });
    expect(store.state.layout.grid).toBe("four");
    expect(store.state.layout.slots).toHaveLength(4);
    // Valid assignment preserved, stale id dropped and every empty slot refilled.
    expect(store.state.layout.slots[0]).toBe("fixture-cam-02");
    expect(store.state.layout.slots).not.toContain("stale-device");
    expect(store.state.layout.slots.filter((slot) => slot !== null)).toHaveLength(4);
    expect(new Set(store.state.layout.slots).size).toBe(4);
    wrapper.unmount();
  });

  it("growing the grid 1 → 4 → 9 fills the new slots incrementally", async () => {
    const ipc = createFakeIpc({
      devices: nineDevices(),
      settings: settings({ rememberLayout: false, autoLayout: true }),
    });
    const { store, wrapper } = await mountApp(ipc, { tileDelayMs: 0 });
    await store.setGrid("one");
    await settle();
    expect(store.state.layout.slots).toHaveLength(1);
    expect(store.state.layout.slots.filter((slot) => slot !== null)).toHaveLength(1);
    await store.setGrid("four");
    await settle();
    expect(store.state.layout.slots).toHaveLength(4);
    expect(store.state.layout.slots.filter((slot) => slot !== null)).toHaveLength(4);
    await store.setGrid("nine");
    await settle();
    expect(store.state.layout.slots).toHaveLength(9);
    expect(store.state.layout.slots.filter((slot) => slot !== null)).toHaveLength(9);
    expect(new Set(store.state.layout.slots).size).toBe(9);
    expect(wrapper.findAll(".tile")).toHaveLength(9);
    wrapper.unmount();
  });

  it("removing a device frees its slot and stays empty", async () => {
    const ipc = createFakeIpc({
      devices: nineDevices(),
      settings: settings({ rememberLayout: false, autoLayout: true }),
    });
    const { store, wrapper } = await mountApp(ipc, { tileDelayMs: 0 });
    const assigned = store.state.layout.slots[0];
    expect(assigned).not.toBeNull();
    const others = store.state.layout.slots.slice(1);
    await store.removeDevice(0);
    await settle();
    expect(store.state.layout.slots[0]).toBeNull();
    // The deliberate removal is not undone by a later sync/refresh.
    await store.refreshDevices();
    await settle();
    expect(store.state.layout.slots[0]).toBeNull();
    expect(store.state.layout.slots.slice(1)).toEqual(others);
    wrapper.unmount();
  });

  it("growing the device list after hydration fills the empty slots", async () => {
    const devices = nineDevices().slice(0, 4);
    const ipc = createFakeIpc({
      devices,
      settings: settings({ rememberLayout: false, autoLayout: true }),
      layout: { ...fixtureLayout, slots: [null, null, null, null] },
    });
    const { store, wrapper } = await mountApp(ipc, { tileDelayMs: 0 });
    expect(store.state.layout.grid).toBe('four');
    expect(store.state.layout.slots.filter((slot) => slot !== null)).toHaveLength(4);
    ipc.state.devices = nineDevices();
    await store.refreshDevices();
    await settle();
    // Auto-layout grows the grid to fit the new devices and fills every new slot.
    expect(store.state.layout.slots.filter((slot) => slot !== null)).toHaveLength(9);
    expect(store.state.layout.grid).toBe("nine");
    expect(store.state.layout.slots).toHaveLength(9);
    wrapper.unmount();
  });
});
