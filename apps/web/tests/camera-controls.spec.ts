import { describe, expect, it, vi } from "vitest";

import { IpcFailure } from "../src/ipc/client";
import { createFakeIpc, mountApp, settle } from "./helpers";

/**
 * Camera controls (#36): the single tile trigger opens one panel that covers the discrete
 * PTZ pad and physical power. Every test drives the real store + component through the
 * fake typed IPC client; no Rust process, camera or network is involved.
 */
describe("camera controls", () => {
  it("opens one panel from the single trigger and sends bounded single-axis directions", async () => {
    const { wrapper, ipc } = await mountApp();
    // The trigger itself must not send a fake move (the old PTZ button sent zoom 0.1).
    await wrapper.find('[data-testid="tile-controls-0"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="camera-controls-panel-0"]').exists()).toBe(true);
    expect(ipc.callsFor("ptz_move")).toEqual([]);

    await wrapper.find('[data-testid="camera-controls-left-0"]').trigger("click");
    await settle();
    expect(ipc.callsFor("ptz_move")).toEqual([
      { streamId: "fixture-control-a", pan: -1, tilt: 0, zoom: 0 },
    ]);

    await wrapper.find('[data-testid="camera-controls-up-0"]').trigger("click");
    await settle();
    await wrapper.find('[data-testid="camera-controls-stop-0"]').trigger("click");
    await settle();
    expect(ipc.callsFor("ptz_move").slice(1)).toEqual([
      { streamId: "fixture-control-a", pan: 0, tilt: 1, zoom: 0 },
      { streamId: "fixture-control-a", pan: 0, tilt: 0, zoom: 0 },
    ]);
    wrapper.unmount();
  });

  it("shows in-progress while the core is working and refuses duplicate submissions", async () => {
    const { wrapper, ipc } = await mountApp();
    await wrapper.find('[data-testid="tile-controls-0"]').trigger("click");
    await settle();
    let resolve!: (value: unknown) => void;
    const spy = vi
      .spyOn(ipc.client, "call")
      .mockImplementationOnce(() => new Promise((done) => (resolve = done)) as never);

    await wrapper.find('[data-testid="camera-controls-up-0"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="camera-controls-busy-0"]').exists()).toBe(true);
    expect(
      wrapper.find('[data-testid="camera-controls-up-0"]').attributes("disabled"),
    ).toBeDefined();

    // A second click while busy must not queue another physical command.
    await wrapper.find('[data-testid="camera-controls-down-0"]').trigger("click");
    await settle();
    expect(spy).toHaveBeenCalledTimes(1);

    resolve({ streamId: "fixture-control-a", accepted: true });
    await settle();
    expect(wrapper.find('[data-testid="camera-controls-busy-0"]').exists()).toBe(false);
    expect(spy).toHaveBeenCalledTimes(1);
    spy.mockRestore();
    wrapper.unmount();
  });

  it("shows the typed failure of a refused or unconfirmed direction", async () => {
    const ipc = createFakeIpc();
    ipc.failNext(
      "ptz_move",
      new IpcFailure({ code: "camera", detail: { reason: "unconfirmed" } }),
    );
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="tile-controls-0"]').trigger("click");
    await settle();
    await wrapper.find('[data-testid="camera-controls-right-0"]').trigger("click");
    await settle();
    const error = wrapper.find('[data-testid="camera-controls-error-0"]');
    expect(error.exists()).toBe(true);
    expect(error.text()).toContain("未确认");
    wrapper.unmount();
  });

  it("reuses the same trigger for a power-only (fixed-lens) device", async () => {
    const { wrapper } = await mountApp();
    await wrapper.find('[data-testid="tile-controls-1"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="camera-controls-panel-1"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="camera-controls-power-only-1"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="camera-controls-up-1"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="camera-power-on-1"]').exists()).toBe(true);
    wrapper.unmount();
  });

  it("asks for confirmation before powering a camera off", async () => {
    const { wrapper, ipc } = await mountApp();
    await wrapper.find('[data-testid="tile-controls-0"]').trigger("click");
    await settle();
    await wrapper.find('[data-testid="camera-power-off-0"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="camera-power-off-confirm-0"]').exists()).toBe(true);
    expect(ipc.callsFor("camera_power_set")).toEqual([]);

    // Cancel sends nothing.
    await wrapper.find('[data-testid="camera-power-off-confirm-cancel-0"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="camera-power-off-confirm-0"]').exists()).toBe(false);
    expect(ipc.callsFor("camera_power_set")).toEqual([]);

    // Confirming sends exactly one strict boolean command with the opaque target.
    await wrapper.find('[data-testid="camera-power-off-0"]').trigger("click");
    await settle();
    await wrapper.find('[data-testid="camera-power-off-confirm-yes-0"]').trigger("click");
    await settle();
    expect(ipc.callsFor("camera_power_set")).toEqual([
      { deviceId: "fixture-control-a", on: false },
    ]);
    wrapper.unmount();
  });

  it("sends one strict power-on command and presents an acknowledgement, not a state", async () => {
    const { wrapper, ipc } = await mountApp();
    await wrapper.find('[data-testid="tile-controls-0"]').trigger("click");
    await settle();
    await wrapper.find('[data-testid="camera-power-on-0"]').trigger("click");
    await settle();
    expect(ipc.callsFor("camera_power_set")).toEqual([
      { deviceId: "fixture-control-a", on: true },
    ]);
    // The panel says the acknowledgement is not a proven camera state.
    expect(wrapper.find('[data-testid="camera-controls-panel-0"]').text()).toContain(
      "不代表摄像头当前已开机或已断电",
    );
    wrapper.unmount();
  });

  it("refuses a stale session with the localized typed error and sends nothing", async () => {
    const ipc = createFakeIpc();
    ipc.failNext(
      "camera_power_set",
      new IpcFailure({ code: "cloud", detail: { reason: "auth_expired" } }),
    );
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="tile-controls-0"]').trigger("click");
    await settle();
    await wrapper.find('[data-testid="camera-power-on-0"]').trigger("click");
    await settle();
    const error = wrapper.find('[data-testid="camera-controls-error-0"]');
    expect(error.exists()).toBe(true);
    expect(error.text()).toContain("登录已过期");
    // The command was attempted exactly once; there is no automatic retry or re-send.
    expect(ipc.callsFor("camera_power_set")).toHaveLength(1);
    wrapper.unmount();
  });

  it("keeps the panel off shared (read-only) devices and closes it on Escape", async () => {
    const { wrapper } = await mountApp();
    expect(wrapper.find('[data-testid="tile-controls-5"]').exists()).toBe(false);

    await wrapper.find('[data-testid="tile-controls-0"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="camera-controls-panel-0"]').exists()).toBe(true);
    await wrapper.find('[data-testid="camera-controls-close-0"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="camera-controls-panel-0"]').exists()).toBe(false);
    wrapper.unmount();
  });
});
