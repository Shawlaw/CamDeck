import { mount } from "@vue/test-utils";
import { afterEach, describe, expect, it, vi } from "vitest";

import App from "../src/App.vue";
import { IpcFailure } from "../src/ipc/client";
import { createAppStore } from "../src/stores/app";
import { STORE_KEY } from "../src/stores/context";
import { createFakeIpc, mountApp, press, settle } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
  vi.useRealTimers();
});

describe("failure and recovery", () => {
  it("shows an engine error banner, retries, and clears it when the engine is ready", async () => {
    const ipc = createFakeIpc({ engine: { state: "error", reason: "unreachable", port: null } });
    const { wrapper } = await mountApp(ipc);
    expect(wrapper.find('[data-testid="banner-engine"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="engine-pill-error"]').exists()).toBe(true);

    ipc.state.engine = { state: "ready", reason: null, port: 39201 };
    await wrapper.find('[data-testid="banner-action-retry_engine"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="banner-engine"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="engine-pill-ready"]').exists()).toBe(true);
    wrapper.unmount();
  });

  it("explains a not-integrated engine and allows dismissing the notice", async () => {
    const ipc = createFakeIpc({
      engine: { state: "unavailable", reason: "supervisor_not_integrated", port: null },
    });
    const { wrapper } = await mountApp(ipc);
    const banner = wrapper.find('[data-testid="banner-engine"]');
    expect(banner.exists()).toBe(true);
    expect(banner.text()).toContain("尚未接入此构建");
    await wrapper.find('[data-testid="banner-dismiss"]').trigger("click");
    expect(wrapper.find('[data-testid="banner-engine"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("prompts for re-login when the account session expired and recovers", async () => {
    const ipc = createFakeIpc({
      account: {
        accountId: "fixture-account-01",
        displayName: "Fixture account",
        region: "cn",
        sharedDeviceCount: 0,
        authState: "expired",
      },
    });
    const { wrapper } = await mountApp(ipc);
    expect(wrapper.find('[data-testid="banner-auth"]').exists()).toBe(true);
    await wrapper.find('[data-testid="banner-action-relogin"]').trigger("click");
    await settle();
    // C16: re-login starts a QR session (the only real login path), not an account switch.
    expect(ipc.callsFor("account_qr_start").length).toBeGreaterThan(0);
    expect(wrapper.find('[data-testid="banner-auth"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("shows a retryable device-list error and recovers, without duplicating it in a banner", async () => {
    // C16d R1: a *first-load* failure has nothing to protect, so the full-page state panel
    // owns the explanation and its retry — the same failure is not also shown as a banner.
    // The banner form is reserved for a failed *refresh* over a live grid (covered in
    // `home-state.spec.ts`).
    const ipc = createFakeIpc();
    ipc.failNext(
      "device_list",
      IpcFailure.fromUnknown({
        code: "unavailable",
        detail: { component: "device_service", reason: "unreachable" },
      }),
    );
    const { wrapper } = await mountApp(ipc);
    expect(wrapper.find('[data-testid="home-error"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="banner-devices"]').exists()).toBe(false);

    // Retrying from the panel recovers to the grid.
    await wrapper.find('[data-testid="home-retry"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="home-error"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="camera-grid"]').exists()).toBe(true);
    wrapper.unmount();
  });

  it("dismisses a toast explicitly", async () => {
    const { wrapper, store } = await mountApp();
    store.deferredFeature("feature.ptz");
    await settle();
    const toast = wrapper.find('[data-testid^="toast-"]');
    expect(toast.exists()).toBe(true);
    const id = Number(toast.attributes("data-testid")?.replace("toast-", ""));
    await wrapper.find(`[data-testid="toast-dismiss-${id}"]`).trigger("click");
    expect(store.state.toasts).toHaveLength(0);
    wrapper.unmount();
  });

  it("auto-dismisses a toast after the configured timeout", async () => {
    vi.useFakeTimers();
    const ipc = createFakeIpc();
    const store = createAppStore({
      ipc: ipc.client,
      tileDelayMs: 0,
      enginePollMs: 0,
      toastMs: 100,
    });
    const wrapper = mount(App, { global: { provide: { [STORE_KEY as symbol]: store } } });
    await store.bootstrap();
    store.deferredFeature("feature.ptz");
    expect(store.state.toasts).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(120);
    expect(store.state.toasts).toHaveLength(0);
    wrapper.unmount();
  });

  it("Esc closes the shortcut dialog before leaving the current view", async () => {
    const { wrapper, store } = await mountApp();
    store.toggleShortcuts();
    store.setView("settings");
    await settle();
    await press({ key: "Escape" });
    expect(store.state.shortcutsVisible).toBe(false);
    expect(store.state.view).toBe("settings");
    await press({ key: "Escape" });
    expect(store.state.view).toBe("live");
    wrapper.unmount();
  });
});
