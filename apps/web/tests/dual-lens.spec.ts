/**
 * C08-R06: dual-lens switch must open the lens stream the core selected, not always lens 0.
 */
import { afterEach, describe, expect, it } from "vitest";

import { createFakeIpc, mountApp, settle } from "./helpers";
import { fixtureSettings } from "./fixtures";

afterEach(() => {
  document.body.innerHTML = "";
});

describe("dual-lens stream selection (C08 repair)", () => {
  it("opens the core-selected lens stream id and toggles between lenses", async () => {
    const ipc = createFakeIpc({
      settings: { ...fixtureSettings, rememberLayout: false, autoLayout: false },
    });
    const { store, wrapper } = await mountApp(ipc, { tileDelayMs: 0, enginePollMs: 100000 });
    // Force the desktop playback path in jsdom (the fake transport is not "loopback").
    store.state.playbackEnabled = true;
    await settle(20);

    const dualSlot = store.state.layout.slots.findIndex((slot) => slot === "fixture-cam-b");
    expect(dualSlot).toBeGreaterThanOrEqual(0);
    expect(store.state.tiles[dualSlot].activeStreamId).toBe("fixture-cam-b");

    await store.dualLensSwitch(dualSlot, 1);
    await settle(100);
    expect(store.state.tiles[dualSlot].lens).toBe(1);
    expect(store.state.tiles[dualSlot].activeStreamId).toBe("fixture-cam-b-lens1");
    expect(
      ipc.callsFor("issue_capability").some((args) => (args as { streamId: string }).streamId === "fixture-cam-b-lens1"),
    ).toBe(true);
    expect(
      ipc.callsFor("stream_open").some((args) => (args as { streamId: string }).streamId === "fixture-cam-b-lens1"),
    ).toBe(true);

    // Switching back opens the main stream again (no stuck lens-1 session).
    await store.dualLensSwitch(dualSlot, 0);
    await settle(30);
    expect(store.state.tiles[dualSlot].activeStreamId).toBe("fixture-cam-b");
    expect(store.state.tiles[dualSlot].lens).toBe(0);
    wrapper.unmount();
  });

  it("keeps the active stream id on the tile when the grid is resized", async () => {
    const ipc = createFakeIpc({
      settings: { ...fixtureSettings, rememberLayout: false, autoLayout: true },
    });
    const { store, wrapper } = await mountApp(ipc, { tileDelayMs: 0 });
    const slot = store.state.layout.slots.findIndex((slot) => slot === "fixture-cam-b");
    expect(slot).toBeGreaterThanOrEqual(0);
    await store.setGrid("one");
    await settle();
    await store.setGrid("four");
    await settle();
    const resizedSlot = store.state.layout.slots.findIndex((s) => s === "fixture-cam-b");
    expect(resizedSlot).toBeGreaterThanOrEqual(0);
    expect(store.state.tiles[resizedSlot].activeStreamId).toBe("fixture-cam-b");
    wrapper.unmount();
  });
});
