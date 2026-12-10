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
 *  * reconnect uses the core's bounded backoff (`stream_reconnect`), never a hot loop, and
 *    the renderer's own budget is only reset by a decoded frame (C16g) — so an unfixable
 *    stream can never reconnect forever.
 *  * mute is per tile and defaults to muted; the audio consumer exists only when unmuted.
 *
 * C16g codec handling: the MIME is negotiated from the codec the **core measured** for this
 * stream (`stream_open.codec`), and a codec this runtime cannot decode reaches a terminal,
 * honest `unsupported` state naming H.265 — it never enters the reconnect loop at all.
 *
 * C22 codec-from-the-stream: a codec the core could **not** measure (`probed: false`, the
 * 2 s probe timed out on the owner's 10 s MISS login) is never pre-decided from the default
 * MIME. The MSE session fetches first and opens the SourceBuffer with the `Content-Type` the
 * engine's own media response announces, which is the exact codec of the bytes that follow.
 */

import type { IpcClient } from "../ipc/client";
import { IpcFailure } from "../ipc/client";
import type {
  CapabilityScope,
  PlaybackTransport,
  PlayerStats,
  StreamOpened,
} from "../ipc/types";
import { E2E_SEAMS_ENABLED } from "../config/e2e-seams";
import {
  H264_BASELINE_MIME,
  negotiateMime,
  streamCodecFromMime,
  type CodecDecision,
  type StreamCodec,
} from "./capabilities";
import {
  MseSession,
  acquireMseReplacementSlot,
  acquireMseSessionSlot,
  releaseMseReplacementSlot,
  releaseMseSessionSlot,
} from "./mse";
import { ReconnectBudget, TimerBag, MAX_RECONNECT_CYCLES } from "./retry";
import { WebRtcSession } from "./webrtc";

export type TilePlaybackPatch = {
  phase?: "connecting" | "ready" | "reconnecting" | "stalled" | "error" | "stopped" | "unsupported";
  transport?: PlaybackTransport | null;
  playing?: boolean;
  frames?: number;
  firstFrameMs?: number | null;
  audioState?: "muted" | "playing" | "unavailable";
  errorCode?: string | null;
  fallbackCount?: number;
  /** C16g: the codec actually in use for this tile (`h264`/`h265`/`unknown`). */
  codec?: string | null;
  /**
   * C16g: the current reconnect attempt, so the tile can say *which* attempt it is on
   * instead of a frozen "reconnecting" that looks identical to an endless loop.
   */
  attempt?: number;
  /** C17: seconds since the last presented frame while the picture is stalled. */
  stallSeconds?: number | null;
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
  /** HTTP reader reopens inside one MSE session (a MediaSource is never re-created). */
  readerReopens: number;
  /** `open()` attempts (every retry counts; a failed attempt never creates a MediaSource). */
  opens: number;
  /** Open attempts that ended with a live session (MSE `start()` resolved or WebRTC started). */
  opensOk: number;
  videoWidth: number;
  videoHeight: number;
  /** Largest decoded frame size seen by this controller (survives element rebinds). */
  maxVideoWidth: number;
  maxVideoHeight: number;
  /** MediaSource objects created for this tile (must stay 1 for a healthy live session). */
  mediaSourceCreations: number;
  /** Seconds buffered by the live MSE SourceBuffer (diagnostics only). */
  bufferedSeconds: number;
  /** MSE session launches and MSE-class failures (fallback proof: attempted then failed). */
  mseAttempts: number;
  mseFailures: number;
  videoConnected: boolean;
  videoDomIndex: number;
  capabilityExpiresAtMs: number | null;
  /** C16g: the codec the core measured for this stream (never a model table). */
  codec: string;
  /** C16g: the exact `codecs="…"` string the engine announced (absent when unmeasured). */
  codecString: string | null;
  /** C16g: the MIME this tile's MediaSource was opened with. */
  mseMime: string;
  /** C16g: whether the codec was measured (`false` = the historical default). */
  codecProbed: boolean;
  /** C16g: reconnect attempts spent without a decoded frame (bounded by the budget). */
  reconnectAttempts: number;
  /** C17: the tile currently reports a stalled picture (frames stopped advancing). */
  stalled: boolean;
  /** C17: seconds since the last presented frame while stalled (0 when healthy). */
  stallSeconds: number;
  /** C17: the renderer phase this controller last published. */
  phase: string;
  /** C20: make-before-break media-session replacements performed for this tile. */
  replacements: number;
  /** C20: outcome of the most recent replacement (`null` before the first one). */
  lastReplacement: SessionReplacementOutcome | null;
  /** C20: a replacement session is currently attaching/staging. */
  replacing: boolean;
};

/**
 * C20: outcome of one make-before-break media-session replacement.
 *
 * `skipped` means there was no MSE session to replace (no controller, WebRTC transport, or a
 * tile that never opened); `refused` means the temporary MSE budget exception was not
 * granted; `failed` means the replacement never presented a frame and the old picture was
 * kept. Only `swapped` changes which session the tile displays.
 */
export type SessionReplacementOutcome = "swapped" | "failed" | "refused" | "skipped";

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
  /**
   * C20-F2: absolute bound for one replacement (tests inject a short bound; production uses
   * {@link REPLACEMENT_TIMEOUT_MS}). It covers mint, response head and first frame.
   */
  replacementTimeoutMs?: number;
};

type E2EDiagnostics = Record<number, TileDiagnostics>;

const diagnosticsRegistry = (): E2EDiagnostics => {
  const scope = globalThis as unknown as { __CAMDECK_E2E__?: E2EDiagnostics };
  if (!scope.__CAMDECK_E2E__) scope.__CAMDECK_E2E__ = {};
  return scope.__CAMDECK_E2E__;
};

/** Fault-injection seams for the C08 E2E (dev/production evidence builds only). */
function faultInjection(tileIndex: number): { forceMseFail: boolean } {
  // C08-R05: production bundles compile `E2E_SEAMS_ENABLED` to false, so the localStorage
  // seam does not exist there at all.
  if (!E2E_SEAMS_ENABLED || import.meta.env.MODE === "test") return { forceMseFail: false };
  try {
    const raw = localStorage.getItem("__camdeck_force_mse_fail");
    if (raw === null) return { forceMseFail: false };
    const value = raw.trim();
    // `1` is the legacy "every MSE attempt fails" seam. C08b scopes the injected failure to a
    // single tile (`tile:<n>`) so proving the one permitted fallback does not force every MSE
    // tile through a simultaneous fallback (which made the recovery assertions flaky).
    return { forceMseFail: value === "1" || value === `tile:${tileIndex}` };
  } catch {
    return { forceMseFail: false };
  }
}

function trace(message: string): void {
  if (import.meta.env.MODE === "test") return;
  const scope = globalThis as unknown as { __CAMDECK_OPEN_LOG__?: string[] };
  if (!scope.__CAMDECK_OPEN_LOG__) scope.__CAMDECK_OPEN_LOG__ = [];
  if (scope.__CAMDECK_OPEN_LOG__.length < 240) scope.__CAMDECK_OPEN_LOG__.push(message);
}

/**
 * C17: coerces a player error/reason code into the closed, bounded vocabulary the core
 * accepts (`[A-Za-z0-9_.:-]{0,64}`), so a free-form message can never reach the persisted
 * diagnostics record through the statistics channel.
 */
function safeCode(code: string | null): string | null {
  if (code === null) return null;
  const cleaned = code.replace(/[^A-Za-z0-9_.:-]/g, "_").slice(0, 64);
  return cleaned.length > 0 ? cleaned : null;
}

/**
 * Renderer-side safety ceiling on reconnect cycles without a decoded frame.
 *
 * The budget (`ReconnectBudget`) is the authority; this alias exists so diagnostics/log lines
 * and the ADR's "bounded reconnect" vocabulary keep one name.
 */
const MAX_LOCAL_RECONNECT_CYCLES = MAX_RECONNECT_CYCLES;

/** How often the reconnecting UI is refreshed while a tile waits out its backoff. */
const RECONNECT_ATTEMPT_TICK_MS = 750;

/**
 * C17: stall threshold — 12 s without a new presented frame while the tile claims `ready`.
 *
 * Why 12 s: the engine's measured worst first-keyframe delivery on a loaded 9-up grid is
 * about 7–8 s (C08b evidence), and a live camera presents at least one frame per second, so
 * a much tighter window would turn normal recovery into a false stall. Why a threshold at
 * all: "no frames yet" and "frames stopped" are different faults — the first-frame watchdog
 * (20 s) covers the former and this covers the latter, and they must never share a state.
 */
export const STALL_AFTER_MS = 12_000;

/** How often the diagnostics counters are sampled (matches `startStats`). */
const STATS_SAMPLE_MS = 500;

/**
 * C20: absolute bound for one complete make-before-break replacement — capability mint,
 * connection/response head (`MseSession.start`) **and** the new session's first frame.
 *
 * C20-F2: the first-frame timer alone was not a bound: `start()` could await a response head
 * forever, leaving `replacing` true, the single above-budget reservation leaked and the drawer
 * unable to close. One deadline covers every phase, the same shape as the C16g codec probe.
 */
const REPLACEMENT_TIMEOUT_MS = 10_000;
/** Poll cadence of the replacement's decode readiness fallback (rVFC may be throttled). */
const REPLACEMENT_READY_POLL_MS = 100;

/**
 * C22: budget for the first real frame of a live session, counted from when the session exists.
 *
 * "First frame" is a property of a media session, not of the HTTP request that creates it: the
 * engine sends its `/api/stream.mp4` response headers only once its producer is up (the owner
 * measured ~10 s for a MISS login), so the first-frame clock must start when
 * `MseSession.start()` resolves and bytes can flow.
 */
const FIRST_FRAME_TIMEOUT_MS = 20_000;

/**
 * C22: bound for the phase *before* a session exists — media-response header wait plus
 * `MediaSource`/`SourceBuffer` setup inside `MseSession.start()`.
 *
 * It cannot be the first-frame budget: a slow engine start (the producer login) would spend it
 * before the first byte arrives and turn a working stream into a false `first_frame_timeout`.
 * It still must be bounded — a start that never answers would hold the tile's engine reader and
 * MSE slot forever — so the start phase gets its own, deliberately generous ceiling.
 */
const MSE_START_TIMEOUT_MS = 30_000;

export class TileController {
  private mse: MseSession | null = null;
  /** The active MSE session whose error is already being handled. */
  private failedMse: MseSession | null = null;
  private rtc: WebRtcSession | null = null;
  private audioRtc: WebRtcSession | null = null;
  private closed = false;
  private transport: PlaybackTransport | null = null;
  private fallbackCount = 0;
  private frames = 0;
  private firstFrameMs: number | null = null;
  private lastError: string | null = null;
  private terminated = false;
  private readerReopens = 0;
  private opens = 0;
  private opensOk = 0;
  private maxVideoWidth = 0;
  private maxVideoHeight = 0;
  private mediaSourceCreations = 0;
  private mseAttempts = 0;
  private mseFailures = 0;
  private firstFrameTimer: ReturnType<typeof setTimeout> | null = null;
  private video!: HTMLVideoElement;
  private rtcStream: MediaStream | null = null;
  private lastOrigin: string | null = null;
  private mseSlotOrigin: string | null = null;
  private mseSlotHeld = false;
  private capabilityExpiresAtMs: number | null = null;
  private statsTimer: ReturnType<typeof setInterval> | null = null;
  private reportTimer: ReturnType<typeof setInterval> | null = null;
  private muted: boolean;
  private audioState: "muted" | "playing" | "unavailable" = "muted";
  /** C16g: exhaustive reconnect budget; only a decoded frame resets it. */
  private readonly retry = new ReconnectBudget(MAX_LOCAL_RECONNECT_CYCLES);
  /** C16g: every timer this tile owns; `dispose()` on close/terminal leaves none firing. */
  private readonly timers = new TimerBag();
  /** C16g: the codec the core measured for this stream (null until `stream_open`). */
  private codec: StreamCodec | null = null;
  /** C16g: the MIME negotiation decision for this tile. */
  private decision: CodecDecision | null = null;
  /**
   * The diagnostics snapshot this controller last published into the E2E registry.
   *
   * Tracked by identity so a *stale* controller's `close()` cannot delete the entry a newer
   * controller for the same tile has published.
   */
  private publishedDiagnostics: TileDiagnostics | null = null;
  /** C17: the phase this controller last published (used to gate stall detection). */
  private phase: "idle" | NonNullable<TilePlaybackPatch["phase"]> = "idle";
  /** C17: whether the current session has presented at least one frame. */
  private sessionSawFrame = false;
  /** C17: last observed session-local frame count and when it last advanced. */
  private lastSessionFrame = 0;
  private lastFrameAt: number | null = null;
  /** C17: the stall state and how long frames have not advanced. */
  private stalled = false;
  private stallSeconds = 0;
  /** C20: replacement bookkeeping (make-before-break after an accepted SD seek/live). */
  private replacementInFlight = false;
  private replacements = 0;
  private lastReplacement: SessionReplacementOutcome | null = null;
  /** C21: attempts so far (swapped or not) and why the last one did not swap. */
  private replacementSeq = 0;
  private replacementReason: string | null = null;
  /** The staging `<video>` that receives the replacement session's frames. */
  private replacementVideo: HTMLVideoElement | null = null;
  /** C20-F2: the candidate session of an in-flight replacement (aborted on close/cancel). */
  private replacementCandidate: MseSession | null = null;
  /** C20-F2: resolves the in-flight replacement's races with an "aborted" sentinel. */
  private cancelReplacementWait: (() => void) | null = null;
  /**
   * C20-F1 invariant: the `<video>` element **Vue owns** for this tile.
   *
   * It is the restore target for every promotion/teardown path. It is only changed by
   * `rebindVideo()` (the component handed the controller a genuinely new element). Keeping it
   * separate from `this.video` is what makes repeated make-before-break swaps safe: a second
   * replacement must never treat the first replacement's staging element as the primary.
   */
  private vueVideo: HTMLVideoElement;
  /** The promoted staging element that currently displays the picture (null = Vue element). */
  private promotedVideo: HTMLVideoElement | null = null;

  constructor(private readonly options: ControllerOptions) {
    this.video = options.video;
    this.vueVideo = options.video;
    this.muted = options.muted;
    this.syncDiagnostics();
  }

  /** Renders the patch and republishes the E2E diagnostic snapshot (no secrets). */
  private update(patch: TilePlaybackPatch): void {
    const phaseChanged = patch.phase !== undefined && patch.phase !== this.phase;
    if (patch.phase !== undefined) this.phase = patch.phase;
    this.options.onUpdate(patch);
    this.syncDiagnostics();
    // C17: publish a phase transition immediately instead of waiting for the next 2 s
    // statistics report, so the persisted lifecycle record never loses a short phase
    // (`connecting` → `ready`, `ready` → `stalled`) that happened between samples.
    if (phaseChanged) void this.reportStats();
  }

  private syncDiagnostics(): void {
    if (this.closed) return;
    const snapshot = this.diagnostics();
    // Remember which snapshot is ours: `close()` will only remove *that* one.
    this.publishedDiagnostics = snapshot;
    diagnosticsRegistry()[this.options.tileIndex] = snapshot;
  }

  /** Live element this controller is attached to (used by the store rebind invariant). */
  videoElement(): HTMLVideoElement {
    return this.video;
  }

  /** Whether this controller currently owns a live media session. */
  sessionOpen(): boolean {
    return !this.closed && !this.terminated && (this.video.srcObject !== null || this.video.src !== "");
  }

  /** Whether the controller was closed (the tile recreates a session after a core close). */
  isClosed(): boolean {
    return this.closed;
  }

  /**
   * Whether the tile reached a terminal error. A terminated controller has closed its
   * transport session (releasing the engine consumer and the MSE budget slot) but is kept
   * until the tile re-renders so the error state/diagnostics stay visible; the tile then
   * re-creates a fresh controller on an explicit retry.
   */
  isTerminated(): boolean {
    return this.terminated;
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
      readerReopens: this.readerReopens,
      opens: this.opens,
      opensOk: this.opensOk,
      videoWidth: this.video.videoWidth,
      videoHeight: this.video.videoHeight,
      maxVideoWidth: this.maxVideoWidth,
      maxVideoHeight: this.maxVideoHeight,
      mediaSourceCreations: this.mediaSourceCreations,
      bufferedSeconds: this.mse?.stats?.bufferedSeconds ?? 0,
      mseAttempts: this.mseAttempts,
      mseFailures: this.mseFailures,
      videoConnected: this.video.isConnected,
      videoDomIndex: Array.from(document.querySelectorAll("video")).indexOf(this.video),
      capabilityExpiresAtMs: this.capabilityExpiresAtMs,
      codec: this.codec?.family ?? "unknown",
      codecString: this.codec?.codecString ?? null,
      mseMime: this.decision?.mime ?? H264_BASELINE_MIME,
      codecProbed: this.codec?.probed ?? false,
      reconnectAttempts: this.retry.used,
      stalled: this.stalled,
      stallSeconds: this.stallSeconds,
      phase: this.phase,
      replacements: this.replacements,
      lastReplacement: this.lastReplacement,
      replacing: this.replacementInFlight,
    };
  }

  /** C16g: the MIME this tile negotiated (diagnostics/E2E only). */
  negotiatedMime(): string {
    return this.decision?.mime ?? H264_BASELINE_MIME;
  }

  /** C16g: the codec family the core measured for this stream. */
  negotiatedCodec(): string {
    return this.codec?.family ?? "unknown";
  }

  /** C16g: whether this tile reached the terminal "codec unsupported" state. */
  codecUnsupported(): boolean {
    return this.decision?.kind === "unsupported";
  }

  /**
   * Opens the tile: capability → stream_open (which carries the measured codec) → codec
   * negotiation → MSE (or the fault-injected fallback).
   */
  /**
   * C16g/C22: (re)arms the frame watchdog for the active transport.
   *
   * `timeoutMs` separates the two phases an MSE attempt has: while `MseSession.start()` is still
   * running (capability → fetch → response head → SourceBuffer) the start budget applies, and
   * once the session is live this is re-armed with the first-frame budget so the clock starts
   * when bytes can actually flow.
   */
  private armFirstFrameWatchdog(timeoutMs: number = FIRST_FRAME_TIMEOUT_MS): void {
    this.clearFirstFrameWatchdog();
    this.firstFrameTimer = setTimeout(() => {
      this.firstFrameTimer = null;
      // C22-R04: the deadline is per **attempt**, not per tile lifetime. The tile keeps
      // `firstFrameMs` as "ever observed", so deciding from it made every later attempt whose
      // headers never arrive a silent no-op and left the tile `connecting` forever.
      if (this.closed || this.terminated || this.sessionSawFrame) return;
      // No decoded frame within the bound for the *active* transport: treat it as a transient
      // media failure so the tile reconnects with a fresh capability instead of waiting
      // forever. Dispatching by transport matters: an MSE watchdog that survived into the
      // WebRTC fallback used to kill a healthy fallback just as it started (C08b-R01).
      // The bound is deliberately generous: on a 9-up grid the engine can take ~7-8 s to
      // deliver the first keyframe (six-connection budget, synthetic GOP), so a tighter
      // bound turns normal recovery into a fallback stampede.
      if (this.transport === "webrtc") {
        void this.onRtcError("first_frame_timeout").catch(() => undefined);
      } else {
        void this.onMseError("first_frame_timeout").catch(() => undefined);
      }
    }, timeoutMs);
  }

  private clearFirstFrameWatchdog(): void {
    if (this.firstFrameTimer !== null) {
      clearTimeout(this.firstFrameTimer);
      this.firstFrameTimer = null;
    }
  }

  /** Re-attaches the live session to a replacement `<video>` node (C08-R10/C08b). */
  rebindVideo(video: HTMLVideoElement): void {
    if (this.closed || this.video === video) return;
    this.cancelReplacement();
    const previous = this.video;
    // C20-F1: a promoted replacement element is not owned by Vue. Re-attaching the tile to the
    // element the component handed back restores the Vue element, removes every staging element
    // and keeps one visible video (the MediaSource moves with `rebind`, no consumer is opened).
    const promoted = this.detachPromotedVideo();
    if (this.rtcStream) {
      previous.srcObject = null;
      previous.pause();
      previous.removeAttribute("src");
      previous.load();
    }
    this.vueVideo = video;
    this.video = video;
    if (this.rtcStream) {
      video.srcObject = this.rtcStream;
      void video.play().catch(() => undefined);
    }
    // The MSE session owns its element hand-off: it detaches the previous element, reuses the
    // same MediaSource through a fresh object URL and restarts only the reader.
    void this.mse?.rebind(video);
    if (promoted && promoted !== video) {
      try {
        promoted.remove();
      } catch {
        /* already detached */
      }
    }
    trace("rebind_video");
  }

  /** C20: whether a make-before-break replacement is currently in flight. */
  isReplacing(): boolean {
    return this.replacementInFlight;
  }

  /**
   * C20: replaces this tile's media session **make-before-break** on the same stream.
   *
   * Why this exists: `sd_seek` switches the camera's already-connected session from live to a
   * recording *in place*. The same MSE session/decoder then receives different content (the
   * owner's "picture got enlarged", cured only by disconnect/reconnect). A fresh consumer gets
   * a fresh init segment and decoder. But the engine tears the camera connection down when the
   * **last** consumer leaves, so the old consumer must stay attached until the new one has
   * presented a frame — never close-then-open.
   *
   * Sequence implemented here:
   *  1. reserve the bounded MSE replacement exception (only for a tile already holding a
   *     session; an unrelated sixth session is still refused by the normal budget);
   *  2. mint a fresh playback capability and start a new `MseSession` on a staging `<video>`
   *     that is composited over the stage at 1% opacity, so the old picture stays visible;
   *  3. wait (bounded) for the new session to present/decode its first frame;
   *  4. swap: promote the staging element, close the old session, release the exception;
   *  5. on any failure: close the new session, remove the staging element, keep the old
   *     picture displayed and report `failed` so the drawer can offer an honest retry.
   */
  async replaceSession(): Promise<SessionReplacementOutcome> {
    const outcome = await this.replaceSessionAttempt();
    // C21: every finished attempt (refused or skipped ones included) is reported at once, so
    // the core records its outcome without waiting for the next statistics tick. A closed
    // tile reports nothing; its teardown is the record.
    this.replacementSeq += 1;
    void this.reportStats();
    return outcome;
  }

  private async replaceSessionAttempt(): Promise<SessionReplacementOutcome> {
    if (this.closed || this.terminated) {
      this.lastReplacement = "skipped";
      this.replacementReason = "closed";
      return "skipped";
    }
    if (this.replacementInFlight) {
      this.lastReplacement = "refused";
      this.replacementReason = "busy";
      return "refused";
    }
    const active = this.mse;
    if (this.transport !== "mse" || !active || !this.mseSlotHeld || !this.mseSlotOrigin) {
      // The decoder replacement applies to live MSE/MISS consumers. See the limits in
      // docs/storage/recording-and-sd.md.
      this.lastReplacement = "skipped";
      this.replacementReason = "no_session";
      return "skipped";
    }
    if (this.failedMse === active) return this.replacementFailed("recovering");
    const origin = this.mseSlotOrigin;
    if (!acquireMseReplacementSlot(origin, true)) {
      this.lastReplacement = "refused";
      this.replacementReason = "budget";
      trace(`replace_refused tile=${this.options.tileIndex}`);
      return "refused";
    }
    this.replacementInFlight = true;
    trace(`replace_start tile=${this.options.tileIndex}`);
    const deadline =
      performance.now() + (this.options.replacementTimeoutMs ?? REPLACEMENT_TIMEOUT_MS);
    let cancelled = false;
    const cancel = new Promise<"aborted">((resolve) => {
      this.cancelReplacementWait = () => {
        cancelled = true;
        resolve("aborted");
      };
    });
    let session: MseSession | null = null;
    let staging: HTMLVideoElement | null = null;
    let keep = false;
    try {
      staging = this.createReplacementVideo();
      if (!staging) return this.replacementFailed("no_stage");
      const minted = await this.raceReplacement(this.mint("playback"), deadline, cancel);
      if (minted.kind !== "value") {
        return this.replacementFailed(
          cancelled || minted.kind === "aborted" ? "cancelled" : "mint_timeout",
        );
      }
      if (cancelled || this.mse !== active) return this.replacementFailed("cancelled");
      const token = minted.value;
      let candidateFailed = false;
      let candidateMime: string | null = null;
      let settleFirstFrame: ((outcome: "frame" | "error") => void) | null = null;
      const firstFrame = new Promise<"frame" | "error">((resolve) => {
        settleFirstFrame = resolve;
      });
      const candidate = new MseSession(staging, {
        onFirstFrame: () => settleFirstFrame?.("frame"),
        onError: (stage, status) => {
          if (this.mse === candidate) {
            void this.onMseError(stage, status);
          } else if (this.replacementCandidate === candidate) {
            candidateFailed = true;
            settleFirstFrame?.("error");
          }
        },
        // C22-R05: capture the candidate's announcement for the promotion step. It must not be
        // adopted while it is still staging (the old picture is the displayed one), but the
        // recording/mode it replaces may carry a different codec than the live session.
        onMime: (mime) => {
          candidateMime = mime;
        },
        onMediaSourceCreated: () => {
          this.mediaSourceCreations += 1;
        },
      });
      session = candidate;
      this.replacementCandidate = candidate;
      // C20-F2: `start()` is raced against the one absolute deadline too. An engine that
      // accepts the connection and never sends response headers used to hang here forever.
      const started = await this.raceReplacement(
        candidate
          .start({
            engineOrigin: origin,
            streamId: this.options.streamId,
            token,
            mint: () => this.mint("playback"),
            // C22: a replacement session reads the MIME from the stream response as well; the
            // live session's MIME is the honest declared value here (diagnostics only).
            mime: this.mse?.mime ?? this.measuredMime(),
          })
          .then(() => "started" as const)
          .catch(() => "error" as const),
        deadline,
        cancel,
      );
      if (started.kind !== "value" || started.value !== "started") {
        return this.replacementFailed(
          cancelled || started.kind === "aborted"
            ? "cancelled"
            : started.kind === "timeout"
              ? "start_timeout"
              : "start_error",
        );
      }
      if (cancelled || this.mse !== active) return this.replacementFailed("cancelled");
      const outcome = await this.waitForReplacementFrame(staging, firstFrame, deadline, cancel);
      // A frame can already be queued when the candidate errors or is cancelled. Check
      // the current state before allowing it to take ownership of the tile.
      if (cancelled || this.mse !== active) return this.replacementFailed("cancelled");
      if (candidateFailed) return this.replacementFailed("candidate_error");
      if (outcome !== "frame") return this.replacementFailed("no_frame");
      this.promoteReplacement(staging, candidate, candidateMime);
      keep = true;
      this.lastReplacement = "swapped";
      this.replacementReason = null;
      this.replacements += 1;
      trace(`replace_swapped tile=${this.options.tileIndex}`);
      return "swapped";
    } catch {
      return this.replacementFailed("exception");
    } finally {
      this.replacementInFlight = false;
      this.cancelReplacementWait = null;
      this.replacementCandidate = null;
      releaseMseReplacementSlot(origin);
      if (!keep) {
        session?.close();
        this.discardReplacementVideo(staging);
      }
      this.syncDiagnostics();
    }
  }

  /**
   * C20-F2: public abort for a replacement (caller close, engine restart/logout invalidation).
   *
   * It closes the candidate (aborting its HTTP reader) and resolves the in-flight races so
   * `replaceSession()` takes its failure path, releases the above-budget reservation and keeps
   * the old picture. Safe to call at any time and idempotent.
   */
  cancelReplacement(): void {
    if (!this.replacementInFlight) return;
    trace(`replace_cancel tile=${this.options.tileIndex}`);
    this.cancelReplacementWait?.();
    this.replacementCandidate?.close();
  }

  /** C20-F2: one failure exit that keeps the old picture and records why. */
  private replacementFailed(reason: string): SessionReplacementOutcome {
    this.replacementReason = reason;
    if (this.closed || this.terminated) {
      this.lastReplacement = "skipped";
      return "skipped";
    }
    trace(`replace_failed tile=${this.options.tileIndex} reason=${reason}`);
    this.lastReplacement = "failed";
    return "failed";
  }

  /** C20-F2: races one replacement stage against the absolute deadline and the abort signal. */
  private raceReplacement<T>(
    promise: Promise<T>,
    deadline: number,
    cancel: Promise<"aborted">,
  ): Promise<{ kind: "value"; value: T } | { kind: "timeout" } | { kind: "aborted" }> {
    let timer: ReturnType<typeof setTimeout> | null = null;
    const timeout = new Promise<{ kind: "timeout" }>((resolve) => {
      timer = setTimeout(() => resolve({ kind: "timeout" }), Math.max(0, deadline - performance.now()));
    });
    return Promise.race([
      promise.then((value) => ({ kind: "value" as const, value })),
      timeout,
      cancel.then(() => ({ kind: "aborted" as const })),
    ]).finally(() => {
      if (timer !== null) clearTimeout(timer);
    });
  }

  /**
   * C20: waits for the replacement to present (or at least decode) its first frame.
   *
   * `requestVideoFrameCallback` is the primary signal; a ready-state/videoWidth poll covers a
   * staging element the compositor may throttle while the old, fully opaque picture still
   * covers it. The whole wait is bounded by the replacement's absolute deadline and aborts when
   * the authored request is cancelled/closed.
   */
  private waitForReplacementFrame(
    video: HTMLVideoElement,
    firstFrame: Promise<"frame" | "error">,
    deadline: number,
    cancel: Promise<"aborted">,
  ): Promise<"frame" | "error" | "timeout" | "aborted"> {
    return new Promise((resolve) => {
      let settled = false;
      const finish = (outcome: "frame" | "error" | "timeout" | "aborted"): void => {
        if (settled) return;
        settled = true;
        clearInterval(poll);
        clearTimeout(timer);
        resolve(outcome);
      };
      const poll = setInterval(() => {
        if (video.readyState >= 2 && video.videoWidth > 0) finish("frame");
      }, REPLACEMENT_READY_POLL_MS);
      const timer = setTimeout(
        () => finish("timeout"),
        Math.max(0, deadline - performance.now()),
      );
      void firstFrame.then(finish);
      void cancel.then(() => finish("aborted"));
    });
  }

  /**
   * C20: creates the staging element over the tile's stage.
   *
   * It is fully in the render tree (so the decoder really presents frames) but composited at
   * 1% opacity above the old picture: the owner keeps seeing the old picture until the swap,
   * while the new session is not an occluded/hidden video the compositor could throttle.
   */
  private createReplacementVideo(): HTMLVideoElement | null {
    const stage = this.video.parentElement;
    if (!stage) return null;
    const replacement = document.createElement("video");
    replacement.muted = true;
    replacement.autoplay = true;
    replacement.playsInline = true;
    replacement.setAttribute("aria-hidden", "true");
    replacement.className = "tile__video tile__video--replacement";
    replacement.style.position = "absolute";
    replacement.style.inset = "0";
    replacement.style.width = "100%";
    replacement.style.height = "100%";
    replacement.style.objectFit = "contain";
    replacement.style.background = "#000";
    replacement.style.display = "block";
    replacement.style.zIndex = "2";
    replacement.style.opacity = "0.01";
    stage.appendChild(replacement);
    this.replacementVideo = replacement;
    return replacement;
  }

  /** C20: removes a staging element that never became the tile's session. */
  private discardReplacementVideo(video: HTMLVideoElement | null): void {
    if (video) {
      try {
        video.remove();
      } catch {
        /* already detached */
      }
    }
    if (this.replacementVideo === video) this.replacementVideo = null;
  }

  /**
   * C20: promotes the staging element to the tile's visible session and closes the old one.
   *
   * The `data-testid` always moves from the **Vue-owned** element to the new staging element, so
   * exactly one visible video owns the tile identity after any number of swaps. The previous
   * promoted staging element (if any) is removed here — it is no longer displayed and must not
   * accumulate in the stage. The Vue element stays hidden but restorable; `detachPromotedVideo`
   * always restores it. The old session is closed **last**, after the new one has a frame.
   */
  private promoteReplacement(
    staging: HTMLVideoElement,
    session: MseSession,
    announcedMime: string | null = null,
  ): void {
    const previousSession = this.mse;
    const previousPromoted = this.promotedVideo;
    staging.style.opacity = "1";
    staging.style.display = "block";
    const testId = this.vueVideo.getAttribute("data-testid") ?? `tile-video-${this.options.tileIndex}`;
    staging.setAttribute("data-testid", testId);
    this.hideVueElement();
    // The previously promoted element is no longer the displayed picture: remove it instead of
    // leaving a growing chain of hidden `<video>`s in the stage (C20-F1).
    if (previousPromoted) {
      try {
        previousPromoted.remove();
      } catch {
        /* already detached */
      }
    }
    this.promotedVideo = staging;
    this.video = staging;
    this.mse = session;
    this.replacementVideo = null;
    // C22-R05/R08: adopt the promoted session's **announced** MIME (never the getter's default
    // fallback — a promotion only happens after a successful start, so an announcement exists).
    const announced = announcedMime ?? session.announcedMime();
    if (announced) this.adoptStreamMime(announced);
    // Restart the stall watch for the new decoder's frame counter. Its first frame has
    // already arrived, so publish recovery if the previous picture was stalled.
    this.resetSessionWatch();
    if (this.phase === "stalled") this.update({ phase: "ready", playing: true, stallSeconds: 0 });
    previousSession?.close();
  }

  /** C20-F1: hides the Vue-owned element while a promoted staging element displays the picture. */
  private hideVueElement(): void {
    const vue = this.vueVideo;
    vue.removeAttribute("data-testid");
    vue.style.display = "none";
  }

  /** C20-F1: restores the Vue-owned element to the state its component expects. */
  private restoreVueElement(): void {
    const vue = this.vueVideo;
    vue.style.display = "";
    vue.style.opacity = "";
    vue.style.zIndex = "";
    if (!vue.getAttribute("data-testid")) {
      vue.setAttribute("data-testid", `tile-video-${this.options.tileIndex}`);
    }
  }

  /**
   * C20: returns the tile to the Vue-owned `<video>` element and removes the promoted staging
   * element. Returns the element that must be detached (if any) so callers can remove it after
   * the MediaSource move. Idempotent: calling it with no promoted element is a no-op.
   */
  private detachPromotedVideo(): HTMLVideoElement | null {
    const promotedElement = this.promotedVideo;
    this.promotedVideo = null;
    this.restoreVueElement();
    this.video = this.vueVideo;
    return promotedElement;
  }

  async open(): Promise<void> {
    // A closed controller never resurrects: `attachController` may hand a redundant controller
    // to the store and discard it, and a resurrected open() would leak an MSE connection slot
    // and an engine consumer that nothing owns.
    if (this.closed) return;
    // C17: every open starts a fresh stall watch; a previous session's frame count must not
    // make a brand-new session look frozen (or look alive).
    this.resetSessionWatch();
    const origin = this.options.engineOrigin();
    if (origin && this.lastOrigin && origin !== this.lastOrigin) {
      // Engine restart: the old consumer/budget does not apply to the new port.
      this.retry.reset();
      this.fallbackCount = 0;
      // The measured codec belonged to the old engine instance as well.
      this.codec = null;
      this.decision = null;
    }
    this.lastOrigin = origin ?? this.lastOrigin;
    trace(`open tile=${this.options.tileIndex} stream=${this.options.streamId}`);
    this.closed = false;
    this.opens += 1;
    this.update({ phase: "connecting", transport: null, errorCode: null, playing: false });
    if (!origin) {
      this.fail(
        new IpcFailure({
          code: "unavailable",
          detail: { component: "engine_supervisor", reason: "unreachable" },
        }),
      );
      return;
    }
    // Reserve the MSE connection synchronously here, before the first await, so the transport
    // of a freshly mounted grid is deterministic (slot order) instead of racing the IPC mints.
    // MSE is the primary transport, but WebView2 allows only six concurrent HTTP/1.1
    // connections per engine origin (measured; see `MSE_MAX_SESSIONS_PER_ORIGIN`). One socket
    // is kept free for WebRTC signalling/reader recovery, so tiles beyond the budget use the
    // permitted WebRTC transport instead of queueing an MSE request forever.
    //
    // C16g: the pre-check no longer probes the hard-coded H.264 MIME. The measured codec is
    // not known until `stream_open` answers, so MSE capability is confirmed there; a tile
    // that reserves a slot and then finds its codec undecodable goes terminal and releases
    // the slot instead of opening a SourceBuffer nobody can decode.
    const transport: PlaybackTransport =
      MseSession.supported() && this.acquireMseSlot(origin) ? "mse" : "webrtc";
    trace(`transport=${transport} mse=${this.mseSlotHeld} tile=${this.options.tileIndex}`);
    let token: string;
    try {
      token = await this.mint("playback");
      trace("mint_ok");
    } catch (error) {
      trace(`mint_fail ${String(error)}`);
      this.fail(error);
      return;
    }
    // C22-R04: a close()/terminal during the mint must not start a media session.
    if (this.closed || this.terminated) return;
    let opened: StreamOpened | null = null;
    try {
      opened = await this.options.ipc.call("stream_open", {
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
    // C22-R04: a close()/terminal during `stream_open` must not start media playout either.
    if (this.closed || this.terminated) return;
    // C16g: the core measured this stream's codec from the engine's own `Content-Type`.
    // Negotiate the MIME *before* any MediaSource exists — MSE requires the exact MIME at
    // `addSourceBuffer`, which happens before the first media byte.
    const openedCodec = opened?.codec ?? null;
    this.codec = openedCodec;
    if (transport === "mse") {
      this.decision = negotiateMime(openedCodec);
      // C22: only a real measurement may pre-decide the outcome. `probed: false` means the
      // core's bounded probe timed out and `mseMime` is the historical default, not a fact
      // about this stream — condemning it here is what sent the owner's H.265 camera into the
      // reconnect storm. In that case the stream's own `Content-Type` decides (see `mse.ts`).
      if (openedCodec?.probed === true && this.decision.kind === "unsupported") {
        // Terminal, honest state: never enter the reconnect loop for a codec this runtime
        // cannot decode (the owner's "一直重连中" symptom).
        this.terminalCodecUnsupported(this.decision);
        return;
      }
    } else {
      // WebRTC carries H.264; the measured codec is still reported for UI/diagnostics.
      this.decision = { kind: "open", mime: H264_BASELINE_MIME, family: openedCodec?.family ?? "unknown" };
    }
    this.transport = transport;
    this.update({
      transport,
      phase: "connecting",
      codec: openedCodec?.family ?? null,
    });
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
    // C22-R04: an in-flight start that was closed/terminated must not start the statistics
    // intervals: a terminated/closed tile would keep two timers alive and report forever.
    if (this.closed || this.terminated) return;
    this.startStats();
  }

  /** Reserves the tile's long-lived MSE connection slot (idempotent per origin). */
  private acquireMseSlot(origin: string): boolean {
    if (this.mseSlotHeld && this.mseSlotOrigin === origin) return true;
    this.releaseMseSlot();
    if (!acquireMseSessionSlot(origin)) return false;
    this.mseSlotOrigin = origin;
    this.mseSlotHeld = true;
    return true;
  }

  /** Releases the tile's MSE connection slot (safe to call repeatedly). */
  private releaseMseSlot(): void {
    if (!this.mseSlotHeld || !this.mseSlotOrigin) return;
    releaseMseSessionSlot(this.mseSlotOrigin);
    this.mseSlotOrigin = null;
    this.mseSlotHeld = false;
  }

  private closeMseSession(): void {
    const session = this.mse;
    this.mse = null;
    this.failedMse = null;
    session?.close();
  }

  /** Closes the tile; idempotent and leaves no engine consumer/peer behind. */
  async close(): Promise<void> {
    if (this.closed) return;
    const wasTerminated = this.terminated;
    this.closed = true;
    // C22-R04: the watchdog is a timer like any other — a closed tile must not leave it armed
    // (it used to keep a `setTimeout` alive after teardown).
    this.clearFirstFrameWatchdog();
    // C16g: no timer may outlive the tile. Draining here (before any await) means a queued
    // reconnect wake-up can never resurrect a session that this close() already tore down.
    this.timers.dispose();
    this.releaseMseSlot();
    this.stopStats();
    this.cancelReplacement();
    this.closeMseSession();
    // Remove the promoted element and restore the element owned by Vue for later controllers.
    const promoted = this.detachPromotedVideo();
    if (promoted) {
      try {
        promoted.remove();
      } catch {
        /* already detached */
      }
    }
    this.discardReplacementVideo(this.replacementVideo);
    this.rtc?.close();
    this.rtc = null;
    this.audioRtc?.close();
    this.audioRtc = null;
    if (!wasTerminated) {
      try {
        await this.options.ipc.call("stream_close", { tile: this.options.tileIndex });
      } catch {
        /* teardown is best effort; the core also closes on shutdown */
      }
    }
    // A closed controller must never look decoded — but only drop *our own* entry. A tile that
    // was stopped and restarted replaces the registry slot with a fresh controller while the
    // old one is still awaiting `stream_close`; deleting unconditionally erased the live
    // controller's diagnostics and made a working tile look like it had none.
    if (diagnosticsRegistry()[this.options.tileIndex] === this.publishedDiagnostics) {
      delete diagnosticsRegistry()[this.options.tileIndex];
    }
    this.publishedDiagnostics = null;
    // A terminal tile keeps showing its error; a normal close reports `stopped`.
    this.update(wasTerminated ? { playing: false } : { playing: false, phase: "stopped" });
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

  /**
   * Explicit reconnect command path with a bounded, exhaustible budget (C16g).
   *
   * Why this cannot loop forever: the allowance comes from [`ReconnectBudget`], which only a
   * **decoded frame** refills. The core's plan (`stream_reconnect`) is still honoured as the
   * delay authority, but it can no longer *extend* the budget: every attempt the core grants
   * is an attempt this tile spends, so `MAX_LOCAL_RECONNECT_CYCLES` failures without a frame
   * always end in `terminal`, whatever the core answers. Previously each successful
   * `stream_open` gave the core a fresh session handle, its attempt counter restarted, and a
   * permanently broken stream produced 231 `open()` cycles (the observed loop).
   */
  async reconnect(): Promise<void> {
    if (this.closed || this.terminated) return;
    this.failedMse = this.mse;
    this.cancelReplacement();
    const decision = this.retry.next();
    if (decision.kind === "terminal") {
      // Spend the last attempt on an honest terminal state, not on another open().
      this.terminal("reconnect_exhausted");
      return;
    }
    let planDelay: number | null = null;
    try {
      const plan = await this.options.ipc.call("stream_reconnect", { tile: this.options.tileIndex });
      if (plan.terminal) {
        this.terminal("reconnect_exhausted");
        return;
      }
      if (Number.isFinite(plan.delayMs) && plan.delayMs > 0) planDelay = plan.delayMs;
    } catch {
      /* the core may not know the tile yet; the renderer's own backoff applies */
    }
    if (this.closed || this.terminated) return;
    // The core's delay is authoritative when it has one, but it is capped by the renderer's
    // own bounded backoff so a core that answers a huge delay cannot park the tile.
    const delay = Math.min(planDelay ?? decision.delayMs, 8000);
    this.update({ phase: "reconnecting", errorCode: null, attempt: decision.attempt });
    trace(
      `reconnect tile=${this.options.tileIndex} attempt=${decision.attempt}/${MAX_LOCAL_RECONNECT_CYCLES} delay=${delay}`,
    );
    await this.sleepWhileOpen(delay);
    if (this.closed || this.terminated) return;
    this.closeMseSession();
    this.rtc?.close();
    this.rtc = null;
    // The reconnect re-selects the transport, so the old MSE connection reservation must be
    // released first (it may legitimately come back as WebRTC if the budget is taken).
    this.releaseMseSlot();
    await this.open();
  }

  /**
   * Waits `ms` without leaving a timer behind after teardown.
   *
   * A plain `sleep()` would resolve into a callback that still runs after `close()`; this
   * registers the wake-up with the tile's [`TimerBag`], which `dispose()` drains, and also
   * publishes the attempt counter so the tile shows "reconnecting (attempt n)" honestly.
   */
  private sleepWhileOpen(ms: number): Promise<void> {
    return new Promise((resolve) => {
      // Teardown releases the waiter instead of leaving it pending: a cancelled backoff must
      // unwind this await, and the caller then sees `closed`/`terminated` and stops.
      const release = this.timers.onDispose(resolve);
      this.timers.schedule(() => {
        release();
        resolve();
      }, ms);
      // Progress tick: the UI keeps saying *which* attempt it is on instead of a frozen
      // "reconnecting" that looks identical to an endless loop.
      let elapsed = 0;
      const tick = (): void => {
        elapsed += RECONNECT_ATTEMPT_TICK_MS;
        if (this.closed || this.terminated || elapsed >= ms) return;
        this.timers.schedule(tick, RECONNECT_ATTEMPT_TICK_MS);
      };
      if (ms > RECONNECT_ATTEMPT_TICK_MS) this.timers.schedule(tick, RECONNECT_ATTEMPT_TICK_MS);
    });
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

  /**
   * C22-R05: adopts a MIME announced by the stream's own media response.
   *
   * The announcement is a measurement and wins over a missing (`probed: false`) or stale /
   * conflicting `stream_open` value: it is the codec of the bytes that actually arrive. Called
   * as soon as the response head is validated (before the SourceBuffer exists and before any
   * append, so even a synchronous first-append failure is classified correctly), again after
   * `start()` as an idempotent fallback, and when a replacement candidate is promoted (the
   * replacement may carry a different codec than the live session).
   */
  private adoptStreamMime(mime: string): void {
    if (this.closed || this.terminated) return;
    const observed = streamCodecFromMime(mime);
    if (!observed) return;
    this.codec = observed;
    this.decision = { kind: "open", mime, family: observed.family };
    this.syncDiagnostics();
  }

  /**
   * C22: the MIME the core actually **measured** for this stream, or `undefined`.
   *
   * `probed: false` means the core could not ask the engine in time and `mseMime` is the
   * historical H.264 default — a default is not a measurement, so the session must not be
   * told to trust it. The media response's own `Content-Type` decides in that case.
   */
  private measuredMime(): string | undefined {
    if (this.codec?.probed !== true || !this.codec.codecString) return undefined;
    return this.codec.mseMime;
  }

  private async startMse(token: string): Promise<void> {
    this.resetSessionWatch();
    this.mseAttempts += 1;
    // C22: the session does not exist yet, so this only bounds the start phase (capability is
    // already minted; the engine's response head may take long because it answers only once its
    // producer is up). The first-frame budget is armed again below, once the session is live.
    this.armFirstFrameWatchdog(MSE_START_TIMEOUT_MS);
    const origin = this.originOrFail();
    const session = new MseSession(this.video, {
      onFirstFrame: (elapsed) => {
        // C20-F1 race guard: an old session that is superseded by a promoted replacement must
        // never drive the tile's state (its close is asynchronous from the decoder's view).
        if (this.closed || this.mse !== session) return;
        this.clearFirstFrameWatchdog();
        // C22-R04: this attempt has delivered a frame; the watchdog must never fire for it.
        this.sessionSawFrame = true;
        // C16g: only a decoded frame proves the stream works, so only a decoded frame may
        // refill the reconnect budget.
        this.retry.onDecodedFrame();
        if (this.firstFrameMs === null) this.firstFrameMs = elapsed;
        this.update({
          phase: "ready",
          playing: true,
          firstFrameMs: this.firstFrameMs,
          codec: this.codec?.family ?? null,
        });
      },
      onError: (stage, status) => {
        // C20-F1 race guard: error recovery belongs to the session that is actually displayed.
        // After a promotion the old session is closed; a late callback must not reconnect or
        // fall back a tile that already shows the replacement picture.
        if (this.closed || this.mse !== session) return;
        void this.onMseError(stage, status);
      },
      // C22-R05: adopt the stream's announcement as soon as its headers are validated, i.e.
      // before the SourceBuffer exists and before any append can fail. Otherwise the first
      // synchronous append error (or any error before `start()` resolves) would still be
      // classified from the stale/missing `stream_open` probe and take the WebRTC fallback on
      // an H.265 stream.
      onMime: (mime) => this.adoptStreamMime(mime),
      onMediaSourceCreated: () => {
        this.mediaSourceCreations += 1;
      },
    });
    this.mse = session;
    if (faultInjection(this.options.tileIndex).forceMseFail) {
      trace(`injected tile=${this.options.tileIndex}`);
      await this.onMseError("injected", 503);
      return;
    }
    // One long-lived session: a single MediaSource + SourceBuffer and one unbounded reader.
    // The session keeps the MediaSource across reader reconnects and element rebinds.
    await session.start({
      engineOrigin: origin,
      streamId: this.options.streamId,
      token,
      mint: () => this.mint("playback"),
      // C22: only a measured MIME is declared. The session opens the SourceBuffer with the
      // MIME the media response itself announces (the engine sends its headers only after the
      // producer is up), so an unmeasured stream is still opened with its real codec.
      mime: this.measuredMime(),
    });
    // C22-R04: a closed/terminated controller must not publish `opensOk` or start intervals.
    if (this.closed || this.terminated) return;
    // C22: only a session that is still current and not already failed may publish what it
    // opened with. A failed start owns no tile state (recovery does).
    if (this.mse !== session || this.failedMse === session) {
      // Still count the attempt exactly like before (a resolved start is an `opensOk`).
      this.opensOk += 1;
      return;
    }
    // C22/C22-R05: the stream's announcement is the measurement of this attempt. It was already
    // adopted by the `onMime` hook when the response head was validated; this is the idempotent
    // fallback for a session whose head was delivered through another path. C22-R08: only an
    // actual announcement is adopted — `mime` would fall back to the historical H.264 default,
    // which is a name this stream never claimed.
    const announced = session.announcedMime();
    if (announced) this.adoptStreamMime(announced);
    // C22-R04: the first-frame clock starts now, and it is armed for every attempt that has not
    // seen a frame (a previous session's frame must not suppress it).
    if (!this.sessionSawFrame) this.armFirstFrameWatchdog();
    // A successful session start is the only thing that may legitimately create a MediaSource;
    // failed `open()` attempts (origin/mint/stream_open) must never inflate this counter
    // (C08b-R2-01: the invariant is `mediaSourceCreations === opensOk`, not `=== opens`).
    this.opensOk += 1;
  }

  private async startWebRtc(token: string): Promise<void> {
    this.resetSessionWatch();
    trace(`webrtc_start tile=${this.options.tileIndex}`);
    // Each transport attempt gets its own first-frame budget: the watchdog armed for the MSE
    // attempt that triggered the fallback must not fire against the fresh WebRTC session.
    this.armFirstFrameWatchdog();
    const rtc = new WebRtcSession({
      onError: (stage, status) => {
        void this.onRtcError(stage, status);
      },
      onTrack: (stream) => {
        this.clearFirstFrameWatchdog();
        // C22-R04: this attempt delivered media; the per-attempt watchdog must not fire.
        this.sessionSawFrame = true;
        this.rtcStream = stream;
        this.video.srcObject = stream;
        void this.video.play().catch(() => undefined);
        this.update({ phase: "ready", playing: true });
      },
    });
    this.rtc = rtc;
    await rtc.start(this.originOrFail(), this.options.streamId, token, ["video"]);
    // C22-R04: a teardown/terminal during the signalling must not publish an open session.
    if (this.closed || this.terminated) {
      rtc.close();
      return;
    }
    this.opensOk += 1;
  }

  private async onMseError(stage: string, status?: number): Promise<void> {
    const failed = this.mse;
    if (this.closed || this.terminated || !failed || this.failedMse === failed) return;
    this.failedMse = failed;
    // Recovery owns the tile now. A staged decoder must release its reader and cannot
    // promote alongside a reconnect or the WebRTC peer.
    this.cancelReplacement();
    this.mseFailures += 1;
    trace(`mse_error tile=${this.options.tileIndex} stage=${stage} status=${status ?? 0} fallback=${this.fallbackCount}`);
    this.lastError = `mse_${stage}${status ? `_${status}` : ""}`;
    if (stage === "codec") {
      // C16g: the MediaSource refused the MIME outright. A retry would make the identical
      // request, and WebRTC cannot carry HEVC either, so this is terminal — never a fallback
      // and never a reconnect. The message names the codec and the remedy.
      this.terminalCodecUnsupported(this.codecFailureDecision(failed));
      return;
    }
    if (status === 401 || status === 403) {
      // Token problem: refresh once, then terminal (never a fallback trigger). The MSE
      // connection reservation is kept: the retry reuses the same transport slot.
      try {
        const token = await this.mint("playback");
        if (this.closed || this.terminated || this.mse !== failed) return;
        this.closeMseSession();
        await this.startMse(token);
        return;
      } catch (error) {
        if (!this.closed && !this.terminated) this.fail(error);
        return;
      }
    }
    if (this.codec?.family === "h265" && this.codec.probed) {
      // C16g / ADR-0004 §5.2: WebView2's WebRTC receiver offers no H.265 codec and the
      // engine refuses to transcode, so the one permitted fallback cannot carry this stream.
      // Spending it would only burn the single fallback and then reconnect — the loop this
      // task exists to remove. A transient MSE failure on a measured H.265 stream therefore
      // stays on MSE under the bounded reconnect budget, and ends in a terminal state.
      this.lastError = `mse_${stage}`;
      await this.reconnect();
      return;
    }
    // Recoverable MSE-class failure: the single permitted WebRTC fallback.
    if (this.transport === "mse" && this.fallbackCount === 0) {
      this.fallbackCount = 1;
      this.transport = "webrtc";
      this.update({ transport: "webrtc", fallbackCount: 1, phase: "reconnecting" });
      this.closeMseSession();
      // WebRTC needs the engine socket the MSE reader held.
      this.releaseMseSlot();
      try {
        const token = await this.mint("playback");
        if (this.closed || this.terminated) return;
        trace("fallback_mint_ok");
        await this.options.ipc.call("stream_open", {
          streamId: this.options.streamId,
          tile: this.options.tileIndex,
          transport: "webrtc",
          muted: this.muted,
        });
        if (this.closed || this.terminated) return;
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
    trace(`rtc_error tile=${this.options.tileIndex} stage=${stage} status=${status ?? 0} fallback=${this.fallbackCount}`);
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
    if (code === "unavailable" || code === "internal") {
      // Engine down / auth required / a transient control-API failure (e.g. a truncated IPC
      // response under load): the bounded reconnect handles recovery; it must not kill a
      // tile that is only one retry away from decoding.
      void this.reconnect().catch(() => undefined);
      return;
    }
    this.terminal(code);
  }

  private terminal(code: string): void {
    if (this.closed) return;
    this.lastError = code;
    trace(`terminal tile=${this.options.tileIndex} code=${code} transport=${this.transport ?? "none"} fallback=${this.fallbackCount}`);
    // C08b-R04: a terminal tile must not keep an engine connection. Close the transport
    // sessions (reader included) and give the MSE budget slot back before publishing the
    // error; otherwise the tile can hold a sixth engine connection with no live session.
    this.cancelReplacement();
    this.closeMseSession();
    this.rtc?.close();
    this.rtc = null;
    this.audioRtc?.close();
    this.audioRtc = null;
    this.releaseMseSlot();
    this.stopStats();
    this.clearFirstFrameWatchdog();
    // C16g: a terminal tile has no pending wake-up. Without this a backoff timer scheduled
    // just before the error could fire afterwards and call open() again — the loop.
    this.timers.dispose();
    this.terminated = true;
    // Release the core's consumer even though the UI keeps the error tile.
    void this.options.ipc
      .call("stream_close", { tile: this.options.tileIndex })
      .catch(() => undefined);
    this.update({ phase: "error", errorCode: code, playing: false });
    this.options.onTerminal(code);
    this.diagnostics();
  }

  /**
   * C22: the terminal decision for a `codec`-stage failure.
   *
   * The MIME that failed can be the one the **stream itself** announced (the media response's
   * `Content-Type`), even when `stream_open` could not measure the codec (`probed: false`,
   * exactly the owner's 10 s MISS login). That announcement *is* a measurement of the
   * payload, so it is classified like a probed codec — which is what keeps the honest,
   * H.265-specific terminal message instead of a generic one.
   *
   * C22-R08: only an actual announcement counts. `MseSession.mime` falls back to the historical
   * H.264 default when nothing was announced (that fallback is what opened the failed attempt),
   * so reading it here used to blame H.264 for a response that carried no `Content-Type` at all.
   * With nothing announced and nothing measured the decision stays `family: "unknown"` and the
   * terminal publishes no codec, which is what makes the tile show the honest "no codec
   * information" hint instead of inventing one.
   */
  private codecFailureDecision(failed: MseSession): Extract<CodecDecision, { kind: "unsupported" }> {
    if (this.decision?.kind === "unsupported") return this.decision;
    const announced = failed.announcedMime();
    const observed = announced ? streamCodecFromMime(announced) : null;
    const negotiated = observed ? negotiateMime(observed) : null;
    if (negotiated?.kind === "unsupported") return negotiated;
    const family = observed?.family ?? this.codec?.family ?? "unknown";
    const codecString = observed?.codecString ?? (announced ? null : this.codec?.codecString) ?? null;
    return {
      kind: "unsupported",
      mime: observed?.mseMime ?? this.decision?.mime ?? H264_BASELINE_MIME,
      family,
      reason: family === "h265" ? "h265_no_os_decoder" : "codec_not_supported",
      codecString,
    };
  }

  /**
   * Terminal state for a codec this runtime cannot decode (C16g).
   *
   * This is the honest replacement for the endless reconnect: the payload is H.265, no
   * MediaSource on this machine can open it, and retrying changes nothing. The tile shows
   * `unsupported` with a message naming H.265 and what to do about it (install the OS HEVC
   * decoder / use a machine that has one), releases its engine consumer and MSE slot, and
   * schedules nothing.
   *
   * The `errorCode` vocabulary is deliberately distinct from a transient failure so the UI
   * never offers a "retry" that is guaranteed to fail identically.
   */
  private terminalCodecUnsupported(decision: Extract<CodecDecision, { kind: "unsupported" }>): void {
    if (this.closed) return;
    // Record the decision that produced the terminal state, so diagnostics/UI report the
    // same codec fact this method acted on (a `codec`-stage failure arrives with the
    // negotiation decision still set to `open`).
    this.decision = decision;
    const code =
      decision.reason === "h265_no_os_decoder" ? "codec_unsupported_h265" : "codec_unsupported";
    this.lastError = code;
    trace(
      // The code is part of the line so an evidence run can read the terminal decision from the
      // same record as the codec it refused (the diagnostics entry is removed when the store
      // detaches the terminated controller).
      `codec_unsupported tile=${this.options.tileIndex} code=${code} codec=${decision.codecString ?? decision.family} mime=${decision.mime}`,
    );
    // Release everything the tile held before it ever created a MediaSource.
    this.cancelReplacement();
    this.closeMseSession();
    this.rtc?.close();
    this.rtc = null;
    this.audioRtc?.close();
    this.audioRtc = null;
    this.releaseMseSlot();
    this.stopStats();
    this.clearFirstFrameWatchdog();
    this.timers.dispose();
    this.terminated = true;
    void this.options.ipc
      .call("stream_close", { tile: this.options.tileIndex })
      .catch(() => undefined);
    this.update({
      phase: "unsupported",
      errorCode: code,
      playing: false,
      // C22: when the stream's own `Content-Type` named the codec, that is what the tile
      // should say it cannot play. C22-R08: with nothing announced **and** nothing measured the
      // tile publishes no codec at all (`null`), never the "unknown" placeholder and never the
      // H.264 default — the no-codec hint is the honest message for that case.
      codec: decision.family === "unknown" ? null : decision.family,
    });
    this.options.onTerminal(code);
    this.diagnostics();
  }

  /**
   * C17: starts a fresh frame-progress watch for the session about to start.
   *
   * `frames`/`firstFrameMs` keep their historical "ever observed" meaning for the tile
   * statistics; stall detection uses session-local counters, so a reconnect never inherits
   * the previous session's frame count.
   */
  private resetSessionWatch(): void {
    this.sessionSawFrame = false;
    this.lastSessionFrame = 0;
    this.lastFrameAt = null;
    this.stalled = false;
    this.stallSeconds = 0;
  }

  /**
   * Frames the **current** session has presented.
   *
   * MSE exposes a session-local counter; WebRTC's per-peer `framesDecoded` is only available
   * through an async stats round-trip every 2 s, so the element's playback-quality counter is
   * used in the 500 ms sample. Both are reset by `resetSessionWatch()`.
   */
  private sessionFrameCount(): number {
    const mseFrames = this.mse?.stats.presentedFrames;
    if (typeof mseFrames === "number") return mseFrames;
    const quality = this.video.getVideoPlaybackQuality?.();
    if (quality && Number.isFinite(quality.totalVideoFrames)) return quality.totalVideoFrames;
    return 0;
  }

  /**
   * C17: the explicit stall state.
   *
   * A live stream presents frames continuously; when the session claims `ready` and the
   * session-local frame counter stops advancing for [`STALL_AFTER_MS`], the picture is
   * frozen even though every API still says the session is healthy. The tile then publishes
   * the distinct `stalled` phase (never `connecting`, never `error`) with the seconds since
   * the last frame and the last counters, and the shell logs it once.
   *
   * If frames resume the tile returns to `ready` and the shell logs the recovery, so a
   * transient freeze is visible in the record without needing a manual reconnect.
   */
  private checkStall(): void {
    if (this.closed || this.terminated) return;
    const now = performance.now();
    const frames = this.sessionFrameCount();
    if (frames > this.lastSessionFrame) {
      this.lastSessionFrame = frames;
      this.sessionSawFrame = true;
      this.lastFrameAt = now;
      if (this.stalled) {
        this.stalled = false;
        this.stallSeconds = 0;
        this.update({ phase: "ready", playing: true, stallSeconds: 0 });
      }
      return;
    }
    // "No frames yet" is the connecting/watchdog fault, not a stall.
    if (!this.sessionSawFrame || this.lastFrameAt === null) return;
    if (this.phase !== "ready" && this.phase !== "stalled") return;
    const idleMs = now - this.lastFrameAt;
    this.stallSeconds = Math.floor(idleMs / 1000);
    if (!this.stalled && idleMs >= STALL_AFTER_MS) {
      this.stalled = true;
      // C18 constraint (tile layout): a stalled tile must keep the **frozen frame** visible —
      // `.tile--playing` is what shows the stage — so `playing` stays true. The dishonest
      // part is the phase: the tile no longer claims to be healthy, the header says it is
      // stalled (with the seconds), and reconnect is always reachable in the toolbar.
      this.update({
        phase: "stalled",
        playing: true,
        frames: this.frames,
        stallSeconds: this.stallSeconds,
      });
    }
  }

  private startStats(): void {
    this.stopStats();
    this.statsTimer = setInterval(() => {
      const mseStats = this.mse?.stats;
      if (mseStats) {
        this.frames = Math.max(this.frames, mseStats.presentedFrames);
        this.maxVideoWidth = Math.max(this.maxVideoWidth, mseStats.width);
        this.maxVideoHeight = Math.max(this.maxVideoHeight, mseStats.height);
        this.readerReopens = Math.max(this.readerReopens, this.mse?.readerReopens ?? 0);
      }
      // C17: a transport-independent frame source. For WebRTC the session-local counter is
      // only refreshed by the 2 s stats round-trip; the element's playback-quality counter
      // advances per displayed frame, so stall detection does not have to wait for it.
      const qualityFrames = this.video.getVideoPlaybackQuality?.().totalVideoFrames;
      if (typeof qualityFrames === "number" && Number.isFinite(qualityFrames)) {
        this.frames = Math.max(this.frames, qualityFrames);
      }
      this.maxVideoWidth = Math.max(this.maxVideoWidth, this.video.videoWidth);
      this.maxVideoHeight = Math.max(this.maxVideoHeight, this.video.videoHeight);
      this.checkStall();
      this.update({
        frames: this.frames,
        transport: this.transport,
        audioState: this.muted ? "muted" : this.audioState,
        stallSeconds: this.stalled ? this.stallSeconds : 0,
      });
      this.diagnostics();
    }, STATS_SAMPLE_MS);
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
      // C17: attribute the sample to its tile and carry the renderer's own lifecycle facts.
      // The core persists the transitions and serves the latest sample per tile back through
      // `player_diagnostics`; without them a frozen picture had no record and no read path.
      tile: this.options.tileIndex,
      phase: this.phase,
      errorCode: safeCode(this.lastError),
      readerReopens: this.readerReopens,
      stalled: this.stalled,
      stallSeconds: this.stalled ? this.stallSeconds : null,
      transport: this.transport,
      firstFrameMs: this.firstFrameMs,
      presentedFrames: this.frames,
      decodedFrames: Math.max(rtcStats?.framesDecoded ?? 0, mseStats?.decodedFrames ?? 0),
      droppedFrames: mseStats?.droppedFrames ?? 0,
      width: rtcStats?.videoWidth || mseStats?.width || this.video.videoWidth || 0,
      height: rtcStats?.videoHeight || mseStats?.height || this.video.videoHeight || 0,
      // C20: the element's own natural size, independent of the transport counters. The core
      // logs a `video_size` event when this changes, which is what diagnoses an in-place SD
      // seek that repaints a differently sized recording into the same decoder.
      videoWidth: this.video.videoWidth,
      videoHeight: this.video.videoHeight,
      audioState: this.muted ? "muted" : this.audioState,
      audioEnergy: rtcStats?.audioEnergy ?? 0,
      capabilityExpiresAtMs: this.capabilityExpiresAtMs,
      fallbackCount: this.fallbackCount,
      // C21: the replacement outcome and why. The core records the attempt when the
      // sequence advances, so a swap that never happened is visible in the log.
      replacements: this.replacements,
      replacementSeq: this.replacementSeq,
      replacementResult: this.lastReplacement,
      replacementReason: this.replacementReason,
    };
    try {
      await this.options.ipc.call("report_player_stats", { stats });
    } catch {
      /* stats are local evidence; a rejected sample is never fatal for playback */
    }
    this.diagnostics();
  }
}


