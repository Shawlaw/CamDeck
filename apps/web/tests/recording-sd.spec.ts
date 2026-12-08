/**
 * C09b UI tests: recording controls/budget/indicator, SD timeline drawer and the closed
 * wire schemas for the six new commands. All data is synthetic (the fake IPC client).
 */
import { afterEach, describe, expect, it } from "vitest";

import { IpcFailure } from "../src/ipc/client";
import {
  recordingResultSchema,
  recordingStatusSchema,
  sdPlaybackSchema,
  sdTimelineSchema,
} from "../src/ipc/validate";
import { fixtureSettings } from "./fixtures";
import { createFakeIpc, mountApp, settle } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
});

function withRecordingDir() {
  return createFakeIpc({
    settings: { ...fixtureSettings, recordingDir: "C:\\Fixture\\recordings" },
  });
}

describe("C09b local recording controls", () => {
  it("starts a recording from the tile, shows the indicator and stops it", async () => {
    const ipc = withRecordingDir();
    const { wrapper, store } = await mountApp(ipc);
    expect(wrapper.find('[data-testid="tile-recording-badge-0"]').exists()).toBe(false);

    await wrapper.find('[data-testid="tile-recording-0"]').trigger("click");
    await settle();

    expect(ipc.callsFor("recording_start").at(-1)).toEqual({
      streamId: "fixture-cam-a",
      tile: 0,
    });
    expect(store.state.recordings).toHaveLength(1);
    expect(store.state.tiles[0].recording).toBe(true);
    expect(wrapper.find('[data-testid="tile-recording-badge-0"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="tile-0"]').classes()).toContain("tile--recording");
    expect(wrapper.text()).toContain("录像已开始");

    await wrapper.find('[data-testid="tile-recording-0"]').trigger("click");
    await settle();

    expect(ipc.callsFor("recording_stop").at(-1)).toEqual({ streamId: "fixture-cam-a" });
    expect(store.state.recordings).toHaveLength(0);
    expect(store.state.tiles[0].recording).toBe(false);
    expect(wrapper.find('[data-testid="tile-recording-badge-0"]').exists()).toBe(false);
    expect(wrapper.text()).toContain("录像已保存");
    const status = await ipc.client.call("recording_status", {});
    expect(recordingStatusSchema(status, "$.recording_status")).toBeTruthy();
    if (status.last) expect(recordingResultSchema(status.last, "$.last")).toBeTruthy();
    wrapper.unmount();
  });

  it("asks for a recording folder before starting (typed not_picked path)", async () => {
    const ipc = createFakeIpc();
    const { wrapper, store } = await mountApp(ipc);
    await wrapper.find('[data-testid="tile-recording-0"]').trigger("click");
    await settle();
    expect(ipc.callsFor("recording_start")).toHaveLength(1);
    expect(store.state.recordings).toHaveLength(0);
    expect(wrapper.text()).toContain("请先在设置中选择录像目录");
    wrapper.unmount();
  });

  it("reports the two-recording budget instead of opening a third consumer", async () => {
    const ipc = withRecordingDir();
    ipc.state.recordings.set("fixture-cam-e", { tile: 1, startedAtMs: 1_765_000_000_000, bytes: 1 });
    ipc.state.recordings.set("fixture-cam-f", { tile: 2, startedAtMs: 1_765_000_000_000, bytes: 2 });
    const { wrapper, store } = await mountApp(ipc);
    await store.refreshRecordings();
    await settle();
    await wrapper.find('[data-testid="tile-recording-0"]').trigger("click");
    await settle();
    expect(store.state.recordings).toHaveLength(2);
    expect(wrapper.text()).toContain("最多同时录制 2 路");
    wrapper.unmount();
  });

  it("surfaces an engine-crash incomplete recording exactly once", async () => {
    const ipc = withRecordingDir();
    const { wrapper, store } = await mountApp(ipc);
    await wrapper.find('[data-testid="tile-recording-0"]').trigger("click");
    await settle();
    expect(store.state.recordings).toHaveLength(1);

    // Engine died mid-recording: the core removed the ledger entry and published an
    // incomplete result. The UI must drop the indicator and warn.
    ipc.state.recordings.delete("fixture-cam-a");
    ipc.state.lastRecording = {
      streamId: "fixture-cam-a",
      tile: 0,
      path: "C:\\Fixture\\recordings\\fixture-cam-a.mp4",
      bytes: 4096,
      durationMs: 1200,
      complete: false,
      reason: "engine_crash",
    };
    await store.refreshRecordings();
    await settle();
    expect(store.state.recordings).toHaveLength(0);
    expect(store.state.tiles[0].recording).toBe(false);
    expect(wrapper.text()).toContain("录像中断");
    const warnings = store.state.toasts.filter((toast) => toast.kind === "warning");
    expect(warnings).toHaveLength(1);
    wrapper.unmount();
  });

  it("finalizes a tile-owned recording on removal without a player session (R04)", async () => {
    const ipc = withRecordingDir();
    const { wrapper, store } = await mountApp(ipc);
    // The harness never opens playback, so the tile has no controller/session at all.
    expect(store.state.playbackEnabled).toBe(false);
    await wrapper.find('[data-testid="tile-recording-0"]').trigger("click");
    await settle();
    expect(store.state.recordings).toHaveLength(1);

    await wrapper.find('[data-testid="tile-remove-0"]').trigger("click");
    await settle();
    expect(ipc.callsFor("stream_close").at(-1)).toEqual({ tile: 0 });
    expect(store.state.recordings).toHaveLength(0);
    expect(store.state.tiles[0].recording).toBe(false);
    expect(wrapper.find('[data-testid="tile-recording-badge-0"]').exists()).toBe(false);
    wrapper.unmount();
  });
});

describe("C09b SD timeline drawer", () => {
  it("loads the timeline, seeks a run, changes speed and returns to live", async () => {
    const ipc = withRecordingDir();
    const { wrapper, store } = await mountApp(ipc);

    await wrapper.find('[data-testid="tile-sd-0"]').trigger("click");
    await settle();

    expect(ipc.callsFor("sd_timeline").at(-1)).toEqual({ streamId: "fixture-cam-a" });
    expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(true);
    expect(wrapper.findAll('[data-testid^="sd-segment-"]')).toHaveLength(2);
    expect(store.state.sd.phase).toBe("ready");

    await wrapper.find('[data-testid="sd-segment-1"]').trigger("click");
    await settle();
    expect(ipc.callsFor("sd_seek").at(-1)).toEqual({
      streamId: "fixture-cam-a",
      timestampMs: 1_700_000_120_000,
      speed: 1,
    });

    await wrapper.find('[data-testid="sd-speed-4"]').trigger("click");
    await settle();
    expect(ipc.callsFor("sd_seek").at(-1)).toEqual({
      streamId: "fixture-cam-a",
      timestampMs: 1_700_000_120_000,
      speed: 4,
    });
    expect(store.state.sd.speed).toBe(4);

    await wrapper.find('[data-testid="sd-live"]').trigger("click");
    await settle();
    expect(ipc.callsFor("sd_live").at(-1)).toEqual({ streamId: "fixture-cam-a" });
    expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("shows a typed failure when the engine refuses the timeline (deferred live path)", async () => {
    const ipc = withRecordingDir();
    ipc.failNext(
      "sd_timeline",
      IpcFailure.fromUnknown({
        code: "invalid_argument",
        detail: { field: "streamId", reason: "sd_unavailable" },
      }),
    );
    const { wrapper } = await mountApp(ipc);
    await wrapper.find('[data-testid="tile-sd-0"]').trigger("click");
    await settle();
    expect(wrapper.find('[data-testid="sd-drawer"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="sd-error"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="sd-track"]').exists()).toBe(false);
    wrapper.unmount();
  });

  it("validates the closed SD wire shapes and rejects a drifted payload", async () => {
    const ipc = withRecordingDir();
    const timeline = await ipc.client.call("sd_timeline", { streamId: "fixture-cam-a" });
    expect(sdTimelineSchema(timeline, "$.timeline")).toBeTruthy();
    const playback = await ipc.client.call("sd_seek", {
      streamId: "fixture-cam-a",
      timestampMs: 1_700_000_000_000,
      speed: 16,
    });
    expect(sdPlaybackSchema(playback, "$.playback")).toBeTruthy();
    expect(() =>
      sdPlaybackSchema({ ...playback, offsetMs: -1 }, "$.bad"),
    ).toThrow();
    expect(() =>
      sdTimelineSchema({ ...timeline, segments: [{ startMs: 5, endMs: 1, durationMs: 0, kind: 0 }] }, "$.bad"),
    ).toThrow();
    // Unsupported speed is rejected by the argument schema before any IPC call.
    const { validateCommandArgs } = await import("../src/ipc/validate");
    expect(() =>
      validateCommandArgs("sd_seek", {
        streamId: "fixture-cam-a",
        timestampMs: 1_700_000_000_000,
        speed: 3,
      }),
    ).toThrow();
  });
});
