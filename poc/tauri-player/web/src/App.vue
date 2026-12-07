<script setup lang="ts">
import { onMounted, reactive, ref } from "vue";
import type {
  GridResult,
  MseResult,
  PocConfig,
  ProbeReport,
  ProbeTest,
  WebRtcResult,
} from "./types";
import { loadConfig, pageParams } from "./config";
import { runGrid, runPlan } from "./probe/runner";

const container = ref<HTMLElement | null>(null);
const status = reactive({
  kind: "idle" as "idle" | "running" | "done" | "error",
  message: "loading config",
});
const config = ref<PocConfig | null>(null);
const configError = ref<string | null>(null);
const report = ref<ProbeReport | null>(null);
const grid = ref<GridResult | null>(null);
const rows = ref<
  Array<{
    id: string;
    type: string;
    verdict: string;
    firstFrame: string;
    frames: string;
    audio: string;
    detail: string;
  }>
>([]);
const params = pageParams();

let markReady: () => void = () => {};
const readyPromise = new Promise<void>((resolve) => {
  markReady = resolve;
});

function setStatus(kind: typeof status.kind, message: string) {
  status.kind = kind;
  status.message = message;
}

async function executeProbe(planJson?: string): Promise<ProbeReport> {
  if (configError.value) throw new Error(configError.value);
  const cfg = config.value;
  if (!cfg) throw new Error("config not loaded");
  const plan = planJson ? JSON.parse(planJson) : cfg.plan;
  if (!plan.engineBase) plan.engineBase = cfg.engineBase;
  setStatus("running", `probe ${plan.planId}: ${plan.tests.length} tests`);
  rows.value = [];
  report.value = null;
  const result = await runPlan(plan, {
    container: container.value!,
    sink: cfg.sink,
    shell: cfg.shell,
    runId: cfg.runId,
    onProgress: (message) => setStatus("running", message),
  });
  report.value = result;
  rows.value = result.results.map((r) => {
    const anyR = r as any;
    if (r.type === "mse" || r.type === "webrtc") {
      const audio = anyR.audio;
      return {
        id: r.testId,
        type: `${r.type} ${anyR.stream}`,
        verdict: String(anyR.verdict ?? (r.ok ? "PASS" : "FAIL")),
        firstFrame:
          anyR.p50FirstFrameMs != null
            ? `p50 ${anyR.p50FirstFrameMs} / p95 ${anyR.p95FirstFrameMs}`
            : anyR.firstFrameMs != null
              ? String(anyR.firstFrameMs)
              : "-",
        frames: anyR.frames != null ? String(anyR.frames) : "-",
        audio:
          audio != null
            ? `rms ${audio.max} (${audio.nonSilentSamples}/${audio.samples})`
            : anyR.audioTotalEnergy != null
              ? `energy ${Number(anyR.audioTotalEnergy).toFixed(2)}`
              : "-",
        detail: anyR.error ? String(anyR.error) : String(anyR.stage ?? ""),
      };
    }
    return {
      id: r.testId,
      type: r.type,
      verdict: r.ok ? "PASS" : "FAIL",
      firstFrame: "-",
      frames: "-",
      audio: "-",
      detail: (r as any).error ?? "",
    };
  });
  setStatus(result.ok ? "done" : "error", `probe finished: ${result.ok ? "PASS" : "FAIL"}`);
  return result;
}

async function executeGrid(tiles?: number): Promise<GridResult> {
  if (configError.value) throw new Error(configError.value);
  const cfg = config.value;
  if (!cfg) throw new Error("config not loaded");
  const count = tiles ?? cfg.grid?.tiles?.[0] ?? 4;
  setStatus("running", `grid ${count} tiles`);
  const result = await runGrid({
    tiles: count,
    streamPattern: cfg.grid?.streamPattern ?? "h264_{n}",
    seconds: cfg.grid?.seconds ?? 10,
    engineBase: cfg.engineBase,
    container: container.value!,
    onProgress: (message) => setStatus("running", message),
  });
  grid.value = result;
  if (cfg.sink) {
    try {
      await fetch(cfg.sink.replace(/\/$/, "") + "/result", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          kind: "grid",
          shell: cfg.shell,
          runId: cfg.runId,
          receivedAt: new Date().toISOString(),
          grid: result,
        }),
      });
    } catch (err) {
      result.error = `${result.error ?? ""} sink POST failed: ${String(err)}`.trim();
    }
  }
  setStatus(result.ok ? "done" : "error", `grid ${count}: ${result.tilesOk}/${count} tiles, ${result.framesTotal} frames`);
  return result;
}

async function listVideos() {
  const videos = Array.from(document.querySelectorAll("video"));
  const frames: number[] = [];
  for (const video of videos) {
    frames.push((video as any).getVideoPlaybackQuality?.().totalVideoFrames ?? 0);
  }
  return {
    videos: videos.length,
    playing: videos.filter((v) => !v.paused).length,
    totalVideoFrames: frames.reduce((a, b) => a + b, 0),
    titles: videos.length,
  };
}

onMounted(async () => {
  try {
    config.value = await loadConfig();
    // The harness can request an auto-run for a page served from loopback (the
    // Tauri shell check reuses the same server config for both modes).
    if (new URLSearchParams(window.location.search).get("auto") === "1") {
      config.value.auto = true;
    }
    setStatus("idle", `config loaded (${config.value.shell}); mode=${params.mode}`);
    markReady();
    if (config.value.auto) {
      if (params.mode === "grid") {
        void executeGrid().catch((err) => setStatus("error", String(err)));
      } else {
        void executeProbe().catch((err) => setStatus("error", String(err)));
      }
    }
  } catch (err) {
    configError.value = err instanceof Error ? err.message : String(err);
    setStatus("error", `config error: ${configError.value}`);
    markReady();
  }
});

// Automation surface used by scripts/poc/c03_measure.mjs over CDP and by the
// Tauri shell check. Promise-returning calls are safe to await from CDP.
const pocApi = {
  ready: null as Promise<void> | null,
  config: () => config.value,
  state: () => ({
    status: status.kind,
    message: status.message,
    configError: configError.value,
    shell: config.value?.shell ?? null,
    runId: config.value?.runId ?? null,
    reportReady: report.value !== null,
    gridReady: grid.value !== null,
  }),
  runProbe: executeProbe,
  runGrid: executeGrid,
  lastReport: () => report.value,
  lastGrid: () => grid.value,
  listVideos,
};
(window as any).__POC__ = pocApi;
pocApi.ready = readyPromise;
</script>

<template>
  <header>
    <h1>CamDeck Fork — C03 playback PoC</h1>
    <span class="badge">{{ config?.shell ?? "?" }}</span>
    <span class="badge">{{ params.service }}</span>
    <span class="badge" v-if="config?.engineBase">{{ config.engineBase }}</span>
    <span class="badge" v-if="config?.runId">{{ config.runId }}</span>
  </header>

  <div class="status" :class="status.kind">
    <span class="dot"></span>
    <span id="poc-status">{{ status.message }}</span>
  </div>
  <div class="meta" v-if="configError">config error: {{ configError }}</div>
  <div class="meta" v-else-if="config">plan {{ config.plan?.planId }} · {{ config.plan?.tests?.length }} tests</div>

  <table v-if="rows.length">
    <thead>
      <tr>
        <th>test</th>
        <th>kind / stream</th>
        <th>verdict</th>
        <th>first frame (ms)</th>
        <th>frames</th>
        <th>audio</th>
        <th>detail</th>
      </tr>
    </thead>
    <tbody>
      <tr v-for="row in rows" :key="row.id + row.type">
        <td class="mono">{{ row.id }}</td>
        <td class="mono">{{ row.type }}</td>
        <td :class="row.verdict">{{ row.verdict }}</td>
        <td class="mono">{{ row.firstFrame }}</td>
        <td class="mono">{{ row.frames }}</td>
        <td class="mono">{{ row.audio }}</td>
        <td class="mono">{{ row.detail }}</td>
      </tr>
    </tbody>
  </table>

  <div class="meta" v-if="grid">
    grid {{ grid.tiles }}: {{ grid.tilesOk }}/{{ grid.tiles }} tiles · {{ grid.framesTotal }} frames ·
    max first frame {{ grid.firstFrameMsMax }} ms
  </div>

  <div
    ref="container"
    class="grid"
    :class="'tiles-' + (grid?.tiles ?? (params.mode === 'grid' ? 4 : 1))"
  ></div>

  <pre v-if="report">{{ JSON.stringify({ ok: report.ok, errors: report.errors }, null, 2) }}</pre>
</template>

<style scoped>
/* Layout classes live in style.css; the dynamic grid column count is bound above. */
</style>
