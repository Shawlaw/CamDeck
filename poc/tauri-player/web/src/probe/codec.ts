// Codec probe: MediaSource.isTypeSupported, HTMLMediaElement.canPlayType and
// navigator.mediaCapabilities.decodingInfo (supported/smooth/powerEfficient) for
// the codecs and containers the product would need, plus the WebRTC receive
// capabilities of this browser engine.

import type { CodecCheck, CodecProbeResult, RendererInfoResult } from "../types";
import { formatError } from "../player/media";

interface CodecSpec {
  id: string;
  mime: string;
  kind: "video" | "audio";
}

export const CODEC_SPECS: CodecSpec[] = [
  {
    id: "h264-mse",
    mime: 'video/mp4; codecs="avc1.42E01E"',
    kind: "video",
  },
  {
    id: "h264-high-mse",
    mime: 'video/mp4; codecs="avc1.64001F"',
    kind: "video",
  },
  {
    id: "h265-hvc1-mse",
    mime: 'video/mp4; codecs="hvc1.1.6.L93.B0"',
    kind: "video",
  },
  {
    id: "h265-hev1-mse",
    mime: 'video/mp4; codecs="hev1.1.6.L93.B0"',
    kind: "video",
  },
  {
    id: "aac-mse",
    mime: 'audio/mp4; codecs="mp4a.40.2"',
    kind: "audio",
  },
  {
    id: "alaw-mse",
    mime: 'audio/mp4; codecs="alaw"',
    kind: "audio",
  },
  {
    id: "ulaw-mse",
    mime: 'audio/mp4; codecs="ulaw"',
    kind: "audio",
  },
  {
    id: "opus-mse",
    mime: 'audio/mp4; codecs="opus"',
    kind: "audio",
  },
];

async function decodingInfoFor(spec: CodecSpec) {
  const caps = (navigator as any).mediaCapabilities;
  if (!caps || typeof caps.decodingInfo !== "function") return null;
  const configuration =
    spec.kind === "video"
      ? {
          type: "media-source",
          video: {
            contentType: spec.mime,
            width: 640,
            height: 360,
            bitrate: 1_000_000,
            framerate: 30,
          },
        }
      : {
          type: "media-source",
          audio: {
            contentType: spec.mime,
            channels: "1",
            bitrate: 64000,
            samplerate: 8000,
          },
        };
  try {
    const info = await caps.decodingInfo(configuration);
    return {
      supported: Boolean(info.supported),
      smooth: Boolean(info.smooth),
      powerEfficient: Boolean(info.powerEfficient),
    };
  } catch (err) {
    return { error: formatError(err) } as const;
  }
}

export async function runCodecProbe(testId: string): Promise<CodecProbeResult> {
  const checks: CodecCheck[] = [];
  try {
    for (const spec of CODEC_SPECS) {
      const check: CodecCheck = {
        id: spec.id,
        mime: spec.mime,
        mediaSourceIsTypeSupported:
          typeof MediaSource !== "undefined" ? MediaSource.isTypeSupported(spec.mime) : null,
        canPlayType: (() => {
          try {
            const el = spec.kind === "video" ? document.createElement("video") : document.createElement("audio");
            return el.canPlayType(spec.mime) || "no";
          } catch {
            return null;
          }
        })(),
      };
      const info = await decodingInfoFor(spec);
      if (info && "error" in info) {
        check.decodingInfo = null;
        check.decodingInfoError = info.error;
      } else if (info) {
        check.decodingInfo = info;
      } else {
        check.decodingInfo = null;
      }
      checks.push(check);
    }
    return {
      testId,
      type: "codecProbe",
      ok: true,
      checks,
      webrtcReceiveCodecs: webrtcReceiveCodecs(),
    };
  } catch (err) {
    return {
      testId,
      type: "codecProbe",
      ok: false,
      checks,
      error: formatError(err),
    };
  }
}

function webrtcReceiveCodecs(): { video: string[]; audio: string[] } {
  const out: { video: string[]; audio: string[] } = { video: [], audio: [] };
  try {
    const recvVideo = (RTCRtpReceiver as any).getCapabilities?.("video");
    const recvAudio = (RTCRtpReceiver as any).getCapabilities?.("audio");
    const collect = (caps: any): string[] =>
      (caps?.codecs ?? []).map((c: any) => `${c.mimeType} (${c.clockRate})`);
    out.video = collect(recvVideo);
    out.audio = collect(recvAudio);
  } catch {
    /* ignore */
  }
  return out;
}

export async function runRendererInfo(testId: string): Promise<RendererInfoResult> {
  const result: RendererInfoResult = {
    testId,
    type: "rendererInfo",
    ok: true,
    userAgent: navigator.userAgent,
    platform: navigator.platform,
    hardwareConcurrency: navigator.hardwareConcurrency ?? 0,
    notes: [],
  };
  try {
    const deviceMemory = (navigator as any).deviceMemory;
    if (typeof deviceMemory === "number") result.deviceMemoryGb = deviceMemory;
    const canvas = document.createElement("canvas");
    const gl =
      (canvas.getContext("webgl2") as WebGL2RenderingContext | null) ??
      (canvas.getContext("webgl") as WebGLRenderingContext | null);
    if (gl) {
      result.webgl2 = typeof WebGL2RenderingContext !== "undefined" && gl instanceof WebGL2RenderingContext;
      result.webglVersion = gl.getParameter(gl.VERSION) as string;
      const ext = gl.getExtension("WEBGL_debug_renderer_info");
      if (ext) {
        result.webglVendor = gl.getParameter(ext.UNMASKED_VENDOR_WEBGL) as string;
        result.webglRenderer = gl.getParameter(ext.UNMASKED_RENDERER_WEBGL) as string;
      } else {
        result.notes?.push("WEBGL_debug_renderer_info unavailable");
      }
      const lose = gl.getExtension("WEBGL_lose_context");
      if (lose) lose.loseContext();
    } else {
      result.notes?.push("no WebGL context");
    }
  } catch (err) {
    result.ok = false;
    result.notes?.push(formatError(err));
  }
  // Audio self-test: an oscillator rendered through the same WebAudio graph the
  // meters use. If this RMS is zero, an all-zero audio measurement in this
  // environment means "no WebAudio rendering", not "silent stream".
  result.audioSelfTest = await audioSelfTest();
  return result;
}

async function audioSelfTest(): Promise<{
  contextState: string;
  rms: number;
  error?: string;
} | null> {
  const Ctor: typeof AudioContext | undefined =
    (window as any).AudioContext || (window as any).webkitAudioContext;
  if (!Ctor) return { contextState: "unavailable", rms: 0, error: "no AudioContext" };
  let ctx: AudioContext | null = null;
  try {
    ctx = new Ctor({ latencyHint: "interactive" });
    if (ctx.state === "suspended") await ctx.resume();
    const oscillator = ctx.createOscillator();
    oscillator.frequency.value = 440;
    const analyser = ctx.createAnalyser();
    analyser.fftSize = 2048;
    const gain = ctx.createGain();
    gain.gain.value = 0;
    oscillator.connect(analyser);
    analyser.connect(gain);
    gain.connect(ctx.destination);
    oscillator.start();
    await new Promise((r) => setTimeout(r, 400));
    const buffer = new Float32Array(analyser.fftSize);
    analyser.getFloatTimeDomainData(buffer);
    let sum = 0;
    for (let i = 0; i < buffer.length; i += 1) sum += buffer[i] * buffer[i];
    const rms = Math.sqrt(sum / buffer.length);
    oscillator.stop();
    oscillator.disconnect();
    analyser.disconnect();
    gain.disconnect();
    return { contextState: ctx.state, rms: Number(rms.toFixed(6)) };
  } catch (err) {
    return { contextState: ctx?.state ?? "error", rms: 0, error: formatError(err) };
  } finally {
    if (ctx) void ctx.close().catch(() => {});
  }
}
