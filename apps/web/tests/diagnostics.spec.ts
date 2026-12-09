/**
 * C17: the user-facing diagnosis path.
 *
 * The owner asked whether a frozen stream can be recognised and handed over. The tile shows
 * the stall; this test proves the *evidence* path: Settings → "Playback diagnostics" reads the
 * redacted lines the shell persisted (`player_diagnostics`) and copies them, with no token,
 * URL, device id or account id in the payload.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createFakeIpc, mountApp, settle } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
});

beforeEach(() => {
  // jsdom has no clipboard; a test must never touch the real one.
  const writeText = vi.fn(async (_text: string) => undefined);
  Object.assign(navigator, { clipboard: { writeText } });
});

describe("C17 playback diagnostics copy", () => {
  it("copies the redacted stall evidence from the in-app view", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="nav-settings"]').trigger("click");
    await settle();

    const copy = wrapper.find('[data-testid="diagnostics-copy"]');
    expect(copy.exists()).toBe(true);
    await copy.trigger("click");
    await settle(15);

    // The view really asked the shell for the persisted lines…
    expect(ipc.callsFor("player_diagnostics")).toHaveLength(1);
    // …and copied exactly those lines.
    const writeText = navigator.clipboard.writeText as unknown as ReturnType<typeof vi.fn>;
    expect(writeText).toHaveBeenCalledTimes(1);
    const payload = String(writeText.mock.calls[0][0]);
    expect(payload).toContain("source=player event=stall");
    expect(payload).toContain("stall_seconds=13");
    expect(payload).toContain("event=stream_open");
    expect(payload).not.toMatch(/https?:\/\/|rtsp:\/\//);
    expect(payload).not.toMatch(/token|ssecurity|cookie/i);
    // The confirmation is visible, and the preview lists the lines the owner can select
    // manually when the clipboard is unavailable.
    expect(wrapper.find('[data-testid="diagnostics-message"]').text()).toContain("诊断已复制");
    expect(wrapper.find('[data-testid="diagnostics-preview"]').text()).toContain("event=stall");
    wrapper.unmount();
  });

  it("reports an empty record honestly instead of inventing evidence", async () => {
    const ipc = createFakeIpc({ diagnosticsLines: [] });
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="nav-settings"]').trigger("click");
    await settle();
    await wrapper.find('[data-testid="diagnostics-read"]').trigger("click");
    await settle(15);
    expect(wrapper.find('[data-testid="diagnostics-message"]').text()).toContain("还没有诊断记录");
    const writeText = navigator.clipboard.writeText as unknown as ReturnType<typeof vi.fn>;
    expect(writeText).not.toHaveBeenCalled();
    wrapper.unmount();
  });
});
