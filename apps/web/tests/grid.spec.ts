import { afterEach, describe, expect, it } from "vitest";

import { createFakeIpc, mountApp, settle } from "./helpers";
import type { Layout } from "../src/ipc/types";

afterEach(() => {
  document.body.innerHTML = "";
});

function layoutWith(grid: Layout["grid"], ids: (string | null)[]): Layout {
  const capacity = { one: 1, four: 4, nine: 9, sixteen: 16 }[grid];
  const slots = [...ids].slice(0, capacity);
  while (slots.length < capacity) slots.push(null);
  return { grid, slots, fullscreenSlot: null };
}

describe("grid layout", () => {
  it("auto-layouts by visible camera count and fills all cameras", async () => {
    const { wrapper, store } = await mountApp();
    expect(store.state.layout.grid).toBe("nine");
    expect(store.occupiedCount.value).toBe(6);
    expect(wrapper.findAll(".tile").length).toBe(9);
    wrapper.unmount();
  });

  it("switches to the 16-grid, marks it as a fork addition and persists the slot list", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="grid-size-sixteen"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="grid-size-sixteen"]').text()).toContain("实验性");
    expect(wrapper.find('[data-testid="grid-size-sixteen"]').attributes("aria-pressed")).toBe("true");
    expect(wrapper.find('[data-testid="grid16-deferred-notice"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="grid16-deferred-notice"]').text()).toContain("尚未批准");
    expect(wrapper.findAll(".tile").length).toBe(16);
    const layout = ipc.callsFor("layout_set").at(-1) as { layout: Layout };
    expect(layout.layout.grid).toBe("sixteen");
    expect(layout.layout.slots).toHaveLength(16);
    wrapper.unmount();
  });

  it("persists only the selected grid size when the user picks a layout", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="grid-size-four"]').trigger("click");
    await settle();
    const payload = ipc.callsFor("layout_set").at(-1) as { layout: Layout };
    expect(payload.layout.grid).toBe("four");
    expect(payload.layout.slots).toHaveLength(4);
    // Manual grid selection disables automatic layout.
    const settings = ipc.callsFor("settings_set").at(-1) as { settings: { autoLayout: boolean } };
    expect(settings.settings.autoLayout).toBe(false);
    wrapper.unmount();
  });

  it("hydrates a persisted layout on start", async () => {
    const ipc = createFakeIpc({
      layout: layoutWith("nine", ["fixture-cam-a", null, "fixture-cam-b"]),
      settings: {
        locale: "zh_cn",
        theme: "dark",
        defaultMuted: true,
        rememberLayout: true,
        autoLayout: false,
        zoomPercent: 100,
        snapshotDir: null,
        recordingDir: null,
      },
    });
    const { wrapper, store } = await mountApp(ipc);
    expect(store.state.layout.grid).toBe("nine");
    expect(store.state.layout.slots[0]).toBe("fixture-cam-a");
    expect(store.state.layout.slots[2]).toBe("fixture-cam-b");
    expect(wrapper.find('[data-testid="tile-0"]').text()).toContain("Fixture camera A");
    wrapper.unmount();
  });

  it("adds and removes a camera from the grid by clicking the device row", async () => {
    const ipc = createFakeIpc({
      layout: layoutWith("four", []),
      settings: {
        locale: "zh_cn",
        theme: "dark",
        defaultMuted: true,
        rememberLayout: true,
        autoLayout: false,
        zoomPercent: 100,
        snapshotDir: null,
        recordingDir: null,
      },
    });
    const { wrapper, store } = await mountApp(ipc);
    await wrapper.find('[data-testid="device-row-fixture-cam-a"]').trigger("click");
    await settle();
    expect(store.state.layout.slots[0]).toBe("fixture-cam-a");
    expect(store.occupiedCount.value).toBe(1);
    await wrapper.find('[data-testid="device-row-fixture-cam-a"]').trigger("click");
    await settle();
    expect(store.state.layout.slots[0]).toBeNull();
    expect(store.occupiedCount.value).toBe(0);
    wrapper.unmount();
  });

  it("grows the grid when the current one is full, and reports a full 16-grid", async () => {
    const baseDevices = createFakeIpc().state.devices;
    const manyDevices = Array.from({ length: 17 }, (_, index) => ({
      ...baseDevices[index % baseDevices.length]!,
      id: `fixture-many-${index}`,
      name: `Fixture camera ${index}`,
    }));
    const ipc = createFakeIpc({
      devices: manyDevices,
      layout: layoutWith("four", manyDevices.slice(0, 4).map((device) => device.id)),
      settings: {
        locale: "zh_cn",
        theme: "dark",
        defaultMuted: true,
        rememberLayout: true,
        autoLayout: false,
        zoomPercent: 100,
        snapshotDir: null,
        recordingDir: null,
      },
    });
    const { wrapper, store } = await mountApp(ipc);
    await wrapper.find('[data-testid="device-row-fixture-many-4"]').trigger("click");
    await settle();
    expect(store.state.layout.grid).toBe("nine");
    expect(store.occupiedCount.value).toBe(5);

    // A full 16-grid cannot take the 17th camera: report it, do not silently drop it.
    const fullIpc = createFakeIpc({
      devices: manyDevices,
      layout: layoutWith("sixteen", manyDevices.slice(0, 16).map((device) => device.id)),
      settings: { ...ipc.state.settings, rememberLayout: true, autoLayout: false },
    });
    const mounted = await mountApp(fullIpc);
    await mounted.wrapper.find('[data-testid="device-row-fixture-many-16"]').trigger("click");
    await settle();
    expect(mounted.store.state.toasts.at(-1)?.message).toBe("布局已满，先移出一台设备");
    expect(mounted.store.occupiedCount.value).toBe(16);
    mounted.wrapper.unmount();
    wrapper.unmount();
  });

  it("does not persist layout changes when 'remember layout' is off", async () => {
    const ipc = createFakeIpc({
      settings: {
        locale: "zh_cn",
        theme: "dark",
        defaultMuted: true,
        rememberLayout: false,
        autoLayout: true,
        zoomPercent: 100,
        snapshotDir: null,
        recordingDir: null,
      },
    });
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="grid-size-nine"]').trigger("click");
    await settle();
    expect(ipc.callsFor("layout_set")).toHaveLength(0);
    wrapper.unmount();
  });

  it("renders the 16-grid fork note (not a parity claim) on the About page", async () => {
    const { wrapper } = await mountApp();
    await wrapper.find('[data-testid="nav-about"]').trigger("click");
    await settle();
    expect(wrapper.text()).toContain("16 宫格为 fork 新增且尚未批准");
    wrapper.unmount();
  });
});
