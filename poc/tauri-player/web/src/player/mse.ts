// MSE playback path: go2rtc fMP4 (`/api/stream.mp4?src=...`) appended to a
// MediaSource SourceBuffer. This is the path C04 would freeze if it chooses MSE.

import type { MseResult, StreamSpec, Verdict } from "../types";
import {
  appendBuffer,
  createAudioMeter,
  decodedAudioBytes,
  formatError,
  nowMs,
  pcmRmsFromMediaStream,
  sleep,
  startFrameCounter,
  teardownVideo,
  videoQuality,
  waitForEvent,
  waitUntil,
} from "./media";

export interface MseOptions {
  testId: string;
  video: HTMLVideoElement;
  engineBase: string;
  stream: StreamSpec;
  seconds: number;
  withAudio: boolean;
}

function bufferedRanges(sb: SourceBuffer | null): string {
  if (!sb) return "no-sourcebuffer";
  try {
    const ranges: string[] = [];
    for (let i = 0; i < sb.buffered.length; i += 1) {
      ranges.push(`${sb.buffered.start(i).toFixed(2)}-${sb.buffered.end(i).toFixed(2)}`);
    }
    return ranges.length ? ranges.join(",") : "empty";
  } catch (err) {
    return `error:${formatError(err)}`;
  }
}

export function mseMimeFor(stream: StreamSpec): string {
  if (stream.mseMime) return stream.mseMime;
  if (stream.mseCodec) {
    return `${stream.kind === "audio" ? "audio" : "video"}/mp4; codecs="${stream.mseCodec}"`;
  }
  return "";
}

export async function runMseTest(opts: MseOptions): Promise<MseResult> {
  const { video, engineBase, stream, seconds } = opts;
  const mime = mseMimeFor(stream);
  const result: MseResult = {
    testId: opts.testId,
    type: "mse",
    stream: stream.src,
    mseMime: mime,
    ok: false,
    stage: "start",
    notes: [],
  };

  if (!mime) {
    result.error = "no MediaSource codec configured for the stream";
    result.stage = "config";
    return result;
  }
  if (typeof MediaSource === "undefined") {
    result.error = "MediaSource API unavailable";
    result.stage = "feature";
    result.verdict = "BLOCKED";
    return result;
  }
  result.isTypeSupported = MediaSource.isTypeSupported(mime);
  if (!result.isTypeSupported) {
    result.error = `MediaSource.isTypeSupported("${mime}") === false`;
    result.stage = "isTypeSupported";
    return result;
  }

  const ms = new MediaSource();
  const msUrl = URL.createObjectURL(ms);
  let sourceBuffer: SourceBuffer | null = null;
  let pumpError: string | null = null;
  const abort = new AbortController();
  const frameCounter = startFrameCounter(video);
  let audioMeter: Awaited<ReturnType<typeof createAudioMeter>> | null = null;
  const audioBefore = decodedAudioBytes(video) ?? 0;

  try {
    video.muted = stream.kind !== "audio";
    video.playsInline = true;
    video.src = msUrl;
    result.stage = "sourceopen";
    const opened = waitForEvent(ms, ["sourceopen"], 8000).then(() => true).catch(() => false);
    if (!(await opened)) {
      result.error = "MediaSource sourceopen timeout";
      return result;
    }
    try {
      sourceBuffer = ms.addSourceBuffer(mime);
    } catch (err) {
      result.error = `addSourceBuffer failed: ${formatError(err)}`;
      result.stage = "addSourceBuffer";
      return result;
    }
    sourceBuffer.mode = "segments";

    if (opts.withAudio) {
      audioMeter = await createAudioMeter(video);
    }

    const t0 = nowMs();
    result.stage = "http";
    let response: Response;
    try {
      response = await fetch(
        `${engineBase}/api/stream.mp4?src=${encodeURIComponent(stream.src)}`,
        { signal: abort.signal, cache: "no-store" },
      );
    } catch (err) {
      result.error = `fetch failed: ${formatError(err)}`;
      return result;
    }
    result.httpStatus = response.status;
    if (!response.ok || !response.body) {
      let body = "";
      try {
        body = (await response.text()).slice(0, 4000);
      } catch {
        /* ignore */
      }
      result.httpBody = body;
      result.error = `fMP4 request rejected: HTTP ${response.status}`;
      result.stage = "http-status";
      // The G.711 A-law case is rejected by the engine's fMP4 consumer (AAC only).
      if (stream.kind === "audio") result.notes?.push("engine fMP4 consumer accepts AAC only");
      return result;
    }

    const reader = response.body.getReader();
    let chunks = 0;
    let bytes = 0;
    let reads = 0;
    let pumpDone = false;
    const pumpState = { reads: 0, chunks: 0, bytes: 0, done: false, error: null as string | null };
    const pump = (async () => {
      try {
        for (;;) {
          const { done, value } = await reader.read();
          reads += 1;
          pumpState.reads = reads;
          if (done) break;
          if (!value || !value.byteLength) continue;
          chunks += 1;
          bytes += value.byteLength;
          pumpState.chunks = chunks;
          pumpState.bytes = bytes;
          if (chunks <= 3) {
            console.log(`[mse] ${stream.src} chunk ${chunks} ${value.byteLength} bytes (total ${bytes})`);
          }
          if (sourceBuffer) await appendBuffer(sourceBuffer, value);
        }
      } catch (err) {
        if (!abort.signal.aborted) {
          pumpError = formatError(err);
          pumpState.error = pumpError;
        }
      } finally {
        pumpDone = true;
        pumpState.done = true;
      }
    })();
    result.bytesReceived = 0; // updated below from local counters
    const pumpTracker = { get chunks() { return chunks; }, get bytes() { return bytes; } };

    result.stage = "play";
    const playPromise = video.play().catch((err) => {
      pumpError = pumpError ?? `video.play(): ${formatError(err)}`;
    });
    audioMeter?.start();
    void playPromise;

    if (stream.kind === "audio") {
      // Audio-only stream: there is no video frame to wait for. Wait for decoded
      // audio bytes to start moving or for the measurement window to expire.
      await waitUntil(
        () => {
          const now = decodedAudioBytes(video) ?? 0;
          return now - audioBefore > 0;
        },
        3000,
      );
    } else {
      result.stage = "first-frame";
      const gotFrame = await waitUntil(() => frameCounter.firstFrameAt !== null, 10000);
      if (!gotFrame) {
        const q = videoQuality(video);
        result.error = `no video frame rendered within 10 s (readyState=${video.readyState}, networkState=${video.networkState}, ${JSON.stringify(pumpState)}, buffered=${bufferedRanges(sourceBuffer)}, updating=${sourceBuffer?.updating}, pumpError=${pumpError})`;
        return result;
      }
      result.firstFrameMs = Number((frameCounter.firstFrameAt! - t0).toFixed(1));
    }

    result.stage = "measure";
    const measureStart = nowMs();
    const framesAtStart = frameCounter.frames;
    await sleep(seconds * 1000);
    const measureEnd = nowMs();
    const q = videoQuality(video);

    result.measurementSeconds = Number(((measureEnd - measureStart) / 1000).toFixed(3));
    result.frames = frameCounter.frames - framesAtStart;
    result.totalVideoFrames = q.totalVideoFrames;
    result.droppedVideoFrames = q.droppedVideoFrames;
    result.videoWidth = video.videoWidth;
    result.videoHeight = video.videoHeight;
    result.chunks = pumpTracker.chunks;
    result.bytesReceived = pumpTracker.bytes;
    result.hasAudioTrack =
      typeof (video as any).webkitAudioDecodedByteCount === "number"
        ? ((video as any).webkitAudioDecodedByteCount as number) - audioBefore > 0
        : undefined;
    if (audioMeter) {
      const audio = audioMeter.stop();
      const after = decodedAudioBytes(video) ?? 0;
      if (audio.decodedAudioBytesDelta == null) {
        audio.decodedAudioBytesDelta = after - audioBefore;
      }
      result.audio = audio;
      if (stream.kind === "audio" && audio.max === 0) {
        const captured = (video as any).captureStream?.() as MediaStream | undefined;
        if (captured) {
          result.pcm = await Promise.race([
            pcmRmsFromMediaStream(captured, 1500),
            sleep(4000).then(() => null),
          ]);
        }
      }
    }
    if (pumpError) result.notes?.push(`pump: ${pumpError}`);
    if (!result.ok) {
      result.notes?.push(
        `pumpState=${JSON.stringify(pumpState)} readyState=${video.readyState} videoError=${video.error?.message ?? "none"} buffered=${bufferedRanges(sourceBuffer)}`,
      );
    }
    result.ok =
      !pumpError &&
      (stream.kind === "audio"
        ? (result.audio?.max ?? 0) > 0 ||
          (result.pcm?.max ?? 0) > 0 ||
          (result.audio?.decodedAudioBytesDelta ?? 0) > 0
        : (result.frames ?? 0) > 0);
    result.stage = "done";
    result.verdict = result.ok ? "PASS" : "FAIL";
    return result;
  } catch (err) {
    result.error = formatError(err);
    result.verdict = "FAIL";
    return result;
  } finally {
    abort.abort();
    frameCounter.stop();
    audioMeter?.stop();
    audioMeter?.dispose();
    try {
      if (sourceBuffer && ms.readyState === "open" && !sourceBuffer.updating) {
        ms.endOfStream();
      }
    } catch {
      /* ignore */
    }
    teardownVideo(video, msUrl);
  }
}

/** Applies the expectation semantics: a rejected unsupported path is not a failure. */
export function applyMseVerdict(result: MseResult, expectUnsupported: boolean): MseResult {
  const rejected =
    !result.ok &&
    (result.stage === "isTypeSupported" || result.stage === "http-status");
  let verdict: Verdict;
  if (expectUnsupported) {
    verdict = rejected ? "EXPECTED_REJECTION" : result.ok ? "UNEXPECTED_PASS" : "FAIL";
  } else {
    verdict = result.ok ? "PASS" : "FAIL";
  }
  return { ...result, expectedUnsupported: expectUnsupported, verdict };
}
