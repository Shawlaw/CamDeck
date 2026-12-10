/**
 * Runtime codec capability probe and MIME negotiation (C16g).
 *
 * Two separate jobs, both of which used to be missing:
 *
 *  1. **`RenderCapabilities` is actually computed.** The type existed since C07 with no
 *     producer, so nothing in the product knew whether this renderer can decode H.265. The
 *     only honest source is `MediaSource.isTypeSupported()` in the real runtime — on
 *     Windows that returns `true` for HEVC only when the OS **Microsoft HEVC Video
 *     Extension** is installed, so the answer cannot be derived from the app's own code.
 *
 *  2. **The MIME is negotiated from the codec the core measured**, not from a constant.
 *     `MSE_MIME` (the H.264 baseline string) stays the default/fallback name; a session
 *     opens whatever MIME the core reported for *that stream*.
 *
 * Nothing here is a guess: a field is `true` only because a probe in this very runtime said
 * so, and a codec is opened only because the engine announced it for that stream.
 */

import type { RenderCapabilities } from "./types";

/** The H.264 baseline MIME the product has always used; kept as the default/fallback. */
export const H264_BASELINE_MIME = 'video/mp4; codecs="avc1.42E01E"';
/** H.264 High profile — the second profile the ADR's capability surface names. */
export const H264_HIGH_MIME = 'video/mp4; codecs="avc1.64001F"';
/** HEVC Main profile, `hvc1` sample entry. */
export const H265_HVC1_MIME = 'video/mp4; codecs="hvc1.1.6.L93.B0"';
/** HEVC Main profile, `hev1` (in-band parameter sets) sample entry. */
export const H265_HEV1_MIME = 'video/mp4; codecs="hev1.1.6.L93.B0"';

/** The MediaSource API this module probes (injected in tests). */
export interface MediaSourceLike {
  isTypeSupported(type: string): boolean;
}

function defaultMediaSource(): MediaSourceLike | null {
  const scope = globalThis as unknown as { MediaSource?: MediaSourceLike };
  const candidate = scope.MediaSource;
  if (!candidate || typeof candidate.isTypeSupported !== "function") return null;
  return candidate;
}

/** One `isTypeSupported` answer with the exact string that produced it. */
export interface CodecProbe {
  mime: string;
  supported: boolean;
}

/** Raw probe results, in the order the capabilities are derived from them. */
export interface CodecProbeResults {
  /** `false` when this runtime has no `MediaSource` at all (not a codec answer). */
  mediaSourcePresent: boolean;
  checks: CodecProbe[];
}

function probe(mime: string, api: MediaSourceLike | null): CodecProbe {
  if (!api) return { mime, supported: false };
  try {
    return { mime, supported: Boolean(api.isTypeSupported(mime)) };
  } catch {
    return { mime, supported: false };
  }
}

/**
 * Probes the codecs the player might be asked to open.
 *
 * `api` is injectable so tests can stub `MediaSource`; production always passes nothing and
 * therefore probes the real WebView2 runtime.
 */
export function probeCodecs(api: MediaSourceLike | null = defaultMediaSource()): CodecProbeResults {
  return {
    mediaSourcePresent: api !== null,
    checks: [
      probe(H264_BASELINE_MIME, api),
      probe(H264_HIGH_MIME, api),
      probe(H265_HVC1_MIME, api),
      probe(H265_HEV1_MIME, api),
    ],
  };
}

/**
 * Derives `RenderCapabilities` from real probe answers.
 *
 * `hevcOsExtension` is **not** a separate guess: on Windows, WebView2/Chromium reports HEVC
 * as supported exactly when the OS decoder ("Microsoft HEVC Video Extension") is present, so
 * the honest value is "this runtime will decode HEVC at all" — the OR of the two HEVC probes.
 * There is no web API that names the OS package, and inventing one would be a field that
 * lies. `webrtcAudio` is likewise measured: the WebRTC receiver must actually offer a
 * PCMA/PCMU codec.
 */
export function renderCapabilities(
  results: CodecProbeResults = probeCodecs(),
  webrtcAudioSupported: boolean = webrtcPcmaSupported(),
): RenderCapabilities {
  const supported = (mime: string): boolean =>
    results.checks.find((check) => check.mime === mime)?.supported ?? false;
  return {
    h264Baseline: supported(H264_BASELINE_MIME),
    h264High: supported(H264_HIGH_MIME),
    h265Hvc1: supported(H265_HVC1_MIME),
    h265Hev1: supported(H265_HEV1_MIME),
    webrtcAudio: webrtcAudioSupported,
    // Derived from the measured HEVC decode answer, never from an OS-package guess: the
    // browser is the only component that knows whether it can hand HEVC to a decoder.
    hevcOsExtension: supported(H265_HVC1_MIME) || supported(H265_HEV1_MIME),
  };
}

/** Whether this WebRTC stack offers PCMA (G.711 A-law), the audio-only consumer's codec. */
export function webrtcPcmaSupported(): boolean {
  const receiver = (globalThis as unknown as { RTCRtpReceiver?: { getCapabilities?: unknown } })
    .RTCRtpReceiver;
  if (!receiver || typeof receiver.getCapabilities !== "function") return false;
  try {
    const capabilities = (
      receiver.getCapabilities as (kind: string) => { codecs?: Array<{ mimeType?: string }> }
    )("audio");
    return (capabilities?.codecs ?? []).some((codec) =>
      /pcma|pcmu/i.test(String(codec?.mimeType ?? "")),
    );
  } catch {
    return false;
  }
}

/** Codec families the renderer can be asked to open, as the core reports them. */
export type CodecFamily = "h264" | "h265" | "unknown";

/**
 * A codec fact reported by the core (`stream_open.codec`, C16g).
 *
 * `probed: false` means the core could not ask the engine yet; `mseMime` is then the
 * historical H.264 default and the renderer must treat it as "not measured", not as a
 * measurement — an unmeasured stream may still be H.265, so an unsupported-codec terminal
 * state must not be entered from a default.
 */
export interface StreamCodec {
  family: CodecFamily;
  codecString: string | null;
  mseMime: string;
  probed: boolean;
}

/** What the renderer should do with one reported codec. */
export type CodecDecision =
  /** Open a MediaSource with `mime` (supported by this runtime). */
  | { kind: "open"; mime: string; family: CodecFamily }
  /** The stream's codec cannot be decoded here: terminal, do not reconnect. */
  | {
      kind: "unsupported";
      mime: string;
      family: CodecFamily;
      reason: "h265_no_os_decoder" | "codec_not_supported";
      codecString: string | null;
    };

/**
 * Chooses the MIME for a stream from the codec the core measured.
 *
 * The one rule that matters: a codec is opened **only** on the exact `codecs="…"` string the
 * engine announced, and only when this runtime says it can decode it. An H.265 stream on a
 * machine without the HEVC decoder resolves to `unsupported` (a terminal, honest state)
 * instead of an `avc1` MediaSource that can never decode the payload.
 */
export function negotiateMime(
  codec: StreamCodec | null | undefined,
  api: MediaSourceLike | null = defaultMediaSource(),
): CodecDecision {
  const family: CodecFamily = codec?.family ?? "unknown";
  const announced = codec?.codecString ?? null;
  const mime = codec?.mseMime || H264_BASELINE_MIME;
  // An unmeasured / unknown codec keeps the historical default and is *not* declared
  // unsupported: the core simply could not ask the engine, so there is nothing to judge.
  if (family === "unknown" || !announced) {
    return { kind: "open", mime, family };
  }
  // A runtime with no MediaSource at all tells us nothing about the *codec*: the transport
  // chooser already routes that case to WebRTC. Declaring a codec unsupported from the
  // absence of the whole API would condemn every stream in such a runtime.
  if (!api) return { kind: "open", mime, family };
  if (isTypeSupported(mime, api)) return { kind: "open", mime, family };
  return {
    kind: "unsupported",
    mime,
    family,
    reason: family === "h265" ? "h265_no_os_decoder" : "codec_not_supported",
    codecString: announced,
  };
}

/**
 * `MediaSource.isTypeSupported(mime)` for this runtime.
 *
 * A throwing implementation counts as unsupported, because `addSourceBuffer` would fail
 * identically. A missing `MediaSource` reports `false` here, but callers must not read that
 * as a codec verdict — see `negotiateMime`.
 */
export function isTypeSupported(mime: string, api: MediaSourceLike | null): boolean {
  if (!api) return false;
  try {
    return Boolean(api.isTypeSupported(mime));
  } catch {
    return false;
  }
}

/**
 * C22: reads the codec a `MediaSource` MIME names (`video/mp4; codecs="hvc1…"`).
 *
 * This is how the renderer interprets a MIME that came from the **stream itself** — the media
 * response's `Content-Type` — rather than from the core's `stream_open` probe. It only reports
 * what the string announces: no `codecs` parameter, an unparsable value or a family this
 * product does not transport returns `null`, and the caller must not invent a codec from it.
 * The family rules match the core's own parser: `avc1`/`avc3` → `h264`, `hvc1`/`hev1` →
 * `h265`. A multi-codec list uses its first video entry, because MSE opens one SourceBuffer
 * per codec.
 */
export function streamCodecFromMime(mime: string | null | undefined): StreamCodec | null {
  if (!mime) return null;
  const match = /codecs\s*=\s*(?:"([^"]+)"|([^;\s]+))/i.exec(mime);
  const raw = (match?.[1] ?? match?.[2] ?? "").trim();
  if (!raw) return null;
  const entries = raw.split(",").map((entry) => entry.trim());
  const video = entries.find((entry) => /^(?:avc[13]|hvc1|hev1)/i.test(entry)) ?? entries[0] ?? "";
  if (!video || !/^[A-Za-z0-9.-]+$/.test(video)) return null;
  const lowered = video.toLowerCase();
  const family: CodecFamily = lowered.startsWith("avc")
    ? "h264"
    : lowered.startsWith("hvc1") || lowered.startsWith("hev1")
      ? "h265"
      : "unknown";
  if (family === "unknown") return null;
  return { family, codecString: video, mseMime: mime, probed: true };
}

/** Human/UI-facing short codec label (`h265` → `H.265`). */
export function describeCodec(decision: CodecDecision): string {
  if (decision.kind === "unsupported") {
    return decision.codecString ?? decision.family.toUpperCase();
  }
  return decision.family === "unknown" ? "unknown" : decision.family.toUpperCase();
}
