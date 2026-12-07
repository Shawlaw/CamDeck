// Shared measurement helpers: audio RMS meter, frame counting, timeouts and MSE
// SourceBuffer plumbing. Used by both playback paths so the numbers are comparable.

import type { AudioRms } from "../types";

export const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

export const nowMs = () =>
  typeof performance !== "undefined" ? performance.now() : Date.now();

export function formatError(err: unknown): string {
  if (err instanceof Error) return `${err.name}: ${err.message}`;
  return String(err);
}

export async function waitUntil(
  predicate: () => boolean,
  timeoutMs: number,
  intervalMs = 50,
): Promise<boolean> {
  const deadline = nowMs() + timeoutMs;
  while (nowMs() < deadline) {
    if (predicate()) return true;
    await sleep(intervalMs);
  }
  return predicate();
}

export function waitForEvent(
  target: EventTarget,
  events: string[],
  timeoutMs: number,
): Promise<string> {
  return new Promise((resolve, reject) => {
    let timer: number | undefined;
    const handlers: Array<[string, EventListener]> = [];
    const cleanup = () => {
      if (timer !== undefined) clearTimeout(timer);
      for (const [name, handler] of handlers) target.removeEventListener(name, handler);
    };
    for (const name of events) {
      const handler: EventListener = () => {
        cleanup();
        resolve(name);
      };
      handlers.push([name, handler]);
      target.addEventListener(name, handler, { once: true });
    }
    timer = window.setTimeout(() => {
      cleanup();
      reject(new Error(`timeout waiting for ${events.join("/")}`));
    }, timeoutMs);
  });
}

/** Counts rendered video frames via requestVideoFrameCallback (rVFC). */
export interface FrameCounter {
  frames: number;
  firstFrameAt: number | null;
  times: number[];
  stop: () => void;
}

export function startFrameCounter(video: HTMLVideoElement): FrameCounter {
  const counter: FrameCounter = {
    frames: 0,
    firstFrameAt: null,
    times: [],
    stop: () => {},
  };
  const v = video as any;
  if (typeof v.requestVideoFrameCallback !== "function") {
    counter.stop = () => {};
    return counter;
  }
  let running = true;
  let handle = 0;
  const onFrame = (ts: number) => {
    if (!running) return;
    counter.frames += 1;
    counter.times.push(ts);
    if (counter.firstFrameAt === null) counter.firstFrameAt = nowMs();
    handle = v.requestVideoFrameCallback(onFrame);
  };
  handle = v.requestVideoFrameCallback(onFrame);
  counter.stop = () => {
    running = false;
    if (typeof v.cancelVideoFrameCallback === "function") {
      try {
        v.cancelVideoFrameCallback(handle);
      } catch {
        /* ignore */
      }
    }
  };
  return counter;
}

/** Chromium exposes decoded audio byte counters on HTMLMediaElement. */
export function decodedAudioBytes(video: HTMLVideoElement): number | null {
  const v = video as any;
  for (const key of ["webkitAudioDecodedByteCount", "audioDecodedByteCount"]) {
    if (typeof v[key] === "number") return v[key] as number;
  }
  return null;
}

export interface AudioMeter {
  start: () => void;
  stop: () => AudioRms;
  dispose: () => void;
  contextState: string;
  error?: string;
}

async function meterFromSource(
  ctx: AudioContext,
  connect: (ctx: AudioContext, analyser: AnalyserNode) => AudioNode,
  decodedBytesSupplier: () => number | null,
  beforeBytes: number,
): Promise<AudioMeter> {
  let meterError: string | undefined;
  try {
    if (ctx.state === "suspended") await ctx.resume();
    const analyser = ctx.createAnalyser();
    analyser.fftSize = 2048;
    const source = connect(ctx, analyser);
    const gain = ctx.createGain();
    gain.gain.value = 0;
    analyser.connect(gain);
    gain.connect(ctx.destination);
    const buffer = new Float32Array(analyser.fftSize);
    let timer: number | undefined;
    let samples = 0;
    let max = 0;
    let sum = 0;
    let nonSilent = 0;
    const activeThreshold = 1e-4;
    const tick = () => {
      analyser.getFloatTimeDomainData(buffer);
      let sumSquares = 0;
      for (let i = 0; i < buffer.length; i += 1) sumSquares += buffer[i] * buffer[i];
      const rms = Math.sqrt(sumSquares / buffer.length);
      samples += 1;
      sum += rms;
      if (rms > max) max = rms;
      if (rms > activeThreshold) nonSilent += 1;
    };
    return {
      contextState: ctx.state,
      error: meterError,
      start: () => {
        if (ctx.state === "suspended") void ctx.resume().catch(() => {});
        if (timer === undefined) timer = window.setInterval(tick, 100);
      },
      stop: () => {
        if (timer !== undefined) {
          clearInterval(timer);
          timer = undefined;
        }
        const after = decodedBytesSupplier();
        return {
          samples,
          max: Number(max.toFixed(6)),
          mean: samples ? Number((sum / samples).toFixed(6)) : 0,
          nonSilentSamples: nonSilent,
          decodedAudioBytesDelta: after === null ? null : after - beforeBytes,
          contextState: ctx.state,
          error: meterError,
        };
      },
      dispose: () => {
        if (timer !== undefined) clearInterval(timer);
        try {
          source.disconnect();
          analyser.disconnect();
          gain.disconnect();
        } catch {
          /* ignore */
        }
        void ctx.close().catch(() => {});
      },
    };
  } catch (err) {
    meterError = formatError(err);
    void ctx.close().catch(() => {});
    return {
      start: () => {},
      stop: () => ({ samples: 0, max: 0, mean: 0, nonSilentSamples: 0 }),
      dispose: () => {},
      contextState: ctx.state,
      error: meterError,
    };
  }
}

/**
 * Taps the media element's decoded PCM with an AnalyserNode. The gain node keeps
 * the graph connected to a destination (required for rendering) at zero volume,
 * so the measurement itself is silent. This proves a decoded audio path even on
 * a headless machine with no physical output device: non-zero RMS means real
 * PCM samples arrived, not that a speaker was heard.
 */
export async function createAudioMeter(video: HTMLVideoElement): Promise<AudioMeter> {
  const Ctor: typeof AudioContext | undefined =
    (window as any).AudioContext || (window as any).webkitAudioContext;
  const before = decodedAudioBytes(video) ?? 0;
  if (!Ctor) {
    return {
      start: () => {},
      stop: () => ({ samples: 0, max: 0, mean: 0, nonSilentSamples: 0 }),
      dispose: () => {},
      contextState: "unavailable",
      error: "AudioContext unavailable",
    };
  }
  const ctx = new Ctor({ latencyHint: "interactive" });
  return meterFromSource(
    ctx,
    (context) => context.createMediaElementSource(video),
    () => decodedAudioBytes(video),
    before,
  );
}

/**
 * Taps a WebRTC remote MediaStream directly. Used instead of the media element
 * because an audio-only remote stream has no video track; the element may not
 * render, while the MediaStream source is clocked by the audio pipeline.
 */
export async function createStreamAudioMeter(stream: MediaStream): Promise<AudioMeter> {
  const Ctor: typeof AudioContext | undefined =
    (window as any).AudioContext || (window as any).webkitAudioContext;
  if (!Ctor) {
    return {
      start: () => {},
      stop: () => ({ samples: 0, max: 0, mean: 0, nonSilentSamples: 0 }),
      dispose: () => {},
      contextState: "unavailable",
      error: "AudioContext unavailable",
    };
  }
  const ctx = new Ctor({ latencyHint: "interactive" });
  return meterFromSource(
    ctx,
    (context) => context.createMediaStreamSource(stream),
    () => null,
    0,
  );
}

export function videoQuality(video: HTMLVideoElement) {
  try {
    const q = video.getVideoPlaybackQuality?.();
    if (q) {
      return {
        totalVideoFrames: q.totalVideoFrames,
        droppedVideoFrames: q.droppedVideoFrames,
      };
    }
  } catch {
    /* ignore */
  }
  return {};
}

export function appendBuffer(sb: SourceBuffer, chunk: Uint8Array): Promise<void> {
  return new Promise((resolve, reject) => {
    const cleanup = () => {
      sb.removeEventListener("updateend", onEnd);
      sb.removeEventListener("error", onError);
      sb.removeEventListener("abort", onError);
    };
    const onEnd = () => {
      cleanup();
      resolve();
    };
    const onError = () => {
      cleanup();
      reject(new Error("SourceBuffer append/update error"));
    };
    sb.addEventListener("updateend", onEnd);
    sb.addEventListener("error", onError);
    sb.addEventListener("abort", onError);
    try {
      sb.appendBuffer(chunk as unknown as BufferSource);
    } catch (err) {
      cleanup();
      reject(err instanceof Error ? err : new Error(String(err)));
    }
  });
}

export function teardownVideo(video: HTMLVideoElement, msUrl?: string) {
  try {
    video.pause();
  } catch {
    /* ignore */
  }
  try {
    video.srcObject = null;
  } catch {
    /* ignore */
  }
  try {
    video.removeAttribute("src");
    video.load();
  } catch {
    /* ignore */
  }
  if (msUrl) {
    try {
      URL.revokeObjectURL(msUrl);
    } catch {
      /* ignore */
    }
  }
}

export interface PcmRms {
  frames: number;
  samples: number;
  max: number;
  mean: number;
  error?: string;
}

/**
 * Decodes raw PCM directly from a MediaStream with WebCodecs
 * MediaStreamTrackProcessor. Independent of the audio output device and of the
 * WebAudio graph, so it is the authoritative "is there audio content" proof on a
 * headless machine. Returns null when the API is unavailable.
 */
export async function pcmRmsFromMediaStream(
  stream: MediaStream,
  durationMs = 1500,
): Promise<PcmRms | null> {
  const w = window as any;
  const Processor = w.MediaStreamTrackProcessor;
  if (typeof Processor !== "function") return null;
  const track = stream.getAudioTracks()[0];
  if (!track) return null;
  let processor: any;
  try {
    processor = new Processor({ track });
  } catch (err) {
    return { frames: 0, samples: 0, max: 0, mean: 0, error: formatError(err) };
  }
  const reader = processor.readable.getReader();
  const deadline = nowMs() + durationMs;
  // reader.read() can block forever when the track produces no frames; cancel the
  // stream after the window so the measurement always terminates.
  const cancelTimer = window.setTimeout(() => {
    reader.cancel().catch(() => {});
  }, durationMs + 500);
  let frames = 0;
  let samples = 0;
  let max = 0;
  let sum = 0;
  try {
    while (nowMs() < deadline) {
      const { done, value } = await reader.read();
      if (done) break;
      const data = value as any;
      const count = Number(data.numberOfFrames ?? 0);
      if (count > 0) {
        const buffer = new Float32Array(count);
        try {
          data.copyTo(buffer, { planeIndex: 0, format: "f32-planar" });
        } catch {
          data.copyTo(buffer, { planeIndex: 0 });
        }
        let sumSquares = 0;
        for (let i = 0; i < count; i += 1) sumSquares += buffer[i] * buffer[i];
        const rms = Math.sqrt(sumSquares / count);
        if (rms > max) max = rms;
        sum += rms;
        frames += 1;
        samples += count;
      }
      try {
        data.close();
      } catch {
        /* ignore */
      }
    }
  } catch (err) {
    return { frames, samples, max, mean: frames ? sum / frames : 0, error: formatError(err) };
  } finally {
    clearTimeout(cancelTimer);
    try {
      reader.cancel();
    } catch {
      /* ignore */
    }
  }
  return {
    frames,
    samples,
    max: Number(max.toFixed(6)),
    mean: Number((frames ? sum / frames : 0).toFixed(6)),
  };
}

export function percentile(values: number[], p: number): number | null {  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  if (sorted.length === 1) return Number(sorted[0].toFixed(1));
  const rank = (p / 100) * (sorted.length - 1);
  const low = Math.floor(rank);
  const high = Math.ceil(rank);
  const weight = rank - low;
  return Number((sorted[low] * (1 - weight) + sorted[high] * weight).toFixed(1));
}
