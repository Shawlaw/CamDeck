/**
 * MSE (fMP4) playback module — the primary transport (ADR-0004 §3.2).
 *
 * The capability token is written only into the `X-CamDeck-Capability` request header; it
 * never appears in a URL, a log, a toast or persisted state. The engine page is a
 * different loopback port, so the request is cross-origin and the browser preflights it
 * with `OPTIONS`; the engine answers 204 with the exact app origin
 * (`Access-Control-Allow-Origin`) and `X-CamDeck-Capability` in `Allow-Headers`.
 *
 * Session lifetime (C08b): **one `MediaSource` and one append pipeline per player session.**
 * The engine serves `/api/stream.mp4` as a bounded segment when `duration` is given and as an
 * unbounded live stream when it is omitted, so the player opens one long-lived GET without
 * `duration` and appends every byte it reads into the same `SourceBuffer`. The MediaSource is
 * never re-created while the session is alive:
 *
 *  * an element swap (Vue re-creates the `<video>`) re-attaches the **same** MediaSource via a
 *    fresh object URL; only its `SourceBuffer` is re-added (WebView2 removes the buffer from
 *    the MediaSource when the element detaches — measured, see C08b evidence);
 *  * a dropped reader re-opens only the HTTP reader, never the MediaSource;
 *  * only `close()` (tile removal, stream switch, explicit teardown) tears the session down.
 *
 * The MIME is negotiated per stream (C16g): `start()` receives the MIME the core measured
 * from the engine's own `Content-Type`, so an H.265 (`hvc1…`) stream opens a MediaSource
 * that can actually decode the payload instead of a hard-coded `avc1` one.
 */

import { H264_BASELINE_MIME } from "./capabilities";

/**
 * The historical default MSE MIME (H.264 baseline).
 *
 * C16g: this is no longer the only MIME a session can use, and it is never assumed to
 * describe the stream. `MediaSource` must be created with a concrete MIME *before* any
 * media byte arrives, so the session opens the MIME the **core measured** for that stream
 * (see `capabilities.ts`); this constant remains the default/fallback name (an unmeasured
 * stream, or a test that does not negotiate).
 */
export const MSE_MIME = H264_BASELINE_MIME;
export const MSE_PATH = "/api/stream.mp4";
/**
 * WebView2 (Chromium) opens at most **6 concurrent HTTP/1.1 connections per origin** — measured
 * with 12 simultaneous `/api/stream.mp4` requests against the real engine: exactly 6 received a
 * response, 6 stayed queued forever (evidence `C08b/05_connection_limit_probe.json`). A live
 * 9-up grid therefore cannot hold nine long-lived fMP4 readers; a sixth reader would also starve
 * the `POST /api/webrtc` signalling socket of every fallback tile (observed: fallback tiles
 * stuck at 0 frames). One connection is kept free for signalling/reader reconnects, so at most
 * five tiles per engine origin use MSE; the remaining tiles use the permitted WebRTC transport.
 */
export const MSE_MAX_SESSIONS_PER_ORIGIN = 5;
/** Bounded reader-reconnect backoff after a transient end-of-response/network failure. */
export const MSE_READER_RETRY_MS = [250, 500, 1000, 2000] as const;
/** Pause reading the response above this queued-byte high-water mark (network backpressure). */
const QUEUE_HIGH_WATER_BYTES = 4 * 1024 * 1024;
/** Trim buffered history once this far behind the playhead (bounded MSE memory per tile). */
const BUFFER_TARGET_BEHIND_S = 45;
/** Keep this much history behind the playhead after a trim (never removes the playhead). */
const BUFFER_KEEP_BEHIND_S = 25;
const SOURCE_OPEN_TIMEOUT_MS = 8000;
const DRAIN_WAIT_TIMEOUT_MS = 2000;

export type MseStats = {
  presentedFrames: number;
  decodedFrames: number;
  droppedFrames: number;
  width: number;
  height: number;
  firstFrameMs: number | null;
  /** Seconds of decodable media currently buffered (diagnostics only, no secrets). */
  bufferedSeconds: number;
};

export type MseHooks = {
  onFirstFrame: (elapsedMs: number) => void;
  onError: (stage: string, status?: number) => void;
  /** A new MediaSource was created; the E2E requires this to stay 1 per live tile. */
  onMediaSourceCreated?: () => void;
};

export type MseStartOptions = {
  engineOrigin: string;
  streamId: string;
  /** Capability for the first request. Reader reopens mint a fresh one through `mint`. */
  token: string;
  /** Mints a fresh playback capability for a reader reopen (never logged). */
  mint: () => Promise<string>;
  /**
   * C16g: the MIME the core measured for **this stream** (`stream_open.codec.mseMime`).
   *
   * `MediaSource.addSourceBuffer` must be called before any media byte arrives, so this is
   * the only chance to open the right codec. Omitted → the historical H.264 default (a test
   * or an unmeasured stream), never a guess at H.265.
   */
  mime?: string;
};

function trace(message: string): void {
  if (import.meta.env.MODE === "test") return;
  const scope = globalThis as unknown as { __CAMDECK_OPEN_LOG__?: string[] };
  if (!scope.__CAMDECK_OPEN_LOG__) scope.__CAMDECK_OPEN_LOG__ = [];
  if (scope.__CAMDECK_OPEN_LOG__.length < 120) scope.__CAMDECK_OPEN_LOG__.push(`mse:${message}`);
}

/**
 * Live MSE sessions per engine origin. Tiles beyond `MSE_MAX_SESSIONS_PER_ORIGIN` use the
 * permitted WebRTC transport instead; releasing happens in every teardown path so a closed
 * tile frees its connection slot for the next one.
 */
const mseSessionSlots = new Map<string, number>();
/**
 * Replacement reservations above the budget (C20).
 *
 * Replacing a tile's session after an SD seek is make-before-break: the new consumer must
 * attach while the old one is still attached, so for a short window the tile holds **two**
 * reservations. This map counts those temporary extras so only one replacement per origin
 * can exist and the budget can never creep upward.
 */
const mseReplacementSlots = new Map<string, number>();

/** Reserves one long-lived MSE connection for `origin` (false when the budget is exhausted). */
export function acquireMseSessionSlot(origin: string): boolean {
  const active = mseSessionSlots.get(origin) ?? 0;
  if (active >= MSE_MAX_SESSIONS_PER_ORIGIN) return false;
  mseSessionSlots.set(origin, active + 1);
  return true;
}

/** Releases one long-lived MSE connection reservation (idempotent per controller). */
export function releaseMseSessionSlot(origin: string): void {
  const active = mseSessionSlots.get(origin) ?? 0;
  if (active <= 1) mseSessionSlots.delete(origin);
  else mseSessionSlots.set(origin, active - 1);
}

/**
 * C20: reserves the short-lived **replacement** slot for a tile that already holds a session
 * on `origin` (make-before-break after an accepted SD seek / return to live).
 *
 * Rules:
 *  * only a caller that already holds a session can use the exception (`holdsSession`);
 *    an unrelated extra session is still refused by [`acquireMseSessionSlot`];
 *  * at most **one** replacement above the budget exists per origin at a time, so the
 *    temporary count is bounded by `MSE_MAX_SESSIONS_PER_ORIGIN + 1`;
 *  * the caller must release the reservation exactly once after the swap (success or
 *    failure), returning the count to its baseline.
 */
export function acquireMseReplacementSlot(origin: string, holdsSession: boolean): boolean {
  if (!holdsSession) return false;
  const active = mseSessionSlots.get(origin) ?? 0;
  const reserved = mseReplacementSlots.get(origin) ?? 0;
  // Only one replacement may exceed the normal budget; a second concurrent attempt (for
  // another tile or a duplicate request) is refused instead of stacking.
  if (reserved > 0 || active > MSE_MAX_SESSIONS_PER_ORIGIN) return false;
  mseSessionSlots.set(origin, active + 1);
  mseReplacementSlots.set(origin, reserved + 1);
  return true;
}

/** Releases a replacement reservation obtained with [`acquireMseReplacementSlot`]. */
export function releaseMseReplacementSlot(origin: string): void {
  const reserved = mseReplacementSlots.get(origin) ?? 0;
  if (reserved > 0) {
    if (reserved <= 1) mseReplacementSlots.delete(origin);
    else mseReplacementSlots.set(origin, reserved - 1);
  }
  releaseMseSessionSlot(origin);
}

/** Test/diagnostics only: number of live MSE connection reservations for an origin. */
export function mseSessionSlotsInUse(origin: string): number {
  return mseSessionSlots.get(origin) ?? 0;
}

/** Test/diagnostics only: temporary replacement reservations above the budget. */
export function mseReplacementSlotsInUse(origin: string): number {
  return mseReplacementSlots.get(origin) ?? 0;
}

// Diagnostics-only read seam for the real-renderer harness: it needs to prove the budget
// exception is bounded and returns to its baseline, without exposing any media or token.
const diagnosticsScope = globalThis as unknown as {
  __CAMDECK_MSE_SLOTS__?: (origin: string) => number;
  __CAMDECK_MSE_REPLACEMENTS__?: (origin: string) => number;
};
if (diagnosticsScope.__CAMDECK_MSE_SLOTS__ === undefined) {
  diagnosticsScope.__CAMDECK_MSE_SLOTS__ = mseSessionSlotsInUse;
}
if (diagnosticsScope.__CAMDECK_MSE_REPLACEMENTS__ === undefined) {
  diagnosticsScope.__CAMDECK_MSE_REPLACEMENTS__ = mseReplacementSlotsInUse;
}

function waitForEvent(target: EventTarget, name: string, timeoutMs: number): Promise<boolean> {
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      target.removeEventListener(name, onEvent);
      resolve(false);
    }, timeoutMs);
    const onEvent = (): void => {
      clearTimeout(timer);
      target.removeEventListener(name, onEvent);
      resolve(true);
    };
    target.addEventListener(name, onEvent, { once: true });
  });
}

/**
 * Appends one continuous fMP4 response into one long-lived MediaSource.
 *
 * Append calls are serialized (`updateend`), the queue applies backpressure, quota errors
 * trim buffered history from the front (never at the playhead) and retry the same chunk, and
 * buffered history is trimmed so nine tiles stay well inside the MSE memory budget.
 */
export class MseSession {
  private closed = false;
  private options: MseStartOptions | null = null;
  private startedAt = 0;
  private firstFrameMs: number | null = null;
  private presented = 0;
  private decoded = 0;
  private dropped = 0;

  private mediaSource: MediaSource | null = null;
  private sourceBuffer: SourceBuffer | null = null;
  private objectUrl: string | null = null;

  private readerAbort: AbortController | null = null;
  private readerGeneration = 0;
  private readerEstablished = false;
  private readerReopenAttempt = 0;
  private firstReaderSettled: (() => void) | null = null;

  private queue: Uint8Array[] = [];
  private queuedBytes = 0;
  private drainWaiters: Array<() => void> = [];
  private retryChunk: Uint8Array | null = null;
  private needsSeekToBufferedStart = false;
  private trimPending = false;
  private lastTrimAt = 0;

  private rebinding = false;
  private pendingRebind: HTMLVideoElement | null = null;

  private frameGeneration = 0;
  private video: HTMLVideoElement;

  private creations = 0;
  private reopens = 0;
  private appendFailures = 0;
  private trims = 0;

  constructor(
    video: HTMLVideoElement,
    private readonly hooks: MseHooks,
  ) {
    this.video = video;
  }

  static supported(mime: string = MSE_MIME): boolean {
    return typeof MediaSource !== "undefined" && MediaSource.isTypeSupported(mime);
  }

  /** The MIME this session opened its one SourceBuffer with (C16g negotiation result). */
  get mime(): string {
    return this.options?.mime ?? MSE_MIME;
  }

  get stats(): MseStats {
    const quality = this.video.getVideoPlaybackQuality?.();
    let bufferedSeconds = 0;
    const buffer = this.sourceBuffer;
    if (buffer && this.mediaSource?.readyState === "open") {
      try {
        if (buffer.buffered.length > 0) {
          bufferedSeconds =
            buffer.buffered.end(buffer.buffered.length - 1) - buffer.buffered.start(0);
        }
      } catch {
        bufferedSeconds = 0;
      }
    }
    return {
      presentedFrames: this.presented,
      decodedFrames: quality?.totalVideoFrames ?? this.decoded,
      droppedFrames: quality?.droppedVideoFrames ?? this.dropped,
      width: this.video.videoWidth,
      height: this.video.videoHeight,
      firstFrameMs: this.firstFrameMs,
      bufferedSeconds,
    };
  }

  /** MediaSource objects created by this session (exactly 1 for a healthy live tile). */
  get mediaSourceCreations(): number {
    return this.creations;
  }

  /** HTTP reader reopens performed without replacing the MediaSource. */
  get readerReopens(): number {
    return this.reopens;
  }

  /** Serialized append failures (recovered quota trims are counted in `trimCount`). */
  get appendFailureCount(): number {
    return this.appendFailures;
  }

  /** Buffered-history trims (memory bound, not a session restart). */
  get trimCount(): number {
    return this.trims;
  }

  /**
   * Opens the session: creates the one MediaSource, adds its SourceBuffer and starts the
   * long-lived reader. Resolves once the first response is accepted (or after reporting a
   * failure through `onError`), so the controller can tell "playing" from "failed".
   */
  async start(options: MseStartOptions): Promise<void> {
    this.options = options;
    this.startedAt = performance.now();
    this.closed = false;
    this.attachFrameCallbacks();
    try {
      const mediaSource = new MediaSource();
      this.mediaSource = mediaSource;
      this.creations += 1;
      this.hooks.onMediaSourceCreated?.();
      trace("media_source_created");
      this.installMediaSourceHandlers(mediaSource);
      this.objectUrl = URL.createObjectURL(mediaSource);
      this.video.src = this.objectUrl;
      // Do not await play(): with an empty MediaSource the promise stays pending until the
      // first data is appended, and awaiting it here would delay the reader below.
      void this.video.play().catch(() => undefined);
      this.sourceBuffer = await this.openSourceBuffer(mediaSource);
      trace("source_open");
    } catch (error) {
      trace(`startup_fail ${String(error)}`);
      // A MIME this MediaSource refuses is not a transient startup failure: reporting it as
      // `media_source` would let the controller fall back and retry forever (C16g).
      const message = error instanceof Error ? error.message : "";
      const stage = message === "mime_not_supported" ? "codec" : "media_source";
      if (!this.closed) this.hooks.onError(stage);
      return;
    }
    await new Promise<void>((resolve) => {
      this.firstReaderSettled = resolve;
      void this.runReader(true);
    });
  }

  /** Waits for `sourceopen` and adds the session's single SourceBuffer. */
  private async openSourceBuffer(mediaSource: MediaSource): Promise<SourceBuffer> {
    if (mediaSource.readyState !== "open") {
      const opened = await waitForEvent(mediaSource, "sourceopen", SOURCE_OPEN_TIMEOUT_MS);
      if (!opened || this.closed) throw new Error("sourceopen_timeout");
    }
    return this.addSourceBuffer(mediaSource);
  }

  /** Adds (or re-adds) the SourceBuffer and wires the serialized append pipeline. */
  private addSourceBuffer(mediaSource: MediaSource): SourceBuffer {
    // The negotiated MIME: H.264 → avc1, H.265 → the exact hvc1/hev1 string the engine
    // reported for this stream. Opening `avc1` for an `hvc1` payload is what made every
    // H.265 tile fail to decode and reconnect forever (C16g).
    const mime = this.mime;
    let buffer: SourceBuffer;
    try {
      buffer = mediaSource.addSourceBuffer(mime);
    } catch (error) {
      // `NotSupportedError`: this MediaSource refuses the MIME outright. Retrying with the
      // same MIME can never succeed and a different MIME cannot decode the payload either,
      // so the session reports the distinct `codec` stage instead of a transient one. The
      // controller turns that into a terminal, honest unsupported state (C16g).
      trace(`source_mime_rejected ${mime}`);
      const name = (error as { name?: string } | null)?.name ?? "";
      throw new Error(name === "NotSupportedError" ? "mime_not_supported" : "source_buffer");
    }
    buffer.mode = "segments";
    buffer.addEventListener("updateend", () => this.onUpdateEnd(buffer));
    // Asynchronous parser errors are fatal for this session (the controller falls back).
    buffer.addEventListener("error", () => {
      if (!this.closed && this.sourceBuffer === buffer) this.hooks.onError("append");
    });
    this.sourceBuffer = buffer;
    return buffer;
  }

  private installMediaSourceHandlers(mediaSource: MediaSource): void {
    mediaSource.addEventListener("sourceended", () => trace("source_ended"));
    mediaSource.addEventListener("sourceclose", () => {
      // Detaching the element during a deliberate rebind closes the MediaSource; that is not
      // a playback failure. Any other close (and any close that leaves it closed after the
      // rebind finished) is a real session failure.
      if (this.closed || this.rebinding) return;
      if (mediaSource.readyState === "open") return;
      this.hooks.onError("sourceclose");
    });
    mediaSource.addEventListener("error", () => {
      if (!this.closed) this.hooks.onError("media_source");
    });
  }

  // ------------------------------------------------------------------ reader pipeline

  /**
   * One long-lived HTTP reader. The response has no `duration` parameter, so the engine keeps
   * the consumer open until the client drops and every byte read goes through `enqueue()`
   * into the same SourceBuffer. On end-of-response/network errors the reader (never the
   * MediaSource) is re-opened with bounded backoff.
   */
  private async runReader(initial: boolean): Promise<void> {
    const options = this.options;
    if (!options || this.closed) {
      this.settleFirstReader();
      return;
    }
    const generation = ++this.readerGeneration;
    const abort = new AbortController();
    this.readerAbort = abort;
    let token = options.token;
    if (!initial) {
      try {
        token = await options.mint();
      } catch {
        if (!this.closed && generation === this.readerGeneration) this.hooks.onError("capability");
        this.settleFirstReader();
        return;
      }
    }
    if (this.closed || generation !== this.readerGeneration) {
      this.settleFirstReader();
      return;
    }
    let response: Response;
    try {
      response = await fetch(
        `${options.engineOrigin}${MSE_PATH}?src=${encodeURIComponent(options.streamId)}`,
        {
          method: "GET",
          headers: { "X-CamDeck-Capability": token },
          cache: "no-store",
          signal: abort.signal,
        },
      );
    } catch {
      // A tile teardown aborts the request; that is not a playback error.
      if (this.closed || generation !== this.readerGeneration) {
        this.settleFirstReader();
        return;
      }
      if (initial) {
        this.hooks.onError("fetch");
        this.settleFirstReader();
        return;
      }
      this.scheduleReaderReopen(generation);
      this.settleFirstReader();
      return;
    }
    trace(`fetch_status ${response.status}`);
    if (this.closed || generation !== this.readerGeneration) {
      this.settleFirstReader();
      return;
    }
    if (!response.ok) {
      // 401/403 are token problems and 5xx engine problems: never retried in-session; the
      // controller owns the single refresh/fallback decision.
      this.hooks.onError("request", response.status);
      this.settleFirstReader();
      return;
    }
    if (!response.body) {
      this.hooks.onError("body", response.status);
      this.settleFirstReader();
      return;
    }
    this.readerEstablished = true;
    this.readerReopenAttempt = 0;
    trace("read_loop");
    void this.pumpReader(response.body, generation, abort);
    this.settleFirstReader();
  }

  /** Resolves the `start()` promise exactly once (first reader accepted or failed). */
  private settleFirstReader(): void {
    const settle = this.firstReaderSettled;
    this.firstReaderSettled = null;
    settle?.();
  }

  /** Reads the response body into the append queue until the response ends or errors. */
  private async pumpReader(
    body: ReadableStream<Uint8Array>,
    generation: number,
    abort: AbortController,
  ): Promise<void> {
    const reader = body.getReader();
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        if (this.closed || generation !== this.readerGeneration) return;
        if (!value || value.byteLength === 0) continue;
        await this.enqueue(new Uint8Array(value));
      }
    } catch {
      /* network failure or abort: handled below */
    }
    if (this.closed || generation !== this.readerGeneration) return;
    if (abort.signal.aborted) return;
    trace("reader_end");
    this.scheduleReaderReopen(generation);
  }

  /** Bounded reader-reopen scheduling; never touches the MediaSource. */
  private scheduleReaderReopen(generation: number): void {
    if (this.closed || generation !== this.readerGeneration) return;
    if (!this.readerEstablished) {
      this.hooks.onError("read");
      return;
    }
    if (this.readerReopenAttempt >= MSE_READER_RETRY_MS.length) {
      this.hooks.onError("read_exhausted");
      return;
    }
    const delay = MSE_READER_RETRY_MS[this.readerReopenAttempt] ?? 2000;
    this.readerReopenAttempt += 1;
    const next = this.readerGeneration + 1;
    // Invalidate the finished reader so a late event cannot double-schedule.
    this.readerGeneration = next;
    window.setTimeout(() => {
      if (this.closed || this.readerGeneration !== next) return;
      void this.reopenReader();
    }, delay);
  }

  /** Re-opens the reader on the same MediaSource with a clean SourceBuffer. */
  private async reopenReader(): Promise<void> {
    if (this.closed || !this.mediaSource) return;
    this.reopens += 1;
    trace("reader_reopen");
    try {
      await this.resetSourceBuffer();
    } catch {
      if (!this.closed) this.hooks.onError("sourcebuffer_reset");
      return;
    }
    await this.runReader(false);
  }

  /**
   * Drops the append pipeline for the current SourceBuffer and installs a fresh one. Used by
   * reader reopens and element rebinds: only the SourceBuffer is replaced, because a new
   * response restarts the fMP4 timeline at zero and an element detach removes the buffer from
   * the MediaSource (measured in WebView2).
   */
  private async resetSourceBuffer(): Promise<void> {
    this.discardQueue();
    const mediaSource = this.mediaSource;
    if (!mediaSource) throw new Error("media_source_missing");
    const previous = this.sourceBuffer;
    this.sourceBuffer = null;
    if (previous) {
      try {
        if (mediaSource.readyState === "open") mediaSource.removeSourceBuffer(previous);
      } catch {
        /* already removed by the detach algorithm */
      }
    }
    if (mediaSource.readyState !== "open") {
      const opened = await waitForEvent(mediaSource, "sourceopen", SOURCE_OPEN_TIMEOUT_MS);
      if (!opened) throw new Error("sourceopen_timeout");
    }
    this.addSourceBuffer(mediaSource);
    // A fresh buffer starts at the fMP4 timeline origin; the element must follow it.
    this.needsSeekToBufferedStart = true;
  }

  private discardQueue(): void {
    this.queue = [];
    this.queuedBytes = 0;
    this.retryChunk = null;
    this.trimPending = false;
    this.notifyDrain();
  }

  // ------------------------------------------------------------------ append pipeline

  /** Queues one response chunk, applying backpressure above the high-water mark. */
  private async enqueue(chunk: Uint8Array): Promise<void> {
    while (!this.closed && this.queuedBytes >= QUEUE_HIGH_WATER_BYTES) {
      await this.waitForDrain();
    }
    if (this.closed) return;
    this.queue.push(chunk);
    this.queuedBytes += chunk.byteLength;
    this.pumpAppend();
  }

  /** Resolves on drain (bounded so a stuck buffer cannot deadlock the reader). */
  private waitForDrain(): Promise<void> {
    return new Promise((resolve) => {
      const onDrain = (): void => resolve();
      const timer = setTimeout(() => {
        this.drainWaiters = this.drainWaiters.filter((waiter) => waiter !== onDrain);
        resolve();
      }, DRAIN_WAIT_TIMEOUT_MS);
      this.drainWaiters.push(() => {
        clearTimeout(timer);
        onDrain();
      });
    });
  }

  private notifyDrain(): void {
    const waiters = this.drainWaiters;
    this.drainWaiters = [];
    for (const waiter of waiters) waiter();
  }

  /** Appends the next queued chunk when the SourceBuffer is idle (serialized appends). */
  private pumpAppend(): void {
    const buffer = this.sourceBuffer;
    if (this.closed || !buffer || this.retryChunk) return;
    if (this.mediaSource?.readyState !== "open" || buffer.updating) return;
    const chunk = this.queue.shift();
    if (!chunk) {
      this.queuedBytes = 0;
      this.notifyDrain();
      if (this.needsSeekToBufferedStart) this.seekToBufferedStart();
      return;
    }
    this.queuedBytes = Math.max(0, this.queuedBytes - chunk.byteLength);
    try {
      buffer.appendBuffer(chunk as unknown as BufferSource);
    } catch (error) {
      this.onAppendError(chunk, error);
    }
  }

  private onUpdateEnd(buffer: SourceBuffer): void {
    if (this.closed || this.sourceBuffer !== buffer) return;
    if (this.trimPending) this.trimPending = false;
    if (this.retryChunk) {
      const retry = this.retryChunk;
      this.retryChunk = null;
      try {
        buffer.appendBuffer(retry as unknown as BufferSource);
      } catch (error) {
        this.onAppendError(retry, error);
      }
      return;
    }
    this.notifyDrain();
    this.maybeTrim();
    if (!buffer.updating) this.pumpAppend();
  }

  private onAppendError(chunk: Uint8Array, error: unknown): void {
    const name = (error as { name?: string } | null)?.name ?? "";
    if (name === "QuotaExceededError") {
      // Buffered history is too large: trim from the front, then retry the same chunk.
      if (this.trimBufferedFront()) {
        this.retryChunk = chunk;
        return;
      }
      this.appendFailures += 1;
      this.hooks.onError("quota");
      return;
    }
    this.appendFailures += 1;
    this.hooks.onError(name === "InvalidStateError" ? "sourcebuffer_state" : "append");
  }

  /** Keeps MSE memory bounded: drop old history once it is far behind the playhead. */
  private maybeTrim(): void {
    const buffer = this.sourceBuffer;
    if (!buffer || this.closed || buffer.updating || this.trimPending) return;
    // At most one history trim per second: removes are asynchronous and the buffered range
    // only moves after they complete, so a tight loop would re-remove the same span.
    if (performance.now() - this.lastTrimAt < 1000) return;
    let buffered: TimeRanges;
    try {
      buffered = buffer.buffered;
    } catch {
      return;
    }
    if (buffered.length === 0) return;
    const playhead = this.video.currentTime;
    const start = buffered.start(0);
    if (!Number.isFinite(playhead) || playhead - start <= BUFFER_TARGET_BEHIND_S) return;
    this.trimBufferedFront();
  }

  /** Removes buffered history in front of the playhead; never removes the playhead itself. */
  private trimBufferedFront(): boolean {
    const buffer = this.sourceBuffer;
    if (!buffer || this.closed || buffer.updating || this.trimPending) return false;
    if (this.mediaSource?.readyState !== "open") return false;
    let buffered: TimeRanges;
    try {
      buffered = buffer.buffered;
    } catch {
      return false;
    }
    if (buffered.length === 0) return false;
    const start = buffered.start(0);
    const playhead = this.video.currentTime;
    const cutoff = Number.isFinite(playhead) ? playhead - BUFFER_KEEP_BEHIND_S : start + 1;
    if (!(cutoff > start + 0.5)) return false;
    try {
      buffer.remove(start, cutoff);
      this.trimPending = true;
      this.lastTrimAt = performance.now();
      this.trims += 1;
      return true;
    } catch {
      return false;
    }
  }

  /** Seeks to the first buffered range after a SourceBuffer reset (fresh fMP4 timeline). */
  private seekToBufferedStart(): void {
    const buffer = this.sourceBuffer;
    if (!buffer || this.closed) return;
    try {
      const buffered = buffer.buffered;
      if (buffered.length === 0) return;
      const start = buffered.start(0);
      if (
        this.video.currentTime < start ||
        this.video.currentTime > buffered.end(buffered.length - 1)
      ) {
        this.video.currentTime = start;
      }
      this.needsSeekToBufferedStart = false;
    } catch {
      /* element not ready yet; retried on the next updateend */
    }
  }

  // ------------------------------------------------------------------ element / frames

  /**
   * Re-attaches the live session to a replacement `<video>` (grid re-render, fullscreen
   * overlay). The MediaSource survives: the object URL is re-created for the new element and
   * only the SourceBuffer is re-added after the new element fires `sourceopen`. The reader is
   * restarted because the old response's fMP4 timeline cannot continue into an empty buffer.
   */
  async rebind(video: HTMLVideoElement): Promise<void> {
    if (this.closed || this.video === video) return;
    if (this.rebinding) {
      // A newer element arrived while this rebind was still awaiting `sourceopen`.
      this.pendingRebind = video;
      return;
    }
    const mediaSource = this.mediaSource;
    if (!mediaSource) return;
    this.rebinding = true;
    trace("rebind");
    const previous = this.video;
    // Stop the reader and the append pipeline first: the detach algorithm removes the
    // SourceBuffer from the MediaSource, so old-timeline bytes must not be appended to it.
    this.readerGeneration += 1;
    this.readerAbort?.abort();
    this.readerAbort = null;
    this.discardQueue();
    this.sourceBuffer = null;
    const previousUrl = this.objectUrl;
    this.objectUrl = null;
    try {
      previous.pause();
      previous.removeAttribute("src");
      previous.load();
    } catch {
      /* detached element */
    }
    if (previousUrl) {
      try {
        URL.revokeObjectURL(previousUrl);
      } catch {
        /* already revoked */
      }
    }
    this.video = video;
    this.frameGeneration += 1;
    this.attachFrameCallbacks();
    let reopened = false;
    try {
      const url = URL.createObjectURL(mediaSource);
      this.objectUrl = url;
      video.src = url;
      void video.play().catch(() => undefined);
      reopened =
        mediaSource.readyState === "open" ||
        (await waitForEvent(mediaSource, "sourceopen", SOURCE_OPEN_TIMEOUT_MS));
      if (reopened && !this.closed) this.addSourceBuffer(mediaSource);
    } catch {
      reopened = false;
    }
    const superseded = this.pendingRebind;
    this.pendingRebind = null;
    this.rebinding = false;
    if (this.closed) return;
    if (!reopened) {
      this.hooks.onError("rebind");
      return;
    }
    this.needsSeekToBufferedStart = true;
    this.readerReopenAttempt = 0;
    await this.runReader(false);
    if (superseded) await this.rebind(superseded);
  }

  private attachFrameCallbacks(): void {
    const generation = ++this.frameGeneration;
    const target = this.video;
    if (typeof target.requestVideoFrameCallback === "function") {
      const tick = (_now: number, metadata: { presentedFrames: number }): void => {
        if (this.closed || generation !== this.frameGeneration || this.video !== target) return;
        this.presented += 1;
        if (this.firstFrameMs === null) {
          this.firstFrameMs = Math.round(performance.now() - this.startedAt);
          this.hooks.onFirstFrame(this.firstFrameMs);
        }
        this.decoded = metadata.presentedFrames;
        target.requestVideoFrameCallback(tick);
      };
      target.requestVideoFrameCallback(tick);
      return;
    }
    target.addEventListener(
      "timeupdate",
      () => {
        if (this.closed || generation !== this.frameGeneration || this.video !== target) return;
        if (this.firstFrameMs === null && target.videoWidth > 0) {
          this.firstFrameMs = Math.round(performance.now() - this.startedAt);
          this.hooks.onFirstFrame(this.firstFrameMs);
        }
        this.presented += 1;
      },
      { passive: true },
    );
  }

  /** Session teardown — the only path that discards the MediaSource. */
  close(): void {
    if (this.closed) return;
    this.closed = true;
    this.readerGeneration += 1;
    this.readerAbort?.abort();
    this.readerAbort = null;
    this.discardQueue();
    this.frameGeneration += 1;
    this.settleFirstReader();
    try {
      this.video.pause();
      this.video.removeAttribute("src");
      this.video.load();
    } catch {
      /* ignore */
    }
    this.sourceBuffer = null;
    this.mediaSource = null;
    if (this.objectUrl) {
      try {
        URL.revokeObjectURL(this.objectUrl);
      } catch {
        /* ignore */
      }
      this.objectUrl = null;
    }
    trace("closed");
  }
}
