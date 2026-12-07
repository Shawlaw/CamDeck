/**
 * WebRTC video/audio module — the single permitted fallback (video) and the audio-only
 * consumer for unmuted tiles (ADR-0004 §3.3).
 *
 * `iceServers` is always `[]`: there is no STUN/TURN server on the loopback path and the
 * engine never gathers non-loopback candidates (C10). The capability token travels only in
 * the signalling POST header; the response is an SDP answer.
 */

export const WEBRTC_PATH = "/api/webrtc";

export type RtcStats = {
  audioEnergy: number;
  audioReceived: boolean;
  videoWidth: number;
  videoHeight: number;
  framesDecoded: number;
};

export type RtcHooks = {
  onError: (stage: string, status?: number) => void;
  onTrack: (stream: MediaStream) => void;
};

export class WebRtcSession {
  private pc: RTCPeerConnection | null = null;
  private closed = false;

  constructor(private readonly hooks: RtcHooks) {}

  static supported(): boolean {
    return typeof RTCPeerConnection !== "undefined";
  }

  get peer(): RTCPeerConnection | null {
    return this.pc;
  }

  async start(
    engineOrigin: string,
    streamId: string,
    token: string,
    kinds: Array<"video" | "audio"> = ["video"],
  ): Promise<void> {
    this.closed = false;
    let stage = "peer";
    try {
      const pc = new RTCPeerConnection({ iceServers: [] });
      this.pc = pc;
      for (const kind of kinds) {
        pc.addTransceiver(kind, { direction: "recvonly" });
      }
      const remote = new MediaStream();
      pc.addEventListener("track", (event) => {
        remote.addTrack(event.track);
        this.hooks.onTrack(remote);
      });
      pc.addEventListener("connectionstatechange", () => {
        if (this.closed) return;
        if (pc.connectionState === "failed") this.hooks.onError("connection");
      });
      stage = "offer";
      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      await waitForIceGathering(pc);
      stage = "signalling";
      const response = await fetch(
        `${engineOrigin}${WEBRTC_PATH}?src=${encodeURIComponent(streamId)}`,
        {
          method: "POST",
          headers: {
            "Content-Type": "application/sdp",
            "X-CamDeck-Capability": token,
          },
          body: pc.localDescription?.sdp ?? offer.sdp ?? "",
          cache: "no-store",
        },
      );
      if (!response.ok) {
        stage = `signalling_${response.status}`;
        throw new Error(`status_${response.status}`);
      }
      stage = "answer";
      const answer = await response.text();
      if (!answer.trim().startsWith("v=0")) throw new Error("not_sdp");
      stage = "remote_description";
      await pc.setRemoteDescription({ type: "answer", sdp: answer });
    } catch (error) {
      // Re-label the failure with the stage; the caller only surfaces a fixed code.
      this.close();
      const name = error instanceof Error ? error.name : "error";
      throw new Error(`webrtc_${stage}:${name}`);
    }
  }

  async stats(): Promise<RtcStats> {
    const empty: RtcStats = {
      audioEnergy: 0,
      audioReceived: false,
      videoWidth: 0,
      videoHeight: 0,
      framesDecoded: 0,
    };
    if (!this.pc) return empty;
    const report = await this.pc.getStats();
    const out = { ...empty };
    report.forEach((entry) => {
      const stats = entry as unknown as Record<string, unknown>;
      if (stats.type === "inbound-rtp" && stats.kind === "audio") {
        out.audioReceived = Number(stats.packetsReceived ?? 0) > 0;
        out.audioEnergy = Math.min(1, Number(stats.totalAudioEnergy ?? 0));
      }
      if (stats.type === "inbound-rtp" && stats.kind === "video") {
        out.framesDecoded = Number(stats.framesDecoded ?? 0);
        out.videoWidth = Number(stats.frameWidth ?? 0);
        out.videoHeight = Number(stats.frameHeight ?? 0);
      }
    });
    return out;
  }

  close(): void {
    this.closed = true;
    this.pc?.close();
    this.pc = null;
  }
}

async function waitForIceGathering(pc: RTCPeerConnection, timeoutMs = 2000): Promise<void> {
  if (pc.iceGatheringState === "complete") return;
  await new Promise<void>((resolve) => {
    const done = (): void => {
      clearTimeout(timer);
      pc.removeEventListener("icegatheringstatechange", check);
      resolve();
    };
    const check = (): void => {
      if (pc.iceGatheringState === "complete") done();
    };
    const timer = setTimeout(done, timeoutMs);
    pc.addEventListener("icegatheringstatechange", check);
  });
}
