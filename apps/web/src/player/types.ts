/**
 * Player contract (TypeScript half) — **C07 defines the interface only**.
 *
 * ADR-0004 freezes the renderer architecture (MSE H.264 primary, one bounded WebRTC
 * H.264 fallback, WebRTC PCMA/PCMU audio-only, no native/mpv backend). C08 implements
 * this interface and the Rust `PlayerBackend` trait; C07's UI renders honest placeholder
 * states and never fakes video.
 *
 * The `streamToken` is a short-lived per-stream capability. It must only be written into
 * the media request header by the player module: never into a URL, log, toast, store
 * persisted to disk, or error message.
 */

export type TransportPolicy = "mse_primary" | "webrtc";

export type CodecHint = "h264" | "h265" | "unknown";

export type AudioState = "muted" | "playing" | "unavailable";

export interface StreamToken {
  /** Opaque capability minted by the Rust core; do not log. */
  readonly value: string;
  /** Expiry, Unix milliseconds. */
  readonly expiresAtMs: number;
}

export interface MediaSession {
  /** Engine stream id (opaque, app-internal). */
  streamId: string;
  codecHint: CodecHint;
  token: StreamToken;
  muted: boolean;
  tileIndex: number;
  transportPolicy: TransportPolicy;
  firstFrameDeadlineMs: number;
}

export interface PlaybackStats {
  transport: TransportPolicy | null;
  firstFrameMs: number | null;
  presentedFrames: number;
  decodedFrames: number;
  droppedFrames: number;
  width: number;
  height: number;
  audioState: AudioState;
  audioEnergy: number;
  capabilityExpiresAtMs: number | null;
  fallbackCount: number;
}

export type PlayerErrorCode =
  | "engine_unreachable"
  | "signalling_rejected"
  | "mse_rejected"
  | "codec_unsupported"
  | "decode_stalled"
  | "media_source_failed"
  | "capability_rejected"
  | "capability_expired"
  | "transport_fallback"
  | "audio_unavailable"
  | "timeout"
  | "closed_by_user"
  | "internal";

export interface PlayerError {
  code: PlayerErrorCode;
  /** Redacted, user-safe detail (never tokens/URLs). */
  detail?: string;
}

export interface RenderCapabilities {
  h264Baseline: boolean;
  h264High: boolean;
  h265Hvc1: boolean;
  h265Hev1: boolean;
  webrtcAudio: boolean;
  hevcOsExtension: boolean;
}

export type PlayerEvent =
  | { type: "opened" }
  | { type: "first_frame" }
  | { type: "stalled" }
  | { type: "fell_back"; from: TransportPolicy; to: TransportPolicy; reason: PlayerError }
  | { type: "codec_unsupported"; codec: string; reason: string }
  | { type: "capability_lost" }
  | { type: "engine_restarted" }
  | { type: "closed" }
  | { type: "error"; error: PlayerError };

/** Session handle owned by the player module. */
export type SessionHandle = number;

/**
 * Player backend contract (C08 implements; C07 consumes the type only).
 *
 * Lifecycle rules from ADR-0004 §5.1: open on tile mount, close on unmount/layout
 * change/stop, at most one fallback per open, at most 9 concurrent video consumers
 * (16-up is not approved), and teardown must not leave engine consumers behind.
 */
export interface PlayerBackend {
  open(session: MediaSession): Promise<SessionHandle>;
  close(handle: SessionHandle): Promise<void>;
  stats(handle: SessionHandle): Promise<PlaybackStats>;
  setMuted(handle: SessionHandle, muted: boolean): Promise<void>;
  refreshCapability(handle: SessionHandle, token: StreamToken): Promise<void>;
  probe(): Promise<RenderCapabilities>;
  setTileSlot(handle: SessionHandle, tileIndex: number): Promise<void>;
  onEvent(listener: (event: PlayerEvent) => void): () => void;
}

/** Maximum concurrent video consumers approved by ADR-0004 §5.1. */
export const MAX_CONCURRENT_CONSUMERS = 9;
