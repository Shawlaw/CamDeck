// WebRTC playback path: browser offer -> go2rtc `POST /api/webrtc?src=...` ->
// answer -> remote track rendered in a <video>. No STUN/TURN servers are
// configured; the engine is configured with loopback ICE filters.

import type { StreamSpec, Verdict, WebRtcResult } from "../types";
import {
  createStreamAudioMeter,
  decodedAudioBytes,
  formatError,
  nowMs,
  pcmRmsFromMediaStream,
  sleep,
  startFrameCounter,
  teardownVideo,
  videoQuality,
  waitUntil,
} from "./media";

export interface WebRtcOptions {
  testId: string;
  video: HTMLVideoElement;
  engineBase: string;
  stream: StreamSpec;
  seconds: number;
}

function parseSdp(sdp: string) {
  const codecs: Record<string, string[]> = {};
  const directions: Record<string, string> = {};
  const candidates: string[] = [];
  let mid: string | null = null;
  for (const raw of sdp.split(/\r?\n/)) {
    const line = raw.trim();
    if (line.startsWith("m=")) {
      const parts = line.slice(2).split(/\s+/);
      mid = parts[0];
      codecs[mid] = codecs[mid] ?? [];
      directions[mid] = "";
    } else if (line.startsWith("a=mid:") && mid) {
      const newMid = line.slice(6).trim();
      codecs[newMid] = codecs[newMid] ?? [];
      if (directions[mid] !== undefined) directions[newMid] = directions[mid];
      mid = newMid;
    } else if (line.startsWith("a=rtpmap:") && mid) {
      const value = line.slice(9);
      const [pt, rest] = value.split(/\s+/, 2);
      const name = (rest ?? "").split("/")[0];
      if (name) codecs[mid].push(`${pt}:${name}`);
    } else if (
      mid &&
      ["sendonly", "recvonly", "inactive", "sendrecv"].includes(line.slice(2))
    ) {
      directions[mid] = line.slice(2);
    } else if (line.startsWith("a=candidate:")) {
      candidates.push(line.slice(2));
    }
  }
  return { codecs, directions, candidates };
}

function candidateAddresses(candidates: string[]): string[] {
  return candidates
    .map((c) => {
      const parts = c.replace(/^candidate:/, "").split(/\s+/);
      return parts[4] ?? "";
    })
    .filter(Boolean);
}

function isLoopbackAddress(address: string): boolean {
  return address === "::1" || /^127\./.test(address) || address === "localhost";
}

export function webrtcLoopbackOnly(candidates: string[]): boolean {
  const addresses = candidateAddresses(candidates);
  if (!addresses.length) return false;
  return addresses.every((a) => isLoopbackAddress(a));
}

async function waitIceGathering(pc: RTCPeerConnection, timeoutMs: number) {
  if (pc.iceGatheringState === "complete") return true;
  return new Promise<boolean>((resolve) => {
    const timer = setTimeout(() => {
      pc.removeEventListener("icegatheringstatechange", check);
      resolve(false);
    }, timeoutMs);
    const check = () => {
      if (pc.iceGatheringState === "complete") {
        clearTimeout(timer);
        pc.removeEventListener("icegatheringstatechange", check);
        resolve(true);
      }
    };
    pc.addEventListener("icegatheringstatechange", check);
  });
}

export async function runWebRtcTest(opts: WebRtcOptions): Promise<WebRtcResult> {
  const { video, engineBase, stream, seconds } = opts;
  const result: WebRtcResult = {
    testId: opts.testId,
    type: "webrtc",
    stream: stream.src,
    ok: false,
    stage: "start",
    notes: [],
  };
  if (typeof RTCPeerConnection === "undefined") {
    result.error = "RTCPeerConnection unavailable";
    result.stage = "feature";
    result.verdict = "BLOCKED";
    return result;
  }

  const pc = new RTCPeerConnection({ iceServers: [], iceCandidatePoolSize: 0 });
  const remoteStream = new MediaStream();
  const localCandidates: string[] = [];
  const frameCounter = startFrameCounter(video);
  let audioMeter: Awaited<ReturnType<typeof createStreamAudioMeter>> | null = null;
  const audioBefore = decodedAudioBytes(video) ?? 0;
  pc.onicecandidate = (event) => {
    if (event.candidate) localCandidates.push(event.candidate.candidate);
  };
  const trackKinds: string[] = [];
  pc.ontrack = (event) => {
    trackKinds.push(event.track.kind);
    remoteStream.addTrack(event.track);
  };
  video.muted = stream.kind !== "audio";
  video.playsInline = true;
  video.srcObject = remoteStream;

  try {
    // Offer both directions; the engine answers sendonly for what the source has
    // and inactive for the rest. Chromium only offers codecs it can decode, which
    // is exactly why H.265 cannot be negotiated from this browser.
    pc.addTransceiver("video", { direction: "recvonly" });
    pc.addTransceiver("audio", { direction: "recvonly" });

    result.stage = "create-offer";
    const offer = await pc.createOffer();
    await pc.setLocalDescription(offer);
    await waitIceGathering(pc, 3000);
    const offerSdp = pc.localDescription?.sdp ?? "";
    if (!offerSdp) {
      result.error = "empty local SDP offer";
      return result;
    }

    result.stage = "signalling";
    const t0 = nowMs();
    let response: Response;
    try {
      response = await fetch(
        `${engineBase}/api/webrtc?src=${encodeURIComponent(stream.src)}`,
        {
          method: "POST",
          headers: { "Content-Type": "application/sdp" },
          body: offerSdp,
          cache: "no-store",
        },
      );
    } catch (err) {
      result.error = `signalling fetch failed: ${formatError(err)}`;
      return result;
    }
    result.httpStatus = response.status;
    const answer = await response.text();
    if (!response.ok) {
      result.httpBody = answer.slice(0, 4000);
      result.error = `go2rtc WebRTC answer rejected with HTTP ${response.status}`;
      result.stage = "signalling-http";
      return result;
    }
    const parsed = parseSdp(answer);
    result.answerCodecs = parsed.codecs;
    result.answerDirection = parsed.directions;
    result.remoteCandidates = parsed.candidates;
    result.remoteCandidatesLoopbackOnly = webrtcLoopbackOnly(parsed.candidates);
    result.localCandidates = localCandidates;
    result.localCandidatesLoopbackOnly = webrtcLoopbackOnly(localCandidates);
    result.tracks = trackKinds;

    result.stage = "set-remote";
    await pc.setRemoteDescription({ type: "answer", sdp: answer });

    result.stage = "connect";
    const connected = await waitUntil(
      () =>
        pc.connectionState === "connected" ||
        pc.connectionState === "failed" ||
        pc.connectionState === "disconnected",
      15000,
    );
    result.connectionState = pc.connectionState;
    if (!connected || pc.connectionState !== "connected") {
      result.error = `ICE connection did not reach "connected" (state=${pc.connectionState})`;
      return result;
    }

    if (audioMeterAllowed()) {
      audioMeter = await createStreamAudioMeter(remoteStream);
      audioMeter?.start();
    }
    void video.play().catch((err) => {
      // Audio-only remote streams may stop the video element's playback; the
      // MediaStream audio meter keeps measuring independently.
      result.notes?.push(`video.play(): ${formatError(err)}`);
    });

    if (stream.kind === "video") {
      result.stage = "first-frame";
      const gotFrame = await waitUntil(() => frameCounter.firstFrameAt !== null, 15000);
      if (!gotFrame) {
        result.error = `no remote video frame within 15 s (tracks=${trackKinds.join(",")}, state=${pc.connectionState})`;
        return result;
      }
      result.firstFrameMs = Number((frameCounter.firstFrameAt! - t0).toFixed(1));
    }
    if (stream.kind === "audio") {
      // Audio-only source: wait until RTP audio has been decoded.
      await waitUntil(() => {
        const now = decodedAudioBytes(video) ?? 0;
        return now - audioBefore > 0;
      }, 4000);
    }

    result.stage = "measure";
    const framesAtStart = frameCounter.frames;
    const measureStart = nowMs();
    await sleep(seconds * 1000);
    const measureEnd = nowMs();
    const q = videoQuality(video);

    result.measurementSeconds = Number(((measureEnd - measureStart) / 1000).toFixed(3));
    if (stream.kind === "video") {
      result.frames = frameCounter.frames - framesAtStart;
      result.totalVideoFrames = q.totalVideoFrames;
      result.droppedVideoFrames = q.droppedVideoFrames;
      result.videoWidth = video.videoWidth;
      result.videoHeight = video.videoHeight;
    }
    if (audioMeter) {
      result.audio = audioMeter.stop();
    }

    const stats = await pc.getStats();
    const inbound: Record<string, Record<string, number | string | null>> = {};
    let audioEnergy: number | null = null;
    let audioLevel: number | null = null;
    stats.forEach((report) => {
      if (report.type === "inbound-rtp") {
        const kind = report.kind === "audio" ? "audio" : "video";
        inbound[kind] = {
          codec: report.codecId ?? null,
          packetsReceived: report.packetsReceived ?? null,
          bytesReceived: report.bytesReceived ?? null,
          framesDecoded: report.framesDecoded ?? null,
          framesDropped: report.framesDropped ?? null,
          frameWidth: report.frameWidth ?? null,
          frameHeight: report.frameHeight ?? null,
          totalSamplesReceived: report.totalSamplesReceived ?? null,
          totalAudioEnergy: report.totalAudioEnergy ?? null,
          audioLevel: report.audioLevel ?? null,
          jitter: report.jitter ?? null,
        };
        if (report.kind === "audio") {
          audioEnergy = typeof report.totalAudioEnergy === "number" ? report.totalAudioEnergy : null;
          audioLevel = typeof report.audioLevel === "number" ? report.audioLevel : null;
        }
      }
    });
    result.inbound = inbound;
    result.audioTotalEnergy = audioEnergy;
    result.audioLevel = audioLevel;
    if (stream.kind === "audio" && (audioEnergy ?? 0) <= 0 && (result.audio?.max ?? 0) <= 0) {
      // WebAudio/MediaElementSource can stay silent in a headless session even
      // when the RTP audio is real; decode the remote track directly instead.
      result.pcm = await Promise.race([
        pcmRmsFromMediaStream(remoteStream, 1500),
        sleep(4000).then(() => null),
      ]);
    }
    result.ok =
      stream.kind === "audio"
        ? (audioEnergy ?? 0) > 0 ||
          (result.audio?.max ?? 0) > 0 ||
          (result.pcm?.max ?? 0) > 0 ||
          (result.audio?.decodedAudioBytesDelta ?? 0) > 0
        : (result.frames ?? 0) > 0;
    result.stage = "done";
    result.verdict = result.ok ? "PASS" : "FAIL";
    return result;
  } catch (err) {
    result.error = formatError(err);
    result.verdict = "FAIL";
    return result;
  } finally {
    frameCounter.stop();
    audioMeter?.stop();
    audioMeter?.dispose();
    try {
      pc.close();
    } catch {
      /* ignore */
    }
    teardownVideo(video);
  }
}

function audioMeterAllowed(): boolean {
  // Headless Chromium has no physical output device; the meter is still created
  // because WebAudio rendering does not require one. The context state is
  // reported so a blocked meter is visible as a limitation, not silently zero.
  return true;
}

export function applyWebRtcVerdict(result: WebRtcResult, expectUnsupported: boolean): WebRtcResult {
  const rejected =
    !result.ok &&
    (result.stage === "signalling-http" || result.stage === "connect" || result.stage === "feature");
  let verdict: Verdict;
  if (expectUnsupported) {
    verdict = rejected ? "EXPECTED_REJECTION" : result.ok ? "UNEXPECTED_PASS" : "FAIL";
  } else {
    verdict = result.ok ? "PASS" : "FAIL";
  }
  return { ...result, expectedUnsupported: expectUnsupported, verdict };
}
