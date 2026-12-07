import { afterEach, describe, expect, it } from "vitest";

import { focusTile, isEditableTarget, resolveShortcut } from "../src/lib/keyboard";
import { createFakeIpc, mountApp, press } from "./helpers";
import { __setDeferred16GridForTest } from "../src/config/features";

afterEach(() => {
  document.body.innerHTML = "";
  __setDeferred16GridForTest(null);
});

function key(init: KeyboardEventInit & { key: string }): KeyboardEvent {
  return new KeyboardEvent("keydown", init);
}

function keyOn(target: EventTarget, init: KeyboardEventInit & { key: string }): KeyboardEvent {
  const event = new KeyboardEvent("keydown", init);
  target.dispatchEvent(event);
  return event;
}

describe("keyboard map (pure)", () => {
  it("maps grid, focus, fullscreen, zoom and escape keys", () => {
    expect(resolveShortcut(key({ key: "F11" }))).toEqual({ type: "fullscreen" });
    expect(resolveShortcut(key({ key: "Escape" }))).toEqual({ type: "escape" });
    expect(resolveShortcut(key({ key: "1", ctrlKey: true }))).toEqual({ type: "grid", grid: "one" });
    expect(resolveShortcut(key({ key: "2", metaKey: true }))).toEqual({ type: "grid", grid: "four" });
    expect(resolveShortcut(key({ key: "3", ctrlKey: true }))).toEqual({ type: "grid", grid: "nine" });
    expect(resolveShortcut(key({ key: "4", ctrlKey: true }))).toEqual({ type: "grid", grid: "sixteen" });
    expect(resolveShortcut(key({ key: "7" }))).toEqual({ type: "focus", index: 6 });
    expect(resolveShortcut(key({ key: "=", ctrlKey: true }))).toEqual({ type: "zoom", delta: 10 });
    expect(resolveShortcut(key({ key: "-", ctrlKey: true }))).toEqual({ type: "zoom", delta: -10 });
    expect(resolveShortcut(key({ key: "0", ctrlKey: true }))).toEqual({ type: "zoom_reset" });
    expect(resolveShortcut(key({ key: ",", ctrlKey: true }))).toEqual({ type: "settings" });
    expect(resolveShortcut(key({ key: "h" }))).toEqual({ type: "immersive" });
    expect(resolveShortcut(key({ key: "?" }))).toEqual({ type: "help" });
    expect(resolveShortcut(key({ key: "x" }))).toBeNull();
    expect(resolveShortcut(key({ key: "1", altKey: true }))).toBeNull();
  });

  it("does not hijack editable targets (except Escape)", () => {
    const input = document.createElement("input");
    document.body.appendChild(input);
    expect(isEditableTarget(input)).toBe(true);
    expect(resolveShortcut(keyOn(input, { key: "3" }))).toBeNull();
    expect(resolveShortcut(keyOn(input, { key: "Escape" }))).toEqual({ type: "escape" });
    expect(isEditableTarget(document.body)).toBe(false);
  });

  it("focuses a tile element by slot index", async () => {
    const { wrapper } = await mountApp();
    expect(focusTile(3)).toBe(true);
    expect(document.activeElement?.getAttribute("data-testid")).toBe("tile-3");
    expect(focusTile(99)).toBe(false);
    wrapper.unmount();
  });
});

describe("keyboard integration", () => {
  it("switches grid size with Ctrl+1..3 and keeps Ctrl+4 inert without the 16 flag", async () => {
    const { wrapper, store } = await mountApp();
    await press({ key: "3", ctrlKey: true });
    expect(store.state.layout.grid).toBe("nine");
    await press({ key: "1", ctrlKey: true });
    expect(store.state.layout.grid).toBe("one");
    await press({ key: "4", ctrlKey: true });
    expect(store.state.layout.grid).toBe("one");
    wrapper.unmount();
  });

  it("allows Ctrl+4 only when the deferred 16-grid flag is on", async () => {
    __setDeferred16GridForTest(true);
    const { wrapper, store } = await mountApp();
    await press({ key: "4", ctrlKey: true });
    expect(store.state.layout.grid).toBe("sixteen");
    wrapper.unmount();
    __setDeferred16GridForTest(false);
  });

  it("focuses tiles with number keys and never traps Tab", async () => {
    const { wrapper } = await mountApp();
    await press({ key: "5" });
    expect(document.activeElement?.getAttribute("data-testid")).toBe("tile-4");
    // Every tile is focusable and every control inside stays in the tab order.
    const tiles = wrapper.findAll(".tile");
    expect(tiles.length).toBeGreaterThan(0);
    for (const tile of tiles) {
      expect(tile.attributes("tabindex")).toBe("0");
    }
    const explicitlyRemoved = wrapper.findAll('[tabindex="-1"]');
    expect(explicitlyRemoved).toHaveLength(0);
    wrapper.unmount();
  });

  it("toggles app fullscreen through typed IPC with F11 and exits with Escape", async () => {
    const ipc = createFakeIpc();
    const { wrapper } = await mountApp(ipc);
    await press({ key: "F11" });
    expect(ipc.callsFor("window_set_fullscreen").at(-1)).toEqual({ enabled: true });
    await press({ key: "Escape" });
    expect(ipc.callsFor("window_set_fullscreen").at(-1)).toEqual({ enabled: false });
    wrapper.unmount();
  });

  it("clamps zoom to 80..140 and reports the limit", async () => {
    const ipc = createFakeIpc();
    const { wrapper, store } = await mountApp(ipc);
    for (let index = 0; index < 6; index += 1) await press({ key: "=", ctrlKey: true });
    expect(store.state.settings.zoomPercent).toBe(140);
    expect(wrapper.text()).toContain("已达到缩放上限");
    for (let index = 0; index < 8; index += 1) await press({ key: "-", ctrlKey: true });
    expect(store.state.settings.zoomPercent).toBe(80);
    expect(wrapper.text()).toContain("已达到缩放下限");
    expect(wrapper.find('[data-testid="zoom-value"]').text()).toBe("80%");
    wrapper.unmount();
  });

  it("opens settings with Ctrl+, and the shortcut help with ?", async () => {
    const { wrapper, store } = await mountApp();
    await press({ key: ",", ctrlKey: true });
    expect(store.state.view).toBe("settings");
    expect(wrapper.find('[data-testid="settings-view"]').exists()).toBe(true);
    await press({ key: "?" });
    expect(wrapper.find('[data-testid="shortcuts-dialog"]').exists()).toBe(true);
    await press({ key: "Escape" });
    expect(wrapper.find('[data-testid="shortcuts-dialog"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("ignores shortcuts while typing in an input", async () => {
    const { wrapper, store } = await mountApp();
    const input = document.createElement("input");
    document.body.appendChild(input);
    input.focus();
    const before = store.state.layout.grid;
    await press({ key: "4", ctrlKey: true }, input);
    expect(store.state.layout.grid).toBe(before);
    input.remove();
    wrapper.unmount();
  });
});
