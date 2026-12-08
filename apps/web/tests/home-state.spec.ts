/**
 * C16d: the Live view must never look broken after a real login.
 *
 * The owner's live run signed in successfully, got an empty (and once a refused) device
 * list, and — with the stylesheet also missing — saw a page that looked like a rendering
 * failure: an empty grid of placeholders plus raw controls. These tests pin the two product
 * states that replace it:
 *
 *  * signed in, zero cameras → a styled "no cameras found" panel with refresh + sign-out;
 *  * device list refused   → a styled error panel that shows the cloud business code and
 *                            offers retry + sign-out.
 *
 * They also pin the two things that made the original bug confusing: a refusal must not be
 * shown as "no cameras", and a successful empty list must not be shown as an error.
 */
import { afterEach, describe, expect, it } from "vitest";

import { IpcFailure } from "../src/ipc/client";
import { createFakeIpc, mountApp, settle } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
});

/** A device-list refusal carrying a Xiaomi business code, as the backend now sends it. */
function cloudRefusal(cloudCode: number, message: string): IpcFailure {
  return IpcFailure.fromUnknown({
    code: "cloud",
    detail: { reason: "rejected", cloudClass: "rejected", cloudCode, message },
  });
}

/** A rejected stored token (the live finding): coarse `rejected`, no business code. */
function rejectedToken(): IpcFailure {
  return IpcFailure.fromUnknown({
    code: "cloud",
    detail: { reason: "rejected", cloudClass: "invalid_credentials" },
  });
}

describe("home screen empty state (signed in, no cameras)", () => {
  it("renders a styled explanation, not an empty grid of placeholders", async () => {
    const { wrapper } = await mountApp(createFakeIpc({ devices: [] }));

    const empty = wrapper.find('[data-testid="home-empty"]');
    expect(empty.exists()).toBe(true);
    expect(empty.text()).toContain("没有找到摄像头");
    // The grid is what looked broken; it must not be rendered for this state.
    expect(wrapper.find('[data-testid="camera-grid"]').exists()).toBe(false);
    // Both escape hatches are present and real buttons.
    expect(wrapper.find('[data-testid="home-retry"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="home-signout"]').exists()).toBe(true);
    // A successful empty list is not an error.
    expect(wrapper.find('[data-testid="home-error"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("refreshes the device list from the empty state and shows the grid once cameras exist", async () => {
    const ipc = createFakeIpc({ devices: [] });
    const { wrapper } = await mountApp(ipc);
    expect(wrapper.find('[data-testid="home-empty"]').exists()).toBe(true);

    // The account now reports one camera; retry must pick it up and render the grid.
    ipc.state.devices = [ipc.state.devices[0] ?? { ...fixtureCamera() }];
    await wrapper.find('[data-testid="home-retry"]').trigger("click");
    await settle();

    expect(ipc.callsFor("device_list").length).toBeGreaterThan(1);
    expect(wrapper.find('[data-testid="home-empty"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="camera-grid"]').exists()).toBe(true);
    wrapper.unmount();
  });

  it("signs out from the empty state so the user can pair cameras to the account", async () => {
    const ipc = createFakeIpc({ devices: [] });
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="home-signout"]').trigger("click");
    await settle();
    expect(ipc.callsFor("account_logout")).toHaveLength(1);
    wrapper.unmount();
  });
});

describe("home screen error state (device list refused)", () => {
  it("shows the cloud business code and a bounded message instead of a generic failure", async () => {
    const ipc = createFakeIpc();
    ipc.failNext("device_list", cloudRefusal(70016, "rejected by risk control"));
    const { wrapper } = await mountApp(ipc);

    const error = wrapper.find('[data-testid="home-error"]');
    expect(error.exists()).toBe(true);
    expect(error.text()).toContain("无法读取设备列表");
    // The evidence the owner needs: the actual Xiaomi code, not just "rejected".
    expect(wrapper.find('[data-testid="home-cloud-code"]').text()).toBe("70016");
    // …and exactly once: interpolating the code into a label *and* rendering it as a value
    // printed "云端返回代码：70016 70016" in the first cut.
    expect(error.text().match(/70016/g) ?? []).toHaveLength(1);
    expect(error.text()).toContain("rejected by risk control");
    // Actions are present; the grid is not rendered behind the error.
    expect(wrapper.find('[data-testid="home-retry"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="home-signout"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="camera-grid"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("a refusal is never rendered as the empty state", async () => {
    const ipc = createFakeIpc();
    ipc.failNext("device_list", cloudRefusal(70022, "token rejected"));
    const { wrapper } = await mountApp(ipc);
    expect(wrapper.find('[data-testid="home-empty"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="home-error"]').exists()).toBe(true);
    wrapper.unmount();
  });

  it("retries the refused list and recovers to the grid", async () => {
    const ipc = createFakeIpc();
    ipc.failNext("device_list", cloudRefusal(70016, "denied"));
    const { wrapper } = await mountApp(ipc);
    expect(wrapper.find('[data-testid="home-error"]').exists()).toBe(true);

    await wrapper.find('[data-testid="home-retry"]').trigger("click");
    await settle();

    expect(wrapper.find('[data-testid="home-error"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="camera-grid"]').exists()).toBe(true);
    wrapper.unmount();
  });

  it("explains a non-business failure without inventing a code", async () => {
    const ipc = createFakeIpc();
    // A timeout has no business code: the UI must say so rather than show a fake number.
    ipc.failNext(
      "device_list",
      IpcFailure.fromUnknown({ code: "cloud", detail: { reason: "timeout", cloudClass: "timeout" } }),
    );
    const { wrapper } = await mountApp(ipc);
    const error = wrapper.find('[data-testid="home-error"]');
    expect(error.exists()).toBe(true);
    expect(wrapper.find('[data-testid="home-cloud-code"]').exists()).toBe(false);
    expect(error.text()).toContain("没有返回业务代码");
    wrapper.unmount();
  });

  it("a rejected stored token leads with sign-in-again, not a pointless retry", async () => {
    // The release probe on the owner's machine found exactly this: authState=valid but the
    // device list failed with class=invalid_credentials. Retrying the same dead token cannot
    // help, so the panel must guide the user to a fresh sign-in.
    const ipc = createFakeIpc();
    ipc.failNext("device_list", rejectedToken());
    const { wrapper } = await mountApp(ipc);

    const error = wrapper.find('[data-testid="home-error"]');
    expect(error.exists()).toBe(true);
    expect(error.text()).toContain("存储的登录令牌已失效");
    // Sign-out becomes the primary action and is labelled as a re-login.
    const signOut = wrapper.find('[data-testid="home-signout"]');
    expect(signOut.text()).toContain("重新登录");
    expect(signOut.classes()).toContain("btn--primary");
    // Retry is still available, but demoted.
    const retry = wrapper.find('[data-testid="home-retry"]');
    expect(retry.exists()).toBe(true);
    expect(retry.classes()).toContain("btn--outline");
    wrapper.unmount();
  });

  it("a permission refusal points at the region instead of a re-login", async () => {
    const ipc = createFakeIpc();
    ipc.failNext(
      "device_list",
      IpcFailure.fromUnknown({
        code: "cloud",
        detail: { reason: "rejected", cloudClass: "permission_denied" },
      }),
    );
    const { wrapper } = await mountApp(ipc);
    const error = wrapper.find('[data-testid="home-error"]');
    expect(error.text()).toContain("区域不匹配");
    // Region is not a token problem: sign-out is a secondary action here.
    expect(wrapper.find('[data-testid="home-signout"]').classes()).toContain("btn--outline");
    wrapper.unmount();
  });

  it("a business refusal asks for the code to be reported", async () => {
    const ipc = createFakeIpc();
    ipc.failNext("device_list", cloudRefusal(70016, "rejected by risk control"));
    const { wrapper } = await mountApp(ipc);
    const error = wrapper.find('[data-testid="home-error"]');
    expect(error.text()).toContain("反馈给开发者");
    expect(wrapper.find('[data-testid="home-retry"]').classes()).toContain("btn--primary");
    wrapper.unmount();
  });

  it("distinct refusals stay distinguishable in the rendered state", async () => {
    for (const code of [70016, 70022, 87001]) {
      document.body.innerHTML = "";
      const ipc = createFakeIpc();
      ipc.failNext("device_list", cloudRefusal(code, "denied"));
      const { wrapper } = await mountApp(ipc);
      expect(wrapper.find('[data-testid="home-cloud-code"]').text()).toBe(String(code));
      wrapper.unmount();
    }
  });

  it("signs out from the error state", async () => {
    const ipc = createFakeIpc();
    ipc.failNext("device_list", cloudRefusal(70016, "denied"));
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="home-signout"]').trigger("click");
    await settle();
    expect(ipc.callsFor("account_logout")).toHaveLength(1);
    wrapper.unmount();
  });
});

describe("live view state selection", () => {
  it("shows the grid when the account has cameras", async () => {
    const { wrapper } = await mountApp(createFakeIpc());
    expect(wrapper.find('[data-testid="camera-grid"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="home-empty"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="home-error"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("keeps the live grid across a view switch and back", async () => {
    const { wrapper, store } = await mountApp(createFakeIpc());
    store.setView("settings");
    await settle();
    expect(wrapper.find('[data-testid="camera-grid"]').exists()).toBe(false);
    store.setView("live");
    await settle();
    expect(wrapper.find('[data-testid="camera-grid"]').exists()).toBe(true);
    wrapper.unmount();
  });
});

/** Minimal camera for tests that only need "at least one device". */
function fixtureCamera() {
  return {
    id: "fixture-cam-a",
    name: "Fixture camera A",
    model: "fixture.camera.h264",
    state: "online" as const,
    capabilities: {
      ptz: false,
      dualLens: false,
      sdPlayback: false,
      audio: false,
      talk: false,
      h265: false,
      snapshot: false,
      recording: false,
    },
    lensCount: 1,
    shared: false,
  };
}
