/**
 * MSE (fMP4) playback module — the primary transport (ADR-0004 §3.2).
 *
 * The capability token is written only into the `X-CamDeck-Capability` request header; it
 * never appears in a URL, a log, a toast or persisted state. The engine page is a
 * different loopback port, so the request is cross-origin and the browser preflights it
 * with `OPTIONS`; the engine answers 204 with the exact app origin
 * (`Access-Control-Allow-Origin`) and `X-CamDeck-Capability` in `Allow-Headers`.
 */

export const MSE_MIME = 'video/mp4; codecs="avc1.42E01E"';
export const MSE_PATH = "/api/stream.mp4";
/**
 * Live mode: one long-lived fMP4 request (no `duration`), so playback is continuous instead
 * of restarting a MediaSource every few seconds. Capabilities are still refreshed on their
 * own timer/directive; a stream end is treated as a transient failure and reconnects.
 */
export const MSE_SEGMENT_MS = 4000;

export type MseStats = {
  presentedFrames: number;
  decodedFrames: number;
  droppedFrames: number;
  width: number;
  height: number;
  firstFrameMs: number | null;
};

export type MseHooks = {
  onFirstFrame: (elapsedMs: number) => void;
  onSegmentEnd: () => void;
  onError: (stage: string, status?: number) => void;
};


function trace(message: string): void {
  if (import.meta.env.MODE === "test") return;
  const scope = globalThis as unknown as { __CAMDECK_OPEN_LOG__?: string[] };
  if (!scope.__CAMDECK_OPEN_LOG__) scope.__CAMDECK_OPEN_LOG__ = [];
  if (scope.__CAMDECK_OPEN_LOG__.length < 120) scope.__CAMDECK_OPEN_LOG__.push(`mse:${message}`);
}

export class MseSession {
  private closed = false;
  private abort: AbortController | null = null;
  private startedAt = 0;
  private firstFrameMs: number | null = null;
  private presented = 0;
  private decoded = 0;
  private dropped = 0;
  private objectUrl: string | null = null;
  private mediaSource: MediaSource | null = null;
  private frameGeneration = 0;
  private video: HTMLVideoElement;

  constructor(
    video: HTMLVideoElement,
    private readonly hooks: MseHooks,
  ) {
    this.video = video;
  }

  static supported(): boolean {
    return typeof MediaSource !== "undefined" && MediaSource.isTypeSupported(MSE_MIME);
  }

  get stats(): MseStats {
    const quality = this.video.getVideoPlaybackQuality?.();
    return {
      presentedFrames: this.presented,
      decodedFrames: quality?.totalVideoFrames ?? this.decoded,
      droppedFrames: quality?.droppedVideoFrames ?? this.dropped,
      width: this.video.videoWidth,
      height: this.video.videoHeight,
      firstFrameMs: this.firstFrameMs,
    };
  }

  /** Starts one fMP4 request and appends its bytes to a fresh MediaSource. */
  async start(engineOrigin: string, streamId: string, token: string): Promise<void> {
    this.startedAt = performance.now();
    this.closed = false;
    this.abort = new AbortController();
    const mediaSource = new MediaSource();
    this.mediaSource = mediaSource;
    const objectUrl = URL.createObjectURL(mediaSource);
    this.objectUrl = objectUrl;
    this.video.src = objectUrl;
    trace("media_source_created");
    const sourceBuffer = await new Promise<SourceBuffer>((resolve, reject) => {
      mediaSource.addEventListener("sourceopen", () => {
        try {
          trace("source_open");
          resolve(mediaSource.addSourceBuffer(MSE_MIME));
        } catch (error) {
          reject(error);
        }
      });
      mediaSource.addEventListener("sourceclose", () => reject(new Error("sourceclose")));
    });
    let queue: Uint8Array[] = [];
    let updating = false;
    const appendNext = (): void => {
      if (updating || this.closed) return;
      const chunk = queue.shift();
      if (!chunk) return;
      updating = true;
      sourceBuffer.appendBuffer(chunk as unknown as BufferSource);
    };
    sourceBuffer.addEventListener("updateend", () => {
      updating = false;
      if (!this.video.paused && this.video.readyState >= 2) {
        // no-op: playing state is owned by the controller
      }
      appendNext();
    });
    sourceBuffer.addEventListener("error", () => this.hooks.onError("append", undefined));

    this.attachFrameCallbacks();

    let response: Response;
    try {
      response = await fetch(
        `${engineOrigin}${MSE_PATH}?src=${encodeURIComponent(streamId)}&duration=${Math.round(
          MSE_SEGMENT_MS / 1000,
        )}`,
        {
          method: "GET",
          headers: { "X-CamDeck-Capability": token },
          cache: "no-store",
          signal: this.abort.signal,
        },
      );
    } catch (error) {
      // A tile teardown aborts the request; that is not a playback error.
      if (!this.closed) this.hooks.onError("fetch");
      return;
    }
    trace(`fetch_status ${response.status}`);
    if (!response.ok) {
      this.hooks.onError("request", response.status);
      return;
    }
    if (!response.body) {
      this.hooks.onError("body", response.status);
      return;
    }
    trace("play_called");
    // Do not await play(): with an empty MediaSource the promise stays pending until the
    // first data is appended, and awaiting it here would deadlock the reader below.
    void this.video.play().catch(() => undefined);
    const reader = response.body.getReader();
    try {
      trace("read_loop");
      for (;;) {
        const { done, value } = await reader.read();
        if (done || this.closed) break;
        if (!value) continue;
        queue.push(value);
        trace(`chunk ${value.byteLength}`);
        if (!updating && sourceBuffer.updating === false) appendNext();
      }
    } catch (error) {
      if (!this.closed) this.hooks.onError("read");
      return;
    }
    if (!this.closed) {
      // The engine sent the bounded segment; the controller refreshes the token and opens
      // the next segment (continuous playback without a second stream object).
      this.hooks.onSegmentEnd();
    }
  }

  /**
   * Element-driven attachment (C08-R10): the controller may be handed a new `<video>` when
   * Vue re-creates the node. Keep the MediaSource/session and re-attach the existing source
   * to the current element instead of tearing the session down.
   */
  rebind(video: HTMLVideoElement): void {
    if (this.closed || this.video === video) return;
    const previous = this.video;
    this.frameGeneration += 1;
    previous.pause();
    previous.removeAttribute("src");
    previous.load();
    this.video = video;
    if (this.objectUrl) URL.revokeObjectURL(this.objectUrl);
    if (this.mediaSource) {
      this.objectUrl = URL.createObjectURL(this.mediaSource);
      video.src = this.objectUrl;
    }
    this.attachFrameCallbacks();
    void video.play().catch(() => undefined);
  }

  private attachFrameCallbacks(): void {
    const generation = ++this.frameGeneration;
    if (typeof this.video.requestVideoFrameCallback === "function") {
      const tick = (_now: number, metadata: { presentedFrames: number }): void => {
        if (this.closed || generation !== this.frameGeneration) return;
        this.presented += 1;
        if (this.firstFrameMs === null) {
          this.firstFrameMs = Math.round(performance.now() - this.startedAt);
          this.hooks.onFirstFrame(this.firstFrameMs);
        }
        this.decoded = metadata.presentedFrames;
        this.video.requestVideoFrameCallback(tick);
      };
      this.video.requestVideoFrameCallback(tick);
    } else {
      this.video.addEventListener(
        "timeupdate",
        () => {
          if (generation !== this.frameGeneration) return;
          if (this.firstFrameMs === null && this.video.videoWidth > 0) {
            this.firstFrameMs = Math.round(performance.now() - this.startedAt);
            this.hooks.onFirstFrame(this.firstFrameMs);
          }
          this.presented += 1;
        },
        { passive: true },
      );
    }
  }

  close(): void {
    this.closed = true;
    this.abort?.abort();
    this.abort = null;
    try {
      this.video.pause();
      this.video.removeAttribute("src");
      this.video.load();
    } catch {
      /* ignore */
    }
    if (this.objectUrl) {
      URL.revokeObjectURL(this.objectUrl);
      this.objectUrl = null;
    }
  }
}
