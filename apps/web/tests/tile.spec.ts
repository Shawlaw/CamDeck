import { afterEach, describe, expect, it } from "vitest";

import { createFakeIpc, mountApp, settle } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
});

describe("camera tiles", () => {
  it("renders honest placeholder states: ready, unsupported H.265, offline and error", async () => {
    const { wrapper } = await mountApp();
    expect(wrapper.find('[data-testid="tile-phase-0"]').text()).toBe("播放器接口就绪");
    expect(wrapper.find('[data-testid="tile-0"]').text()).toContain("C08 接入");
    expect(wrapper.find('[data-testid="tile-phase-2"]').text()).toBe("视频暂不可用");
    expect(wrapper.find('[data-testid="tile-2"]').text()).toContain("设备离线");
    expect(wrapper.find('[data-testid="tile-phase-4"]').text()).toBe("H.265 条件支持");
    // Unsupported codec is terminal: no retry storm.
    expect(wrapper.find('[data-testid="tile-retry-4"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("defaults every tile to muted and toggles mute per tile", async () => {
    const { wrapper } = await mountApp();
    expect(wrapper.find('[data-testid="tile-mute-0"]').attributes("aria-pressed")).toBe("false");
    await wrapper.find('[data-testid="tile-mute-0"]').trigger("click");
    expect(wrapper.find('[data-testid="tile-mute-0"]').attributes("aria-pressed")).toBe("true");
    expect(wrapper.find('[data-testid="tile-mute-1"]').attributes("aria-pressed")).toBe("false");
    wrapper.unmount();
  });

  it("retries an offline tile through device reconnect and recovers", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="tile-retry-2"]').trigger("click");
    await settle(15);
    expect(ipc.callsFor("device_reconnect").at(-1)).toEqual({ deviceId: "fixture-cam-c" });
    expect(wrapper.find('[data-testid="tile-phase-2"]').text()).toBe("播放器接口就绪");
    expect(wrapper.text()).toContain("设备已恢复连接");
    wrapper.unmount();
  });

  it("stops and resumes a tile", async () => {
    const { wrapper } = await mountApp();
    await wrapper.find('[data-testid="tile-stop-0"]').trigger("click");
    expect(wrapper.find('[data-testid="tile-phase-0"]').text()).toBe("已停止");
    await wrapper.find('[data-testid="tile-play-0"]').trigger("click");
    await settle(15);
    expect(wrapper.find('[data-testid="tile-phase-0"]').text()).toBe("播放器接口就绪");
    wrapper.unmount();
  });

  it("renders capability controls only when the capability is present", async () => {
    const { wrapper } = await mountApp();
    // Fixture A has PTZ, SD playback, snapshot and recording.
    for (const key of ["ptz", "sd", "snapshot", "recording"]) {
      expect(wrapper.find(`[data-testid="tile-${key}-0"]`).exists()).toBe(true);
    }
    // Dual lens only on B.
    expect(wrapper.find('[data-testid="tile-dual-1"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="tile-ptz-1"]').exists()).toBe(false);
    // Shared doorbell has no PTZ/dual controls.
    expect(wrapper.find('[data-testid="tile-ptz-5"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="tile-snapshot-5"]').exists()).toBe(true);

    await wrapper.find('[data-testid="tile-ptz-0"]').trigger("click");
    expect(wrapper.text()).toContain("云台控制 将在 C08 接入");
    wrapper.unmount();
  });

  it("focuses a single tile fullscreen without unmounting the grid, and closes it with Escape", async () => {
    const { wrapper } = await mountApp();
    const videosBefore = wrapper.findAll("video").length;
    await wrapper.find('[data-testid="tile-fullscreen-0"]').trigger("click");
    expect(wrapper.find('[data-testid="tile-fullscreen-overlay"]').exists()).toBe(true);
    // C08b-R05: fullscreen is a CSS focus of the mounted grid; the tile player session (and
    // its <video> element) must not be re-created by the transition.
    expect(wrapper.find('[data-testid="camera-grid"]').exists()).toBe(true);
    expect(wrapper.findAll("video").length).toBe(videosBefore);
    expect(wrapper.find('[data-testid="tile-0"]').classes()).toContain("tile--focused");
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await settle();
    // The keyboard listener is on window, not document.
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await settle();
    expect(wrapper.find('[data-testid="tile-fullscreen-overlay"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="camera-grid"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="tile-0"]').classes()).not.toContain("tile--focused");
    expect(wrapper.findAll("video").length).toBe(videosBefore);
    wrapper.unmount();
  });

  it("removes a camera from the grid from the tile footer", async () => {
    const { wrapper, store } = await mountApp();
    await wrapper.find('[data-testid="tile-remove-0"]').trigger("click");
    await settle();
    expect(store.state.layout.slots[0]).toBeNull();
    const tile = wrapper.find('[data-testid="tile-0"]');
    expect(tile.classes()).toContain("tile--empty");
    expect(tile.text()).toContain("空位");
    wrapper.unmount();
  });
});
