// Shared types for the C03 playback PoC. Keep everything JSON-serialisable: the
// same objects are POSTed to the harness sink, returned over CDP and embedded in
// docs/poc/tauri-player-report.md.

export type StreamKind = "video" | "audio";

export interface StreamSpec {
  /** go2rtc stream name passed as ?src= to the engine API. */
  src: string;
  kind: StreamKind;
  /** Codec string used for MediaSource.addSourceBuffer, e.g. avc1.42E01E. */
  mseCodec?: string;
  mseMime?: string;
  /** Human label for the report table. */
  label?: string;
}

export interface ProbeTest {
  id: string;
  type: "codecProbe" | "mse" | "webrtc" | "rendererInfo";
  stream?: string;
  seconds?: number;
  reps?: number;
  /** The test is expected to be rejected (e.g. G.711 over MSE). */
  expectUnsupported?: boolean;
}

export interface ProbePlan {
  planId: string;
  engineBase: string;
  streams: Record<string, StreamSpec>;
  tests: ProbeTest[];
  notes?: string;
}

export interface PocConfig {
  /** "tauri" or "browser"; browser includes the headless harness. */
  shell: "tauri" | "browser";
  /** Where results are POSTed. The harness sink is the same origin in headless mode. */
  sink?: string;
  /** Harness static config is served from /poc-config.json; Tauri config comes from a command. */
  engineBase: string;
  plan: ProbePlan;
  auto?: boolean;
  runId?: string;
  grid?: {
    tiles: number[];
    /** Stream name pattern, index substituted for {n}. */
    streamPattern: string;
    seconds: number;
  };
}

export interface AudioRms {
  samples: number;
  max: number;
  mean: number;
  nonSilentSamples: number;
  /** HTMLMediaElement.webkitAudioDecodedByteCount delta, when available. */
  decodedAudioBytesDelta?: number | null;
  contextState?: string;
  error?: string;
}

export type Verdict = "PASS" | "FAIL" | "EXPECTED_REJECTION" | "UNEXPECTED_PASS" | "BLOCKED";

export interface MseResult {
  testId: string;
  type: "mse";
  stream: string;
  mseMime: string;
  ok: boolean;
  verdict?: Verdict;
  expectedUnsupported?: boolean;
  stage: string;
  error?: string;
  httpStatus?: number;
  httpBody?: string;
  firstFrameMs?: number;
  frames?: number;
  measurementSeconds?: number;
  totalVideoFrames?: number;
  droppedVideoFrames?: number;
  videoWidth?: number;
  videoHeight?: number;
  bytesReceived?: number;
  chunks?: number;
  audio?: AudioRms;
  pcm?: { frames: number; samples: number; max: number; mean: number; error?: string } | null;
  hasAudioTrack?: boolean;
  isTypeSupported?: boolean;
  reps?: MseResult[];
  p50FirstFrameMs?: number;
  p95FirstFrameMs?: number;
  notes?: string[];
}

export interface WebRtcResult {
  testId: string;
  type: "webrtc";
  stream: string;
  ok: boolean;
  verdict?: Verdict;
  expectedUnsupported?: boolean;
  stage: string;
  error?: string;
  httpStatus?: number;
  httpBody?: string;
  answerCodecs?: Record<string, string[]>;
  answerDirection?: Record<string, string>;
  localCandidates?: string[];
  remoteCandidates?: string[];
  localCandidatesLoopbackOnly?: boolean;
  remoteCandidatesLoopbackOnly?: boolean;
  tracks?: string[];
  connectionState?: string;
  firstFrameMs?: number;
  frames?: number;
  measurementSeconds?: number;
  totalVideoFrames?: number;
  droppedVideoFrames?: number;
  videoWidth?: number;
  videoHeight?: number;
  inbound?: {
    video?: Record<string, number | string | null>;
    audio?: Record<string, number | string | null>;
  };
  audio?: AudioRms;
  pcm?: { frames: number; samples: number; max: number; mean: number; error?: string } | null;
  audioTotalEnergy?: number | null;
  audioLevel?: number | null;
  reps?: WebRtcResult[];
  p50FirstFrameMs?: number;
  p95FirstFrameMs?: number;
  notes?: string[];
}

export interface CodecCheck {
  id: string;
  mime: string;
  mediaSourceIsTypeSupported?: boolean | null;
  canPlayType?: string | null;
  decodingInfo?: {
    supported: boolean;
    smooth: boolean;
    powerEfficient: boolean;
  } | null;
  decodingInfoError?: string | null;
}

export interface CodecProbeResult {
  testId: string;
  type: "codecProbe";
  ok: boolean;
  checks: CodecCheck[];
  webrtcReceiveCodecs?: { video: string[]; audio: string[] };
  error?: string;
}

export interface RendererInfoResult {
  testId: string;
  type: "rendererInfo";
  ok: boolean;
  userAgent: string;
  platform: string;
  hardwareConcurrency: number;
  webglVendor?: string | null;
  webglRenderer?: string | null;
  webglVersion?: string | null;
  webgl2?: boolean;
  deviceMemoryGb?: number | null;
  audioSelfTest?: { contextState: string; rms: number; error?: string } | null;
  notes?: string[];
}

export interface GridTile {
  index: number;
  src: string;
  ok: boolean;
  firstFrameMs?: number | null;
  frames: number;
  error?: string;
}

export interface GridResult {
  scenario: "grid";
  tiles: number;
  seconds: number;
  ok: boolean;
  tilesStarted: number;
  tilesOk: number;
  framesTotal: number;
  firstFrameMsMax?: number | null;
  perTile: GridTile[];
  error?: string;
}

export interface ProbeReport {
  planId: string;
  shell: string;
  userAgent: string;
  startedAt: string;
  finishedAt: string;
  engineBase: string;
  results: Array<CodecProbeResult | MseResult | WebRtcResult | RendererInfoResult>;
  ok: boolean;
  errors: string[];
}

export interface SinkPayload {
  kind: "probe" | "grid";
  shell: string;
  runId?: string;
  receivedAt: string;
  report?: ProbeReport;
  grid?: GridResult;
  pageState?: Record<string, unknown>;
}
