/**
 * Per-tile playback controller: this is the `PlayerBackend` (renderer side) of
 * ADR-0004 §5.1. It owns one tile's transport session(s), the capability lifecycle, the
 * single permitted fallback, bounded reconnect scheduling and the stats sample reported
 * back to the Rust core with `report_player_stats`.
 *
 * Rules enforced here (mirrors `crates/player`):
 *  * the token comes only from `issue_capability`; it is written only into the media
 *    request header (never a URL/log/error).
 *  * a 401/403 is a token problem, not a fallback trigger: refresh once, then terminal.
 *  * at most one MSE→WebRTC fallback per open; a second transport failure is terminal.
 *  * reconnect uses the core's bounded backoff (`stream_reconnect`), never a hot loop.
 *  * mute is per tile and defaults to muted; the audio consumer exists only when unmuted.
 */

import type { IpcClient } from "../ipc/client";
import { IpcFailure } from "../ipc/client";
import type { CapabilityScope, PlaybackTransport, PlayerStats } from "../ipc/types";
import { E2E_SEAMS_ENABLED } from "../config/e2e-seams";
import { MSE_SEGMENT_MS, MseSession } from "./mse";
import { WebRtcSession } from "./webrtc";

export type TilePlaybackPatch = {
  phase?: "connecting" | "ready" | "reconnecting" | "error" | "stopped" | "unsupported";
  transport?: PlaybackTransport | null;
  playing?: boolean;
  frames?: number;
  firstFrameMs?: number | null;
  audioState?: "muted" | "playing" | "unavailable";
  errorCode?: string | null;
  fallbackCount?: number;
};

export type TileDiagnostics = {
  tile: number;
  streamId: string;
  transport: PlaybackTransport | null;
  frames: number;
  firstFrameMs: number | null;
  fallbackCount: number;
  muted: boolean;
  audioState: "muted" | "playing" | "unavailable";
  lastError: string | null;
  segmentEnds: number;
  opens: number;
  videoWidth: number;
  videoHeight: number;
  /** Largest decoded frame size seen by this controller (survives 4 s MediaSource swaps). */
  maxVideoWidth: number;
  maxVideoHeight: number;
  /** MSE session launches and MSE-class failures (fallback proof: attempted then failed). */
  mseAttempts: number;
  mseFailures: number;
  videoConnected: boolean;
  videoDomIndex: number;
  capabilityExpiresAtMs: number | null;
};

export type ControllerOptions = {
  ipc: IpcClient;
  streamId: string;
  tileIndex: number;
  engineOrigin: () => string | null;
  muted: boolean;
  video: HTMLVideoElement;
  audio: HTMLAudioElement;
  onUpdate: (patch: TilePlaybackPatch) => void;
  onTerminal: (code: string) => void;
};

type E2EDiagnostics = Record<number, TileDiagnostics>;

const diagnosticsRegistry = (): E2EDiagnostics => {
  const scope = globalThis as unknown as { __CAMDECK_E2E__?: E2EDiagnostics };
  if (!scope.__CAMDECK_E2E__) scope.__CAMDECK_E2E__ = {};
  return scope.__CAMDECK_E2E__;
};

/** Fault-injection seams for the C08 E2E (dev/production evidence builds only). */
function faultInjection(): { forceMseFail: boolean } {
  // C08-R05: production bundles compile `E2E_SEAMS_ENABLED` to false, so the localStorage
  // seam does not exist there at all.
  if (!E2E_SEAMS_ENABLED || import.meta.env.MODE === "test") return { forceMseFail: false };
  try {
    return { forceMseFail: localStorage.getItem("__camdeck_force_mse_fail") === "1" };
  } catch {
    return { forceMseFail: false };
  }
}

function trace(message: string): void {
  if (import.meta.env.MODE === "test") return;
  const scope = globalThis as unknown as { __CAMDECK_OPEN_LOG__?: string[] };
  if (!scope.__CAMDECK_OPEN_LOG__) scope.__CAMDECK_OPEN_LOG__ = [];
  if (scope.__CAMDECK_OPEN_LOG__.length < 80) scope.__CAMDECK_OPEN_LOG__.push(message);
}

const sleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

export class TileController {
  private mse: MseSession | null = null;
  private rtc: WebRtcSession | null = null;
  private audioRtc: WebRtcSession | null = null;
  private closed = false;
  private transport: PlaybackTransport | null = null;
  private fallbackCount = 0;
  private frames = 0;
  private firstFrameMs: number | null = null;
  private lastError: string | null = null;
  private segmentEnds = 0;
  private opens = 0;
  private maxVideoWidth = 0;
  private maxVideoHeight = 0;
  private mseAttempts = 0;
  private mseFailures = 0;
  private firstFrameTimer: ReturnType<typeof setTimeout> | null = null;
  private video!: HTMLVideoElement;
  private rtcStream: MediaStream | null = null;
  private reconnectAttempts = 0;
  private lastOrigin: string | null = null;
  private capabilityExpiresAtMs: number | null = null;
  private statsTimer: ReturnType<typeof setInterval> | null = null;
  private reportTimer: ReturnType<typeof setInterval> | null = null;
  private muted: boolean;
  private audioState: "muted" | "playing" | "unavailable" = "muted";

  constructor(private readonly options: ControllerOptions) {
    this.video = options.video;
    this.muted = options.muted;
    this.syncDiagnostics();
  }

  /** Renders the patch and republishes the E2E diagnostic snapshot (no secrets). */
  private update(patch: TilePlaybackPatch): void {
    this.options.onUpdate(patch);
    this.syncDiagnostics();
  }

  private syncDiagnostics(): void {
    if (this.closed) return;
    diagnosticsRegistry()[this.options.tileIndex] = this.diagnostics();
  }

  /** Live element this controller is attached to (used by the store rebind invariant). */
  videoElement(): HTMLVideoElement {
    return this.video;
  }

  /** Whether this controller currently owns a live media session. */
  sessionOpen(): boolean {
    return !this.closed && (this.video.srcObject !== null || this.video.src !== "");
  }

  /** Whether the controller was closed (the tile recreates a session after a core close). */
  isClosed(): boolean {
    return this.closed;
  }

  diagnostics(): TileDiagnostics {
    return {
      tile: this.options.tileIndex,
      streamId: this.options.streamId,
      transport: this.transport,
      frames: this.frames,
      firstFrameMs: this.firstFrameMs,
      fallbackCount: this.fallbackCount,
      muted: this.muted,
      audioState: this.audioState,
      lastError: this.lastError,
      segmentEnds: this.segmentEnds,
      opens: this.opens,
      videoWidth: this.video.videoWidth,
      videoHeight: this.video.videoHeight,
      maxVideoWidth: this.maxVideoWidth,
      maxVideoHeight: this.maxVideoHeight,
      mseAttempts: this.mseAttempts,
      mseFailures: this.mseFailures,
      videoConnected: this.video.isConnected,
      videoDomIndex: Array.from(document.querySelectorAll("video")).indexOf(this.video),
      capabilityExpiresAtMs: this.capabilityExpiresAtMs,
    };
  }

  /** Opens the tile: capability → stream_open → MSE (or the fault-injected fallback). */
  private armFirstFrameWatchdog(): void {
    this.clearFirstFrameWatchdog();
    this.firstFrameTimer = setTimeout(() => {
      this.firstFrameTimer = null;
      if (this.closed || this.firstFrameMs !== null) return;
      // No decoded frame within the bound: treat as a transient media failure so the tile
      // reconnects with a fresh capability instead of waiting forever.
      void this.onMseError("first_frame_timeout").catch(() => undefined);
    }, 8000);
  }

  private clearFirstFrameWatchdog(): void {
    if (this.firstFrameTimer !== null) {
      clearTimeout(this.firstFrameTimer);
      this.firstFrameTimer = null;
    }
  }

  /** Re-attaches the live session to a replacement `<video>` node (C08-R10). */
  rebindVideo(video: HTMLVideoElement): void {
    if (this.closed || this.video === video) return;
    const previous = this.video;
    if (previous.srcObject) previous.srcObject = null;
    previous.pause();
    previous.removeAttribute("src");
    previous.load();
    this.video = video;
    if (this.rtcStream) {
      video.srcObject = this.rtcStream;
      void video.play().catch(() => undefined);
    }
    this.mse?.rebind(video);
    trace("rebind_video");
  }

  async open(): Promise<void> {
    const origin = this.options.engineOrigin();
    if (origin && this.lastOrigin && origin !== this.lastOrigin) {
      // Engine restart: the old consumer/budget does not apply to the new port.
      this.reconnectAttempts = 0;
      this.fallbackCount = 0;
    }
    this.lastOrigin = origin ?? this.lastOrigin;
    trace(`open tile=${this.options.tileIndex} stream=${this.options.streamId}`);
    this.closed = false;
    this.opens += 1;
    this.update({ phase: "connecting", transport: null, errorCode: null, playing: false });
    let token: string;
    try {
      token = await this.mint("playback");
      trace("mint_ok");
    } catch (error) {
      trace(`mint_fail ${String(error)}`);
      this.fail(error);
      return;
    }
    const transport: PlaybackTransport = MseSession.supported() ? "mse" : "webrtc";
    try {
      await this.options.ipc.call("stream_open", {
        streamId: this.options.streamId,
        tile: this.options.tileIndex,
        transport,
        muted: this.muted,
      });
      trace(`stream_open_ok transport=${transport}`);
    } catch (error) {
      trace(`stream_open_fail ${String(error)}`);
      this.fail(error);
      return;
    }
    this.transport = transport;
    this.update({ transport, phase: "connecting" });
    try {
      if (transport === "webrtc") {
        await this.startWebRtc(token);
      } else {
        await this.startMse(token);
      }
    } catch (error) {
      this.fail(error);
      return;
    }
    this.startStats();
  }

  /** Closes the tile; idempotent and leaves no engine consumer/peer behind. */
  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    this.stopStats();
    this.mse?.close();
    this.mse = null;
    this.rtc?.close();
    this.rtc = null;
    this.audioRtc?.close();
    this.audioRtc = null;
    try {
      await this.options.ipc.call("stream_close", { tile: this.options.tileIndex });
    } catch {
      /* teardown is best effort; the core also closes on shutdown */
    }
    // A closed controller must never look decoded: drop its diagnostics entry.
    delete diagnosticsRegistry()[this.options.tileIndex];
    this.update({ playing: false, phase: "stopped" });
  }

  /** Mute/unmute one tile: the audio consumer exists only while unmuted. */
  async setMuted(muted: boolean): Promise<void> {
    this.muted = muted;
    if (muted) {
      this.audioRtc?.close();
      this.audioRtc = null;
      this.audioState = "muted";
      this.options.audio.pause();
      this.update({ audioState: "muted" });
      return;
    }
    try {
      const token = await this.mint("audio");
      const audio = new WebRtcSession({
        onError: () => {
          this.audioState = "unavailable";
          this.update({ audioState: "unavailable" });
        },
        onTrack: (stream) => {
          this.options.audio.srcObject = stream;
          void this.options.audio.play().catch(() => undefined);
        },
      });
      this.audioRtc = audio;
      await audio.start(this.originOrFail(), this.options.streamId, token, ["audio"]);
      this.audioState = "playing";
      this.update({ audioState: "playing" });
    } catch {
      this.audioState = "unavailable";
      this.update({ audioState: "unavailable" });
    }
  }

  /** Supplies a fresh token for the next request (RefreshCapability directive). */
  async refreshCapability(): Promise<void> {
    if (this.closed) return;
    try {
      await this.mint("playback");
    } catch (error) {
      this.fail(error);
    }
  }

  /** Explicit reconnect command path (bounded backoff). */
  async reconnect(): Promise<void> {
    if (this.closed) return;
    let plan = { attempt: 0, delayMs: 500, terminal: false, accepted: true };
    try {
      plan = await this.options.ipc.call("stream_reconnect", { tile: this.options.tileIndex });
    } catch {
      /* the core may not know the tile yet; fall back to the local bounded delay */
    }
    if (plan.terminal) {
      this.terminal("reconnect_exhausted");
      return;
    }
    this.reconnectAttempts += 1;
    this.update({ phase: "reconnecting" });
    await sleep(plan.delayMs || 500);
    if (this.closed) return;
    this.mse?.close();
    this.mse = null;
    this.rtc?.close();
    this.rtc = null;
    await this.open();
  }

  private originOrFail(): string {
    const origin = this.options.engineOrigin();
    if (!origin) throw new IpcFailure({ code: "unavailable", detail: { component: "engine_supervisor", reason: "unreachable" } });
    return origin;
  }

  private async mint(scope: CapabilityScope): Promise<string> {
    const grant = await this.options.ipc.call("issue_capability", {
      streamId: this.options.streamId,
      scope,
    });
    this.capabilityExpiresAtMs = grant.expiresAtMs;
    return grant.token;
  }

  private async startMse(token: string): Promise<void> {
    this.mseAttempts += 1;
    this.armFirstFrameWatchdog();
    const session = new MseSession(this.video, {
      onFirstFrame: (elapsed) => {
        this.firstFrameMs = elapsed;
        this.update({ phase: "ready", playing: true, firstFrameMs: elapsed });
      },
      onSegmentEnd: () => {
        this.segmentEnds += 1;
        void this.nextSegment().catch(() => undefined);
      },
      onError: (stage, status) => {
        void this.onMseError(stage, status);
      },
    });
    this.mse = session;
    if (faultInjection().forceMseFail) {
      await this.onMseError("injected", 503);
      return;
    }
    await session.start(this.originOrFail(), this.options.streamId, token);
  }

  private async nextSegment(): Promise<void> {
    if (this.closed) return;
    try {
      const token = await this.mint("playback");
      this.mse?.close();
      this.mse = null;
      this.mseAttempts += 1;
      this.armFirstFrameWatchdog();
      const session = new MseSession(this.video, {
        onFirstFrame: (elapsed) => {
          this.clearFirstFrameWatchdog();
          if (this.firstFrameMs === null) this.firstFrameMs = elapsed;
          this.update({ phase: "ready", playing: true, firstFrameMs: this.firstFrameMs });
        },
        onSegmentEnd: () => {
          this.segmentEnds += 1;
          void this.nextSegment().catch(() => undefined);
        },
        onError: (stage, status) => {
          void this.onMseError(stage, status);
        },
      });
      this.mse = session;
      await session.start(this.originOrFail(), this.options.streamId, token);
    } catch (error) {
      // A refresh failure is a token problem; one refresh already happened in `mint`.
      this.fail(error);
    }
  }

  private async startWebRtc(token: string): Promise<void> {
    trace(`webrtc_start tile=${this.options.tileIndex}`);
    const rtc = new WebRtcSession({
      onError: (stage, status) => {
        void this.onRtcError(stage, status);
      },
      onTrack: (stream) => {
        this.rtcStream = stream;
        this.video.srcObject = stream;
        void this.video.play().catch(() => undefined);
        this.update({ phase: "ready", playing: true });
      },
    });
    this.rtc = rtc;
    await rtc.start(this.originOrFail(), this.options.streamId, token, ["video"]);
  }

  private async onMseError(stage: string, status?: number): Promise<void> {
    if (this.closed) return;
    this.mseFailures += 1;
    if (status === 401 || status === 403) {
      // Token problem: refresh once, then terminal (never a fallback trigger).
      try {
        const token = await this.mint("playback");
        this.mse?.close();
        this.mse = null;
        await this.startMse(token);
        return;
      } catch (error) {
        this.fail(error);
        return;
      }
    }
    // Recoverable MSE-class failure: the single permitted WebRTC fallback.
    if (this.transport === "mse" && this.fallbackCount === 0) {
      this.fallbackCount = 1;
      this.transport = "webrtc";
      this.update({ transport: "webrtc", fallbackCount: 1, phase: "reconnecting" });
      this.mse?.close();
      this.mse = null;
      try {
        const token = await this.mint("playback");
        trace("fallback_mint_ok");
        await this.options.ipc.call("stream_open", {
          streamId: this.options.streamId,
          tile: this.options.tileIndex,
          transport: "webrtc",
          muted: this.muted,
        });
        trace("fallback_stream_open_ok");
        await this.startWebRtc(token);
      } catch (error) {
        const message = error instanceof Error ? error.message : "";
        if (message.startsWith("webrtc_")) {
          trace(`webrtc_transient ${message}`);
          this.lastError = message.split(":")[0] ?? "webrtc";
          await this.reconnect();
        } else {
          this.fail(error);
        }
      }
      return;
    }
    this.lastError = `mse_${stage}`;
    await this.reconnect();
  }

  private async onRtcError(stage: string, status?: number): Promise<void> {
    if (this.closed) return;
    this.lastError = `webrtc_${stage}${status ? `_${status}` : ""}`;
    if (this.fallbackCount > 0) {
      this.terminal("fallback_exhausted");
      return;
    }
    await this.reconnect();
  }

  private fail(error: unknown): void {
    const code = error instanceof IpcFailure ? error.code : "internal";
    const detail = error instanceof IpcFailure ? String((error.detail as { reason?: string }).reason ?? "") : "";
    trace(`fail ${code}:${detail || String(error)}`);
    if (code === "invalid_argument" && detail === "capability_missing") {
      // Ordering issue: the renderer must always mint the token before stream_open.
      this.terminal("capability_missing");
      return;
    }
    if (code === "unavailable") {
      // Engine down / auth required: bounded reconnect handles recovery.
      void this.reconnect().catch(() => undefined);
      return;
    }
    this.terminal(code);
  }

  private terminal(code: string): void {
    this.lastError = code;
    this.stopStats();
    this.update({ phase: "error", errorCode: code, playing: false });
    this.options.onTerminal(code);
    this.diagnostics();
  }

  private startStats(): void {
    this.stopStats();
    this.statsTimer = setInterval(() => {
      const mseStats = this.mse?.stats;
      if (mseStats) {
        this.frames = Math.max(this.frames, mseStats.presentedFrames);
        this.maxVideoWidth = Math.max(this.maxVideoWidth, mseStats.width);
        this.maxVideoHeight = Math.max(this.maxVideoHeight, mseStats.height);
      }
      this.maxVideoWidth = Math.max(this.maxVideoWidth, this.video.videoWidth);
      this.maxVideoHeight = Math.max(this.maxVideoHeight, this.video.videoHeight);
      this.update({
        frames: this.frames,
        transport: this.transport,
        audioState: this.muted ? "muted" : this.audioState,
      });
      this.diagnostics();
    }, 500);
    this.reportTimer = setInterval(() => {
      void this.reportStats();
    }, 2000);
  }

  private stopStats(): void {
    if (this.statsTimer) clearInterval(this.statsTimer);
    if (this.reportTimer) clearInterval(this.reportTimer);
    this.statsTimer = null;
    this.reportTimer = null;
  }

  private async reportStats(): Promise<void> {
    if (this.closed) return;
    const rtcStats = await this.rtc?.stats().catch(() => null);
    const mseStats = this.mse?.stats;
    this.frames = Math.max(this.frames, rtcStats?.framesDecoded ?? 0, mseStats?.presentedFrames ?? 0);
    this.maxVideoWidth = Math.max(
      this.maxVideoWidth,
      rtcStats?.videoWidth ?? 0,
      mseStats?.width ?? 0,
      this.video.videoWidth,
    );
    this.maxVideoHeight = Math.max(
      this.maxVideoHeight,
      rtcStats?.videoHeight ?? 0,
      mseStats?.height ?? 0,
      this.video.videoHeight,
    );
    const stats: PlayerStats = {
      transport: this.transport,
      firstFrameMs: this.firstFrameMs,
      presentedFrames: this.frames,
      decodedFrames: Math.max(rtcStats?.framesDecoded ?? 0, mseStats?.decodedFrames ?? 0),
      droppedFrames: mseStats?.droppedFrames ?? 0,
      width: rtcStats?.videoWidth || mseStats?.width || this.video.videoWidth || 0,
      height: rtcStats?.videoHeight || mseStats?.height || this.video.videoHeight || 0,
      audioState: this.muted ? "muted" : this.audioState,
      audioEnergy: rtcStats?.audioEnergy ?? 0,
      capabilityExpiresAtMs: this.capabilityExpiresAtMs,
      fallbackCount: this.fallbackCount,
    };
    try {
      await this.options.ipc.call("report_player_stats", { stats });
    } catch {
      /* stats are local evidence; a rejected sample is never fatal for playback */
    }
    this.diagnostics();
  }
}

export { MSE_SEGMENT_MS };
