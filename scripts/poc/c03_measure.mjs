#!/usr/bin/env node
// C03 playback measurement harness (Windows, no third-party dependencies).
//
// What it does, without a visible desktop session:
//   1. generates synthetic H.264 / H.265 / G.711 media with ffmpeg;
//   2. starts a loopback "camera" go2rtc instance that receives the ffmpeg RTSP
//      pushes, and the go2rtc engine under test (the C02 build) pulling them;
//   3. serves the built Vue PoC over loopback, plus /poc-config.json and the
//      /result JSON sink that the page POSTs to;
//   4. launches headless Edge (Chromium/WebView2 engine family) with a fresh
//      temp profile and a DevTools endpoint, drives the page over CDP, runs the
//      probe plan and the 1/4/9 grid scenarios, samples CPU/RSS of the browser
//      and engine process trees, captures real headless screenshots;
//   5. or, with --tauri-exe, launches the real Tauri app and records what the
//      WebView2 shell does in this session (sink result, WebView2 CDP, failure);
//   6. writes JSON reports/logs/screenshots to the evidence directory and kills
//      and verifies every process it started.
//
// Usage (headless measurement):
//   node scripts/poc/c03_measure.mjs \
//     --engine <go2rtc.exe> --web-dist poc/tauri-player/web/dist \
//     --outdir .agent-local/evidence/C03 --work .agent-local/build/c03/run
//
// Usage (Tauri shell check):
//   node scripts/poc/c03_measure.mjs --tauri-exe <camdeck-poc-player.exe> \
//     --engine <go2rtc.exe> --outdir .agent-local/evidence/C03 \
//     --work .agent-local/build/c03/run-tauri
//
// Exit codes: 0 = all measured scenarios passed and cleanup verified; 1 = a
// scenario failed; 2 = environment/setup failure; 3 = cleanup could not be
// verified. The JSON report is written in every case.

import { spawn, execFile } from "node:child_process";
import { createServer } from "node:http";
import { createHash } from "node:crypto";
import {
  appendFileSync,
  closeSync,
  createWriteStream,
  existsSync,
  mkdirSync,
  openSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, extname, isAbsolute, join, normalize, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const execFileP = promisify(execFile);
const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, "..", "..");
const IS_WINDOWS = process.platform === "win32";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ------------------------------------------------------------------ CLI

function parseArgs(argv) {
  const args = {
    engine: null,
    "web-dist": join(REPO_ROOT, "poc", "tauri-player", "web", "dist"),
    outdir: join(REPO_ROOT, ".agent-local", "evidence", "C03"),
    work: join(REPO_ROOT, ".agent-local", "build", "c03", "run"),
    edge: "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    ffmpeg: "ffmpeg",
    ffprobe: "ffprobe",
    seconds: 10,
    "grid-seconds": 10,
    reps: 3,
    "grid-reps": 1,
    "skip-grid": false,
    "skip-probe": false,
    "env-only": false,
    "tauri-exe": null,
    "tauri-timeout": 150,
    keep: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i];
    if (!key.startsWith("--")) throw new Error(`unexpected argument ${key}`);
    const name = key.slice(2);
    if (name in args && typeof args[name] === "boolean") {
      args[name] = true;
    } else if (["seconds", "grid-seconds", "reps", "grid-reps", "tauri-timeout"].includes(name)) {
      args[name] = Number(argv[++i]);
    } else {
      args[name] = argv[++i];
    }
  }
  if (!args.engine) throw new Error("--engine <go2rtc binary> is required");
  return args;
}

const ARGS = parseArgs(process.argv.slice(2));
const GRID_FILE_INDEX = { 1: 0, 4: 1, 9: 2 };

// ------------------------------------------------------------------ utils

function log(msg) {
  process.stdout.write(`[c03] ${msg}\n`);
}

function sha256File(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function ensureDir(path) {
  mkdirSync(path, { recursive: true });
  return path;
}

function writeJson(name, value) {
  const path = join(ARGS.outdir, name);
  writeFileSync(path, JSON.stringify(value, null, 2));
  log(`wrote ${name}`);
  return path;
}

function writeText(name, text) {
  const path = join(ARGS.outdir, name);
  writeFileSync(path, text);
  return path;
}

async function freePort() {
  return new Promise((res, rej) => {
    const server = createServer();
    server.unref();
    server.on("error", rej);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => res(port));
    });
  });
}

async function runCapture(file, args, opts = {}) {
  try {
    const { stdout, stderr } = await execFileP(file, args, {
      timeout: opts.timeout ?? 60000,
      maxBuffer: 64 * 1024 * 1024,
      windowsHide: true,
      ...opts,
    });
    return { exitCode: 0, stdout, stderr };
  } catch (err) {
    return {
      exitCode: typeof err.code === "number" ? err.code : 1,
      stdout: err.stdout ?? "",
      stderr: err.stderr ?? String(err),
      error: String(err),
    };
  }
}

async function fetchJson(url, timeoutMs = 10000) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const res = await fetch(url, { signal: controller.signal, cache: "no-store" });
    const text = await res.text();
    let json = null;
    try {
      json = JSON.parse(text);
    } catch {
      /* not json */
    }
    return { status: res.status, ok: res.ok, headers: Object.fromEntries(res.headers), text, json };
  } finally {
    clearTimeout(timer);
  }
}

async function waitHttp(url, timeoutMs, label) {
  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(url, { cache: "no-store" });
      if (res.ok) return true;
      lastError = `HTTP ${res.status}`;
    } catch (err) {
      lastError = String(err);
    }
    await sleep(250);
  }
  throw new Error(`${label ?? url} not ready after ${timeoutMs} ms (${lastError})`);
}

function spawnLogged(name, file, args, logPath, env) {
  // Synchronous fd: child_process.spawn rejects not-yet-open WriteStreams.
  if (existsSync(logPath)) rmSync(logPath, { force: true });
  const fd = openSync(logPath, "a");
  writeFileSync(logPath, `# ${name}: ${file} ${args.join(" ")}\n`);
  const child = spawn(file, args, {
    stdio: ["ignore", fd, fd],
    windowsHide: true,
    env: { ...process.env, ...(env ?? {}) },
  });
  closeSync(fd);
  child.on("error", (err) => {
    try {
      appendFileSync(logPath, `# spawn error: ${err}\n`);
    } catch {
      /* ignore */
    }
  });
  const entry = { name, file, args, child, pid: child.pid, logPath, stream: { end() {} } };
  log(`started ${name} pid=${child.pid}`);
  return entry;
}

async function killProcessTree(pid) {
  if (!pid) return { pid, killed: false, reason: "no pid" };
  if (IS_WINDOWS) {
    const r = await runCapture("taskkill", ["/PID", String(pid), "/T", "/F"], { timeout: 20000 });
    return { pid, killed: r.exitCode === 0, stderr: r.stderr.trim(), stdout: r.stdout.trim() };
  }
  try {
    process.kill(pid, "SIGKILL");
    return { pid, killed: true };
  } catch (err) {
    return { pid, killed: false, stderr: String(err) };
  }
}

function closeStreams(entries) {
  for (const entry of entries) {
    try {
      entry.stream.end();
    } catch {
      /* ignore */
    }
  }
}

async function processAlive(pid) {
  if (!pid) return false;
  const r = await runCapture("pwsh", [
    "-NoProfile",
    "-NonInteractive",
    "-Command",
    `if (Get-Process -Id ${pid} -ErrorAction SilentlyContinue) { 'alive' } else { 'dead' }`,
  ], { timeout: 15000 });
  return r.stdout.trim() === "alive";
}

// ------------------------------------------------------------------ media

function ffmpegJobs(mediaDir) {
  return {
    "h264.mp4": [
      "-hide_banner", "-loglevel", "error", "-y",
      "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30", "-t", "10",
      "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
      "-pix_fmt", "yuv420p", "-g", "30", "-f", "mp4", join(mediaDir, "h264.mp4"),
    ],
    "h265.mp4": [
      "-hide_banner", "-loglevel", "error", "-y",
      "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30", "-t", "10",
      "-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=error",
      "-pix_fmt", "yuv420p", "-g", "30", "-f", "mp4", join(mediaDir, "h265.mp4"),
    ],
    "g711_alaw.wav": [
      "-hide_banner", "-loglevel", "error", "-y",
      "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=8000:duration=10",
      "-c:a", "pcm_alaw", "-ac", "1", "-f", "wav", join(mediaDir, "g711_alaw.wav"),
    ],
  };
}

async function generateMedia(mediaDir, evidence) {
  ensureDir(mediaDir);
  const report = { jobs: {}, probes: {} };
  for (const [name, args] of Object.entries(ffmpegJobs(mediaDir))) {
    const r = await runCapture(ARGS.ffmpeg, args);
    report.jobs[name] = { exitCode: r.exitCode, stderr: r.stderr.slice(0, 2000) };
    if (r.exitCode !== 0) throw new Error(`ffmpeg media generation failed for ${name}: ${r.stderr}`);
    const probe = await runCapture(ARGS.ffprobe, [
      "-hide_banner", "-v", "error",
      "-show_entries", "stream=codec_type,codec_name,width,height,sample_rate,channels",
      "-of", "json", join(mediaDir, name),
    ]);
    report.probes[name] = { exitCode: probe.exitCode, stdout: probe.stdout.trim() };
  }
  writeJson("03_media.json", report);
  return report;
}

// ------------------------------------------------------------------ engine

function writeConfigs(workDir, ports) {
  ensureDir(join(workDir, "configs"));
  const camera = [
    "log:",
    "  level: info",
    "api:",
    `  listen: 127.0.0.1:${ports.cam_api}`,
    "rtsp:",
    `  listen: 127.0.0.1:${ports.cam_rtsp}`,
    "webrtc:",
    '  listen: ""',
    "srtp:",
    '  listen: ""',
    "streams:",
    "  h264:",
    "  h265:",
    "  g711:",
    "",
  ].join("\n");
  const engine = [
    "log:",
    "  level: info",
    "api:",
    `  listen: 127.0.0.1:${ports.eng_api}`,
    // The webview page is served from a different loopback origin, so the engine
    // must answer CORS. `origin: "*"` only controls the ACAO header; the patched
    // engine still rejects any non-loopback Origin/Host in middlewareLoopbackHost
    // (see docs/poc/tauri-player-report.md §7).
    '  origin: "*"',
    "rtsp:",
    `  listen: 127.0.0.1:${ports.eng_rtsp}`,
    "webrtc:",
    `  listen: 127.0.0.1:${ports.eng_webrtc}`,
    "  ice_servers: []",
    "  filters:",
    "    loopback: true",
    "    networks: [udp4]",
    "srtp:",
    '  listen: ""',
    "ffmpeg:",
    `  bin: ${ARGS.ffmpeg}`,
    "streams:",
    `  h264: "rtsp://127.0.0.1:${ports.cam_rtsp}/h264#backchannel=0"`,
    `  h265: "rtsp://127.0.0.1:${ports.cam_rtsp}/h265#backchannel=0"`,
    `  g711: "rtsp://127.0.0.1:${ports.cam_rtsp}/g711#backchannel=0"`,
    `  g711_aac: "ffmpeg:rtsp://127.0.0.1:${ports.cam_rtsp}/g711#audio=aac"`,
    ...Array.from({ length: 9 }, (_, i) => `  h264_${i + 1}: "rtsp://127.0.0.1:${ports.cam_rtsp}/h264#backchannel=0"`),
    "",
  ].join("\n");
  const cameraPath = join(workDir, "configs", "camera.yaml");
  const enginePath = join(workDir, "configs", "engine.yaml");
  writeFileSync(cameraPath, camera);
  writeFileSync(enginePath, engine);
  return { camera: cameraPath, engine: enginePath, cameraText: camera, engineText: engine };
}

function startPublishers(mediaDir, ports, workDir) {
  const base = (input) => [
    "-hide_banner", "-loglevel", "warning", "-nostdin", "-re",
    "-stream_loop", "-1", "-i", input,
    "-c", "copy", "-f", "rtsp", "-rtsp_transport", "tcp",
  ];
  const jobs = {
    h264: [...base(join(mediaDir, "h264.mp4")), `rtsp://127.0.0.1:${ports.cam_rtsp}/h264`],
    h265: [...base(join(mediaDir, "h265.mp4")), `rtsp://127.0.0.1:${ports.cam_rtsp}/h265`],
    g711: [...base(join(mediaDir, "g711_alaw.wav")), `rtsp://127.0.0.1:${ports.cam_rtsp}/g711`],
  };
  return Object.entries(jobs).map(([name, args]) =>
    spawnLogged(`publisher-${name}`, ARGS.ffmpeg, args, join(workDir, `publisher_${name}.log`)),
  );
}

async function waitProducers(apiBase, timeoutMs = 25000) {
  const deadline = Date.now() + timeoutMs;
  const want = ["h264", "h265", "g711"];
  while (Date.now() < deadline) {
    const res = await fetchJson(`${apiBase}/api/streams`).catch(() => null);
    if (res?.json) {
      const ready = want.every((name) => {
        const info = res.json[name];
        return info && (info.producers ?? []).length > 0;
      });
      if (ready) return res.json;
    }
    await sleep(300);
  }
  throw new Error("synthetic RTSP producers did not become active");
}

// ------------------------------------------------------------------ process sampling

const PS_SAMPLE_SCRIPT = (roots, count, intervalMs) => `
$ErrorActionPreference = 'Stop'
$rootIds = @(${roots.join(",")})
$snapshots = New-Object System.Collections.Generic.List[string]
for ($i = 0; $i -lt ${count}; $i++) {
  $procs = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | Select-Object ProcessId, ParentProcessId, Name, WorkingSetSize, UserModeTime, KernelModeTime)
  $obj = @{ t = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds(); roots = $rootIds; procs = $procs }
  $snapshots.Add(($obj | ConvertTo-Json -Compress -Depth 4))
  if ($i -lt ${count - 1}) { Start-Sleep -Milliseconds ${intervalMs} }
}
$snapshots -join "\`n"
`;

function treeOf(snapshot, rootPid) {
  const byPid = new Map(snapshot.procs.map((p) => [Number(p.ProcessId), p]));
  const set = new Set([Number(rootPid)]);
  let changed = true;
  while (changed) {
    changed = false;
    for (const proc of snapshot.procs) {
      const pid = Number(proc.ProcessId);
      if (!set.has(pid) && set.has(Number(proc.ParentProcessId))) {
        set.add(pid);
        changed = true;
      }
    }
  }
  const members = [...set]
    .map((pid) => byPid.get(pid))
    .filter(Boolean);
  const rssBytes = members.reduce((sum, p) => sum + Number(p.WorkingSetSize ?? 0), 0);
  const cpuSeconds = members.reduce(
    (sum, p) => sum + (Number(p.UserModeTime ?? 0) + Number(p.KernelModeTime ?? 0)) / 1e7,
    0,
  );
  return { rssBytes, cpuSeconds, processes: members.length };
}

function summarizeGroup(samples, rootPid) {
  if (!samples.length) return null;
  const points = samples.map((snapshot) => {
    const tree = treeOf(snapshot, rootPid);
    return { t: snapshot.t, ...tree };
  });
  let cpuPctSum = 0;
  let cpuPctCount = 0;
  let cpuPctPeak = 0;
  for (let i = 1; i < points.length; i += 1) {
    const dt = (points[i].t - points[i - 1].t) / 1000;
    if (dt <= 0) continue;
    const pct = ((points[i].cpuSeconds - points[i - 1].cpuSeconds) / dt) * 100;
    cpuPctSum += pct;
    cpuPctCount += 1;
    cpuPctPeak = Math.max(cpuPctPeak, pct);
  }
  const rss = points.map((p) => p.rssBytes);
  return {
    rootPid,
    samples: points.length,
    processesMean: Number((points.reduce((s, p) => s + p.processes, 0) / points.length).toFixed(2)),
    rssPeakBytes: Math.max(...rss),
    rssMeanBytes: Math.round(rss.reduce((a, b) => a + b, 0) / rss.length),
    cpuPctMeanOneCore: Number((cpuPctSum / Math.max(1, cpuPctCount)).toFixed(2)),
    cpuPctPeakOneCore: Number(cpuPctPeak.toFixed(2)),
    cpuSecondsDelta: Number((points[points.length - 1].cpuSeconds - points[0].cpuSeconds).toFixed(3)),
  };
}

async function sampleProcesses(roots, durationMs, intervalMs = 500) {
  if (!roots.length) return { samples: [], groups: {} };
  const count = Math.max(2, Math.ceil(durationMs / intervalMs));
  const script = PS_SAMPLE_SCRIPT(roots, count, intervalMs);
  const started = Date.now();
  const r = await runCapture("pwsh", ["-NoProfile", "-NonInteractive", "-Command", script], {
    timeout: durationMs + 60000,
  });
  if (r.exitCode !== 0) {
    return { error: r.stderr.slice(0, 2000), durationMs: Date.now() - started, samples: [], groups: {} };
  }
  const samples = r.stdout
    .split(/\r?\n/)
    .filter((line) => line.trim().startsWith("{"))
    .map((line) => JSON.parse(line));
  const groups = {};
  for (const root of roots) groups[String(root)] = summarizeGroup(samples, root);
  return { samples, groups, durationMs: Date.now() - started, intervalMs };
}

// ------------------------------------------------------------------ CDP

class CdpSession {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 1;
    this.pending = new Map();
    this.handlers = new Map();
    this.closed = false;
    ws.addEventListener("message", (event) => this.onMessage(event.data));
    ws.addEventListener("close", () => {
      this.closed = true;
      for (const { reject } of this.pending.values()) reject(new Error("CDP socket closed"));
      this.pending.clear();
    });
  }

  static async connect(url, timeoutMs = 15000) {
    const ws = new WebSocket(url);
    await new Promise((resolveP, rejectP) => {
      const timer = setTimeout(() => rejectP(new Error(`CDP connect timeout: ${url}`)), timeoutMs);
      ws.addEventListener("open", () => {
        clearTimeout(timer);
        resolveP();
      });
      ws.addEventListener("error", (event) => {
        clearTimeout(timer);
        rejectP(new Error(`CDP connect error: ${event?.message ?? "websocket error"}`));
      });
    });
    return new CdpSession(ws);
  }

  on(method, fn) {
    if (!this.handlers.has(method)) this.handlers.set(method, []);
    this.handlers.get(method).push(fn);
  }

  onMessage(raw) {
    let msg;
    try {
      msg = JSON.parse(typeof raw === "string" ? raw : String(raw));
    } catch {
      return;
    }
    if (msg.id) {
      const entry = this.pending.get(msg.id);
      if (!entry) return;
      this.pending.delete(msg.id);
      clearTimeout(entry.timer);
      if (msg.error) entry.reject(new Error(`${entry.method}: ${msg.error.message} (code ${msg.error.code})`));
      else entry.resolve(msg.result);
      return;
    }
    const handlers = this.handlers.get(msg.method) ?? [];
    for (const handler of handlers) handler(msg.params);
  }

  send(method, params = {}, timeoutMs = 60000) {
    const id = this.nextId++;
    return new Promise((resolveP, rejectP) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        rejectP(new Error(`${method}: CDP timeout after ${timeoutMs} ms`));
      }, timeoutMs);
      this.pending.set(id, { resolve: resolveP, reject: rejectP, timer, method });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async evaluate(expression, opts = {}) {
    const result = await this.send(
      "Runtime.evaluate",
      {
        expression,
        awaitPromise: opts.awaitPromise ?? true,
        returnByValue: true,
        userGesture: true,
        timeout: opts.timeoutMs,
      },
      (opts.timeoutMs ?? 30000) + 5000,
    );
    if (result.exceptionDetails) {
      const description =
        result.exceptionDetails.exception?.description ??
        result.exceptionDetails.text ??
        "unknown evaluation exception";
      throw new Error(`page exception: ${description}`);
    }
    return result.result?.value;
  }

  close() {
    try {
      this.ws.close();
    } catch {
      /* ignore */
    }
  }
}

async function waitCdpTarget(port, predicate, timeoutMs = 30000) {
  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  while (Date.now() < deadline) {
    try {
      const list = await fetchJson(`http://127.0.0.1:${port}/json/list`, 3000);
      if (list.json) {
        const target = list.json.find(predicate);
        if (target?.webSocketDebuggerUrl) return target;
      }
      lastError = "no matching target";
    } catch (err) {
      lastError = String(err);
    }
    await sleep(300);
  }
  throw new Error(`no CDP target on port ${port}: ${lastError}`);
}

// ------------------------------------------------------------------ static + sink server

const CSP_FALLBACK =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
  "img-src 'self' data:; media-src 'self' blob: http://127.0.0.1:*; " +
  "connect-src 'self' http://127.0.0.1:*; worker-src 'self'; object-src 'none'; " +
  "base-uri 'none'; frame-src 'none'; form-action 'none'";

function tauriCsp() {
  try {
    const conf = JSON.parse(
      readFileSync(join(REPO_ROOT, "poc", "tauri-player", "src-tauri", "tauri.conf.json"), "utf8"),
    );
    return conf?.app?.security?.csp ?? CSP_FALLBACK;
  } catch {
    return CSP_FALLBACK;
  }
}

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".ico": "image/x-icon",
  ".woff2": "font/woff2",
};

function startServer(webDist, config, sinkStore) {
  const csp = tauriCsp();
  const server = createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    if (req.method === "OPTIONS" && url.pathname === "/result") {
      res.writeHead(204, {
        "Access-Control-Allow-Origin": "*",
        "Access-Control-Allow-Methods": "POST, OPTIONS",
        "Access-Control-Allow-Headers": "Content-Type",
        "Access-Control-Max-Age": "600",
      });
      res.end();
      return;
    }
    if (req.method === "POST" && url.pathname === "/result") {
      const chunks = [];
      req.on("data", (chunk) => chunks.push(chunk));
      req.on("end", () => {
        const body = Buffer.concat(chunks).toString("utf8");
        let parsed = null;
        try {
          parsed = JSON.parse(body);
        } catch {
          /* keep raw */
        }
        sinkStore.push({ receivedAt: new Date().toISOString(), body: parsed ?? body });
        res.writeHead(200, {
          "Content-Type": "application/json",
          "Access-Control-Allow-Origin": "*",
          "Cache-Control": "no-store",
        });
        res.end('{"stored":true}');
      });
      return;
    }
    if (url.pathname === "/poc-config.json") {
      res.writeHead(200, {
        "Content-Type": "application/json",
        "Access-Control-Allow-Origin": "*",
        "Cache-Control": "no-store",
        "Content-Security-Policy": csp,
      });
      res.end(JSON.stringify(config));
      return;
    }
    if (url.pathname === "/health") {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end('{"ok":true}');
      return;
    }
    const rel = normalize(url.pathname === "/" ? "/index.html" : url.pathname).replace(/^[\\/]+/, "");
    const root = resolve(webDist);
    const file = resolve(root, rel);
    if (!file.startsWith(root + (process.platform === "win32" ? "\\" : "/")) || !existsSync(file)) {
      res.writeHead(404, { "Content-Type": "text/plain" });
      res.end("not found");
      return;
    }
    res.writeHead(200, {
      "Content-Type": MIME[extname(file).toLowerCase()] ?? "application/octet-stream",
      "Cache-Control": "no-store",
      "Content-Security-Policy": csp,
    });
    res.end(readFileSync(file));
  });
  return new Promise((resolveP, rejectP) => {
    server.on("error", rejectP);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      resolveP({ server, port, csp });
    });
  });
}

// ------------------------------------------------------------------ plan

function makePlan(engineBase, streams, opts) {
  return {
    planId: `c03-headless-${new Date().toISOString()}`,
    engineBase,
    streams,
    tests: [
      { id: "codec-probe", type: "codecProbe" },
      { id: "renderer-info", type: "rendererInfo" },
      { id: "mse-h264", type: "mse", stream: "h264", seconds: opts.seconds, reps: opts.reps },
      { id: "webrtc-h264", type: "webrtc", stream: "h264", seconds: opts.seconds, reps: opts.reps },
      { id: "mse-h265", type: "mse", stream: "h265", seconds: 6, reps: 1 },
      { id: "webrtc-h265", type: "webrtc", stream: "h265", seconds: 6, reps: 1, expectUnsupported: true },
      { id: "webrtc-g711", type: "webrtc", stream: "g711", seconds: 8, reps: 2 },
      { id: "mse-g711-alaw", type: "mse", stream: "g711", seconds: 3, reps: 1, expectUnsupported: true },
      { id: "mse-g711-engine", type: "mse", stream: "g711_aac_mime", seconds: 3, reps: 1, expectUnsupported: true },
      { id: "mse-g711-aac", type: "mse", stream: "g711_aac", seconds: 8, reps: 2 },
    ],
  };
}

function streamSpecs() {
  return {
    h264: { src: "h264", kind: "video", mseCodec: "avc1.42E01E", label: "H.264 640x360@30" },
    h265: { src: "h265", kind: "video", mseCodec: "hvc1.1.6.L93.B0", label: "H.265 640x360@30" },
    g711: { src: "g711", kind: "audio", mseMime: 'audio/mp4; codecs="alaw"', label: "G.711 A-law 8 kHz" },
    g711_aac_mime: {
      src: "g711",
      kind: "audio",
      mseMime: 'audio/mp4; codecs="mp4a.40.2"',
      label: "G.711 requested as fMP4 (engine rejects)",
    },
    g711_aac: {
      src: "g711_aac",
      kind: "audio",
      mseMime: 'audio/mp4; codecs="mp4a.40.2"',
      label: "G.711 transcoded to AAC by engine ffmpeg",
    },
  };
}

// ------------------------------------------------------------------ browser mode

function edgeArgs(profileDir, debugPort, windowSize) {
  // go2rtc treats a HeadlessChrome UA as Safari ("Safari/" without " Chrome/")
  // and redirects /api/stream.mp4 to HLS. Real Edge/WebView2 sends a normal UA,
  // so the harness pins the installed Edge UA to exercise the real code path.
  const edgeUserAgent =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 " +
    "(KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36 Edg/158.0.0.0";
  return [
    "--headless=new",
    `--remote-debugging-port=${debugPort}`,
    "--remote-debugging-address=127.0.0.1",
    `--user-data-dir=${profileDir}`,
    `--user-agent=${edgeUserAgent}`,
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-default-apps",
    "--disable-sync",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-extensions",
    "--disable-backgrounding-occluded-windows",
    "--disable-renderer-backgrounding",
    "--disable-background-timer-throttling",
    "--metrics-recording-only",
    "--no-pings",
    "--disable-features=Translate,MediaRouter,OptimizationHints,WebRtcHideLocalIpsWithMdns",
    "--autoplay-policy=no-user-gesture-required",
    "--allow-loopback-in-peer-connection",
    `--window-size=${windowSize}`,
    "--hide-scrollbars",
    "about:blank",
  ];
}

async function waitPocReady(cdp, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const ok = await cdp.evaluate(
        "Boolean(window.__POC__ && window.__POC__.ready) ? document.readyState : false",
        { awaitPromise: false, timeoutMs: 3000 },
      );
      if (ok === "complete") {
        await cdp.evaluate("window.__POC__.ready.then(() => true)", { timeoutMs: 15000 });
        return;
      }
    } catch {
      /* page may be navigating */
    }
    await sleep(200);
  }
  throw new Error("PoC page did not expose window.__POC__ in time");
}

async function navigate(cdp, url, timeoutMs = 30000) {
  const load = new Promise((resolveP) => {
    const handler = () => resolveP();
    cdp.on("Page.loadEventFired", handler);
    setTimeout(resolveP, timeoutMs);
  });
  await cdp.send("Page.navigate", { url });
  await load;
  await waitPocReady(cdp);
}

async function screenshot(cdp, name) {
  const shot = await cdp.send("Page.captureScreenshot", { format: "png", fromSurface: true }, 20000);
  const path = join(ARGS.outdir, name);
  writeFileSync(path, Buffer.from(shot.data, "base64"));
  log(`screenshot ${name} (${readFileSync(path).length} bytes)`);
  return name;
}

async function captureConsole(cdp, events) {
  cdp.on("Runtime.consoleAPICalled", (params) => {
    events.push({
      kind: "console",
      type: params.type,
      text: (params.args ?? [])
        .map((arg) => arg.value ?? arg.description ?? arg.type)
        .join(" "),
      at: new Date().toISOString(),
    });
  });
  cdp.on("Runtime.exceptionThrown", (params) => {
    events.push({
      kind: "exception",
      text:
        params.exceptionDetails?.exception?.description ??
        params.exceptionDetails?.text ??
        "exception",
      at: new Date().toISOString(),
    });
  });
  cdp.on("Log.entryAdded", (params) => {
    events.push({
      kind: "log",
      level: params.entry?.level,
      source: params.entry?.source,
      text: params.entry?.text,
      url: params.entry?.url,
      at: new Date().toISOString(),
    });
  });
}

// ------------------------------------------------------------------ Tauri shell mode

async function runTauriAttempt(ctx, attempt) {
  const { workDir, ports, sinkStore, engineBase } = ctx;
  const exe = resolve(ARGS["tauri-exe"]);
  if (!existsSync(exe)) throw new Error(`Tauri exe not found: ${exe}`);
  const webviewDebugPort = ports.webview_debug;
  const plan = {
    planId: `c03-tauri-shell-${new Date().toISOString()}`,
    engineBase,
    streams: {
      h264: { src: "h264", kind: "video", mseCodec: "avc1.42E01E" },
      h265: { src: "h265", kind: "video", mseCodec: "hvc1.1.6.L93.B0" },
      g711: { src: "g711", kind: "audio", mseMime: 'audio/mp4; codecs="alaw"' },
      g711_aac: { src: "g711_aac", kind: "audio", mseMime: 'audio/mp4; codecs="mp4a.40.2"' },
    },
    tests: [
      { id: "codec-probe", type: "codecProbe" },
      { id: "renderer-info", type: "rendererInfo" },
      { id: "mse-h264", type: "mse", stream: "h264", seconds: 5, reps: 1 },
      { id: "webrtc-h264", type: "webrtc", stream: "h264", seconds: 5, reps: 1 },
      { id: "mse-h265", type: "mse", stream: "h265", seconds: 5, reps: 1 },
      { id: "webrtc-g711", type: "webrtc", stream: "g711", seconds: 5, reps: 1 },
      { id: "mse-g711-aac", type: "mse", stream: "g711_aac", seconds: 5, reps: 1 },
    ],
  };
  const shellConfig = {
    shell: "tauri",
    engineBase,
    sink: `http://127.0.0.1:${ctx.serverPort}`,
    auto: true,
    runId: `tauri-${Date.now()}`,
    plan,
    grid: { tiles: [1, 4, 9], streamPattern: "h264_{n}", seconds: 10 },
  };
  const exeInfo = {
    path: exe,
    sizeBytes: readFileSync(exe).length,
    sha256: sha256File(exe),
  };
  const tauriLog = join(workDir, `tauri_shell_${attempt.label}.log`);
  const env = {
    C03_ENGINE_BASE: engineBase,
    C03_SINK: shellConfig.sink,
    C03_PLAN: JSON.stringify(plan),
    C03_AUTO: "1",
    C03_RUN_ID: shellConfig.runId,
  };
  if (attempt.pageUrl) env.C03_PAGE_URL = attempt.pageUrl;
  // The loopback-served page reads its config from /poc-config.json; point that
  // at this attempt's shell plan/runId so the result can be attributed.
  if (attempt.pageUrl && ctx.pageConfig) {
    ctx.pageConfig.plan = plan;
    ctx.pageConfig.runId = shellConfig.runId;
    ctx.pageConfig.engineBase = engineBase;
    ctx.pageConfig.shell = "tauri";
    ctx.pageConfig.auto = true;
  }
  // Try to expose WebView2's DevTools endpoint; Tauri 2 does not set
  // additionalBrowserArgs in this PoC, so WebView2 honours this env var.
  env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS =
    `--remote-debugging-port=${webviewDebugPort} --disable-features=msWebOOUI,msPdfOOUI`;
  const stream = { end() {} };
  if (existsSync(tauriLog)) rmSync(tauriLog, { force: true });
  writeFileSync(
    tauriLog,
    `# ${exe} (cwd=${workDir})\n# env: C03_ENGINE_BASE=${engineBase} C03_SINK=${shellConfig.sink} C03_AUTO=1\n# WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=${env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS}\n`,
  );
  const startedAt = Date.now();
  const fd = openSync(tauriLog, "a");
  const child = spawn(exe, [], {
    cwd: workDir,
    stdio: ["ignore", fd, fd],
    windowsHide: false,
    env: { ...process.env, ...env },
  });
  closeSync(fd);
  log(`started tauri shell pid=${child.pid}`);

  const evidence = {
    label: attempt.label,
    pageUrl: attempt.pageUrl ?? "bundled (tauri://localhost/index.html)",
    expectSink: attempt.expectSink,
    exe: exeInfo,
    startedAt: new Date().toISOString(),
    pid: child.pid,
    processExit: null,
    webview2: { cdpAvailable: false, error: null, targets: [], pageState: null, lastReport: null, screenshot: null },
    sink: { received: false, payload: null, waitMs: null },
    processTree: null,
    sessionFacts: null,
    notes: [],
  };

  try {
    // Wait for the page to POST its result through the sink. A missing result is
    // a finding, not a harness crash: record what happened.
    const deadline = Date.now() + attempt.timeoutSeconds * 1000;
    while (Date.now() < deadline) {
      const payload = sinkStore.find(
        (entry) =>
          entry.body?.kind === "probe" && entry.body?.runId === shellConfig.runId,
      );
      if (payload) {
        evidence.sink = { received: true, payload: payload.body, waitMs: Date.now() - startedAt };
        break;
      }
      if (child.exitCode !== null) break;
      await sleep(500);
    }

    // Inspect the process tree once (first WebView2 children appear quickly).
    const roots = [child.pid];
    const sample = await sampleProcesses(roots, 1200, 500);
    evidence.processTree = sample.groups[String(child.pid)] ?? null;

    // Attach to WebView2's CDP when the runtime exposed it.
    try {
      const target = await waitCdpTarget(
        webviewDebugPort,
        (t) => t.type === "page" && /tauri|localhost|index\.html/i.test(t.url ?? ""),
        8000,
      );
      evidence.webview2.cdpAvailable = true;
      evidence.webview2.targets = [target];
      const cdp = await CdpSession.connect(target.webSocketDebuggerUrl);
      try {
        await cdp.send("Page.enable");
        await cdp.send("Runtime.enable");
        evidence.webview2.pageState = await cdp.evaluate(
          "JSON.stringify({ title: document.title, url: location.href, ready: document.readyState, hasPoc: Boolean(window.__POC__), status: window.__POC__ ? window.__POC__.state() : null })",
          { awaitPromise: false, timeoutMs: 8000 },
        ).then((v) => JSON.parse(v));
        if (evidence.webview2.pageState?.hasPoc) {
          evidence.webview2.lastReport = await cdp.evaluate(
            "window.__POC__.lastReport()",
            { timeoutMs: 8000 },
          );
        }
        try {
          evidence.webview2.screenshot = await screenshot(cdp, `72_tauri_shell_${attempt.label}.png`);
        } catch (err) {
          evidence.webview2.screenshotError = String(err);
        }
      } finally {
        cdp.close();
      }
    } catch (err) {
      evidence.webview2.error = String(err);
    }

    // Window + session facts (disconnected-session evidence).
    const win = await runCapture("pwsh", [
      "-NoProfile", "-NonInteractive", "-Command",
      `$p = Get-Process -Id ${child.pid} -ErrorAction SilentlyContinue; if ($p) { @{ pid=$p.Id; name=$p.ProcessName; sessionId=$p.SessionId; mainWindowHandle=$p.MainWindowHandle; title=$p.MainWindowTitle; responding=$p.Responding; rssBytes=$p.WorkingSet64 } | ConvertTo-Json -Compress } else { '{}' }`,
    ], { timeout: 20000 });
    try {
      evidence.window = JSON.parse(win.stdout.trim() || "{}");
    } catch {
      evidence.window = { raw: win.stdout.trim() };
    }
    const qwinsta = await runCapture("qwinsta", [], { timeout: 15000 });
    evidence.sessionFacts = { qwinsta: qwinsta.stdout, qwinstaExit: qwinsta.exitCode };
    const cim = await runCapture("pwsh", [
      "-NoProfile", "-NonInteractive", "-Command",
      `Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" | Select-Object ProcessId,ParentProcessId,CommandLine | ConvertTo-Json -Compress -Depth 3`,
    ], { timeout: 20000 });
    try {
      evidence.webview2.processes = JSON.parse(cim.stdout.trim() || "[]");
    } catch {
      evidence.webview2.processes = [];
    }
  } finally {
    // Terminate the shell + WebView2 children and anything it spawned.
    const kill = await killProcessTree(child.pid);
    evidence.kill = kill;
    await sleep(800);
    evidence.exitedAfterKill = !(await processAlive(child.pid));
    stream.end();
    child.unref?.();
  }
  writeJson(`71_tauri_shell_${attempt.label}.json`, evidence);
  return evidence;
}

/**
 * Runs the real Tauri app twice in this session:
 *  - `bundled`: the shipping posture (bundled assets on the tauri custom origin)
 *    talking directly to the engine over loopback. Expected to expose the
 *    cross-origin problem; the exact failure is evidence.
 *  - `loopback`: the same page served from a loopback http origin and loaded by
 *    the same Tauri shell. Isolates "can WebView2 decode the streams" from
 *    "can the bundled origin call the engine".
 */
async function tauriShellCheck(ctx) {
  const results = { bundled: null, loopback: null, pass: false, notes: [] };
  results.bundled = await runTauriAttempt(ctx, {
    label: "bundled",
    pageUrl: null,
    timeoutSeconds: 25,
    expectSink: true,
  });
  await sleep(2500);
  results.loopback = await runTauriAttempt(ctx, {
    label: "loopback",
    pageUrl: `http://127.0.0.1:${ctx.serverPort}/index.html?mode=probe&service=tauri&auto=1`,
    timeoutSeconds: ARGS["tauri-timeout"],
    expectSink: true,
  });
  const loopbackReport = results.loopback.sink.payload?.report;
  results.pass = Boolean(results.loopback.sink.received && loopbackReport?.ok);
  if (!results.loopback.sink.received) {
    results.notes.push("loopback-served WebView2 page did not deliver a probe result");
  }
  if (loopbackReport && !loopbackReport.ok) {
    results.notes.push("loopback-served WebView2 probe reported FAIL");
  }
  writeJson("70_tauri_shell.json", results);
  return results;
}

// ------------------------------------------------------------------ evidence probes

/**
 * Records the environment facts the report cites but the basic host probe does not
 * cover: Rust/Cargo and Tauri crate/CLI versions, the HEVC system extension, sound
 * devices and whether desktop capture works in this session. Raw command output is
 * written to 00_environment_probe.txt so every value is traceable.
 */
async function collectEnvironmentExtras(outdir) {
  const lines = [];
  const note = (label, result, extra = "") => {
    lines.push(`# ${label}`);
    lines.push(`$ ${result.file} ${result.args.join(" ")}`);
    lines.push(`exit=${result.exitCode}${result.error ? ` error=${result.error}` : ""}`);
    const out = `${result.stdout ?? ""}${result.stderr ?? ""}`.trim();
    if (out) lines.push(out);
    if (extra) lines.push(extra);
    lines.push("");
  };

  const rustc = await runCapture("rustc", ["--version"], { timeout: 20000 });
  note("rustc", { ...rustc, file: "rustc", args: ["--version"] });
  const cargo = await runCapture("cargo", ["--version"], { timeout: 20000 });
  note("cargo", { ...cargo, file: "cargo", args: ["--version"] });

  const hevc = await runCapture("pwsh", [
    "-NoProfile", "-NonInteractive", "-Command",
    "Get-AppxPackage Microsoft.HEVCVideoExtension | Select-Object Name,Version,Status,InstallLocation | ConvertTo-Json -Compress",
  ], { timeout: 30000 });
  note("HEVC system extension", {
    ...hevc, file: "pwsh", args: ["Get-AppxPackage Microsoft.HEVCVideoExtension"],
  });

  const sound = await runCapture("pwsh", [
    "-NoProfile", "-NonInteractive", "-Command",
    "Get-CimInstance Win32_SoundDevice | Select-Object Name,Status | ConvertTo-Json -Compress",
  ], { timeout: 30000 });
  note("sound devices", {
    ...sound, file: "pwsh", args: ["Get-CimInstance Win32_SoundDevice"],
  });

  // npx is a .cmd shim on Windows; execFile cannot launch it without the extension.
  const npx = process.platform === "win32" ? "npx.cmd" : "npx";
  // .cmd shims need a shell on Windows; without it execFile fails with EINVAL.
  const cli = await runCapture(npx, ["--yes", "@tauri-apps/cli@2", "--version"], {
    timeout: 180000,
    shell: process.platform === "win32",
  });
  note("Tauri CLI", { ...cli, file: npx, args: ["--yes", "@tauri-apps/cli@2", "--version"] });

  let crates = {};
  try {
    const lockText = readFileSync(
      join(REPO_ROOT, "poc", "tauri-player", "src-tauri", "Cargo.lock"),
      "utf8",
    );
    const wanted = ["tauri", "wry", "tauri-build", "tauri-runtime-wry", "tauri-runtime", "tao", "webview2-com"];
    // Cargo.lock is TOML: [[package]] blocks with name/version lines.
    for (const block of lockText.split("[[package]]").slice(1)) {
      const name = /^\s*name\s*=\s*"([^"]+)"/m.exec(block)?.[1];
      const version = /^\s*version\s*=\s*"([^"]+)"/m.exec(block)?.[1];
      if (name && version && wanted.includes(name)) crates[name] = version;
    }
    if (!crates.tauri) lines.push("# Warning: tauri crate not found in Cargo.lock\n");
  } catch (err) {
    lines.push(`# Cargo.lock parse failed: ${String(err)}\n`);
  }
  lines.push("# Tauri crate versions (poc/tauri-player/src-tauri/Cargo.lock)");
  lines.push(JSON.stringify(crates));
  lines.push("");

  const gitHead = await runCapture("git", ["rev-parse", "HEAD"], { timeout: 15000 });
  const gitBranch = await runCapture("git", ["rev-parse", "--abbrev-ref", "HEAD"], { timeout: 15000 });

  // Desktop capture probe: records whether a visible desktop exists in this
  // session. It is evidence about the session, not a measurement input.
  const pngPath = join(outdir, "00_desktop_capture.png");
  const capture = await runCapture("pwsh", [
    "-NoProfile", "-NonInteractive", "-Command",
    `Add-Type -AssemblyName System.Windows.Forms,System.Drawing
try {
  $b = [System.Windows.Forms.SystemInformation]::VirtualScreen
  $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $g.CopyFromScreen($b.Left, $b.Top, 0, 0, $bmp.Size)
  $bmp.Save('${pngPath.replace(/'/g, "''")}', [System.Drawing.Imaging.ImageFormat]::Png)
  $g.Dispose(); $bmp.Dispose()
  "ok:$($b.Width)x$($b.Height)"
} catch { "failed:$($_.Exception.Message)" }`,
  ], { timeout: 30000 });
  note("CopyFromScreen probe", {
    ...capture, file: "pwsh", args: ["CopyFromScreen probe -> 00_desktop_capture.png"],
  });
  const captureOut = (capture.stdout ?? "").trim();
  const displayCapture = {
    ok: captureOut.startsWith("ok:"),
    detail: captureOut,
    file: captureOut.startsWith("ok:") ? "00_desktop_capture.png" : null,
    fileBytes: captureOut.startsWith("ok:") ? readFileSync(pngPath).length : null,
  };

  writeText("00_environment_probe.txt", lines.join("\n"));
  return {
    toolchain: {
      rustc: rustc.stdout.trim() || null,
      cargo: cargo.stdout.trim() || null,
      node: process.version,
    },
    tauri: {
      cli: cli.stdout.trim() || null,
      crates,
      cargoLock: "poc/tauri-player/src-tauri/Cargo.lock",
    },
    hevcExtension: safeJson(hevc.stdout),
    soundDevices: safeJson(sound.stdout),
    displayCapture,
    repo: {
      branch: gitBranch.stdout.trim() || null,
      head: gitHead.stdout.trim() || null,
    },
    rawProbeFile: "00_environment_probe.txt",
  };
}

/**
 * External verification of the audio paths: decode the camera's G.711 RTSP stream
 * and the engine-transcoded AAC fMP4 with ffmpeg volumedetect. This is the artifact
 * behind the dB values quoted in the report (WebAudio taps are silent in a headless
 * session, see report §6).
 */
async function verifyAudioPaths(workDir, ports, apiBase) {
  const lines = [];
  const record = (label, result) => {
    lines.push(`# ${label}`);
    lines.push(`$ ${result.file} ${result.args.join(" ")}`);
    lines.push(`exit=${result.exitCode}`);
    lines.push(`${result.stdout ?? ""}${result.stderr ?? ""}`.trim());
    lines.push("");
  };
  const parseDb = (text) => {
    const mean = /mean_volume:\s*(-?[\d.]+) dB/.exec(text ?? "");
    const max = /max_volume:\s*(-?[\d.]+) dB/.exec(text ?? "");
    return {
      meanDb: mean ? Number(mean[1]) : null,
      maxDb: max ? Number(max[1]) : null,
    };
  };

  const wavPath = join(workDir, "media", "g711_alaw.wav");
  const wav = await runCapture(ARGS.ffmpeg, [
    "-hide_banner", "-i", wavPath, "-af", "volumedetect", "-f", "null", "-",
  ], { timeout: 60000 });
  record("synthetic G.711 source (workdir clip, not the stream under test)", {
    ...wav, file: ARGS.ffmpeg, args: ["-i", "media/g711_alaw.wav", "-af", "volumedetect", "-f", "null", "-"],
  });

  const cam = await runCapture(ARGS.ffmpeg, [
    "-hide_banner", "-rtsp_transport", "tcp",
    "-i", `rtsp://127.0.0.1:${ports.cam_rtsp}/g711`,
    "-t", "3", "-af", "volumedetect", "-f", "null", "-",
  ], { timeout: 90000 });
  record("camera RTSP G.711 A-law as served over loopback (engine input)", {
    ...cam, file: ARGS.ffmpeg, args: ["-rtsp_transport", "tcp", "-i", "rtsp://127.0.0.1:<cam>/g711", "-t", "3", "-af", "volumedetect", "-f", "null", "-"],
  });

  let aac = { httpStatus: null, bytes: 0, sha256: null, probe: null, meanDb: null, maxDb: null, error: null };
  try {
    const response = await fetch(`${apiBase}/api/stream.mp4?src=g711_aac&duration=3`, { cache: "no-store" });
    aac.httpStatus = response.status;
    const buffer = Buffer.from(await response.arrayBuffer());
    aac.bytes = buffer.length;
    aac.sha256 = createHash("sha256").update(buffer).digest("hex");
    if (response.ok) {
      const aacPath = join(workDir, "audio_probe_g711_aac.mp4");
      writeFileSync(aacPath, buffer);
      const probe = await runCapture(ARGS.ffprobe, [
        "-hide_banner", "-v", "error", "-show_entries", "stream=codec_type,codec_name,sample_rate,channels",
        "-of", "json", aacPath,
      ], { timeout: 30000 });
      aac.probe = safeJson(probe.stdout);
      record("engine-transcoded AAC fMP4 (ffprobe)", {
        ...probe, file: ARGS.ffprobe, args: ["-show_entries", "stream=codec_type,codec_name,...", "audio_probe_g711_aac.mp4"],
      });
      const vol = await runCapture(ARGS.ffmpeg, [
        "-hide_banner", "-i", aacPath, "-af", "volumedetect", "-f", "null", "-",
      ], { timeout: 60000 });
      Object.assign(aac, parseDb(`${vol.stdout ?? ""}${vol.stderr ?? ""}`));
      record("engine-transcoded AAC fMP4 (volumedetect)", {
        ...vol, file: ARGS.ffmpeg, args: ["-i", "audio_probe_g711_aac.mp4", "-af", "volumedetect", "-f", "null", "-"],
      });
    } else {
      aac.error = `HTTP ${response.status}: ${(await response.text()).slice(0, 300)}`;
    }
  } catch (err) {
    aac.error = String(err);
  }

  const cameraDb = parseDb(`${cam.stdout ?? ""}${cam.stderr ?? ""}`);
  const result = {
    note: "ffmpeg volumedetect on the loopback audio paths; the WebAudio RMS meter is silent in a headless session (report §6)",
    sourceWav: parseDb(`${wav.stdout ?? ""}${wav.stderr ?? ""}`),
    cameraRtspG711: cameraDb,
    engineAacFmp4: aac,
    textFile: "06_audio_volumedetect.txt",
  };
  writeText("06_audio_volumedetect.txt", lines.join("\n"));
  writeJson("06_audio_volumedetect.json", result);
  return result;
}

/**
 * Records which engine middleware branch rejects a browser-like request. The
 * CamDeck patch has two independent checks (Origin allowlist and Sec-Fetch-Site),
 * and the bundled Tauri page trips the second one; C08 must handle both.
 */
async function probeEngineOriginPolicy(apiBase) {
  const cases = [
    { name: "native-no-origin", headers: {} },
    { name: "loopback-web-origin", headers: { Origin: "http://127.0.0.1:65000" } },
    { name: "tauri-localhost-origin", headers: { Origin: "http://tauri.localhost" } },
    {
      name: "tauri-localhost-origin-cross-site-fetch",
      headers: { Origin: "http://tauri.localhost", "Sec-Fetch-Site": "cross-site" },
    },
    { name: "tauri-scheme-origin", headers: { Origin: "tauri://localhost" } },
  ];
  const results = [];
  for (const testCase of cases) {
    try {
      const response = await fetch(`${apiBase}/api/streams`, { headers: testCase.headers, cache: "no-store" });
      const body = (await response.text()).slice(0, 300).trim();
      results.push({
        name: testCase.name,
        requestHeaders: testCase.headers,
        status: response.status,
        accessControlAllowOrigin: response.headers.get("access-control-allow-origin"),
        body,
      });
    } catch (err) {
      results.push({ name: testCase.name, requestHeaders: testCase.headers, error: String(err) });
    }
  }
  const text = [
    "# Engine middleware probe: CamDeck-patched loopback origin policy (report §7)",
    `GET ${apiBase}/api/streams with the headers below`,
    "",
    ...results.map((r) =>
      [
        `## ${r.name}`,
        `headers: ${JSON.stringify(r.requestHeaders)}`,
        `status: ${r.status ?? "error"}  access-control-allow-origin: ${r.accessControlAllowOrigin ?? "-"}`,
        `body: ${r.body ?? r.error ?? ""}`,
        "",
      ].join("\n"),
    ),
  ].join("\n");
  writeText("07_origin_probe.txt", text);
  writeJson("07_origin_probe.json", { apiBase, results, textFile: "07_origin_probe.txt" });
  return results;
}

// ------------------------------------------------------------------ main

async function main() {
  ensureDir(ARGS.outdir);
  ensureDir(ARGS.work);
  const startedAt = new Date().toISOString();
  const summary = {
    task: "C03",
    startedAt,
    finishedAt: null,
    mode: ARGS["tauri-exe"] ? "tauri-shell" : "headless-edge",
    engine: null,
    environment: null,
    scenarios: {},
    tauriShell: null,
    failures: [],
    cleanup: null,
    exitCode: null,
  };
  const cleanups = [];
  const startedEntries = [];
  const sinkStore = [];
  let server = null;
  let edgeEntry = null;
  let engineEntry = null;
  let cameraEntry = null;

  try {
    // Environment record ------------------------------------------------
    const qwinsta = await runCapture("qwinsta", [], { timeout: 15000 });
    const edgeVersion = await runCapture("pwsh", [
      "-NoProfile", "-NonInteractive", "-Command",
      `(Get-Item '${ARGS.edge}').VersionInfo.ProductVersion`,
    ], { timeout: 20000 });
    const wv2 = await runCapture("pwsh", [
      "-NoProfile", "-NonInteractive", "-Command",
      `Get-ChildItem 'C:\\Program Files (x86)\\Microsoft\\EdgeWebView\\Application' -Directory -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Name`,
    ], { timeout: 20000 });
    const cpu = await runCapture("pwsh", [
      "-NoProfile", "-NonInteractive", "-Command",
      "Get-CimInstance Win32_Processor | Select-Object Name,NumberOfCores,NumberOfLogicalProcessors | ConvertTo-Json -Compress",
    ], { timeout: 20000 });
    const os = await runCapture("pwsh", [
      "-NoProfile", "-NonInteractive", "-Command",
      "(Get-CimInstance Win32_OperatingSystem | Select-Object Caption,Version,BuildNumber,OSArchitecture | ConvertTo-Json -Compress)",
    ], { timeout: 20000 });
    const nodeVersion = process.version;
    const ffmpegVersion = (await runCapture(ARGS.ffmpeg, ["-version"])).stdout.split(/\r?\n/)[0];
    let engineProvenance = null;
    const provPath = join(dirname(ARGS.engine), "..", "provenance.json");
    if (existsSync(provPath)) {
      try {
        engineProvenance = JSON.parse(readFileSync(provPath, "utf8"));
      } catch {
        /* ignore */
      }
    }
    const extras = await collectEnvironmentExtras(ARGS.outdir);
    const envRecord = {
      host: {
        os: safeJson(os.stdout),
        cpu: safeJson(cpu.stdout),
        logicalProcessors: safeJson(cpu.stdout)?.NumberOfLogicalProcessors ?? null,
        session: { qwinsta: qwinsta.stdout },
        displayCapture: extras.displayCapture,
      },
      browsers: {
        edgePath: ARGS.edge,
        edgeProductVersion: edgeVersion.stdout.trim(),
        webview2RuntimeVersions: wv2.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean),
        mode: "headless Edge via CDP (Chromium engine family shared with WebView2)",
      },
      toolchain: extras.toolchain,
      tauri: extras.tauri,
      hevcExtension: extras.hevcExtension,
      soundDevices: extras.soundDevices,
      node: nodeVersion,
      ffmpeg: ffmpegVersion,
      repo: extras.repo,
      rawProbeFile: extras.rawProbeFile,
      engine: {
        path: resolve(ARGS.engine),
        sizeBytes: readFileSync(ARGS.engine).length,
        sha256: sha256File(ARGS.engine),
        provenance: engineProvenance,
      },
    };
    summary.environment = envRecord;
    writeJson("00_environment.json", envRecord);
    if (ARGS["env-only"]) {
      // Re-collect only the environment artifacts (no media/process work). Used to
      // refresh environment evidence without regenerating measurement results.
      summary.finishedAt = new Date().toISOString();
      summary.exitCode = 0;
      writeJson("00_environment_only_summary.json", summary);
      if (server) server.close();
      return 0;
    }

    // Ports, media, config, processes ----------------------------------
    const ports = {
      cam_api: await freePort(),
      cam_rtsp: await freePort(),
      eng_api: await freePort(),
      eng_rtsp: await freePort(),
      eng_webrtc: await freePort(),
      edge_debug: await freePort(),
      webview_debug: await freePort(),
    };
    log(`ports ${JSON.stringify(ports)}`);
    await generateMedia(join(ARGS.work, "media"), ARGS.outdir);
    const configs = writeConfigs(ARGS.work, ports);
    writeText("02_camera_config.yaml", configs.cameraText);
    writeText("02_engine_config.yaml", configs.engineText);

    cameraEntry = spawnLogged("camera-engine", resolve(ARGS.engine), ["-c", configs.camera],
      join(ARGS.work, "camera.log"));
    engineEntry = spawnLogged("engine", resolve(ARGS.engine), ["-c", configs.engine],
      join(ARGS.work, "engine.log"));
    startedEntries.push(cameraEntry, engineEntry);
    await waitHttp(`http://127.0.0.1:${ports.cam_api}/api/streams`, 20000, "camera api");
    await waitHttp(`http://127.0.0.1:${ports.eng_api}/api/streams`, 20000, "engine api");
    const publishers = startPublishers(join(ARGS.work, "media"), ports, ARGS.work);
    startedEntries.push(...publishers);
    await waitProducers(`http://127.0.0.1:${ports.cam_api}`);

    const engineBase = `http://127.0.0.1:${ports.eng_api}`;
    summary.originProbe = await probeEngineOriginPolicy(engineBase);
    summary.audioVerify = await verifyAudioPaths(ARGS.work, ports, engineBase);
    writeText("07_origin_probe_summary.txt", summary.originProbe
      .map((r) => `${r.name}: status=${r.status} body=${r.body ?? r.error ?? ""}`)
      .join("\n"));
    const summaryStreams = {};
    for (const name of ["h264", "h265", "g711", "g711_aac", "h264_1", "h264_4", "h264_9"]) {
      const res = await fetchJson(`${engineBase}/api/streams`);
      summaryStreams[name] = summarizeStreams(res.json?.[name]);
    }
    writeJson("04_engine_streams_initial.json", summaryStreams);

    // Serve the PoC and the sink.
    const plan = makePlan(engineBase, streamSpecs(), ARGS);
    const pageConfig = {
      shell: "browser",
      sink: null,
      engineBase,
      auto: false,
      runId: `headless-${Date.now()}`,
      plan,
      grid: { tiles: [1, 4, 9], streamPattern: "h264_{n}", seconds: ARGS["grid-seconds"] },
    };
    const started = await startServer(ARGS["web-dist"], pageConfig, sinkStore);
    server = started.server;
    pageConfig.sink = `http://127.0.0.1:${started.port}`;
    writeJson("01_plan.json", plan);
    writeJson("05_page_config.json", pageConfig);
    log(`static server on 127.0.0.1:${started.port}`);
    writeJson("06_csp.json", { csp: started.csp });

    if (ARGS["tauri-exe"]) {
      summary.tauriShell = await tauriShellCheck({
        workDir: ARGS.work,
        ports,
        config: pageConfig,
        pageConfig,
        sinkStore,
        serverPort: started.port,
        engineBase,
      });
      summary.exitCode = summary.tauriShell.pass ? 0 : 1;
      if (!summary.tauriShell.pass) {
        summary.failures.push("Tauri shell WebView2 playback did not pass (see 70_tauri_shell.json)");
      }
    } else {
      // Launch headless Edge and drive it over CDP.
      const profileDir = join(ARGS.work, "edge-profile");
      rmSync(profileDir, { recursive: true, force: true });
      ensureDir(profileDir);
      edgeEntry = spawnLogged(
        "edge",
        ARGS.edge,
        edgeArgs(profileDir, ports.edge_debug, "1280,900"),
        join(ARGS.work, "edge.log"),
      );
      startedEntries.push(edgeEntry);
      const target = await waitCdpTarget(ports.edge_debug, (t) => t.type === "page");
      const cdp = await CdpSession.connect(target.webSocketDebuggerUrl);
      const consoleEvents = [];
      await cdp.send("Runtime.enable");
      await cdp.send("Log.enable");
      await cdp.send("Page.enable");
      await captureConsole(cdp, consoleEvents);

      const pageUrl = `http://127.0.0.1:${started.port}/index.html`;
      const roots = { app: edgeEntry.pid, engine: engineEntry.pid, camera: cameraEntry.pid };
      const groupRoots = Object.values(roots);

      // --- probe scenario ---
      if (!ARGS["skip-probe"]) {
        await navigate(cdp, `${pageUrl}?mode=probe&service=headless`);
        const idle = await sampleProcesses(groupRoots, 2000, 500);
        const startedMs = Date.now();
        const evalPromise = cdp.evaluate(
          `window.__POC__.runProbe(${JSON.stringify(JSON.stringify(plan))})`,
          { timeoutMs: 900000 },
        );
        await sleep(3000);
        const runningShot = await screenshot(cdp, "10_headless_probe_running.png").catch(() => null);
        const probeResult = await evalPromise;
        const finishedMs = Date.now();
        const sinkPayload = sinkStore.filter((entry) => entry.body?.kind === "probe").pop() ?? null;
        const streamsAfter = await fetchJson(`${engineBase}/api/streams`);
        summary.scenarios.probe = {
          wallSeconds: Number(((finishedMs - startedMs) / 1000).toFixed(2)),
          result: probeResult,
          sinkReceived: Boolean(sinkPayload),
          sinkWaitDeltaMs: sinkPayload
            ? new Date(sinkPayload.receivedAt).getTime() - finishedMs
            : null,
          idleProcessSample: idle.groups,
          streamsAfter: summarizeAllStreams(streamsAfter.json),
          screenshot: runningShot,
        };
        writeJson("10_headless_probe.json", summary.scenarios.probe);
        if (sinkPayload) writeJson("11_headless_probe_sink.json", sinkPayload.body);
        if (!probeResult?.ok) summary.failures.push("probe scenario reported FAIL");
      }

      // --- grid scenarios 1/4/9 ---
      if (!ARGS["skip-grid"]) {
        for (const tiles of [1, 4, 9]) {
          await navigate(cdp, `${pageUrl}?mode=grid&service=headless&n=${tiles}`);
          const idle = await sampleProcesses(groupRoots, 2000, 500);
          const seconds = ARGS["grid-seconds"];
          const sampling = sampleProcesses(groupRoots, (seconds + 10) * 1000, 500);
          const startedMs = Date.now();
          const evalPromise = cdp.evaluate(`window.__POC__.runGrid(${tiles})`, {
            timeoutMs: 600000,
          });
          await sleep(3500);
          const runningShot = await screenshot(cdp, `20_headless_grid_${tiles}.png`).catch(() => null);
          const midStreams = await fetchJson(`${engineBase}/api/streams`);
          const gridResult = await evalPromise;
          const finishedMs = Date.now();
          const samples = await sampling;
          const finalShot = await screenshot(cdp, `21_headless_grid_${tiles}_final.png`).catch(() => null);
          const sinkPayload = sinkStore.filter((entry) => entry.body?.kind === "grid").pop() ?? null;
          summary.scenarios[`grid_${tiles}`] = {
            tiles,
            seconds,
            wallSeconds: Number(((finishedMs - startedMs) / 1000).toFixed(2)),
            result: gridResult,
            idleProcessSample: idle.groups,
            activeProcessSample: samples.groups,
            sampleError: samples.error ?? null,
            streamsDuring: summarizeAllStreams(midStreams.json),
            sinkReceived: Boolean(sinkPayload),
            screenshots: [runningShot, finalShot].filter(Boolean),
          };
          writeJson(`2${GRID_FILE_INDEX[tiles]}_headless_grid_${tiles}.json`, summary.scenarios[`grid_${tiles}`]);
          if (!gridResult?.ok) summary.failures.push(`grid ${tiles} reported FAIL`);
        }
      }

      writeJson("50_console.json", consoleEvents);
      const engineLogs = {
        engine: readFileSync(join(ARGS.work, "engine.log"), "utf8").slice(-20000),
        camera: readFileSync(join(ARGS.work, "camera.log"), "utf8").slice(-8000),
      };
      writeText("60_engine.log", engineLogs.engine);
      writeText("61_camera.log", engineLogs.camera);
      cdp.close();
    }

    // Cleanup ----------------------------------------------------------
    const cleanup = { started: startedEntries.map((e) => ({ name: e.name, pid: e.pid })), kills: [] };
    // Kill in reverse order so consumers stop before producers.
    for (const entry of [...startedEntries].reverse()) {
      cleanup.kills.push({ name: entry.name, ...(await killProcessTree(entry.pid)) });
    }
    closeStreams(startedEntries);
    await sleep(1500);
    cleanup.aliveAfterCleanup = [];
    for (const entry of startedEntries) {
      if (await processAlive(entry.pid)) cleanup.aliveAfterCleanup.push({ name: entry.name, pid: entry.pid });
    }
    // Edge occasionally relaunches its browser process (the spawned PID exits and
    // a new one owns the profile), so also sweep by command line before scanning.
    const sweep = await runCapture("pwsh", [
      "-NoProfile", "-NonInteractive", "-Command",
      `Get-CimInstance Win32_Process | Where-Object { ($_.Name -in @('msedge.exe','msedgewebview2.exe','go2rtc.exe','ffmpeg.exe','camdeck-poc-player.exe')) -and $_.CommandLine -like '*${escapeLike(ARGS.work)}*' } | ForEach-Object { $id = $_.ProcessId; try { Stop-Process -Id $id -Force -ErrorAction Stop; $id } catch {} }`,
    ], { timeout: 30000 });
    cleanup.sweptPids = sweep.stdout
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter((line) => /^\d+$/.test(line))
      .map(Number);
    if (cleanup.sweptPids.length) log(`cleanup sweep killed ${cleanup.sweptPids.join(",")}`);
    await sleep(800);
    // Scan for orphans: only the process kinds this harness starts are matched,
    // so the harness/Node/pwsh command lines (which also contain the work dir)
    // are not reported as orphans.
    const scan = await runCapture("pwsh", [
      "-NoProfile", "-NonInteractive", "-Command",
      `Get-CimInstance Win32_Process | Where-Object { ($_.Name -in @('msedge.exe','go2rtc.exe','ffmpeg.exe','camdeck-poc-player.exe','msedgewebview2.exe')) -and $_.CommandLine -like '*${escapeLike(ARGS.work)}*' } | Select-Object ProcessId,Name,CommandLine | ConvertTo-Json -Compress -Depth 3`,
    ], { timeout: 30000 });
    let orphans = [];
    try {
      const parsed = JSON.parse(scan.stdout.trim() || "[]");
      orphans = Array.isArray(parsed) ? parsed : [parsed];
    } catch {
      orphans = [];
    }
    cleanup.orphansMatchingWorkDir = orphans;
    cleanup.windowSessionQwinsta = (await runCapture("qwinsta", [], { timeout: 15000 })).stdout;
    writeJson("99_cleanup.json", cleanup);
    summary.cleanup = {
      verifiedNoStartedPidAlive: cleanup.aliveAfterCleanup.length === 0,
      orphansMatchingWorkDir: orphans.length,
    };
    if (cleanup.aliveAfterCleanup.length || orphans.length) {
      summary.failures.push("cleanup verification found surviving processes");
      summary.exitCode = 3;
    }

    if (server) server.close();
    summary.finishedAt = new Date().toISOString();
    if (summary.exitCode === null) {
      summary.exitCode = summary.failures.length ? 1 : 0;
    }
    writeJson("summary.json", summary);
    log(`done: exit=${summary.exitCode} failures=${summary.failures.length}`);
    return summary.exitCode;
  } catch (err) {
    summary.failures.push(`fatal: ${err?.stack ?? String(err)}`);
    // Best-effort cleanup even on fatal errors.
    try {
      for (const entry of [...startedEntries].reverse()) {
        cleanups.push({ name: entry.name, ...(await killProcessTree(entry.pid)) });
      }
      closeStreams(startedEntries);
      writeJson("98_cleanup_on_error.json", cleanups);
    } catch {
      /* ignore */
    }
    if (server) server.close();
    summary.finishedAt = new Date().toISOString();
    summary.exitCode = 2;
    writeJson("summary.json", summary);
    log(`fatal: ${err?.stack ?? err}`);
    return 2;
  }
}

function safeJson(text) {
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

function summarizeStreams(info) {
  if (!info) return null;
  return {
    producers: (info.producers ?? []).map((p) => ({
      protocol: p.protocol,
      format_name: p.format_name,
      remote_addr: p.remote_addr,
      medias: p.medias,
    })),
    consumers: (info.consumers ?? []).map((c) => ({
      format_name: c.format_name,
      remote_addr: c.remote_addr,
      user_agent: c.user_agent,
      medias: c.medias,
    })),
  };
}

function summarizeAllStreams(json) {
  if (!json) return null;
  const out = {};
  for (const [name, info] of Object.entries(json)) {
    const summary = summarizeStreams(info);
    if (summary && (summary.producers.length || summary.consumers.length)) out[name] = summary;
  }
  return out;
}

function escapeLike(text) {
  // The pattern is embedded in a PowerShell single-quoted string, where the only
  // special character is the single quote (doubled). Backslashes are literal.
  return text.replace(/'/g, "''");
}

main()
  .then((code) => {
    process.exitCode = code;
  })
  .catch((err) => {
    log(`unhandled: ${err?.stack ?? err}`);
    process.exitCode = 2;
  });
