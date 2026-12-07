// Test-plan runner. Executes the JSON plan from the harness, aggregates repeated
// runs into p50/p95 first-frame numbers, and POSTs the JSON result to the local
// sink. The exact same module runs inside the Tauri shell and in headless Edge.

import type {
  CodecProbeResult,
  GridResult,
  GridTile,
  MseResult,
  ProbePlan,
  ProbeReport,
  ProbeTest,
  RendererInfoResult,
  SinkPayload,
  StreamSpec,
  WebRtcResult,
} from "../types";
import { percentile, sleep, startFrameCounter } from "../player/media";
import { applyMseVerdict, mseMimeFor, runMseTest } from "../player/mse";
import { applyWebRtcVerdict, runWebRtcTest } from "../player/webrtc";
import { runCodecProbe, runRendererInfo } from "./codec";

export interface RunnerOptions {
  container: HTMLElement;
  sink?: string;
  shell: string;
  runId?: string;
  onProgress?: (message: string) => void;
}

function createVideo(container: HTMLElement, label: string): HTMLVideoElement {
  const card = document.createElement("div");
  card.className = "tile";
  const title = document.createElement("div");
  title.className = "tile-title";
  title.textContent = label;
  const video = document.createElement("video");
  video.autoplay = true;
  video.muted = true;
  video.playsInline = true;
  card.append(title, video);
  container.append(card);
  return video;
}

function videoCard(video: HTMLVideoElement): HTMLElement | null {
  return video.parentElement;
}

export async function runPlan(plan: ProbePlan, opts: RunnerOptions): Promise<ProbeReport> {
  const startedAt = new Date().toISOString();
  const report: ProbeReport = {
    planId: plan.planId,
    shell: opts.shell,
    userAgent: navigator.userAgent,
    startedAt,
    finishedAt: "",
    engineBase: plan.engineBase,
    results: [],
    ok: false,
    errors: [],
  };

  for (const test of plan.tests) {
    opts.onProgress?.(`running ${test.id}`);
    try {
      if (test.type === "codecProbe") {
        report.results.push(await runCodecProbe(test.id));
      } else if (test.type === "rendererInfo") {
        report.results.push(await runRendererInfo(test.id));
      } else if (test.type === "mse" || test.type === "webrtc") {
        const stream = plan.streams[test.stream ?? ""];
        if (!stream) {
          report.errors.push(`${test.id}: unknown stream "${test.stream}"`);
          continue;
        }
        report.results.push(
          await runRepeated(test, stream, plan.engineBase, opts, test.type),
        );
      }
      await sleep(400);
    } catch (err) {
      report.errors.push(`${test.id}: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  report.finishedAt = new Date().toISOString();
  report.ok = report.errors.length === 0 && report.results.every((r) => resultVerdict(r) !== "FAIL");
  if (opts.sink) {
    try {
      await postSink(opts.sink, {
        kind: "probe",
        shell: opts.shell,
        runId: opts.runId,
        receivedAt: new Date().toISOString(),
        report,
      });
    } catch (err) {
      report.errors.push(`sink POST failed: ${err instanceof Error ? err.message : String(err)}`);
    }
  }
  return report;
}

function resultVerdict(result: { verdict?: string; ok?: boolean }): string {
  if (result.verdict) return result.verdict;
  return result.ok ? "PASS" : "FAIL";
}

async function runRepeated(
  test: ProbeTest,
  stream: StreamSpec,
  engineBase: string,
  opts: RunnerOptions,
  kind: "mse" | "webrtc",
): Promise<MseResult | WebRtcResult> {
  const reps = Math.max(1, test.reps ?? 1);
  const seconds = test.seconds ?? 10;
  const withAudio = stream.kind === "audio" || Boolean((test as any).withAudio);
  const results: Array<MseResult | WebRtcResult> = [];
  for (let rep = 0; rep < reps; rep += 1) {
    opts.onProgress?.(`${test.id} rep ${rep + 1}/${reps}`);
    const video = createVideo(opts.container, `${test.id} · ${stream.src} · ${rep + 1}/${reps}`);
    try {
      if (kind === "mse") {
        const r = await runMseTest({
          testId: test.id,
          video,
          engineBase,
          stream,
          seconds,
          withAudio,
        });
        results.push(applyMseVerdict(r, Boolean(test.expectUnsupported)));
      } else {
        const r = await runWebRtcTest({
          testId: test.id,
          video,
          engineBase,
          stream,
          seconds,
        });
        results.push(applyWebRtcVerdict(r, Boolean(test.expectUnsupported)));
      }
    } finally {
      const card = videoCard(video);
      card?.remove();
    }
    await sleep(700);
  }
  const first = results[0];
  if (!first) throw new Error("no repetition executed");
  const firstFrames = results
    .map((r) => (r as any).firstFrameMs)
    .filter((v: unknown): v is number => typeof v === "number");
  const unsupportedAll = results.every((r) => r.verdict === "EXPECTED_REJECTION");
  const primary = { ...first } as any;
  primary.reps = results;
  if (kind === "mse") {
    primary.mseMime = mseMimeFor(stream);
  }
  primary.p50FirstFrameMs = percentile(firstFrames, 50);
  primary.p95FirstFrameMs = percentile(firstFrames, 95);
  if (test.expectUnsupported && unsupportedAll) {
    primary.verdict = "EXPECTED_REJECTION";
    primary.ok = false;
  }
  return primary as MseResult | WebRtcResult;
}

export async function runGrid(opts: {
  tiles: number;
  streamPattern: string;
  seconds: number;
  engineBase: string;
  container: HTMLElement;
  onProgress?: (message: string) => void;
}): Promise<GridResult> {
  const { tiles, streamPattern, seconds, engineBase, container } = opts;
  container.replaceChildren();
  const perTile: GridTile[] = [];
  const jobs: Promise<void>[] = [];
  const startAt = performance.now();
  for (let i = 1; i <= tiles; i += 1) {
    const src = streamPattern.replace("{n}", String(i));
    const video = createVideo(container, `tile ${i} · ${src}`);
    const counter = startFrameCounter(video);
    const job = (async () => {
      const r = await runMseTest({
        testId: `grid-${tiles}-${i}`,
        video,
        engineBase,
        stream: { src, kind: "video", mseCodec: "avc1.42E01E" },
        seconds,
        withAudio: false,
      });
      counter.stop();
      perTile.push({
        index: i,
        src,
        ok: r.ok,
        firstFrameMs: r.firstFrameMs ?? null,
        frames: r.frames ?? 0,
        error: r.error,
      });
      const card = videoCard(video);
      card?.classList.toggle("failed", !r.ok);
    })();
    jobs.push(job);
  }
  opts.onProgress?.(`grid ${tiles}: ${jobs.length} tiles started`);
  await Promise.all(jobs);
  perTile.sort((a, b) => a.index - b.index);
  const elapsed = (performance.now() - startAt) / 1000;
  const framesTotal = perTile.reduce((sum, t) => sum + t.frames, 0);
  const firstFrames = perTile
    .map((t) => t.firstFrameMs)
    .filter((v): v is number => typeof v === "number");
  return {
    scenario: "grid",
    tiles,
    seconds,
    ok: perTile.length === tiles && perTile.every((t) => t.ok && t.frames > 0),
    tilesStarted: perTile.length,
    tilesOk: perTile.filter((t) => t.ok).length,
    framesTotal,
    firstFrameMsMax: firstFrames.length ? Math.max(...firstFrames) : null,
    perTile,
    error: perTile
      .filter((t) => !t.ok)
      .map((t) => `${t.src}: ${t.error ?? "no frames"}`)
      .join("; ") || undefined,
  };
}

export async function postSink(sink: string, payload: SinkPayload): Promise<void> {
  const url = sink.replace(/\/$/, "");
  const response = await fetch(url + "/result", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
    cache: "no-store",
  });
  if (!response.ok) throw new Error(`sink HTTP ${response.status}`);
}
