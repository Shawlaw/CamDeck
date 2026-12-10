import { afterEach, describe, expect, it } from "vitest";

import { createFakeIpc, mountApp, settle } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
});

describe("camera tiles", () => {
  it("renders honest placeholder states: ready, offline and error", async () => {
    const { wrapper } = await mountApp();
    expect(wrapper.find('[data-testid="tile-phase-0"]').text()).toBe("播放器接口就绪");
    expect(wrapper.find('[data-testid="tile-0"]').text()).toContain("C08 接入");
    expect(wrapper.find('[data-testid="tile-phase-2"]').text()).toBe("视频暂不可用");
    expect(wrapper.find('[data-testid="tile-2"]').text()).toContain("设备离线");
    wrapper.unmount();
  });

  it("shows the measured H.265 codec as a terminal state naming the remedy", async () => {
    // C16g: the `unsupported` phase is reached from the *measured* codec (the controller),
    // never from `device.capabilities.h265`, so the store/UI contract is asserted here with
    // the exact patch the controller publishes and `CameraTile` must render.
    const { wrapper, store } = await mountApp();
    // The H.265 demo device is tile 4; `startTile` no longer short-circuits it.
    expect(wrapper.find('[data-testid="tile-phase-4"]').text()).toBe("播放器接口就绪");
    store.setTilePlayback(4, {
      phase: "unsupported",
      codec: "h265",
      errorCode: "codec_unsupported_h265",
      playing: false,
    });
    await settle();
    expect(wrapper.find('[data-testid="tile-phase-4"]').text()).toBe("无法解码视频流");
    const hint = wrapper.find('[data-testid="tile-unsupported-hint-4"]').text();
    expect(hint).toContain("H.265");
    expect(hint).toContain("HEVC");
    expect(hint).toContain("HEVC 视频扩展");
    // The generic "retry" of the error state must not appear: retrying cannot fix a codec.
    expect(wrapper.find('[data-testid="tile-retry-4"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("does not let a generic error patch overwrite the honest codec terminal state", async () => {
    // C16g regression: `CameraTile` used to wire `onTerminal` to
    // `setTilePlayback(index, { phase: "error", errorCode: code })`. Because the controller
    // publishes its `unsupported` phase first, that second write clobbered it back to the
    // generic "video unavailable" error — exactly the state that hid the owner's H.265
    // failure. The store now refuses that downgrade for a tile with a measured codec.
    const { wrapper, store } = await mountApp();
    store.setTilePlayback(4, {
      phase: "unsupported",
      codec: "h265",
      errorCode: "codec_unsupported_h265",
      playing: false,
    });
    await settle();
    expect(wrapper.find('[data-testid="tile-phase-4"]').text()).toBe("无法解码视频流");

    // A late/duplicate generic terminal callback must not replace the codec state.
    store.setTilePlayback(4, { phase: "error", errorCode: "codec_unsupported_h265" });
    await settle();
    expect(wrapper.find('[data-testid="tile-phase-4"]').text()).toBe("无法解码视频流");
    expect(wrapper.find('[data-testid="tile-unsupported-hint-4"]').text()).toContain("HEVC");

    // An explicit restart still leaves the terminal state (the owner installed the extension).
    store.setTilePlayback(4, { phase: "connecting" });
    await settle();
    expect(wrapper.find('[data-testid="tile-phase-4"]').text()).not.toBe("无法解码视频流");
    wrapper.unmount();
  });

  it("names the real cause of an unsupported tile instead of inventing H.264", async () => {
    // C22-R08: when the media response announced no usable Content-Type, nothing was measured
    // and no decode path was chosen. The old fallback hint said "cannot decode H.264", which
    // invented a codec: the honest hint is "the stream carried no codec information" + the
    // diagnostics route. The other two branches keep their existing, accurate hints.
    const { wrapper, store } = await mountApp();

    // (a) Nothing announced, nothing measured → the no-codec hint.
    store.setTilePlayback(4, {
      phase: "unsupported",
      codec: null,
      errorCode: "codec_unsupported",
      playing: false,
    });
    await settle();
    const noCodecHint = wrapper.find('[data-testid="tile-unsupported-hint-4"]').text();
    expect(noCodecHint).toContain("Content-Type");
    expect(noCodecHint).toContain("播放诊断");
    expect(noCodecHint).not.toContain("H.264");

    // (b) A measured H.265 stream keeps the H.265/HEVC remedy.
    store.setTilePlayback(4, {
      phase: "unsupported",
      codec: "h265",
      errorCode: "codec_unsupported_h265",
      playing: false,
    });
    await settle();
    const h265Hint = wrapper.find('[data-testid="tile-unsupported-hint-4"]').text();
    expect(h265Hint).toContain("H.265");
    expect(h265Hint).toContain("HEVC");
    expect(h265Hint).not.toContain("Content-Type");

    // (c) An announced-but-undecodable H.264 stream still names the actual codec.
    store.setTilePlayback(4, {
      phase: "unsupported",
      codec: "h264",
      errorCode: "codec_unsupported",
      playing: false,
    });
    await settle();
    const h264Hint = wrapper.find('[data-testid="tile-unsupported-hint-4"]').text();
    expect(h264Hint).toContain("H.264");
    expect(h264Hint).toContain("不支持");
    expect(h264Hint).not.toContain("Content-Type");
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

  it("shows a frozen picture as its own stalled state, distinct from connecting and failed", async () => {
    // C17: a stream that stops advancing while it claims `ready` must not keep looking
    // healthy. `stalled` is its own phase: the frozen frame stays visible (C18's layout keeps
    // `playing`), the header chip names the elapsed seconds, and reconnect is offered.
    const { wrapper, store } = await mountApp();
    store.setTilePlayback(0, { phase: "stalled", playing: true, frames: 900, stallSeconds: 13 });
    await settle();

    const phase = wrapper.find('[data-testid="tile-phase-0"]').text();
    expect(phase).toContain("画面卡住");
    expect(phase).toContain("13");
    expect(phase).not.toBe("连接中");
    expect(phase).not.toBe("视频暂不可用");
    // The frozen frame is not replaced by an empty placeholder.
    expect(wrapper.find('[data-testid="tile-0"]').classes()).toContain("tile--playing");
    // Reconnect for this tile, in the always-present toolbar.
    expect(wrapper.find('[data-testid="tile-reconnect-0"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="tile-phase-0"]').attributes("title")).toContain("重新连接");
    wrapper.unmount();
  });

  it("always offers reconnect from the toolbar, even on a healthy-looking tile", async () => {
    const { wrapper } = await mountApp();
    expect(wrapper.find('[data-testid="tile-phase-0"]').text()).toBe("播放器接口就绪");
    const reconnect = wrapper.find('[data-testid="tile-reconnect-0"]');
    expect(reconnect.exists()).toBe(true);
    await reconnect.trigger("click");
    await settle(15);
    // The click ran the tile's recovery path (a fresh connect transition), not a no-op.
    expect(wrapper.find('[data-testid="tile-phase-0"]').text()).not.toBe("已停止");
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

  it("renders the single camera-controls trigger only for devices with a control target", async () => {
    const { wrapper } = await mountApp();
    // Fixture A has PTZ + SD playback + snapshot + recording. Camera controls (#36) replace
    // the old PTZ button with one trigger that covers the PTZ pad and physical power.
    for (const key of ["controls", "sd", "snapshot", "recording"]) {
      expect(wrapper.find(`[data-testid="tile-${key}-0"]`).exists()).toBe(true);
    }
    // Dual lens only on B; B has no PTZ but does have a power target, so the same trigger
    // is rendered (power-only panel).
    expect(wrapper.find('[data-testid="tile-dual-1"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="tile-controls-1"]').exists()).toBe(true);
    // Shared doorbell has no control target at all.
    expect(wrapper.find('[data-testid="tile-controls-5"]').exists()).toBe(false);
    expect(wrapper.find('[data-testid="tile-snapshot-5"]').exists()).toBe(true);

    await wrapper.find('[data-testid="tile-controls-0"]').trigger("click");
    expect(wrapper.find('[data-testid="camera-controls-panel-0"]').exists()).toBe(true);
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
