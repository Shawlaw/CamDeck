/**
 * C16g codec negotiation and runtime capability probes.
 *
 * These are the unit-level proofs for the two things that made every H.265 tile reconnect
 * forever: `RenderCapabilities` was never computed (a type with no producer), and the MSE
 * MIME was one hard-coded H.264 string. Both are now derived from measurements, and each
 * assertion here is sensitive to reverting that: hard-coding `avc1` again fails the
 * negotiation tests, and returning a constant `RenderCapabilities` fails the probe tests.
 */
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  H264_BASELINE_MIME,
  H264_HIGH_MIME,
  H265_HEV1_MIME,
  H265_HVC1_MIME,
  describeCodec,
  negotiateMime,
  probeCodecs,
  renderCapabilities,
  webrtcPcmaSupported,
  type MediaSourceLike,
  type StreamCodec,
} from "../src/player/capabilities";
import { MSE_MIME } from "../src/player/mse";

/** A stub `MediaSource` that answers from an explicit support list. */
function stubMediaSource(supported: string[]): MediaSourceLike & { calls: string[] } {
  const calls: string[] = [];
  return {
    calls,
    isTypeSupported(type: string): boolean {
      calls.push(type);
      return supported.includes(type);
    },
  };
}

function codec(family: "h264" | "h265" | "unknown", codecString: string | null, probed = true): StreamCodec {
  const mseMime = codecString ? `video/mp4; codecs="${codecString}"` : H264_BASELINE_MIME;
  return { family, codecString, mseMime, probed };
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("MIME negotiation per codec (C16g)", () => {
  /** The exact MIME the owner's camera produces. */
  const H265_OWNER_MIME = 'video/mp4; codecs="hvc1.1.6.L153.B0"';

  it("opens the exact hvc1 string the engine announced for an H.265 stream", () => {
    const api = stubMediaSource([H265_OWNER_MIME]);
    const decision = negotiateMime(codec("h265", "hvc1.1.6.L153.B0"), api);
    expect(decision.kind).toBe("open");
    if (decision.kind !== "open") return;
    // The owner's measured announcement: 6.1 Main, level 153, tier B0.
    expect(decision.mime).toBe(H265_OWNER_MIME);
    expect(decision.family).toBe("h265");
    // This is the regression that mattered: the hard-coded constant must not win.
    expect(decision.mime).not.toBe(MSE_MIME);
    // The runtime was asked about the exact string, not a generic "hvc1".
    expect(api.calls).toEqual([H265_OWNER_MIME]);
  });

  it("opens hev1 when that is what the engine reported", () => {
    const hev1 = 'video/mp4; codecs="hev1.1.6.L153.B0"';
    const decision = negotiateMime(
      codec("h265", "hev1.1.6.L153.B0"),
      stubMediaSource([H265_HVC1_MIME, hev1]),
    );
    expect(decision).toMatchObject({ kind: "open", mime: hev1 });
  });

  it("opens the engine's exact H.264 profile rather than the baseline constant", () => {
    const high = 'video/mp4; codecs="avc1.64001F"';
    const decision = negotiateMime(
      codec("h264", "avc1.64001F"),
      stubMediaSource([H264_BASELINE_MIME, H264_HIGH_MIME, high]),
    );
    expect(decision).toMatchObject({ kind: "open", mime: high });
  });

  it("keeps the historical default for an unmeasured stream instead of declaring it unsupported", () => {
    // `probed: false` means "the core could not ask the engine yet". A default is not a
    // measurement, so the tile must not be condemned by it.
    const decision = negotiateMime({ ...codec("unknown", null, false), mseMime: H264_BASELINE_MIME });
    expect(decision).toMatchObject({ kind: "open", mime: H264_BASELINE_MIME, family: "unknown" });
  });

  it("does not condemn a codec when the runtime has no MediaSource at all", () => {
    // No `MediaSource` is a *transport* fact (the controller routes those tiles to WebRTC),
    // not a codec verdict. Treating it as one would mark every stream unsupported in a
    // runtime that cannot do MSE but can still do WebRTC.
    const decision = negotiateMime(codec("h265", "hvc1.1.6.L153.B0"), null);
    expect(decision).toMatchObject({ kind: "open", family: "h265" });
  });

  it("declares H.265 unsupported on a runtime without an HEVC decoder (terminal, not retried)", () => {
    // No HEVC decoder: `isTypeSupported` is false for both HEVC sample entries.
    const api = stubMediaSource([H264_BASELINE_MIME]);
    const decision = negotiateMime(codec("h265", "hvc1.1.6.L153.B0"), api);
    expect(decision).toMatchObject({
      kind: "unsupported",
      family: "h265",
      reason: "h265_no_os_decoder",
      codecString: "hvc1.1.6.L153.B0",
    });
    // It must not silently downgrade the MIME and try to decode anyway.
    expect(decision.kind === "unsupported" && decision.mime).not.toBe(H264_BASELINE_MIME);
  });

  it("names H.265 in the message text so the owner sees what to fix", () => {
    const h265Decision = negotiateMime(codec("h265", "hvc1.1.6.L153.B0"), stubMediaSource([]));
    expect(describeCodec(h265Decision)).toBe("hvc1.1.6.L153.B0");
    const nonH265 = negotiateMime(codec("h264", "avc1.64001F"), stubMediaSource([]));
    expect(nonH265).toMatchObject({ kind: "unsupported", reason: "codec_not_supported" });
    expect(describeCodec(nonH265)).toBe("avc1.64001F");
  });
});

describe("RenderCapabilities from a real probe (C16g)", () => {
  it("derives every field from MediaSource.isTypeSupported answers", () => {
    const api = stubMediaSource([H264_BASELINE_MIME, H264_HIGH_MIME, H265_HVC1_MIME]);
    const results = probeCodecs(api);
    expect(results.mediaSourcePresent).toBe(true);
    // Each capability is probed with the exact MIME it names.
    expect(api.calls).toEqual([H264_BASELINE_MIME, H264_HIGH_MIME, H265_HVC1_MIME, H265_HEV1_MIME]);

    const capabilities = renderCapabilities(results, true);
    expect(capabilities).toEqual({
      h264Baseline: true,
      h264High: true,
      h265Hvc1: true,
      h265Hev1: false,
      webrtcAudio: true,
      // Honest: true because this runtime answered "supported" for HEVC, which on Windows
      // happens exactly when the OS HEVC decoder is installed.
      hevcOsExtension: true,
    });
  });

  it("reports H.265 unsupported (and hevcOsExtension false) on a runtime without the codec", () => {
    const capabilities = renderCapabilities(probeCodecs(stubMediaSource([H264_BASELINE_MIME])), true);
    expect(capabilities.h265Hvc1).toBe(false);
    expect(capabilities.h265Hev1).toBe(false);
    // The field must never claim an OS extension this runtime did not demonstrate.
    expect(capabilities.hevcOsExtension).toBe(false);
    expect(capabilities.h264Baseline).toBe(true);
  });

  it("is not a constant: no MediaSource at all reports everything false", () => {
    const results = probeCodecs(null);
    expect(results.mediaSourcePresent).toBe(false);
    const capabilities = renderCapabilities(results, false);
    expect(capabilities).toEqual({
      h264Baseline: false,
      h264High: false,
      h265Hvc1: false,
      h265Hev1: false,
      webrtcAudio: false,
      hevcOsExtension: false,
    });
  });

  it("reports webrtcAudio from the real receiver capabilities, not a hard-coded true", () => {
    vi.stubGlobal("RTCRtpReceiver", {
      getCapabilities: (kind: string) =>
        kind === "audio"
          ? { codecs: [{ mimeType: "audio/PCMA" }, { mimeType: "audio/opus" }] }
          : { codecs: [] },
    });
    expect(webrtcPcmaSupported()).toBe(true);
    vi.stubGlobal("RTCRtpReceiver", {
      getCapabilities: () => ({ codecs: [{ mimeType: "audio/opus" }] }),
    });
    expect(webrtcPcmaSupported()).toBe(false);
    vi.stubGlobal("RTCRtpReceiver", undefined);
    expect(webrtcPcmaSupported()).toBe(false);
  });

  it("probes the real global MediaSource when no stub is injected", () => {
    // The default path must reach the runtime's own MediaSource (this is exactly what the
    // release WebView2 probe relies on).
    class RuntimeMediaSource {
      static isTypeSupported(type: string): boolean {
        return type === H265_HVC1_MIME;
      }
    }
    vi.stubGlobal("MediaSource", RuntimeMediaSource);
    const capabilities = renderCapabilities();
    expect(capabilities.h265Hvc1).toBe(true);
    expect(capabilities.h264Baseline).toBe(false);
    expect(capabilities.hevcOsExtension).toBe(true);
    // Calling `probeCodecs()` with no argument must have used the global.
    expect(probeCodecs().checks.find((check) => check.mime === H265_HVC1_MIME)?.supported).toBe(true);
  });
});
