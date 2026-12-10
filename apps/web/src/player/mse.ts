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
 * The MIME comes from the **stream itself** (C22): `start()` no longer trusts a MIME the
 * caller passed — it fetches the media response first and opens the SourceBuffer with the
 * exact `Content-Type` that response announces. The engine sends `/api/stream.mp4` response
 * headers only after its producer is up, so that header is the codec of the bytes that
 * follow (`video/mp4; codecs="hvc1…"` for H.265, `avc1…` for H.264). That is how an H.265
 * stream gets an HEVC MediaSource even when `stream_open`'s 2 s codec probe timed out.
 */

import { H264_BASELINE_MIME } from "./capabilities";

/**
 * The historical default MSE MIME (H.264 baseline).
 *
 * C16g/C22: it is never assumed to describe a stream. It is the pre-response fallback name
 * only (a session that has not received its media response yet, or a test that stubs MSE);
 * a live session opens the MIME its media response announced (see `start()`).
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
  /**
   * C22-R05: the exact MIME the media response announced, delivered as soon as its headers are
   * validated — **before** any SourceBuffer exists or a byte is appended.
   *
   * The controller adopts it as the measurement for this attempt. Otherwise a first append that
   * fails synchronously (or any later error) would be classified from the stale/missing
   * `stream_open` probe and a real H.265 stream could still take the useless WebRTC fallback.
   */
  onMime?: (mime: string) => void;
};

export type MseStartOptions = {
  engineOrigin: string;
  streamId: string;
  /** Capability for the first request. Reader reopens mint a fresh one through `mint`. */
  token: string;
  /** Mints a fresh playback capability for a reader reopen (never logged). */
  mint: () => Promise<string>;
  /**
   * C16g/C22: the MIME the core measured for **this stream** (`stream_open.codec.mseMime`),
   * passed only when the core really measured it (otherwise `undefined`).
   *
   * C22: it is not used to open the SourceBuffer. `start()` takes the MIME from the media
   * response's own `Content-Type` (the engine only sends that header once the producer is up,
   * so it is the exact codec of the bytes that follow). This value is the pre-response name
   * (diagnostics / `mime` getter) and must never override a response header. A missing or
   * garbage response `Content-Type` is **not** replaced by this value either: falling back to
   * a default MIME would re-create exactly the bug C22 removes, so the session reports `codec`
   * instead (the controller's terminal, honest unsupported state).
   */
  mime?: string;
};

/** One validated HTTP media reader, ready to be pumped into the session's SourceBuffer. */
type OpenedResponse = {
  response: Response;
  generation: number;
  abort: AbortController;
};

/**
 * C22: the MSE type a media response announces, or `null` when it announces none.
 *
 * The engine answers `/api/stream.mp4` with `Content-Type: video/mp4; codecs="hvc1…"` — the
 * codec of the bytes it is about to send. A missing header, a non-`video/mp4` media type or
 * an empty value is **never** replaced by a guess: the session reports `codec` and the
 * controller reaches its honest terminal state instead of opening a decoder that cannot
 * decode the stream (the owner's H.265 reconnect storm).
 */
function announcedMseType(response: Response): string | null {
  let raw: string | null | undefined;
  try {
    raw = response.headers?.get("content-type");
  } catch {
    raw = null;
  }
  if (!raw) return null;
  const type = raw.trim();
  if (!/^video\/mp4(?:[;\s]|$)/i.test(type)) return null;
  return type;
}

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
  /** C22: the exact MIME the media response announced (null until its headers arrive). */
  private sessionMime: string | null = null;
  /**
   * C22-R01: `start()` is still running (header wait, or waiting for `sourceopen`).
   *
   * During this window the session owns no live SourceBuffer/reader, so a `<video>` rebind must
   * only retarget the element; `start()` then builds the MediaSource on the new one.
   */
  private starting = false;

  private readerAbort: AbortController | null = null;
  private readerGeneration = 0;
  private readerEstablished = false;
  private readerReopenAttempt = 0;

  private queue: Uint8Array[] = [];
  private queuedBytes = 0;
  private drainWaiters: Array<() => void> = [];
  private retryChunk: Uint8Array | null = null;
  private needsSeekToBufferedStart = false;
  private trimPending = false;
  private lastTrimAt = 0;

  private rebinding = false;
  /** C22-R01: token of the most recent starting-phase retarget waiting for `sourceopen`. */
  private rebindWait = 0;
  /** Cancels the pending starting-phase `sourceopen` fallback timer (session teardown). */
  private rebindWaitCancel: (() => void) | null = null;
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

  /**
   * The MIME this session's one SourceBuffer uses.
   *
   * C22: the exact string the media response announced, once its headers have arrived; before
   * that (and for a session that never got a valid response) the declared/measured MIME.
   */
  get mime(): string {
    return this.sessionMime ?? this.options?.mime ?? MSE_MIME;
  }

  /**
   * C22-R08: the exact MIME the media response **announced**, or `null` when it announced none.
   *
   * Unlike [`mime`], this never falls back to the declared/historical default: a caller that
   * reports a *cause* (the controller's terminal codec decision) must be able to tell "the
   * stream said hvc1" from "nobody said anything". The fallback MIME is still the name used by
   * the `mime` getter for pre-response diagnostics only.
   */
  announcedMime(): string | null {
    return this.sessionMime;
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
   * Opens the session: fetches the media response, creates the one MediaSource with the MIME
   * that response announced, adds its SourceBuffer and starts the long-lived reader. Resolves
   * once the first reader is accepted (or after reporting a failure through `onError`), so the
   * controller can tell "playing" from "failed".
   */
  async start(options: MseStartOptions): Promise<void> {
    this.options = options;
    this.startedAt = performance.now();
    this.closed = false;
    this.starting = true;
    this.attachFrameCallbacks();
    try {
      // C22: fetch first. The engine sends the `/api/stream.mp4` response headers only once the
      // producer is up, so this response's `Content-Type` is the exact codec of the bytes that
      // follow — the stream tells the session which SourceBuffer to open, instead of the session
      // guessing a MIME before the engine has answered (the owner's H.265 reconnect storm).
      const opened = await this.openReader(true);
      // C22-R01: a teardown can land while the headers are being delivered (between
      // `openReader` validating them and this continuation). Never build a MediaSource or an
      // object URL for a session that is already closed.
      if (!opened || this.closed) return;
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
        // The response body was already accepted, so a MediaSource this runtime refuses must not
        // leave the engine consumer attached to a session that will never append a byte.
        this.readerAbort?.abort();
        this.readerAbort = null;
        // C22-R01: a close() during `sourceopen`/`addSourceBuffer` must leave no object URL or
        // `src` behind on a session that will never append. `close()` already released it; this
        // is the idempotent guarantee for the other orderings.
        if (this.closed) this.releaseObjectUrl();
        // A MIME this MediaSource refuses is not a transient startup failure: reporting it as
        // `media_source` would let the controller fall back and retry forever (C16g).
        const message = error instanceof Error ? error.message : "";
        const stage = message === "mime_not_supported" ? "codec" : "media_source";
        if (!this.closed) this.hooks.onError(stage);
        return;
      }
      if (this.closed) return;
      this.acceptReader(opened);
    } finally {
      this.starting = false;
    }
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
    // C22: the MIME is the exact string the media response announced for **this** stream
    // (H.264 → the engine's `avc1…`, H.265 → its `hvc1…`/`hev1…`). Opening `avc1` for an
    // `hvc1` payload is what made every H.265 tile fail to decode and reconnect forever.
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
   * Opens and validates one HTTP media reader.
   *
   * The **first** reader is the session's only MIME source (C22): its response `Content-Type`
   * must be a `video/mp4` type this runtime supports, otherwise the session reports `codec`
   * and no MediaSource is ever created. Reader reopens keep the already-open SourceBuffer, so
   * they neither re-validate nor change the MIME.
   *
   * The response has no `duration` parameter, so the engine keeps the consumer open until the
   * client drops. Every error stage name is unchanged from C16g (`fetch`, `request`, `body`,
   * `capability`, `codec`); an abort caused by `close()` reports nothing.
   */
  private async openReader(initial: boolean): Promise<OpenedResponse | null> {
    const options = this.options;
    if (!options || this.closed) return null;
    const generation = ++this.readerGeneration;
    const abort = new AbortController();
    this.readerAbort = abort;
    let token = options.token;
    if (!initial) {
      try {
        token = await options.mint();
      } catch {
        if (!this.closed && generation === this.readerGeneration) this.hooks.onError("capability");
        return null;
      }
    }
    if (this.closed || generation !== this.readerGeneration) return null;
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
      if (this.closed || generation !== this.readerGeneration) return null;
      if (initial) {
        this.hooks.onError("fetch");
        return null;
      }
      this.scheduleReaderReopen(generation);
      return null;
    }
    trace(`fetch_status ${response.status}`);
    if (this.closed || generation !== this.readerGeneration) return null;
    if (!response.ok) {
      // 401/403 are token problems and 5xx engine problems: never retried in-session; the
      // controller owns the single refresh/fallback decision.
      this.hooks.onError("request", response.status);
      return null;
    }
    if (initial) {
      const announced = announcedMseType(response);
      if (!announced) {
        // No usable `Content-Type`: the session cannot know which decoder to open and will not
        // guess. The controller turns `codec` into its terminal, honest unsupported state.
        trace("response_mime_missing");
        this.hooks.onError("codec");
        return null;
      }
      // Record the announced MIME *before* judging it, so a terminal message can name the
      // codec that actually arrived even when this runtime cannot decode it (C22).
      this.sessionMime = announced;
      // C22-R05: hand the announcement to the owner now — before the isTypeSupported check and
      // before any SourceBuffer/append — so every later failure this attempt can produce is
      // classified from the codec the stream really carries (a synchronous first-append throw
      // used to be classified from the stale `stream_open` probe and took the WebRTC fallback).
      try {
        this.hooks.onMime?.(announced);
      } catch {
        /* an owner diagnostic callback must never break the media session */
      }
      if (!MseSession.supported(announced)) {
        trace(`response_mime_unsupported ${announced}`);
        this.hooks.onError("codec");
        return null;
      }
      trace(`response_mime ${announced}`);
    }
    if (!response.body) {
      this.hooks.onError("body", response.status);
      return null;
    }
    return { response, generation, abort };
  }

  /** Accepts one validated reader: marks the session live and starts pumping its body. */
  private acceptReader(opened: OpenedResponse): void {
    this.readerEstablished = true;
    this.readerReopenAttempt = 0;
    trace("read_loop");
    void this.pumpReader(
      opened.response.body as ReadableStream<Uint8Array>,
      opened.generation,
      opened.abort,
    );
  }

  /**
   * Re-opens the reader on the same MediaSource after an end-of-response/network failure. The
   * MIME was fixed by the first response (C22), so only the HTTP reader is replaced.
   */
  private async runReader(): Promise<void> {
    const opened = await this.openReader(false);
    if (opened) this.acceptReader(opened);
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
    await this.runReader();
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
   * C22-R01: moves a **starting** session to a replacement `<video>`.
   *
   * During the header wait the old element has no media session at all: only the frame callbacks
   * and `this.video` move, and `start()` creates the MediaSource on the new element.
   *
   * Once the response head has arrived the MediaSource exists and `start()` is waiting for
   * `sourceopen`. Detaching the old element closes that MediaSource and fires `sourceclose`,
   * which is a deliberate hand-over — exactly like the post-start [`rebind`] — so the
   * deliberate-rebind guard is held until the new element has the MediaSource open again (with
   * the [`SOURCE_OPEN_TIMEOUT_MS`] fallback so a failed attach can never leave the guard stuck).
   * A second retarget while that wait is still pending moves the URL again and keeps the guard
   * until the final element opens.
   */
  private retargetStartingElement(video: HTMLVideoElement): void {
    const previous = this.video;
    if (previous === video) return;
    const mediaSource = this.mediaSource;
    const previousUrl = this.objectUrl;
    this.video = video;
    this.frameGeneration += 1;
    if (!mediaSource) {
      // Header wait: the old element never had a src; start() will create the URL on the new one.
      this.detachElement(previous);
      this.attachFrameCallbacks();
      return;
    }
    // C22-R01: this is a deliberate MediaSource hand-over while `start()` waits for
    // `sourceopen`; the `sourceclose` caused by detaching the old element is not a failure.
    this.rebinding = true;
    this.objectUrl = null;
    // Mirror the post-start rebind: detach the old element first, then attach the new one.
    this.detachElement(previous);
    if (previousUrl) {
      try {
        URL.revokeObjectURL(previousUrl);
      } catch {
        /* already revoked */
      }
    }
    let url: string | null = null;
    try {
      url = URL.createObjectURL(mediaSource);
    } catch {
      url = null;
    }
    if (url) {
      this.objectUrl = url;
      video.src = url;
      void video.play().catch(() => undefined);
    }
    this.attachFrameCallbacks();
    this.clearRebindingWhenOpen(mediaSource);
  }

  /** Pauses and detaches one element without treating the detach as a media error. */
  private detachElement(element: HTMLVideoElement): void {
    try {
      element.pause();
      element.removeAttribute("src");
      element.load();
    } catch {
      /* detached element */
    }
  }

  /**
   * C22-R01: clears the deliberate-rebind guard once `mediaSource` is attached (open) again.
   *
   * A per-wait token makes only the most recent retarget clear the guard (a stale `sourceopen`
   * from a superseded element must not reopen the session to `sourceclose` errors), and the
   * [`SOURCE_OPEN_TIMEOUT_MS`] fallback keeps a failed attach from leaving the flag stuck.
   */
  private clearRebindingWhenOpen(mediaSource: MediaSource): void {
    if (mediaSource.readyState === "open") {
      this.rebinding = false;
      this.rebindWaitCancel?.();
      this.rebindWaitCancel = null;
      return;
    }
    // A newer retarget (or this one) supersedes the previous wait.
    this.rebindWaitCancel?.();
    this.rebindWaitCancel = null;
    const wait = (this.rebindWait += 1);
    let timer: ReturnType<typeof setTimeout> | null = null;
    const finish = (): void => {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      if (wait === this.rebindWait) this.rebindWaitCancel = null;
      if (wait !== this.rebindWait || !this.rebinding) return;
      if (this.mediaSource !== mediaSource) return;
      this.rebinding = false;
    };
    timer = setTimeout(finish, SOURCE_OPEN_TIMEOUT_MS);
    this.rebindWaitCancel = () => {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
    };
    mediaSource.addEventListener("sourceopen", finish, { once: true });
  }

  /** Releases the session's object URL and the element's `src` (idempotent). */
  private releaseObjectUrl(): void {
    if (!this.objectUrl) return;
    try {
      URL.revokeObjectURL(this.objectUrl);
    } catch {
      /* already revoked */
    }
    this.objectUrl = null;
    try {
      this.video.removeAttribute("src");
      this.video.load();
    } catch {
      /* detached element */
    }
  }

  /**
   * Re-attaches the live session to a replacement `<video>` (grid re-render, fullscreen
   * overlay). The MediaSource survives: the object URL is re-created for the new element and
   * only the SourceBuffer is re-added after the new element fires `sourceopen`. The reader is
   * restarted because the old response's fMP4 timeline cannot continue into an empty buffer.
   *
   * C22-R01: before the session actually started (the initial media response's headers are still
   * pending, or `sourceopen`/`addSourceBuffer` is in flight) there is no reader or append
   * pipeline to hand over yet: the rebind only retargets the element and `start()` then builds
   * the MediaSource on it. Dropping such a rebind left the visible tile blank forever, because
   * `TileController.rebindVideo` had already switched the element and never repeats it.
   */
  async rebind(video: HTMLVideoElement): Promise<void> {
    if (this.closed || this.video === video) return;
    if (this.starting) {
      trace("rebind_starting");
      this.retargetStartingElement(video);
      return;
    }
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
    await this.runReader();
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
    // C22-R01: no starting-phase rebind fallback timer may outlive the session.
    this.rebindWaitCancel?.();
    this.rebindWaitCancel = null;
    this.discardQueue();
    this.frameGeneration += 1;
    try {
      this.video.pause();
      this.video.removeAttribute("src");
      this.video.load();
    } catch {
      /* ignore */
    }
    this.sourceBuffer = null;
    this.mediaSource = null;
    this.releaseObjectUrl();
    trace("closed");
  }
}
