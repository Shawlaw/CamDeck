import { afterEach, describe, expect, it } from "vitest";

import type { Settings } from "../src/ipc/types";
import { fixtureAbout } from "./fixtures";
import { createFakeIpc, mountApp, settle } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
});

type SettingsCall = { settings: Settings };

async function openSettings(): Promise<Awaited<ReturnType<typeof mountApp>>> {
  const mounted = await mountApp(createFakeIpc());
  await mounted.wrapper.find('[data-testid="nav-settings"]').trigger("click");
  await settle();
  return mounted;
}

describe("settings", () => {
  it("persists mute/auto-layout/remember-layout toggles through typed IPC", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="nav-settings"]').trigger("click");
    await settle();

    await wrapper.find('[data-testid="toggle-default-muted"]').trigger("click");
    await settle();
    let last = ipc.callsFor("settings_set").at(-1) as SettingsCall;
    expect(last.settings.defaultMuted).toBe(false);
    expect(wrapper.find('[data-testid="toggle-default-muted"]').attributes("aria-checked")).toBe("false");

    await wrapper.find('[data-testid="toggle-auto-layout"]').trigger("click");
    await settle();
    last = ipc.callsFor("settings_set").at(-1) as SettingsCall;
    expect(last.settings.autoLayout).toBe(false);

    await wrapper.find('[data-testid="toggle-remember-layout"]').trigger("click");
    await settle();
    last = ipc.callsFor("settings_set").at(-1) as SettingsCall;
    expect(last.settings.rememberLayout).toBe(false);
    wrapper.unmount();
  });

  it("switches the UI language and renders English strings", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="nav-settings"]').trigger("click");
    await wrapper.find('[data-testid="locale-en_us"]').trigger("click");
    await settle();
    expect((ipc.callsFor("settings_set").at(-1) as { settings: { locale: string } }).settings.locale).toBe("en_us");
    expect(wrapper.find('[data-testid="nav-settings"]').text()).toBe("Settings");
    expect(wrapper.find('[data-testid="settings-view"]').text()).toContain("All settings stay on this machine");
    await wrapper.find('[data-testid="locale-zh_cn"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="nav-settings"]').text()).toBe("设置");
    wrapper.unmount();
  });

  it("switches the theme and applies it to the shell", async () => {
    const { wrapper } = await openSettings();
    await wrapper.find('[data-testid="theme-light"]').trigger("click");
    await settle();
    expect(wrapper.find(".app").attributes("data-theme")).toBe("light");
    expect(wrapper.find('[data-testid="theme-light"]').attributes("aria-pressed")).toBe("true");
    wrapper.unmount();
  });

  it("picks storage directories through IPC only and shows the picked path", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="nav-settings"]').trigger("click");
    await wrapper.find('[data-testid="pick-snapshot"]').trigger("click");
    await settle();
    expect(ipc.callsFor("snapshot_dir_pick").at(-1)).toEqual({ kind: "snapshot" });
    expect(wrapper.find('[data-testid="snapshot-dir"]').text()).toBe("C:\\Fixture\\snapshots");

    await wrapper.find('[data-testid="pick-recording"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="recording-dir"]').text()).toBe("C:\\Fixture\\recordings");
    wrapper.unmount();
  });

  it("adjusts and resets zoom, reflected in the status bar", async () => {
    const { wrapper, store } = await openSettings();
    await wrapper.find('[data-testid="settings-zoom-in"]').trigger("click");
    await settle();
    expect(store.state.settings.zoomPercent).toBe(110);
    expect(wrapper.find('[data-testid="status-zoom"]').text()).toContain("110%");
    await wrapper.find('[data-testid="settings-zoom-out"]').trigger("click");
    await settle();
    expect(store.state.settings.zoomPercent).toBe(100);

    store.setLocale("en_us");
    await settle();
    await wrapper.find('[data-testid="settings-reset"]').trigger("click");
    await settle();
    expect(store.state.settings.locale).toBe("zh_cn");
    expect(store.state.settings.theme).toBe("dark");
    expect(store.state.settings.zoomPercent).toBe(100);
    wrapper.unmount();
  });

  it("states the privacy and local-storage posture", async () => {
    const { wrapper } = await openSettings();
    const text = wrapper.find('[data-testid="settings-view"]').text();
    expect(text).toContain("不加载远程页面");
    expect(text).toContain("目录只能通过系统选择器指定");
    expect(text).toContain("系统应用配置目录");
    // C16f: the default (mock) build discloses synthetic data; the live build must not.
    expect(text).toContain("演示构建使用合成数据");
    wrapper.unmount();
  });

  it("describes the live account path instead of synthetic data in a live build", async () => {
    const ipc = createFakeIpc({ about: { ...fixtureAbout, dataSource: "live" } });
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="nav-settings"]').trigger("click");
    await settle();
    const text = wrapper.find('[data-testid="settings-view"]').text();
    expect(text).toContain("只用于小米账户服务");
    expect(text).not.toContain("演示构建使用合成数据");
    wrapper.unmount();
  });
});
