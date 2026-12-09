import { afterEach, describe, expect, it } from "vitest";

import { IpcFailure } from "../src/ipc/client";
import { fixtureAccount, fixtureAbout } from "./fixtures";
import { createFakeIpc, mountApp, settle } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
});

describe("device rail", () => {
  it("shows a loading skeleton before the device list arrives", async () => {
    const { wrapper } = await mountApp(createFakeIpc(), { bootstrap: false });
    expect(wrapper.find('[data-testid="device-list-loading"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="device-row-fixture-cam-a"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("renders online/offline/error states, shared badges and capability icons", async () => {
    const { wrapper } = await mountApp();
    expect(wrapper.find('[data-testid="device-row-fixture-cam-a"]').exists()).toBe(true);
    expect(wrapper.find(".device--offline").text()).toContain("离线");
    expect(wrapper.find(".device--error").text()).toContain("失败");
    // Shared device badge (DEV-02 is deferred upstream; the UI must explain it).
    expect(wrapper.find('[data-testid="device-row-fixture-cam-f"]').text()).toContain("共享");
    // Capability icons are derived from capabilities, not from the model string.
    const cardOf = (id: string) => {
      const row = wrapper.find(`[data-testid="device-row-${id}"]`);
      return wrapper.findAll(".device").find((card) => card.element.contains(row.element))!;
    };
    const rowA = cardOf("fixture-cam-a");
    expect(rowA.find('[aria-label="云台"]').exists()).toBe(true);
    expect(rowA.find('[aria-label="音频"]').exists()).toBe(true);
    const doorbell = cardOf("fixture-cam-f");
    expect(doorbell.find('[aria-label="云台"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("refreshes through IPC and updates the list", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    ipc.state.devices = ipc.state.devices.filter((device) => device.id !== "fixture-cam-b");
    await wrapper.find('[data-testid="refresh-devices"]').trigger("click");
    await settle();
    expect(ipc.callsFor("device_list").at(-1)).toEqual({ refresh: true });
    expect(wrapper.find('[data-testid="device-row-fixture-cam-b"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("shows the error state and recovers on retry", async () => {
    const ipc = createFakeIpc();
    ipc.failNext("device_list", IpcFailure.fromUnknown({ code: "unavailable", detail: { component: "device_service", reason: "unreachable" } }));
    const { wrapper } = await mountApp(ipc);
    expect(wrapper.find('[data-testid="device-list-error"]').exists()).toBe(true);
    await wrapper.find('[data-testid="device-list-retry"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="device-list-error"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="device-row-fixture-cam-a"]').exists()).toBe(true);
    wrapper.unmount();
  });

  it("renders an honest empty state for an account without devices", async () => {
    const { wrapper } = await mountApp(createFakeIpc({ devices: [] }));
    expect(wrapper.find('[data-testid="device-list-empty"]').exists()).toBe(true);
    expect(wrapper.text()).toContain("没有设备");
    wrapper.unmount();
  });

  it("switches account from the account menu and reloads devices", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="account-menu-button"]').trigger("click");
    expect(wrapper.find('[data-testid="account-menu"]').exists()).toBe(true);
    await wrapper.find('[data-testid="account-switch-demo-account-02"]').trigger("click");
    await settle();
    expect(ipc.callsFor("account_switch").at(-1)).toEqual({ accountId: "demo-account-02" });
    expect(wrapper.find('[data-testid="device-row-fixture-cam-a"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("logs out through IPC and clears the grid", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="account-menu-button"]').trigger("click");
    await wrapper.find('[data-testid="account-logout"]').trigger("click");
    await settle();
    expect(ipc.callsFor("account_logout")).toHaveLength(1);
    expect(wrapper.find('[data-testid="device-list-empty"]').exists()).toBe(true);
    wrapper.unmount();
  });

  it("reconnects an offline device from the rail", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="device-reconnect-fixture-cam-c"]').trigger("click");
    await settle();
    expect(ipc.callsFor("device_reconnect").at(-1)).toEqual({ deviceId: "fixture-cam-c" });
    expect(wrapper.find(".device--offline").exists()).toBe(false);
    wrapper.unmount();
  });

  /**
   * C16f defect 4: the owner's real account has no display name (the QR login returns only a
   * user id), so the old chip rendered an empty name as "未登录" next to 21 loaded devices.
   * The signed-in state must come from `authState`, and the count must be the filtered camera
   * count the rail actually shows.
   */
  it("shows the signed-in state and camera count for a real account without a display name", async () => {
    const ipc = createFakeIpc({
      about: { ...fixtureAbout, dataSource: "live" },
      account: { ...fixtureAccount, displayName: "", sharedDeviceCount: 0, authState: "valid" },
    });
    const { wrapper } = await mountApp(ipc);
    expect(wrapper.find('[data-testid="account-name"]').text()).toBe("已登录");
    const meta = wrapper.find('[data-testid="account-meta"]').text();
    expect(meta).toContain("中国大陆");
    expect(meta).toContain("6 路画面");
    expect(meta).not.toContain("未登录");
    expect(meta).not.toContain("0 台共享设备");
    // The footer must describe the live account path, not the demo build's synthetic data.
    const privacy = wrapper.find('[data-testid="privacy-note"]').text();
    expect(privacy).toContain("只用于小米账户服务");
    expect(privacy).not.toContain("演示构建使用合成数据");
    expect(privacy).not.toContain("不读取");
    // C16F-R01: the account menu must not repeat the false "never reads the token" claim.
    await wrapper.find('[data-testid="account-menu-button"]').trigger("click");
    const note = wrapper.find(".account-menu__note").text();
    expect(note).toContain("启动时");
    expect(note).not.toContain("不读取");
    wrapper.unmount();
  });

  it("keeps the synthetic-data disclosure for the mock build only", async () => {
    const { wrapper } = await mountApp();
    expect(wrapper.find('[data-testid="privacy-note"]').text()).toContain("演示构建使用合成数据");
    wrapper.unmount();
  });
});
