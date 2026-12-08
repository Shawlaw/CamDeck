/**
 * C16c: QR login failure detail in the panel.
 *
 * The owner's live scan failed with "本机登录组件未就绪" and there was no way to see why. The
 * failed poll now carries a redacted, names-only `detail` (`missing=… body_keys=[…]
 * location_query=[…] cookies=[…]`) which the panel shows under the failure text. These
 * tests drive the fake IPC client (no Rust process) and assert:
 *
 * - a `protocol` failure shows the "unrecognised response" text plus the detail line,
 * - the detail is rendered verbatim (it is already names-only) and never contains a token,
 * - a successful poll clears the detail,
 * - a session-lifecycle `timeout` shows "scan a new QR code" and no `not_configured` text.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import { createFakeIpc, mountApp, settle, type FakeIpcOptions } from "./helpers";
import { fixtureAbout } from "./fixtures";

afterEach(() => {
  document.body.innerHTML = "";
  vi.useRealTimers();
});

/** The live build (`dataSource: "live"`) with a signed-out account shows the login panel. */
function liveSignedOut(): FakeIpcOptions {
  return {
    about: { ...fixtureAbout, dataSource: "live" },
    account: {
      accountId: "fixture-account-01",
      displayName: "",
      region: "cn",
      sharedDeviceCount: 0,
      authState: "signed_out",
    },
  };
}

const PROTOCOL_DETAIL =
  "missing=passToken,ssecurity body_keys=[code,cUserId,location] location_query=[ssecurity] cookies=[serviceToken,cUserId]";

describe("QR login failure detail (C16c)", () => {
  it("shows the protocol failure text and the redacted names-only detail", async () => {
    const ipc = createFakeIpc({
      ...liveSignedOut(),
      qrPolls: [
        {
          state: "failed",
          failure: "protocol",
          detail: PROTOCOL_DETAIL,
          account: null,
        },
      ],
    });
    const { wrapper } = await mountApp(ipc);
    // The panel auto-starts a QR session when signed out on a live build.
    expect(wrapper.find('[data-testid="login-panel"]').exists()).toBe(true);
    await wrapper.find('[data-testid="login-retry"]').trigger("click");
    await settle();
    const status = wrapper.find('[data-testid="login-status"]').text();
    expect(status).toContain("无法识别的响应");
    expect(status).not.toContain("本机登录组件未就绪");
    const detail = wrapper.find('[data-testid="login-detail"]');
    expect(detail.exists()).toBe(true);
    expect(detail.text()).toContain(PROTOCOL_DETAIL);
    // Belt and braces: the rendered panel never contains an obvious token marker.
    expect(wrapper.html()).not.toMatch(/passToken=[^,\]]|ssecurity=[^,\]]|serviceToken=[^,\]]/);
    wrapper.unmount();
  });

  it("shows a session-lifecycle timeout as 'scan a new QR code', without a detail line", async () => {
    const ipc = createFakeIpc({
      ...liveSignedOut(),
      qrPolls: [{ state: "expired", failure: "timeout", detail: null, account: null }],
    });
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="login-retry"]').trigger("click");
    await settle();
    const status = wrapper.find('[data-testid="login-status"]').text();
    expect(status).toContain("登录会话已超时");
    expect(status).not.toContain("本机登录组件未就绪");
    expect(wrapper.find('[data-testid="login-detail"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("clears the failure detail after a successful confirmation", async () => {
    const ipc = createFakeIpc({
      ...liveSignedOut(),
      qrPolls: [
        { state: "failed", failure: "protocol", detail: PROTOCOL_DETAIL, account: null },
        { state: "confirmed", failure: null, detail: null, account: null },
      ],
    });
    const { wrapper } = await mountApp(ipc);
    // The panel auto-starts a session on a signed-out live build; scripted answer 1 fails.
    await settle();
    expect(wrapper.find('[data-testid="login-detail"]').exists()).toBe(true);
    // A retry confirms: the whole login panel (and with it the failure + detail) goes away.
    await wrapper.find('[data-testid="login-retry"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="login-panel"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="login-detail"]').exists()).toBe(false);
    wrapper.unmount();
  });
});
