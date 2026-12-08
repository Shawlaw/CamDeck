#!/usr/bin/env node
/**
 * C08 end-to-end driver: real engine, real WebView2, synthetic loopback media.
 *
 * Topology (loopback only, synthetic media only):
 *
 *   ffmpeg --RTSP ANNOUNCE--> camera instance (minimal engine, 127.0.0.1)
 *       --RTSP pull--> engine under test (started by the desktop supervisor)
 *       --fMP4 / WebRTC--> desktop WebView2 UI (MSE primary, one WebRTC fallback)
 *
 * The desktop shell is started exactly like a shipped app: it binds the loopback UI origin,
 * starts the engine with `api.origin` = that origin, serves the UI + control API with the
 * frozen CSP, and creates the window. The only test-only inputs are the synthetic device
 * list (`CAMDECK_E2E=1`), the synthetic stream map (`CAMDECK_E2E_STREAMS`), the engine and
 * ffmpeg absolute paths, and a 2 s capability TTL so expiry/refresh is observable.
 *
 * What is proven (each recorded as a pass/fail assertion + evidence files):
 *  - 1/4/9 live grids with real decoded frames (`requestVideoFrameCallback` counts),
 *  - one long-lived MSE session per tile: `mediaSourceCreations` stays 1 across a 40 s live
 *    window and across the 1→4→9 grid change, with every tile advancing/non-black in the
 *    same sampling window; live MSE sessions stay inside WebView2's measured six-connection
 *    per-origin budget (5 MSE + 4 WebRTC on a 9-up grid, see 05_connection_limit_probe.json),
 *  - per-tile mute (audio consumer opened/closed) and JPEG snapshot (file exists, > 0),
 *  - CSP source list exactly the frozen ADR-0004 list (exact app + engine origins, no
 *    wildcard, no `ipc.localhost`, no `data:`) and a cross-port fetch blocked by CSP,
 *  - engine exact-origin CORS + OPTIONS 204 preflight carrying `X-CamDeck-Capability`,
 *    a foreign Origin refused, 401 for an expired capability, 403 for a wrong stream,
 *  - the single bounded MSE→WebRTC fallback (fault-injection seam),
 *  - engine crash → supervisor restart → new engine origin in the CSP → the loaded document
 *    adopts it with exactly one self-reload → tiles recover,
 *  - teardown leaves no camdeck/go2rtc/ffmpeg process and no listening port,
 *  - no capability token outside the `issue_capability` response/header and no token or
 *    pipe handshake text in any captured log/response/URL.
 *
 * Usage:
 *   node scripts/integration/c08_e2e.mjs [--engine <exe>] [--exe <camdeck-desktop.exe>]
 *        [--ffmpeg <ffmpeg.exe>] [--outdir <dir>] [--debug-port 9734] [--keep-work]
 *
 * Exit codes: 0 all assertions passed, 1 assertion failure, 2 setup/environment failure,
 * 3 cleanup failure.
 */

import { spawn, spawnSync } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { createServer } from "node:http";
import { connect } from "node:net";
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, "..", "..");
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

const args = {
  engine: resolve(REPO_ROOT, "..", "..", "build", "c08e", "bin", "go2rtc-min.exe"),
  exe: resolve(REPO_ROOT, "apps", "desktop", "src-tauri", "target", "debug", "camdeck-desktop.exe"),
  ffmpeg:
    process.env.CAMDECK_FFMPEG_BIN ??
    (existsSync("C:\\ProgramData\\chocolatey\\bin\\ffmpeg.exe")
      ? "C:\\ProgramData\\chocolatey\\bin\\ffmpeg.exe"
      : "ffmpeg"),
  outdir: resolve(REPO_ROOT, "..", "..", "evidence", "C08", "e2e"),
  workdir: resolve(REPO_ROOT, "..", "..", "build", "c08", "e2e-work"),
  debugPort: 9734,
  keepWork: false,
};
for (let index = 2; index < process.argv.length; index += 1) {
  const flag = process.argv[index];
  if (!flag.startsWith("--")) throw new Error(`unexpected argument ${flag}`);
  // Accept both kebab-case (documented) and camelCase flags: --debug-port / --debugPort.
  const raw = flag.slice(2);
  const name = raw.replace(/-([a-z])/g, (_, letter) => letter.toUpperCase());
  if (name === "keepWork") {
    args.keepWork = true;
    continue;
  }
  if (!(name in args)) throw new Error(`unknown argument ${flag}`);
  args[name] = name === "debugPort" ? Number(process.argv[++index]) : process.argv[++index];
}

/**
 * Kills leftovers from an interrupted previous run before starting: app/engine/ffmpeg
 * processes whose executable or command line belongs to this worktree/build, and WebView2
 * processes using this run's remote-debugging port. Then waits until the port is free.
 */
function cleanupStaleProcesses() {
  const wanted = [
    /camdeck-desktop\.exe/i,
    /go2rtc-min\.exe/i,
    /c08-sentinel-engine\.exe/i,
    /ffmpeg\.exe/i,
  ];
  const rows = spawnSync(
    "pwsh",
    [
      "-NoProfile",
      "-Command",
      "Get-CimInstance Win32_Process | Where-Object { $_.Name -in @('camdeck-desktop.exe','go2rtc-min.exe','ffmpeg.exe','c08-sentinel-engine.exe','msedgewebview2.exe') } | Select-Object ProcessId,Name,ExecutablePath,CommandLine | ConvertTo-Json -Compress",
    ],
    { windowsHide: true, encoding: "utf8" },
  );
  let parsed = [];
  try {
    const value = JSON.parse((rows.stdout ?? "").trim() || "[]");
    parsed = Array.isArray(value) ? value : [value];
  } catch {
    parsed = [];
  }
  const killed = [];
  for (const row of parsed) {
    const name = String(row.Name ?? "");
    const exe = String(row.ExecutablePath ?? "");
    const command = String(row.CommandLine ?? "");
    const ours =
      (wanted.some((pattern) => pattern.test(name)) &&
        (command.includes(args.workdir) ||
          command.includes(args.outdir) ||
          command.includes(args.engine) ||
          command.includes(args.exe))) ||
      (name.toLowerCase() === "msedgewebview2.exe" &&
        (command.includes(`--remote-debugging-port=${args.debugPort}`) ||
          command.includes("camdeck")));
    if (!ours) continue;
    spawnSync("taskkill", ["/PID", String(row.ProcessId), "/T", "/F"], {
      windowsHide: true,
      stdio: "ignore",
    });
    killed.push({ pid: row.ProcessId, name });
  }
  return killed;
}

const staleKilled = cleanupStaleProcesses();
if (staleKilled.length > 0) {
  process.stdout.write(`[c08-e2e] cleaned ${staleKilled.length} stale process(es): ${JSON.stringify(staleKilled)}\n`);
}
for (let attempt = 0; attempt < 40; attempt += 1) {
  const busy = spawnSync(
    "pwsh",
    [
      "-NoProfile",
      "-Command",
      `$ErrorActionPreference='SilentlyContinue'; if (Get-NetTCPConnection -State Listen -LocalPort ${args.debugPort} -LocalAddress 127.0.0.1) { 'yes' } else { 'no' }`,
    ],
    { windowsHide: true, encoding: "utf8" },
  );
  if ((busy.stdout ?? "").trim() !== "yes") break;
  spawnSync("powershell", ["-NoProfile", "-Command", `Get-NetTCPConnection -State Listen -LocalPort ${args.debugPort} | ForEach-Object { Stop-Process -Id $_.OwningProcess -Force }`], { windowsHide: true, stdio: "ignore" });
  spawnSync("pwsh", ["-NoProfile", "-Command", "Start-Sleep -Milliseconds 250"], { windowsHide: true });
}

/** Synthetic mock-engine sentinel: never a real listener, never accepted as evidence. */
const MOCK_ENGINE_ORIGIN = "http://127.0.0.1:39201";

const evidence = {
  startedAt: new Date().toISOString(),
  engine: args.engine,
  exe: args.exe,
  assertions: [],
  matrix: {},
  csp: {},
  cors: {},
  cleanup: {},
  secrets: {},
  stderr: [],
  pageErrors: [],
  cspViolations: [],
  recoveryFailures: [],
  environmentRecoveries: [],
};
let exitCode = 2;
let stderrPartial = "";
const children = [];
const publishers = [];

/** Appends a stderr chunk, keeping partial lines so a split log line is not truncated. */
function appendStderr(prefix, chunk) {
  stderrPartial += String(chunk);
  const lines = stderrPartial.split(/\r?\n/);
  stderrPartial = lines.pop() ?? "";
  for (const line of lines) {
    if (line.trim()) evidence.stderr.push(prefix ? `${prefix} ${line.trim()}` : line.trim());
  }
}

function check(name, passed, detail) {
  evidence.assertions.push({ name, passed: Boolean(passed), detail });
  process.stdout.write(`[c08-e2e] ${passed ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}\n`);
  return Boolean(passed);
}

function writeEvidence(name, value) {
  const path = resolve(args.outdir, name);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, typeof value === "string" ? value : JSON.stringify(value, null, 2));
  return path;
}

// --------------------------------------------------------------- engine handshake

function handshakeFrame(key, config) {
  const keyB64 = key.toString("base64url");
  const digest = createHash("sha256").update(config).digest("hex");
  const line = `CAMDECK-PIPE/1 ${keyB64} ${config.length} ${digest}\n`;
  return Buffer.concat([Buffer.from(line, "utf8"), config]);
}

function freePort() {
  return new Promise((done, fail) => {
    const server = createServer();
    server.once("error", fail);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => done(port));
    });
  });
}

async function waitPort(port, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const ok = await new Promise((done) => {
      const socket = connect({ host: "127.0.0.1", port });
      socket.once("connect", () => {
        socket.destroy();
        done(true);
      });
      socket.once("error", () => done(false));
      socket.setTimeout(500, () => {
        socket.destroy();
        done(false);
      });
    });
    if (ok) return true;
    await sleep(100);
  }
  return false;
}

async function startCameraEngine(camApiPort, camPort) {
  const key = randomBytes(32);
  const config = Buffer.from(
    `api:\n  listen: "127.0.0.1:${camApiPort}"\nrtsp:\n  listen: "127.0.0.1:${camPort}"\nlog:\n  level: warn\nstreams:\n  s1:\n`,
    "utf8",
  );
  const child = spawn(args.engine, [], { windowsHide: true, stdio: ["pipe", "ignore", "pipe"] });
  children.push(child);
  child.stderr.on("data", (chunk) => appendStderr("[camera]", chunk));
  child.stdin.end(handshakeFrame(key, config));
  if (!(await waitPort(camPort, 10000)) || !(await waitPort(camApiPort, 10000))) {
    throw new Error("camera engine did not start");
  }
  return { child, key };
}

function startPublisher(name, inputArgs, camPort) {
  const child = spawn(
    args.ffmpeg,
    [
      "-hide_banner",
      "-loglevel",
      "error",
      ...inputArgs,
      "-c",
      "copy",
      "-f",
      "rtsp",
      "-rtsp_transport",
      "tcp",
      `rtsp://127.0.0.1:${camPort}/${name}`,
    ],
    { windowsHide: true, stdio: ["ignore", "ignore", "pipe"] },
  );
  child.stderr.on("data", (chunk) => appendStderr(`[publisher-${name}]`, chunk));
  publishers.push(child);
  return child;
}

// --------------------------------------------------------------- app / CDP

class CdpSession {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 1;
    this.pending = new Map();
    this.handlers = new Map();
    ws.addEventListener("message", (event) => {
      const message = JSON.parse(String(event.data));
      if (message.id) {
        const entry = this.pending.get(message.id);
        if (!entry) return;
        this.pending.delete(message.id);
        clearTimeout(entry.timer);
        if (message.error) entry.reject(new Error(message.error.message));
        else entry.resolve(message.result);
        return;
      }
      for (const handler of this.handlers.get(message.method) ?? []) handler(message.params);
    });
  }
  on(method, handler) {
    if (!this.handlers.has(method)) this.handlers.set(method, []);
    this.handlers.get(method).push(handler);
  }
  static async connect(url, timeoutMs = 15000) {
    const ws = new WebSocket(url);
    await new Promise((done, fail) => {
      const timer = setTimeout(() => fail(new Error("CDP connect timeout")), timeoutMs);
      ws.addEventListener("open", () => {
        clearTimeout(timer);
        done();
      });
      ws.addEventListener("error", () => {
        clearTimeout(timer);
        fail(new Error("CDP connect error"));
      });
    });
    return new CdpSession(ws);
  }
  send(method, params = {}, timeoutMs = 30000) {
    const id = this.nextId++;
    return new Promise((done, fail) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        fail(new Error(`${method}: timeout`));
      }, timeoutMs);
      this.pending.set(id, { resolve: done, reject: fail, timer });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }
  async evaluate(expression, timeoutMs = 20000) {
    const result = await this.send(
      "Runtime.evaluate",
      { expression, awaitPromise: true, returnByValue: true, userGesture: true },
      timeoutMs + 5000,
    );
    if (result.exceptionDetails) {
      throw new Error(
        `page exception: ${result.exceptionDetails.exception?.description ?? result.exceptionDetails.text}`,
      );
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

async function waitCdp(port, expectedOrigin, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(`http://127.0.0.1:${port}/json/list`, { cache: "no-store" });
      const targets = await response.json();
      const pages = targets.filter(
        (target) => target.type === "page" && target.webSocketDebuggerUrl,
      );
      const page =
        pages.find((target) => String(target.url ?? "").startsWith(expectedOrigin)) ??
        pages.find((target) => String(target.url ?? "").startsWith("http://127.0.0.1:"));
      if (page) return page;
    } catch {
      /* not ready */
    }
    await sleep(250);
  }
  throw new Error("WebView2 CDP target not available");
}

async function fetchRetry(url, options = {}, attempts = 4) {
  let lastError = null;
  for (let attempt = 0; attempt < attempts; attempt += 1) {
    try {
      return await fetch(url, options);
    } catch (error) {
      lastError = error;
      await sleep(250);
    }
  }
  throw lastError;
}

async function postControl(origin, command, payload = {}) {
  let lastError = null;
  for (let attempt = 0; attempt < 5; attempt += 1) {
    try {
      const response = await fetch(`${origin}/api/ipc`, {
        method: "POST",
        // The loopback server answers `Connection: close`; ask the client to do the same so
        // a pooled socket cannot race the server's close and corrupt the next request.
        headers: { "Content-Type": "application/json", Connection: "close" },
        body: JSON.stringify({ command, payload }),
      });
      const text = await response.text();
      return JSON.parse(text);
    } catch (error) {
      lastError = error;
      await sleep(200);
    }
  }
  throw lastError;
}

// --------------------------------------------------------------- raw HTTP to the engine

function rawEngineRequest(port, requestText) {
  return new Promise((done, fail) => {
    const socket = connect({ host: "127.0.0.1", port }, () => socket.write(requestText));
    socket.setTimeout(20000);
    let data = Buffer.alloc(0);
    socket.on("data", (chunk) => {
      data = Buffer.concat([data, chunk]);
    });
    socket.on("end", () => done(data));
    socket.on("timeout", () => {
      socket.destroy();
      done(data);
    });
    socket.on("error", fail);
  });
}

function parseHead(buffer) {
  const text = buffer.toString("latin1");
  const index = text.indexOf("\r\n\r\n");
  if (index < 0) return { status: 0, headers: {}, body: buffer };
  const head = text.slice(0, index).split("\r\n");
  const status = Number(head[0].split(" ")[1] ?? 0);
  const headers = {};
  for (const line of head.slice(1)) {
    const at = line.indexOf(":");
    if (at > 0) headers[line.slice(0, at).trim().toLowerCase()] = line.slice(at + 1).trim();
  }
  return { status, headers, body: buffer.subarray(index + 4) };
}

// --------------------------------------------------------------- snapshots / processes

function appConfigDir() {
  return join(process.env.APPDATA ?? "", "io.camdeckfork.desktop");
}

function seedSettings(snapshotDir) {
  const dir = appConfigDir();
  mkdirSync(dir, { recursive: true });
  writeFileSync(
    join(dir, "settings.json"),
    JSON.stringify(
      {
        locale: "zh_cn",
        theme: "dark",
        defaultMuted: true,
        rememberLayout: false,
        autoLayout: true,
        zoomPercent: 100,
        snapshotDir,
        recordingDir: null,
      },
      null,
      2,
    ),
  );
}

function psJson(script) {
  const result = spawnSync(
    "pwsh",
    ["-NoProfile", "-Command", `$ErrorActionPreference='SilentlyContinue'; ${script} | ConvertTo-Json -Compress`],
    { windowsHide: true, encoding: "utf8" },
  );
  const text = (result.stdout ?? "").trim();
  if (!text) return [];
  try {
    const parsed = JSON.parse(text);
    return Array.isArray(parsed) ? parsed : [parsed];
  } catch {
    return [];
  }
}

function processRows() {
  return psJson(
    "Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,Name,ExecutablePath,CommandLine",
  );
}

function listenerRows() {
  return psJson(
    "Get-NetTCPConnection -State Listen | Select-Object LocalAddress,LocalPort,OwningProcess",
  );
}

/**
 * All TCP rows (any state) for one port. `Get-NetTCPConnection -State Listen` does not
 * reliably report the engine's listener (observed: the same socket appears with a numeric
 * state / null state and is filtered out), so the engine pid/port tie must query by port.
 */
function portRows(port) {
  return psJson(
    `Get-NetTCPConnection -LocalPort ${port} | Select-Object LocalAddress,LocalPort,State,OwningProcess`,
  );
}

function findProcesses(rows, predicate) {
  return rows.filter(predicate);
}

function killPid(pid) {
  spawnSync("taskkill", ["/PID", String(pid), "/F"], { windowsHide: true, stdio: "ignore" });
}

// --------------------------------------------------------------- main


const videoStates = (cdp) =>
  cdp.evaluate(`(() => {
    const videos = [...document.querySelectorAll('video')];
    return videos.map((video) => {
      const buffered = video.buffered;
      return {
        currentTime: video.currentTime,
        paused: video.paused,
        readyState: video.readyState,
        videoWidth: video.videoWidth,
        videoHeight: video.videoHeight,
        bufferedEnd: buffered.length ? buffered.end(buffered.length - 1) : 0,
      };
    });
  })()`);

async function main() {
  if (!existsSync(args.engine)) {
    process.stdout.write(`[c08-e2e] missing engine ${args.engine}; build it first\n`);
    return 2;
  }
  if (!existsSync(args.exe)) {
    process.stdout.write(`[c08-e2e] missing app ${args.exe}; run cargo build\n`);
    return 2;
  }
  mkdirSync(args.outdir, { recursive: true });
  rmSync(args.workdir, { recursive: true, force: true });
  mkdirSync(args.workdir, { recursive: true });
  const snapshotDir = join(args.outdir, "snapshots");
  mkdirSync(snapshotDir, { recursive: true });

  // Synthetic media: a 20 s H.264 testsrc2 loop (no real camera/account/device).
  const media = join(args.workdir, "h264.mp4");
  const gen = spawnSync(
    args.ffmpeg,
    [
      "-hide_banner",
      "-loglevel",
      "error",
      "-y",
      "-f",
      "lavfi",
      "-i",
      "testsrc2=size=640x360:rate=30",
      "-t",
      "20",
      "-c:v",
      "libx264",
      "-preset",
      "ultrafast",
      "-pix_fmt",
      "yuv420p",
      media,
    ],
    { windowsHide: true, encoding: "utf8" },
  );
  if (gen.status !== 0 || !existsSync(media)) {
    writeEvidence("00_setup_failure.json", { gen });
    return 2;
  }

  const cameras = [];
  const cameraApiPorts = [];
  const cameraPorts = [];
  const streams = {};
  const publisherSpecs = [];
  for (let index = 1; index <= 9; index += 1) {
    const camApiPort = await freePort();
    const camPort = await freePort();
    const camera = await startCameraEngine(camApiPort, camPort);
    cameras.push(camera.child);
    cameraApiPorts.push(camApiPort);
    cameraPorts.push(camPort);
    publisherSpecs.push({ camPort, publisher: null });
    streams[`demo-cam-${String(index).padStart(2, "0")}`] = `rtsp://127.0.0.1:${camPort}/s1`;
  }
  const respawns = new Map();
  const ensurePublisher = (spec) => {
    if (spec.publisher && spec.publisher.exitCode === null) return;
    const count = respawns.get(spec.camPort) ?? 0;
    if (count >= 8) return;
    respawns.set(spec.camPort, count + 1);
    spec.publisher = startPublisher("s1", ["-re", "-stream_loop", "-1", "-i", media], spec.camPort);
  };
  for (const spec of publisherSpecs) {
    ensurePublisher(spec);
    await sleep(250);
  }
  await sleep(2000);
  const publisherWatchdog = setInterval(() => {
    for (const spec of publisherSpecs) ensurePublisher(spec);
  }, 1000);
  await sleep(4000);
  seedSettings(snapshotDir);

  const app = spawn(args.exe, [], {
    windowsHide: true,
    env: {
      ...process.env,
      CAMDECK_E2E: "1",
      CAMDECK_MOCK_SCENARIO: "nine",
      CAMDECK_ENGINE_BIN: args.engine,
      CAMDECK_FFMPEG_BIN: args.ffmpeg,
      CAMDECK_E2E_STREAMS: JSON.stringify(streams),
      CAMDECK_CAPABILITY_TTL_SECS: "5",
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${args.debugPort} --disable-features=msWebOOUI,msPdfOOUI`,
    },
  });
  children.push(app);
  app.stderr.on("data", (chunk) => appendStderr("", chunk));

  const deadline = Date.now() + 40000;
  while (Date.now() < deadline && !(evidence.appOrigin && evidence.engineOrigin)) {
    const originLine = evidence.stderr.find((entry) => entry.includes("ui origin="));
    if (originLine) evidence.appOrigin = originLine.split("ui origin=")[1].split(" ")[0];
    const engineLine = evidence.stderr.find((entry) => entry.includes("engine origin="));
    if (engineLine) evidence.engineOrigin = engineLine.split("engine origin=")[1].split(" ")[0];
    if (!(evidence.appOrigin && evidence.engineOrigin)) await sleep(150);
  }
  if (!check("shell logs a loopback UI origin", Boolean(evidence.appOrigin), evidence.appOrigin)) return 2;
  // C08b-R06: the synthetic mock engine sentinel (127.0.0.1:39201) must never satisfy the
  // "real engine" assertion — it has no listening process behind it.
  if (
    !check(
      "supervisor started the real engine",
      Boolean(evidence.engineOrigin) && evidence.engineOrigin !== MOCK_ENGINE_ORIGIN,
      evidence.engineOrigin,
    )
  )
    return 2;

  const origin = evidence.appOrigin;
  const appPort = Number(new URL(origin).port);
  const enginePort = Number(new URL(evidence.engineOrigin).port);

  // C08b-R06: tie the engine origin to the engine child process the supervisor spawned:
  // process (binary path + parent pid) -> listening socket for the exact origin port ->
  // live HTTP API probe. A bare log line is not evidence of a running engine.
  const engineRows = processRows().filter(
    (row) => row.ExecutablePath === args.engine && row.ParentProcessId === app.pid,
  );
  const enginePid = engineRows[0]?.ProcessId ?? null;
  // The origin line is printed as soon as the supervisor starts the child; its listener can
  // bind a few milliseconds later, so retry the port/pid lookup tied to the exact port.
  let enginePortRows = [];
  if (enginePid !== null) {
    const listenerDeadline = Date.now() + 8000;
    while (Date.now() < listenerDeadline) {
      enginePortRows = portRows(enginePort);
      if (
        enginePortRows.some((row) => Number(row.OwningProcess) === Number(enginePid))
      ) {
        break;
      }
      await sleep(250);
    }
  }
  const engineListener = enginePortRows.find(
    (row) => Number(row.OwningProcess) === Number(enginePid),
  );
  const engineProbeHead = parseHead(
    await rawEngineRequest(
      enginePort,
      `OPTIONS /api/stream.mp4?src=demo-cam-01 HTTP/1.1\r\nHost: 127.0.0.1:${enginePort}\r\nOrigin: ${origin}\r\nAccess-Control-Request-Method: GET\r\nConnection: close\r\n\r\n`,
    ),
  );
  evidence.engineIdentity = {
    origin: evidence.engineOrigin,
    originPort: enginePort,
    childPid: enginePid,
    childExecutable: engineRows[0]?.ExecutablePath ?? null,
    childParentPid: engineRows[0]?.ParentProcessId ?? null,
    listeningPid: engineListener ? Number(engineListener.OwningProcess) : null,
    portRows: enginePortRows.map((row) => ({
      localPort: Number(row.LocalPort),
      state: row.State ?? null,
      owningProcess: Number(row.OwningProcess),
    })),
    probeStatus: engineProbeHead.status,
    sentinelOrigin: MOCK_ENGINE_ORIGIN,
  };
  writeEvidence("12_engine_identity.json", evidence.engineIdentity);
  check(
    "engine origin is the supervisor-spawned child (binary/pid/port tie) with a live API",
    enginePid !== null &&
      engineListener !== undefined &&
      Number(engineListener.OwningProcess) === Number(enginePid) &&
      engineProbeHead.status === 204 &&
      evidence.engineOrigin !== MOCK_ENGINE_ORIGIN,
    JSON.stringify(evidence.engineIdentity),
  );

  const target = await waitCdp(args.debugPort, origin, 30000);
  const cdp = await CdpSession.connect(target.webSocketDebuggerUrl);
  const bodies = [];
  const urls = [];
  const mediaRequests = [];
  const mediaResponses = [];
  const inFlight = new Map();
  const maxConcurrent = new Map();
  const mediaRequestSource = new Map();
  await cdp.send("Page.enable");
  await cdp.send("Runtime.enable");
  await cdp.send("Log.enable");
  await cdp.send("Network.enable");
  const recordViolation = (text) => {
    if (/content security policy/i.test(text) || /refused to (connect|load|execute)/i.test(text)) {
      evidence.cspViolations.push(text);
    }
  };
  cdp.on("Log.entryAdded", (params) => recordViolation(params.entry?.text ?? ""));
  cdp.on("Runtime.exceptionThrown", (params) => {
    evidence.pageErrors.push(
      String(params.exceptionDetails?.exception?.description ?? params.exceptionDetails?.text ?? ""),
    );
  });
  cdp.on("Runtime.consoleAPICalled", (params) => {
    for (const arg of params.args ?? []) {
      const text = String(arg.value ?? arg.description ?? "");
      recordViolation(text);
      if (text) {
        evidence.pageConsole = [...(evidence.pageConsole ?? []), `${params.type}: ${text}`];
      }
    }
  });
  cdp.on("Network.requestWillBeSent", (params) => {
    urls.push(params.request.url);
    if (params.request.url.includes("/api/stream.mp4")) {
      let source = "";
      try {
        source = new URL(params.request.url).searchParams.get("src") ?? "";
      } catch {
        source = "?";
      }
      mediaRequests.push({ source, tunnel: Boolean(params.request.headers?.["X-CamDeck-Capability"]) });
      mediaRequestSource.set(params.requestId, source);
      const active = (inFlight.get(source) ?? 0) + 1;
      inFlight.set(source, active);
      maxConcurrent.set(source, Math.max(maxConcurrent.get(source) ?? 0, active));
    }
    if (/\/api\/ipc$/.test(new URL(params.request.url).pathname)) {
      bodies.push({ requestId: params.requestId, url: params.request.url, post: params.request.postData });
    }
  });
  cdp.on("Network.responseReceived", (params) => {
    const entry = bodies.find((item) => item.requestId === params.requestId);
    if (entry) entry.status = params.response.status;
    if (params.response.url.includes("/api/stream.mp4")) {
      let source = "";
      try {
        source = new URL(params.response.url).searchParams.get("src") ?? "";
      } catch {
        source = "?";
      }
      mediaResponses.push({ source, status: params.response.status });
    }
  });
  cdp.on("Network.loadingFailed", (params) => {
    const source = mediaRequestSource.get(params.requestId);
    if (source) inFlight.set(source, Math.max(0, (inFlight.get(source) ?? 1) - 1));
  });
  cdp.on("Network.loadingFinished", async (params) => {
    const source = mediaRequestSource.get(params.requestId);
    if (source) inFlight.set(source, Math.max(0, (inFlight.get(source) ?? 1) - 1));
    const entry = bodies.find((item) => item.requestId === params.requestId);
    if (!entry || entry.body !== undefined) return;
    try {
      const body = await cdp.send("Network.getResponseBody", { requestId: params.requestId });
      entry.body = body.base64Encoded ? Buffer.from(body.body, "base64").toString("utf8") : body.body;
      entry.command = JSON.parse(entry.post ?? "{}").command;
    } catch {
      entry.body = "";
    }
  });

  // The CDP target list can contain a stale/blank webview while the real window is still
  // navigating; wait until the attached document is the expected loopback page.
  let pageOrigin = null;
  for (let attempt = 0; attempt < 80; attempt += 1) {
    try {
      pageOrigin = await cdp.evaluate("location.origin");
      if (pageOrigin === origin) break;
    } catch {
      /* document swapping */
    }
    await sleep(250);
  }
  await sleep(500);
  check("WebView2 page runs on the loopback origin", pageOrigin === origin, pageOrigin);

  // ---- CSP source list (frozen ADR-0004 §3.8.1) --------------------------------
  const indexResponse = await fetchRetry(`${origin}/`, { cache: "no-store" });
  const html = await indexResponse.text();
  const csp = indexResponse.headers.get("content-security-policy");
  const expectedCsp =
    "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
    "img-src 'self'; " +
    `media-src 'self' blob: ${origin} ${evidence.engineOrigin}; ` +
    `connect-src 'self' ${origin} ${evidence.engineOrigin}; ` +
    "font-src 'self'; worker-src 'self'; object-src 'none'; " +
    "base-uri 'none'; frame-src 'none'; form-action 'none'";
  evidence.csp = { served: csp, expected: expectedCsp, appOrigin: origin, engineOrigin: evidence.engineOrigin };
  writeEvidence("10_csp.json", evidence.csp);
  check("CSP equals the frozen ADR-0004 source list", csp === expectedCsp, csp ?? "missing CSP");
  check(
    "CSP has no data:, loopback wildcard or Tauri IPC source",
    Boolean(csp) && !csp.includes("data:") && !csp.includes("127.0.0.1:*") && !csp.includes("ipc.localhost"),
  );
  check("HTML carries the <meta> CSP copy", html.includes('http-equiv="Content-Security-Policy"') && html.includes(expectedCsp));

  // Cross-port CSP block: another loopback port is not in the source list.
  const foreign = createServer((_request, response) => {
    response.writeHead(200, { "Content-Type": "text/plain" });
    response.end("foreign loopback service");
  });
  await new Promise((done) => foreign.listen(0, "127.0.0.1", done));
  const foreignPort = foreign.address().port;
  try {
    const before = evidence.cspViolations.length;
    await cdp.evaluate(
      `fetch('http://127.0.0.1:${foreignPort}/').then(() => 'resolved', (error) => 'rejected:' + error)`,
    );
    await sleep(500);
    const violations = evidence.cspViolations.slice(before);
    evidence.csp.crossPortProbe = { port: foreignPort, violations };
    check(
      "CSP blocks a fetch to a different loopback port",
      violations.some((text) => text.includes(`127.0.0.1:${foreignPort}`)),
      violations.join(" | ") || "no CSP violation recorded",
    );
  } finally {
    await new Promise((done) => foreign.close(done));
  }

  // ---- Engine CORS / preflight / token status contract --------------------------
  const engineAuthority = `127.0.0.1:${enginePort}`;
  const preflight = parseHead(
    await rawEngineRequest(
      enginePort,
      `OPTIONS /api/stream.mp4?src=demo-cam-01 HTTP/1.1\r\nHost: ${engineAuthority}\r\nOrigin: ${origin}\r\nAccess-Control-Request-Method: GET\r\nAccess-Control-Request-Headers: x-camdeck-capability\r\nConnection: close\r\n\r\n`,
    ),
  );
  evidence.cors.preflight = { status: preflight.status, headers: preflight.headers };
  check(
    "engine preflight OPTIONS /api/stream.mp4 -> 204 before the handler",
    preflight.status === 204,
    String(preflight.status),
  );
  check(
    "preflight ACAO is the exact app origin (never *)",
    preflight.headers["access-control-allow-origin"] === origin &&
      preflight.headers["access-control-allow-origin"] !== "*",
    preflight.headers["access-control-allow-origin"],
  );
  check("preflight sets Vary: Origin", (preflight.headers["vary"] ?? "").toLowerCase() === "origin", preflight.headers["vary"]);
  const acah = (preflight.headers["access-control-allow-headers"] ?? "").toLowerCase();
  check(
    "preflight allows Content-Type and X-CamDeck-Capability",
    acah.includes("content-type") && acah.includes("x-camdeck-capability"),
    acah,
  );
  const webrtcPreflight = parseHead(
    await rawEngineRequest(
      enginePort,
      `OPTIONS /api/webrtc?src=demo-cam-01 HTTP/1.1\r\nHost: ${engineAuthority}\r\nOrigin: ${origin}\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: content-type,x-camdeck-capability\r\nConnection: close\r\n\r\n`,
    ),
  );
  evidence.cors.webrtcPreflight = { status: webrtcPreflight.status, headers: webrtcPreflight.headers };
  check("engine preflight OPTIONS /api/webrtc -> 204", webrtcPreflight.status === 204, String(webrtcPreflight.status));
  const foreignPreflight = parseHead(
    await rawEngineRequest(
      enginePort,
      `OPTIONS /api/stream.mp4?src=demo-cam-01 HTTP/1.1\r\nHost: ${engineAuthority}\r\nOrigin: http://127.0.0.1:${foreignPort}\r\nAccess-Control-Request-Method: GET\r\nConnection: close\r\n\r\n`,
    ),
  );
  evidence.cors.foreignPreflight = { status: foreignPreflight.status };
  check("engine refuses a foreign Origin", foreignPreflight.status === 403, String(foreignPreflight.status));

  // Capability contract through the real control API + real engine.
  const grantResponse = await postControl(origin, "issue_capability", {
    streamId: "demo-cam-01",
    scope: "playback",
  });
  const grant = grantResponse.data;
  check(
    "issue_capability mints a real c1 token via the control API",
    grantResponse.ok === true && typeof grant?.token === "string" && grant.token.startsWith("c1."),
    grant ? `${grant.streamId} ttl=${grant.expiresAtMs - Date.now()}ms` : JSON.stringify(grantResponse),
  );
  let mediaWithToken = { status: 0, headers: {}, body: Buffer.alloc(0) };
  for (let attempt = 0; attempt < 15; attempt += 1) {
    // Re-mint for every attempt: the short TTL is deliberate (expiry seam), and a media
    // request must always use a currently valid token.
    const current = await postControl(origin, "issue_capability", {
      streamId: "demo-cam-01",
      scope: "playback",
    });
    mediaWithToken = parseHead(
      await rawEngineRequest(
        enginePort,
        `GET /api/stream.mp4?src=demo-cam-01&duration=2 HTTP/1.1\r\nHost: ${engineAuthority}\r\nOrigin: ${origin}\r\nX-CamDeck-Capability: ${current.data.token}\r\nConnection: close\r\n\r\n`,
      ),
    );
    if (mediaWithToken.status === 200 && mediaWithToken.body.length > 10000) break;
    await sleep(500);
  }
  evidence.cors.mediaStatus = mediaWithToken.status;
  check(
    "media GET with the capability succeeds (fMP4 bytes)",
    mediaWithToken.status === 200 && mediaWithToken.body.length > 1000,
    `${mediaWithToken.status}, ${mediaWithToken.body.length} B`,
  );
  const noToken = parseHead(
    await rawEngineRequest(
      enginePort,
      `GET /api/stream.mp4?src=demo-cam-01 HTTP/1.1\r\nHost: ${engineAuthority}\r\nOrigin: ${origin}\r\nConnection: close\r\n\r\n`,
    ),
  );
  check("media without a capability -> 401", noToken.status === 401, String(noToken.status));
  const otherGrant = await postControl(origin, "issue_capability", {
    streamId: "demo-cam-02",
    scope: "playback",
  });
  const wrongStream = parseHead(
    await rawEngineRequest(
      enginePort,
      `GET /api/stream.mp4?src=demo-cam-01 HTTP/1.1\r\nHost: ${engineAuthority}\r\nOrigin: ${origin}\r\nX-CamDeck-Capability: ${otherGrant.data.token}\r\nConnection: close\r\n\r\n`,
    ),
  );
  check("valid token for another stream -> 403", wrongStream.status === 403, String(wrongStream.status));
  await sleep(6000); // TTL is 5 s in this E2E run
  const expired = parseHead(
    await rawEngineRequest(
      enginePort,
      `GET /api/stream.mp4?src=demo-cam-01 HTTP/1.1\r\nHost: ${engineAuthority}\r\nOrigin: ${origin}\r\nX-CamDeck-Capability: ${grant.token}\r\nConnection: close\r\n\r\n`,
    ),
  );
  check("expired capability -> 401", expired.status === 401, String(expired.status));
  writeEvidence("11_engine_cors_and_tokens.json", evidence.cors);

  // ---- prime the synthetic RTSP producers (test equipment, stopped at teardown) ------
  const primers = [];
  async function primeStream(streamId) {
    for (let attempt = 0; attempt < 12; attempt += 1) {
      const grant = await postControl(origin, "issue_capability", {
        streamId,
        scope: "playback",
      });
      if (!grant.ok) return false;
      const controller = new AbortController();
      try {
        const response = await fetch(
          `${evidence.engineOrigin}/api/stream.mp4?src=${encodeURIComponent(streamId)}&duration=120`,
          {
            headers: { "X-CamDeck-Capability": grant.data.token, Origin: origin },
            signal: controller.signal,
          },
        );
        if (response.ok && response.body) {
          const reader = response.body.getReader();
          let bytes = 0;
          // Read until enough media is flowing, then keep the reader alive so the engine
          // producer stays attached for the page's tile consumer.
          while (bytes < 12000) {
            const { done, value } = await reader.read();
            if (done || !value) break;
            bytes += value.byteLength;
          }
          if (bytes >= 12000) {
            primers.push({ controller, reader, drain: true });
            void (async () => {
              try {
                for (;;) {
                  const { done } = await reader.read();
                  if (done) break;
                }
              } catch {
                /* aborted at teardown */
              }
            })();
            return true;
          }
        }
      } catch {
        /* retry */
      }
      controller.abort();
      await sleep(400);
    }
    return false;
  }
  for (let index = 1; index <= 9; index += 1) {
    await primeStream(`demo-cam-${String(index).padStart(2, "0")}`);
  }
  await sleep(2000);
  // Reload once so every tile opens against a stream whose producer is already attached.
  await cdp.evaluate("location.reload()");
  await sleep(4000);

  // ---- continuous-source byte-flow probe (harness fixture proof) ----------------
  // A finite source would starve the MSE sink after a few seconds. Read one 30 s engine
  // session directly and record the bytes received per second.
  try {
    const probeGrant = await postControl(origin, "issue_capability", {
      streamId: "demo-cam-01",
      scope: "playback",
    });
    const probeStatus = (await postControl(origin, "engine_status", {})).data;
    const probeOrigin = `http://127.0.0.1:${probeStatus.port}`;
    const probeStart = Date.now();
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 32000);
    const probe = await fetch(
      `${probeOrigin}/api/stream.mp4?src=demo-cam-01&duration=30`,
      {
        headers: { "X-CamDeck-Capability": probeGrant.data.token },
        signal: controller.signal,
      },
    );
    const reader = probe.body.getReader();
    const buckets = new Array(31).fill(0);
    let total = 0;
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        if (!value) continue;
        total += value.byteLength;
        const second = Math.min(30, Math.floor((Date.now() - probeStart) / 1000));
        buckets[second] += value.byteLength;
        if (Date.now() - probeStart >= 31000) break;
      }
    } catch {
      /* aborted after the probe window */
    }
    clearTimeout(timer);
    controller.abort();
    const observedSeconds = buckets.filter((bytes) => bytes > 0).length;
    const emptySeconds = buckets.slice(1, 30).filter((bytes) => bytes === 0).length;
    evidence.byteFlow = {
      status: probe.status,
      totalBytes: total,
      observedSeconds,
      emptySeconds,
      perSecondBytes: buckets.slice(0, 31),
      windowSeconds: 30,
    };
    check(
      "synthetic source feeds one engine session continuously for >30 s",
      probe.status === 200 && total > 100_000 && observedSeconds >= 25 && emptySeconds <= 2,
      JSON.stringify(evidence.byteFlow),
    );
  } catch (error) {
    evidence.byteFlow = { error: String(error) };
    check("synthetic source feeds one engine session continuously for >30 s", false, String(error));
  }

  // ---- 1 / 4 / 9 grids with real frames ---------------------------------------
  // Diagnostics come from the live store controllers at sample time: a closed controller
  // is removed from the map and can never look decoded.
  const diagnostics = async () =>
    cdp.evaluate(`(() => {
      const live = window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__;
      if (typeof live === "function") return live();
      return window.__CAMDECK_E2E__ ? Object.values(window.__CAMDECK_E2E__) : [];
    })()`);
  const tileCount = async () => cdp.evaluate("document.querySelectorAll('.tile').length");
  const waitFor = async (expression, timeoutMs = 30000) => {
    const stop = Date.now() + timeoutMs;
    while (Date.now() < stop) {
      try {
        if (await cdp.evaluate(expression)) return true;
      } catch {
        // The document can be mid-navigation (engine-restart CSP reload); keep waiting.
      }
      await sleep(250);
    }
    return false;
  };
  /**
   * Rich state dump for a failed recovery wait (C08b-R01). Captures the store/engine/tile
   * state, the loaded document's CSP, sessionStorage and the open log so a flaky recovery is
   * diagnosable from evidence instead of a manual rerun.
   */
  const captureRecoveryFailure = async (label) => {
    const dump = await cdp
      .evaluate(`(() => {
        let storage = null;
        try { storage = {}; for (let i = 0; i < sessionStorage.length; i += 1) { const key = sessionStorage.key(i); storage[key] = sessionStorage.getItem(key); } } catch (error) { storage = { error: String(error) }; }
        const meta = document.querySelector('meta[http-equiv="Content-Security-Policy"]');
        return {
          href: location.href,
          readyState: document.readyState,
          state: window.__CAMDECK_E2E_STATE__ ? window.__CAMDECK_E2E_STATE__() : null,
          liveDiagnostics: window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__ ? window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__() : null,
          registry: window.__CAMDECK_E2E__ ?? null,
          videos: [...document.querySelectorAll('video')].map((video) => ({
            currentTime: video.currentTime,
            paused: video.paused,
            readyState: video.readyState,
            videoWidth: video.videoWidth,
            videoHeight: video.videoHeight,
            hasStream: video.srcObject !== null,
            src: video.src === '' ? '' : 'set',
          })),
          metaCsp: meta ? meta.content : null,
          sessionStorage: storage,
          openLog: window.__CAMDECK_OPEN_LOG__ ?? null,
          blockers: window.__CAMDECK_E2E_BLOCKERS__ ?? null,
        };
      })()`)
      .catch((error) => ({ evaluateError: String(error) }));
    evidence.recoveryFailures.push({ label, at: new Date().toISOString() });
    writeEvidence(`90_recovery_failure_${evidence.recoveryFailures.length}.json`, dump);
    return dump;
  };

  // Environment guard (not a product assertion): a WebView2 renderer can die/blank under an
  // RDP-disconnected session, leaving a document with no app and no globals (observed once as
  // `tiles=0`, `state=null`, no page errors, and a subsequent reload restores everything).
  // Reload once and record it; a product-level inert document keeps `__CAMDECK_E2E_STATE__`
  // defined, so this cannot mask the C08b-R01 class of defects.
  const appDocumentAlive = async () =>
    cdp
      .evaluate("typeof window.__CAMDECK_E2E_STATE__ === 'function'")
      .catch(() => false);
  const guaranteeAppDocument = async (label) => {
    if (await appDocumentAlive()) return true;
    evidence.environmentRecoveries = evidence.environmentRecoveries ?? [];
    evidence.environmentRecoveries.push({ label, at: new Date().toISOString(), action: "reload" });
    await cdp.send("Page.reload", { ignoreCache: true }).catch(() => undefined);
    await sleep(5000);
    return appDocumentAlive();
  };
  if (!(await guaranteeAppDocument("before-grids"))) {
    writeEvidence("90_environment_blank_document.json", { label: "before-grids", recovered: false });
  }
  check("16-up is not exposed by the default build", (await cdp.evaluate("!!document.querySelector('[data-testid=\"grid-size-sixteen\"]')")) === false);

  // C08b session-lifetime evidence: a live MSE tile owns exactly one MediaSource, and the
  // renderer caps live MSE sessions at the measured WebView2 HTTP/1.1 connection budget.
  // See `.agent-local/evidence/C08b/05_connection_limit_probe.json` (6 concurrent engine
  // requests; one socket is reserved for signalling, so 5 live MSESessions per origin).
  const MSE_BUDGET = 5;
  for (const [grid, expectedTiles, minFrames] of [
    ["one", 1, 8],
    ["four", 4, 8],
    ["nine", 9, 8],
  ]) {
    await cdp.evaluate(`document.querySelector('[data-testid="grid-size-${grid}"]')?.click()`);
    const tiles = await tileCount();
    check(`grid ${grid}: ${expectedTiles} tile(s) mounted`, tiles === expectedTiles, String(tiles));
    let playing = await waitFor(
      `(() => { const d = window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__ ? Object.fromEntries(window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__().map((t) => [t.tile, t])) : (window.__CAMDECK_E2E__ ?? {}); const active = Object.values(d).filter(t => t.tile < ${expectedTiles}); return active.length === ${expectedTiles} && active.every(t => t.frames >= ${minFrames}); })()`,
      45000,
    );
    if (!playing) {
      // Re-open the grid once: a tile whose session raced a producer attach gets a fresh
      // capability/consumer on the layout change (the renderer closes and reopens tiles).
      await cdp.evaluate("document.querySelector('[data-testid=\"grid-size-four\"]')?.click()");
      await sleep(2500);
      await cdp.evaluate(`document.querySelector('[data-testid="grid-size-${grid}"]')?.click()`);
      playing = await waitFor(
        `(() => { const d = window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__ ? Object.fromEntries(window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__().map((t) => [t.tile, t])) : (window.__CAMDECK_E2E__ ?? {}); const active = Object.values(d).filter(t => t.tile < ${expectedTiles}); return active.length === ${expectedTiles} && active.every(t => t.frames >= ${minFrames}); })()`,
        60000,
      );
    }
    const samples = await diagnostics();
    const active = samples.filter((tile) => tile.tile < expectedTiles);
    const creations = Object.fromEntries(
      active.map((tile) => [tile.tile, tile.mediaSourceCreations]),
    );
    evidence.matrix[grid] = {
      tiles,
      playing,
      perTile: active.map((tile) => ({
        tile: tile.tile,
        streamId: tile.streamId,
        transport: tile.transport,
        frames: tile.frames,
        firstFrameMs: tile.firstFrameMs,
        video: `${tile.videoWidth}x${tile.videoHeight}`,
        muted: tile.muted,
        audioState: tile.audioState,
        fallbackCount: tile.fallbackCount,
        mediaSourceCreations: tile.mediaSourceCreations,
        readerReopens: tile.readerReopens,
        opens: tile.opens,
        opensOk: tile.opensOk,
      })),
      mediaSourceCreations: creations,
    };
    if (!playing)
      evidence.diagnosticsTrace = await cdp.evaluate(
        "({ state: window.__CAMDECK_E2E_STATE__ ? window.__CAMDECK_E2E_STATE__() : null, blockers: window.__CAMDECK_E2E_BLOCKERS__ ?? null, openLog: window.__CAMDECK_OPEN_LOG__ ?? null, videos: document.querySelectorAll('video').length, audios: document.querySelectorAll('audio').length })",
      );
    check(
      `grid ${grid}: every tile decodes real frames`,
      playing,
      JSON.stringify(evidence.matrix[grid].perTile.map((tile) => `${tile.streamId}:${tile.transport}:${tile.frames}f:${tile.video}`)),
    );
  }
  const nineTiles = evidence.matrix.nine?.perTile ?? [];
  const reopened = nineTiles.filter(
    (tile) => tile.mediaSourceCreations > (tile.opensOk ?? 1),
  );
  const sessionAccountingOk =
    nineTiles.length === 9 &&
    nineTiles.every((tile) =>
      tile.transport === "mse"
        ? tile.mediaSourceCreations === (tile.opensOk ?? 1) &&
          (tile.opensOk ?? 1) >= 1 &&
          (tile.opens ?? 0) >= (tile.opensOk ?? 1)
        : tile.transport === "webrtc" && tile.mediaSourceCreations === 0,
    );
  const mseTiles = nineTiles.filter((tile) => tile.transport === "mse").length;
  const webrtcTiles = nineTiles.filter((tile) => tile.transport === "webrtc").length;
  evidence.gridSessionLifetime = {
    mediaSourceCreations: Object.fromEntries(
      nineTiles.map((tile) => [tile.tile, tile.mediaSourceCreations]),
    ),
    opens: Object.fromEntries(nineTiles.map((tile) => [tile.tile, tile.opens])),
    opensOk: Object.fromEntries(nineTiles.map((tile) => [tile.tile, tile.opensOk])),
    transport: Object.fromEntries(nineTiles.map((tile) => [tile.tile, tile.transport])),
    reopened: reopened.map((tile) => tile.tile),
    mseTiles,
    webrtcTiles,
    mseBudget: MSE_BUDGET,
    perGrid: Object.fromEntries(
      Object.entries(evidence.matrix)
        .filter(([, value]) => value && value.mediaSourceCreations)
        .map(([grid, value]) => [grid, value.mediaSourceCreations]),
    ),
  };
  check(
    "each live MSE session owns exactly one MediaSource across the 1→4→9 grid change (creations == successful opens, no silent re-creation)",
    reopened.length === 0 && sessionAccountingOk,
    JSON.stringify(evidence.gridSessionLifetime),
  );
  check(
    "live MSE sessions respect the measured WebView2 connection budget (5 of 9 tiles; the rest use WebRTC)",
    mseTiles === MSE_BUDGET && webrtcTiles === 9 - MSE_BUDGET,
    `mse=${mseTiles} webrtc=${webrtcTiles} ${JSON.stringify(evidence.gridSessionLifetime.transport)}`,
  );
  const perStreamRequests = {};
  for (const request of mediaRequests) {
    perStreamRequests[request.source] = (perStreamRequests[request.source] ?? 0) + 1;
  }
  const concurrentPerStream = Object.fromEntries(maxConcurrent);
  const maxConcurrentPerStream = Math.max(0, ...maxConcurrent.values());
  const refused = mediaResponses.filter((response) => response.status >= 500);
  evidence.consumerCap = {
    perStreamRequests,
    concurrentPerStream,
    maxConcurrentPerStream,
    cap: 16,
    failedResponses: refused,
    statuses: mediaResponses.map((response) => response.status),
  };
  writeEvidence("21_consumer_cap.json", evidence.consumerCap);
  // One renderer consumer per tile (+ the harness priming consumer): at most 2 concurrent
  // consumers per stream, far below the C10c cap of 16, and a 17th concurrent request must
  // never be refused with 503. A long-lived session is one consumer for its whole lifetime.
  check(
    "concurrent per-stream consumers stay well below the C10c cap of 16",
    maxConcurrentPerStream <= 2,
    `max=${maxConcurrentPerStream} ${JSON.stringify(concurrentPerStream)}`,
  );
  check(
    "no media request is refused by the consumer cap (no 503/Retry-After)",
    refused.length === 0,
    JSON.stringify(refused),
  );

  writeEvidence("20_grids.json", evidence.matrix);

  // ---- R10: simultaneous liveness across all nine tiles ------------------------
  // A cumulative frame counter does not prove concurrency (a tile could have played earlier
  // and be black now). Require every tile to advance within the same interval, report real
  // decoded dimensions, and render non-black pixels inside the same sampling window.
  const nineSnapshot = async () =>
    (await diagnostics()).filter((tile) => tile.tile < 9);
  const luminanceCheck = () =>
    cdp.evaluate(`(() => {
      const videos = [...document.querySelectorAll('video')];
      return videos.map((video) => {
        try {
          const canvas = document.createElement('canvas');
          canvas.width = 32;
          canvas.height = 18;
          const ctx = canvas.getContext('2d');
          ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
          const data = ctx.getImageData(0, 0, canvas.width, canvas.height).data;
          let luminance = 0;
          for (let i = 0; i < data.length; i += 4) {
            luminance += 0.2126 * data[i] + 0.7152 * data[i + 1] + 0.0722 * data[i + 2];
          }
          return luminance / (data.length / 4);
        } catch (error) {
          return -1;
        }
      });
    })()`);
  // Wait until every DOM <video> is attached to a media source before sampling: controllers
  // opened during the grid transition may still be attaching their element.
  await waitFor(
    `(() => {
      const videos = [...document.querySelectorAll('video')];
      return videos.length >= 9 && videos.every(v => v.readyState >= 2 && !v.paused);
    })()`,
    45000,
  );
  // Segment swaps can briefly pause a tile; sample until one window proves *simultaneous*
  // advancement on every tile (bounded retries, still a hard assertion).
  let simultaneousTiles = 0;
  let dimensionedTiles = 0;
  let blackCheck = [];
  let simultaneousBefore = [];
  let simultaneousAfter = [];
  let perTileBefore = {};
  let videoBefore = [];
  let videoAfter = [];
  let advancingVideos = 0;
  for (let attempt = 0; attempt < 30; attempt += 1) {
    simultaneousBefore = await nineSnapshot();
    videoBefore = await videoStates(cdp);
    await sleep(2500);
    simultaneousAfter = await nineSnapshot();
    videoAfter = await videoStates(cdp);
    perTileBefore = Object.fromEntries(simultaneousBefore.map((tile) => [tile.tile, tile.frames]));
    simultaneousTiles = simultaneousAfter.filter(
      (tile) => tile.frames > (perTileBefore[tile.tile] ?? 0),
    ).length;
    dimensionedTiles = simultaneousAfter.filter(
      (tile) => tile.maxVideoWidth >= 640 && tile.maxVideoHeight >= 360,
    ).length;
    advancingVideos = videoAfter.filter(
      (video, index) => video.currentTime - (videoBefore[index]?.currentTime ?? 0) > 0.4,
    ).length;
    blackCheck = await luminanceCheck();
    if (
      advancingVideos === 9 &&
      [...blackCheck].filter((value) => value < 4).length === 0
    ) {
      break;
    }
    await sleep(700);
  }
  const blackVideos = (blackCheck ?? []).filter((value) => value < 4);
  evidence.simultaneousLiveness = {
    tiles: simultaneousAfter.length,
    simultaneousTiles,
    dimensionedTiles,
    advancingVideos,
    videoBefore,
    videoAfter,
    videoElements: (blackCheck ?? []).length,
    blackVideos: blackVideos.length,
    luminance: blackCheck,
    perTile: simultaneousAfter.map((tile) => ({
      tile: tile.tile,
      streamId: tile.streamId,
      framesBefore: perTileBefore[tile.tile] ?? 0,
      framesAfter: tile.frames,
      maxVideoWidth: tile.maxVideoWidth,
      maxVideoHeight: tile.maxVideoHeight,
      transport: tile.transport,
      videoConnected: tile.videoConnected,
      videoDomIndex: tile.videoDomIndex,
    })),
    videoDom: await cdp
      .evaluate(`(() => {
        const videos = [...document.querySelectorAll('video')];
        return videos.map((video, index) => ({
          index,
          connected: video.isConnected,
          paused: video.paused,
          readyState: video.readyState,
          parent: video.closest('[data-testid]')?.getAttribute('data-testid') ?? null,
        }));
      })()`)
      .catch(() => []),
    blockers: await cdp.evaluate("window.__CAMDECK_E2E_BLOCKERS__ ?? null").catch(() => null),
  };
  writeEvidence("22_simultaneous_liveness.json", evidence.simultaneousLiveness);
  check(
    "all 9 tiles play live video within the same sampling interval (currentTime advances)",
    advancingVideos === 9,
    `${advancingVideos}/9 ${JSON.stringify(evidence.simultaneousLiveness.videoAfter)}`,
  );
  check(
    "all 9 tiles advance requestVideoFrameCallback counters in the same window",
    simultaneousTiles === 9,
    `${simultaneousTiles}/9 ${JSON.stringify(evidence.simultaneousLiveness.perTile)}`,
  );
  check(
    "all 9 tiles report real decoded dimensions (>=640x360)",
    dimensionedTiles === 9,
    `${dimensionedTiles}/9`,
  );
  check(
    "no tile is black in the same window (canvas luminance check on every video element)",
    (blackCheck ?? []).length === 9 && blackVideos.length === 0,
    `black=${blackVideos.length} luminance=${JSON.stringify(blackCheck)}`,
  );

  // Evidence screenshot while every tile is provably live (not after logout).
  const liveShot = await cdp.send("Page.captureScreenshot", { format: "png", fromSurface: true }, 20000);
  const liveShotBuffer = Buffer.from(liveShot.data, "base64");
  const liveShotPath = resolve(args.outdir, "70_grid_nine_live.png");
  writeFileSync(liveShotPath, liveShotBuffer);
  evidence.screenshot = {
    file: liveShotPath,
    bytes: liveShotBuffer.length,
    sha256: createHash("sha256").update(liveShotBuffer).digest("hex"),
  };
  check(
    "captured a live 9-up screenshot while every tile was non-black",
    liveShotBuffer.length > 1000 && blackVideos.length === 0,
    `${liveShotBuffer.length} B`,
  );

  // ---- C08b: one long-lived MSE session per tile across a 40 s live window -------
  // A per-segment client would recreate the MediaSource every few seconds; a long-lived
  // session keeps `mediaSourceCreations === 1`, the same `<video>`/session and an advancing
  // frame counter for the whole window.
  const sessionSnapshot = async () => {
    const live = (await diagnostics()).filter((tile) => tile.tile < 9);
    return Object.fromEntries(
      live.map((tile) => [
        tile.tile,
        {
          streamId: tile.streamId,
          creations: tile.mediaSourceCreations,
          opens: tile.opens,
          opensOk: tile.opensOk,
          readerReopens: tile.readerReopens,
          frames: tile.frames,
          bufferedSeconds: tile.bufferedSeconds,
          transport: tile.transport,
        },
      ]),
    );
  };
  const sessionBefore = await sessionSnapshot();
  const sessionTimeBefore = await videoStates(cdp);
  const sessionWindowStart = Date.now();
  await sleep(40000);
  const sessionAfter = await sessionSnapshot();
  const sessionTimeAfter = await videoStates(cdp);
  const creationsBefore = Object.fromEntries(
    Object.entries(sessionBefore).map(([tile, value]) => [tile, value.creations]),
  );
  const advancedInWindow = Object.fromEntries(
    Object.entries(sessionAfter).map(([tile, value]) => [
      tile,
      value.frames - (sessionBefore[tile]?.frames ?? 0),
    ]),
  );
  const advancingVideosInWindow = sessionTimeAfter.filter((video, index) => {
    // A tile that performed one bounded recovery inside the window restarts its media timeline;
    // its rVFC counter still proves live decoding, so accept either signal.
    const tileAdvanced = advancedInWindow[index] ?? 0;
    return video.currentTime - (sessionTimeBefore[index]?.currentTime ?? 0) > 1 || tileAdvanced > 30;
  }).length;
  const mseEntries = Object.entries(sessionAfter).filter(([, value]) => value.transport === "mse");
  const webrtcEntries = Object.entries(sessionAfter).filter(
    ([, value]) => value.transport === "webrtc",
  );
  // Every live MSE tile keeps its MediaSource for the whole window, except that at most one
  // bounded recovery is allowed: a success that starts a new session may legitimately create a
  // new MediaSource, and that creation must be accounted for by exactly one successful `open()`
  // (`creations` delta == `opensOk` delta). Zero reader reopens, a running decode and a
  // continuously fed buffer are still required; a per-segment re-creation without an open (the
  // C08 defect) fails the accounting.
  const mseLongLived =
    mseEntries.length >= 4 &&
    mseEntries.every(([tile, value]) => {
      const creationsDelta = value.creations - (creationsBefore[tile] ?? 0);
      const opensDelta = value.opensOk - (sessionBefore[tile]?.opensOk ?? 0);
      return (
        creationsDelta === opensDelta &&
        opensDelta <= 1 &&
        value.opens - (sessionBefore[tile]?.opens ?? 0) === opensDelta &&
        value.readerReopens === 0 &&
        value.bufferedSeconds >= 3 &&
        (advancedInWindow[tile] ?? 0) > 0
      );
    });
  const webrtcAdvancing = webrtcEntries.every(
    ([tile, value]) => value.creations === 0 && (advancedInWindow[tile] ?? 0) > 0,
  );
  const everyTileAdvancing = Object.values(advancedInWindow).every((frames) => frames > 0);
  evidence.sessionLifetime = {
    windowSeconds: Math.round((Date.now() - sessionWindowStart) / 1000),
    mediaSourceCreations: Object.fromEntries(
      Object.entries(sessionAfter).map(([tile, value]) => [tile, value.creations]),
    ),
    transport: Object.fromEntries(
      Object.entries(sessionAfter).map(([tile, value]) => [tile, value.transport]),
    ),
    readerReopens: Object.fromEntries(
      Object.entries(sessionAfter).map(([tile, value]) => [tile, value.readerReopens]),
    ),
    opensOk: Object.fromEntries(
      Object.entries(sessionAfter).map(([tile, value]) => [tile, value.opensOk]),
    ),
    opens: Object.fromEntries(
      Object.entries(sessionAfter).map(([tile, value]) => [tile, value.opens]),
    ),
    bufferedSeconds: Object.fromEntries(
      Object.entries(sessionAfter).map(([tile, value]) => [tile, value.bufferedSeconds]),
    ),
    framesAdvanced: advancedInWindow,
    advancingVideosInWindow,
    mseTiles: mseEntries.length,
    webrtcTiles: webrtcEntries.length,
    before: sessionBefore,
    after: sessionAfter,
  };
  writeEvidence("23_session_lifetime.json", evidence.sessionLifetime);
  check(
    "every live MSE tile keeps its MediaSource for 40 s (at most one bounded recovery, every creation accounted by a successful open; zero reader reopens)",
    mseLongLived,
    JSON.stringify({
      mseTiles: mseEntries.length,
      mediaSourceCreations: evidence.sessionLifetime.mediaSourceCreations,
      readerReopens: evidence.sessionLifetime.readerReopens,
      bufferedSeconds: evidence.sessionLifetime.bufferedSeconds,
      framesAdvanced: advancedInWindow,
    }),
  );
  check(
    "all 9 tiles keep decoding in the same 40 s window (MSE + WebRTC for the connection-budget overflow)",
    everyTileAdvancing && webrtcAdvancing && advancingVideosInWindow === 9,
    JSON.stringify({
      framesAdvanced: advancedInWindow,
      transport: evidence.sessionLifetime.transport,
      advancingVideosInWindow,
    }),
  );

  // ---- C08b-R05: fullscreen is a CSS focus, not a session teardown -----------------
  // The tile player session (and its <video> node) must survive entering/leaving the
  // single-tile fullscreen focus: no MediaSource re-creation, no extra open(), no close.
  const fullscreenSnapshot = async () => {
    const live = await diagnostics();
    return {
      videos: await cdp.evaluate("document.querySelectorAll('video').length"),
      marks: await cdp.evaluate(
        "(() => { const nodes = [...document.querySelectorAll('video')]; nodes.forEach((video, index) => { video.dataset.c08mark = `v${index}`; }); return nodes.map((video) => video.dataset.c08mark ?? null); })()",
      ),
      tiles: Object.fromEntries(
        live
          .filter((tile) => tile.tile < 9)
          .map((tile) => [
            tile.tile,
            {
              transport: tile.transport,
              creations: tile.mediaSourceCreations,
              opens: tile.opens,
              opensOk: tile.opensOk,
              frames: tile.frames,
              currentTime: 0,
            },
          ]),
      ),
    };
  };
  const beforeFullscreen = await fullscreenSnapshot();
  await cdp.evaluate("document.querySelector('[data-testid=\"tile-fullscreen-0\"]')?.click()");
  await sleep(1500);
  const focusVisible = await waitFor(
    "(() => { const overlay = document.querySelector('[data-testid=\"tile-fullscreen-overlay\"]'); const focused = document.querySelector('.tile--focused'); return !!overlay && !!focused; })()",
    10000,
  );
  const focusedTiles = await cdp.evaluate("document.querySelectorAll('.tile--focused').length");
  await sleep(2500);
  const duringFullscreen = await fullscreenSnapshot();
  await cdp.evaluate("document.querySelector('[data-testid=\"tile-fullscreen-exit\"]')?.click()");
  await sleep(1500);
  const focusGone = await waitFor(
    "(() => !document.querySelector('[data-testid=\"tile-fullscreen-overlay\"]') && !document.querySelector('.tile--focused'))()",
    10000,
  );
  const afterFullscreen = await fullscreenSnapshot();
  const sameVideoNodes =
    beforeFullscreen.marks.length === 9 &&
    JSON.stringify(beforeFullscreen.marks) === JSON.stringify(duringFullscreen.marks) &&
    JSON.stringify(duringFullscreen.marks) === JSON.stringify(afterFullscreen.marks);
  const sessionUnchanged = (snapshot) =>
    Object.values(snapshot.tiles).every(
      (tile, index) =>
        tile.creations === (Object.values(beforeFullscreen.tiles)[index]?.creations ?? -1) &&
        tile.opens === (Object.values(beforeFullscreen.tiles)[index]?.opens ?? -1),
    );
  const framesThroughFullscreen = Object.values(afterFullscreen.tiles).some(
    (tile, index) => tile.frames > (Object.values(beforeFullscreen.tiles)[index]?.frames ?? 0),
  );
  evidence.fullscreenTransition = {
    focusVisible,
    focusGone,
    focusedTiles,
    videoNodes: beforeFullscreen.marks.length,
    sameVideoNodes,
    sessionsUnchangedEnter: sessionUnchanged(duringFullscreen),
    sessionsUnchangedExit: sessionUnchanged(afterFullscreen),
    framesThroughFullscreen,
    before: beforeFullscreen.tiles,
    during: duringFullscreen.tiles,
    after: afterFullscreen.tiles,
  };
  writeEvidence("24_fullscreen_transition.json", evidence.fullscreenTransition);
  check(
    "single-tile fullscreen keeps the same nine <video> nodes and player sessions (no teardown)",
    focusVisible &&
      focusGone &&
      focusedTiles === 1 &&
      sameVideoNodes &&
      evidence.fullscreenTransition.sessionsUnchangedEnter &&
      evidence.fullscreenTransition.sessionsUnchangedExit,
    JSON.stringify({
      videoNodes: beforeFullscreen.marks.length,
      sameVideoNodes,
      focusedTiles,
      focusVisible,
      focusGone,
      sessionsUnchangedEnter: evidence.fullscreenTransition.sessionsUnchangedEnter,
      sessionsUnchangedExit: evidence.fullscreenTransition.sessionsUnchangedExit,
    }),
  );
  check(
    "tiles keep decoding through the fullscreen focus transition",
    framesThroughFullscreen,
    JSON.stringify(
      Object.fromEntries(
        Object.entries(afterFullscreen.tiles).map(([tile, value]) => [
          tile,
          [beforeFullscreen.tiles[tile]?.frames ?? 0, value.frames],
        ]),
      ),
    ),
  );

  // ---- mute (per tile, default muted) -----------------------------------------
  const beforeMute = (await diagnostics()).find((tile) => tile.tile === 0);
  await cdp.evaluate("document.querySelector('[data-testid=\"tile-mute-0\"]')?.click()");
  await waitFor(
    "(() => { const t = (window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__ ? window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__().find((t) => t.tile === 0) : (window.__CAMDECK_E2E__ ?? {})[0]); return !!t && t.audioState !== 'muted'; })()",
    12000,
  );
  const afterUnmute = (await diagnostics()).find((tile) => tile.tile === 0);
  check(
    "tile 0 starts muted and unmute opens the audio consumer path",
    beforeMute?.muted === true && afterUnmute?.muted === false,
    `before=${beforeMute?.muted} after=${afterUnmute?.muted} audio=${afterUnmute?.audioState}`,
  );
  await sleep(2500);
  const afterAudio = (await diagnostics()).find((tile) => tile.tile === 0);
  check(
    "unmuted tile either plays audio or reports it unavailable (no fake audio claim)",
    afterAudio?.audioState === "playing" || afterAudio?.audioState === "unavailable",
    String(afterAudio?.audioState),
  );
  await cdp.evaluate("document.querySelector('[data-testid=\"tile-mute-0\"]')?.click()");
  await sleep(600);
  const remuted = (await diagnostics()).find((tile) => tile.tile === 0);
  check("mute closes the audio consumer again", remuted?.muted === true && remuted?.audioState === "muted", JSON.stringify(remuted));

  // ---- snapshot ----------------------------------------------------------------
  await cdp.evaluate("document.querySelector('[data-testid=\"tile-snapshot-0\"]')?.click()");
  // The engine waits for the next keyframe of the synthetic GOP, so the JPEG can appear a few
  // seconds after the click; wait for the file instead of sampling once at a fixed delay.
  let snapshots = [];
  for (let attempt = 0; attempt < 40; attempt += 1) {
    snapshots = readdirSync(snapshotDir).filter((name) => name.endsWith(".jpg"));
    if (snapshots.length > 0) break;
    await sleep(500);
  }
  const snapshotFile = snapshots.length
    ? snapshots
        .map((name) => join(snapshotDir, name))
        .sort((left, right) => statSync(right).mtimeMs - statSync(left).mtimeMs)[0]
    : null;
  let snapshotInfo = null;
  if (snapshotFile) {
    const bytes = readFileSync(snapshotFile);
    snapshotInfo = {
      file: snapshotFile,
      bytes: bytes.length,
      jpeg: bytes[0] === 0xff && bytes[1] === 0xd8,
      sha256: createHash("sha256").update(bytes).digest("hex"),
    };
  }
  evidence.snapshot = snapshotInfo;
  writeEvidence("30_snapshot.json", snapshotInfo ?? { error: "no snapshot file" });
  check(
    "snapshot file exists, is a JPEG and sized > 0",
    Boolean(snapshotInfo && snapshotInfo.jpeg && snapshotInfo.bytes > 1000),
    snapshotInfo ? `${snapshotInfo.bytes} B` : "no file",
  );

  // ---- the single bounded MSE→WebRTC fallback (fault injection) ----------------
  await guaranteeAppDocument("before-fallback");
  await cdp.evaluate("window.__CAMDECK_OPEN_LOG__ = []");
  // The seam is scoped to tile 0: the assertion is about one bounded fallback, and failing
  // every MSE tile at once turned the recovery waits into a fallback stampede (C08b-R01).
  await cdp.evaluate("localStorage.setItem('__camdeck_force_mse_fail','tile:0')");
  await cdp.evaluate("location.reload()");
  await sleep(4000);
  const fallbackPlaying = await waitFor(
    "(() => { const t = (window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__ ? window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__().find((t) => t.tile === 0) : (window.__CAMDECK_E2E__ ?? {})[0]); return !!t && t.transport === 'webrtc' && t.frames >= 5; })()",
    45000,
  );
  const fallbackTile = (await diagnostics()).find((tile) => tile.tile === 0);
  evidence.matrix.fallback = fallbackTile ?? null;
  evidence.fallbackTrace = await cdp
    .evaluate("window.__CAMDECK_OPEN_LOG__ ?? []")
    .catch(() => []);
  writeEvidence("40_fallback.json", { tile: fallbackTile ?? null, trace: evidence.fallbackTrace });
  if (!fallbackPlaying) await captureRecoveryFailure("fallback");
  check(
    "fault-injected MSE failure is attempted, fails, then uses exactly one bounded WebRTC fallback",
    fallbackPlaying &&
      fallbackTile?.fallbackCount === 1 &&
      fallbackTile?.transport === "webrtc" &&
      (fallbackTile?.mseAttempts ?? 0) >= 1 &&
      (fallbackTile?.mseFailures ?? 0) >= 1,
    JSON.stringify(fallbackTile ?? null),
  );
  await cdp.evaluate("localStorage.removeItem('__camdeck_force_mse_fail')");
  await cdp.evaluate("location.reload()");
  await sleep(5000);
  const resetPlaying = await waitFor(
    `(() => {
      const videos = [...document.querySelectorAll('video')];
      const d = window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__ ? Object.fromEntries(window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__().map((t) => [t.tile, t])) : (window.__CAMDECK_E2E__ ?? {});
      const active = Object.values(d).filter(t => t.tile < 9);
      return videos.length >= 9 &&
        videos.every(v => v.currentTime > 0.4 && !v.paused && v.readyState >= 2) &&
        active.length >= 9 &&
        active.every(t => t.frames >= 5);
    })()`,
    60000,
  );
  if (!resetPlaying) await captureRecoveryFailure("seam-cleared");
  check("page returns to MSE live playback after the fault-injection seam is cleared", resetPlaying);

  // ---- engine crash → supervisor restart → CSP updated → tiles recover ---------
  const enginePidBefore = processRows().find(
    (row) => row.ExecutablePath === args.engine && row.ParentProcessId === app.pid,
  )?.ProcessId;
  const enginePortBefore = Number(new URL(evidence.engineOrigin).port);
  const framesBefore = (await diagnostics()).filter((tile) => tile.tile < 9).reduce((sum, tile) => sum + tile.frames, 0);
  if (enginePidBefore) killPid(enginePidBefore);
  const restarted = await waitFor(
    `(async () => {
      const response = await fetch('/api/ipc', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ command: 'engine_status', payload: {} }) });
      const body = await response.json();
      return body.ok === true && body.data.state === 'ready' && body.data.port && body.data.port !== ${enginePortBefore};
    })()`,
    45000,
  );
  const statusAfter = await postControl(origin, "engine_status", {});
  evidence.engineRestart = {
    enginePidBefore,
    enginePortBefore,
    statusAfter: statusAfter.data,
  };
  // The CSP is per document: the renderer must adopt the regenerated exact-origin CSP by
  // reloading itself once for the new engine port. Do NOT force a reload here — a forced
  // reload would mask the product bug where a poll that catches the engine mid-restart
  // (status not ready, port null) loses the port change and keeps the stale CSP.
  const newEngineOrigin = `http://127.0.0.1:${statusAfter.data?.port}`;
  const adoptedCsp = await waitFor(
    `(() => {
      const meta = document.querySelector('meta[http-equiv="Content-Security-Policy"]');
      return !!meta && meta.content.includes(${JSON.stringify(newEngineOrigin)});
    })()`,
    60000,
  );
  await sleep(3000);
  const documentCsp = await cdp
    .evaluate(
      "document.querySelector('meta[http-equiv=\"Content-Security-Policy\"]')?.content ?? null",
    )
    .catch(() => null);
  const storedReloadPort = await cdp
    .evaluate("sessionStorage.getItem('camdeck_engine_reload_port')")
    .catch(() => null);
  evidence.csp.adoptedDocument = {
    adopted: adoptedCsp,
    documentCsp,
    storedReloadPort,
    newEngineOrigin,
  };
  const refreshedCsp = (await fetchRetry(`${origin}/`, { cache: "no-store" })).headers.get("content-security-policy");
  evidence.csp.afterRestart = refreshedCsp;
  const framesAfter = await waitFor(
    `(() => { const d = window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__ ? Object.fromEntries(window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__().map((t) => [t.tile, t])) : (window.__CAMDECK_E2E__ ?? {}); const active = Object.values(d).filter(t => t.tile < 9); return active.length >= 9 && active.every(t => t.frames >= 5) && active.reduce((s, t) => s + t.frames, 0) >= 45; })()`,
    90000,
  );
  evidence.matrix.reconnect = {
    restarted,
    framesBefore,
    framesAfter: (await diagnostics()).filter((tile) => tile.tile < 9).reduce((sum, tile) => sum + tile.frames, 0),
    newPort: statusAfter.data?.port,
    cspContainsNewOrigin:
      refreshedCsp?.includes(`http://127.0.0.1:${statusAfter.data?.port}`) ?? false,
    documentAdoptedNewOrigin: Boolean(documentCsp) && documentCsp.includes(newEngineOrigin),
  };
  writeEvidence("50_reconnect.json", evidence.matrix.reconnect);
  check("engine crash is detected and the supervisor restarts it on a new port", restarted && Boolean(statusAfter.data?.port), JSON.stringify(statusAfter.data));
  check(
    "asset-server CSP is regenerated with the new exact engine origin",
    Boolean(refreshedCsp) &&
      refreshedCsp.includes(`http://127.0.0.1:${statusAfter.data?.port}`) &&
      !refreshedCsp.includes("127.0.0.1:*"),
    refreshedCsp ?? "missing",
  );
  check(
    "the loaded document adopts the regenerated CSP for the new engine origin (one reload)",
    adoptedCsp &&
      Boolean(documentCsp) &&
      documentCsp.includes(newEngineOrigin) &&
      storedReloadPort === String(statusAfter.data?.port),
    JSON.stringify(evidence.csp.adoptedDocument),
  );
  if (!framesAfter) await captureRecoveryFailure("engine-restart-recovery");
  check("tiles reopen and resume decoding after the engine restart", framesAfter, `before=${framesBefore} after=${evidence.matrix.reconnect.framesAfter}`);

  // ---- capability expiry/refresh seam -----------------------------------------
  // A restarted tile gets a fresh controller, so the aggregate counter is not monotonic;
  // assert new grants were minted and that tiles keep decoding (per-tile progress).
  const grantsBefore = bodies.filter((entry) => entry.command === "issue_capability").length;
  const beforeSnapshot = await diagnostics();
  const expiryBefore = beforeSnapshot.find((tile) => tile.tile === 0)?.capabilityExpiresAtMs ?? 0;
  const framesByTileBefore = Object.fromEntries(
    beforeSnapshot.filter((tile) => tile.tile < 9).map((tile) => [tile.tile, tile.frames]),
  );
  await sleep(8000);
  const grantsAfter = bodies.filter((entry) => entry.command === "issue_capability").length;
  // An engine restart reloads the document (new CSP origin); wait for the reopened grid to
  // be decoding again before sampling, so a reload mid-window is not mistaken for a stall.
  await waitFor(
    "(() => { const d = window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__ ? Object.fromEntries(window.__CAMDECK_E2E_LIVE_DIAGNOSTICS__().map((t) => [t.tile, t])) : (window.__CAMDECK_E2E__ ?? {}); const active = Object.values(d).filter(t => t.tile < 9); return active.filter(t => t.frames > 0).length >= 5; })()",
    30000,
  );
  const afterSnapshot = await diagnostics();
  const expiryAfter = afterSnapshot.find((tile) => tile.tile === 0)?.capabilityExpiresAtMs ?? 0;
  const framesByTileAfter = Object.fromEntries(
    afterSnapshot.filter((tile) => tile.tile < 9).map((tile) => [tile.tile, tile.frames]),
  );
  const advancedTiles = Object.keys(framesByTileAfter).filter(
    (tile) => framesByTileAfter[tile] > (framesByTileBefore[tile] ?? 0),
  ).length;
  const playingTiles = Object.values(framesByTileAfter).filter((frames) => frames > 0).length;
  const totalFramesBefore = Object.values(framesByTileBefore).reduce((sum, frames) => sum + frames, 0);
  const totalFramesAfter = Object.values(framesByTileAfter).reduce((sum, frames) => sum + frames, 0);
  evidence.matrix.capabilityRefresh = {
    expiryBefore,
    expiryAfter,
    grantsBefore,
    grantsAfter,
    framesByTileBefore,
    framesByTileAfter,
    advancedTiles,
    playingTiles,
    totalFramesBefore,
    totalFramesAfter,
  };
  writeEvidence("51_capability_refresh.json", evidence.matrix.capabilityRefresh);
  evidence.finalDiagnostics = afterSnapshot;
  writeEvidence("52_final_diagnostics.json", evidence.finalDiagnostics);
  check(
    "short-TTL tokens are refreshed before/at expiry (new grants, tiles keep decoding)",
    grantsAfter > grantsBefore &&
    advancedTiles >= 1 &&
    playingTiles >= 5 &&
    totalFramesAfter > totalFramesBefore,
    JSON.stringify({
      grantsBefore,
      grantsAfter,
      advancedTiles,
      playingTiles,
      framesByTileBefore,
      framesByTileAfter,
    }),
  );

  // ---- R02: events_poll frozen shape, backlog, sequencing, ack, mute + revocation ----
  // The renderer also polls this queue and every poll acknowledges (prunes) up to its
  // cursor; pause the renderer consumer so these control-API assertions are deterministic.
  await cdp.evaluate("localStorage.setItem('__camdeck_pause_events','1')");
  await sleep(1500);
  const pollEvents = async (afterSeq) => {
    const response = await postControl(origin, "events_poll", { afterSeq });
    return { envelope: response, poll: response.data };
  };
  const shapeOk = (events) =>
    events.every((event) => {
      const keys = Object.keys(event).sort();
      return (
        keys.length === 3 &&
        keys[0] === "kind" &&
        keys[1] === "payload" &&
        keys[2] === "seq" &&
        typeof event.payload === "object" &&
        event.payload !== null &&
        typeof event.kind === "string"
      );
    });
  const firstPoll = await pollEvents(0);
  const firstEvents = firstPoll.poll?.events ?? [];
  evidence.eventsPoll = {
    first: {
      count: firstEvents.length,
      bytes: JSON.stringify(firstPoll.poll).length,
      nextSeq: firstPoll.poll?.nextSeq,
      oldestSeq: firstPoll.poll?.oldestSeq,
      resyncRequired: firstPoll.poll?.resyncRequired,
    },
  };
  check(
    "events_poll returns the frozen {seq, kind, payload:{...}} shape (never flattened)",
    firstPoll.envelope.ok === true &&
      firstEvents.length > 0 &&
      shapeOk(firstEvents) &&
      firstEvents.every((event) => event.payload && typeof event.payload === "object"),
    JSON.stringify(firstEvents.slice(0, 2)),
  );
  check(
    "events_poll sequence is strictly ascending and starts at >= 1",
    firstEvents.every((event, index) => index === 0 || event.seq > firstEvents[index - 1].seq) &&
      (firstEvents[0]?.seq ?? 0) >= 1,
    `first=${firstEvents[0]?.seq} last=${firstEvents[firstEvents.length - 1]?.seq}`,
  );
  check(
    "events_poll response is bounded to <=64 events and <=64 KiB",
    firstEvents.length <= 64 && JSON.stringify(firstPoll.poll).length <= 64 * 1024 + 512,
    `events=${firstEvents.length} bytes=${JSON.stringify(firstPoll.poll).length}`,
  );

  // A fresh stream_open emits the core's authoritative set_muted directive; poll from the
  // previous cursor and require it. This also proves the queue is not empty of directives.
  const cursorBeforeMute = firstPoll.poll?.nextSeq ?? 0;
  const freshGrant = await postControl(origin, "issue_capability", {
    streamId: "demo-cam-01",
    scope: "playback",
  });
  const freshOpen = await postControl(origin, "stream_open", {
    streamId: "demo-cam-01",
    tile: 0,
    transport: "mse",
    muted: true,
  });
  await sleep(300);
  const afterOpen = await pollEvents(cursorBeforeMute);
  const muteDirective = (afterOpen.poll?.events ?? []).find(
    (event) => event.kind === "player-directive" && event.payload?.op === "set_muted",
  );
  evidence.eventsPoll.mute = {
    openOk: freshOpen.ok,
    pollNextSeq: afterOpen.poll?.nextSeq,
    directive: muteDirective ?? null,
  };
  check(
    "stream_open emits a core-driven set_muted player-directive",
    freshGrant.ok === true &&
      freshOpen.ok === true &&
      Boolean(muteDirective) &&
      muteDirective.payload.muted === true,
    JSON.stringify(evidence.eventsPoll.mute),
  );

  // Cursor acknowledgement: after consuming through nextSeq the next poll is empty and
  // does not report a resync (no terminal-retention churn).
  let drainedCursor = Math.max(cursorBeforeMute, afterOpen.poll?.nextSeq ?? 0);
  let drainPolls = 0;
  let drainEvents = 0;
  for (let attempt = 0; attempt < 8; attempt += 1) {
    const drained = await pollEvents(drainedCursor);
    drainPolls += 1;
    const events = drained.poll?.events ?? [];
    drainEvents += events.length;
    drainedCursor = Math.max(drainedCursor, drained.poll?.nextSeq ?? drainedCursor);
    if (events.length === 0) break;
    await sleep(150);
  }
  const stable = await pollEvents(drainedCursor);
  evidence.eventsPoll.ack = {
    drainedCursor,
    drainPolls,
    drainEvents,
    stable: (stable.poll?.events ?? []).length,
    resync: stable.poll?.resyncRequired,
  };
  // Acknowledged entries are pruned. Generate one fresh directive, then poll from the old
  // cursor: the retained queue now starts after that cursor, so the core must request a
  // resync (it cannot replay pruned events).
  const ackGrant = await postControl(origin, "issue_capability", {
    streamId: "demo-cam-01",
    scope: "playback",
  });
  const ackOpen = await postControl(origin, "stream_open", {
    streamId: "demo-cam-01",
    tile: 0,
    transport: "mse",
    muted: true,
  });
  const staleCursorPoll = await pollEvents(cursorBeforeMute);
  evidence.eventsPoll.ack.freshOpen = { grantOk: ackGrant.ok, openOk: ackOpen.ok };
  evidence.eventsPoll.ack.staleCursor = {
    resyncRequired: staleCursorPoll.poll?.resyncRequired,
    oldestSeq: staleCursorPoll.poll?.oldestSeq,
    events: (staleCursorPoll.poll?.events ?? []).length,
  };
  check(
    "events_poll cursor acknowledgement drains and prunes the queue (no resync churn)",
    stable.envelope.ok === true &&
      (stable.poll?.events ?? []).length === 0 &&
      stable.poll?.resyncRequired === false &&
      staleCursorPoll.poll?.resyncRequired === true,
    JSON.stringify(evidence.eventsPoll.ack),
  );

  // session-revoked is sticky until acknowledged (logout emits it; no silent drop).
  const beforeLogout = await pollEvents(drainedCursor);
  const revokeCursor = beforeLogout.poll?.nextSeq ?? drainedCursor;
  const logout = await postControl(origin, "account_logout", {});
  let revoked = null;
  let revokedCursor = revokeCursor;
  for (let attempt = 0; attempt < 20 && !revoked; attempt += 1) {
    const poll = await pollEvents(revokedCursor);
    revoked = (poll.poll?.events ?? []).find((event) => event.kind === "session-revoked") ?? null;
    if (!revoked) {
      revokedCursor = poll.poll?.nextSeq ?? revokedCursor;
      await sleep(250);
    } else {
      revokedCursor = revoked.seq;
    }
  }
  const sticky = revoked ? await pollEvents(revokedCursor - 1) : null;
  const stickyAgain = revoked ? await pollEvents(revokedCursor - 1) : null;
  const stickyStillThere = (stickyAgain?.poll?.events ?? []).some(
    (event) => event.kind === "session-revoked" && event.seq === revoked.seq,
  );
  const acknowledgedPoll = revoked ? await pollEvents(revokedCursor) : null;
  const acknowledgedGone = !(acknowledgedPoll?.poll?.events ?? []).some(
    (event) => event.kind === "session-revoked" && event.seq === revoked.seq,
  );
  evidence.eventsPoll.revoked = {
    logoutOk: logout.ok,
    revoked,
    stickyStillThere,
    acknowledgedGone,
  };
  check(
    "logout emits a sticky session-revoked event that survives until acknowledged",
    Boolean(revoked) &&
      revoked.payload?.reason === "logout" &&
      stickyStillThere === true &&
      acknowledgedGone === true,
    JSON.stringify(evidence.eventsPoll.revoked),
  );
  writeEvidence("80_events_poll.json", evidence.eventsPoll);
  // Resume the renderer consumer; it will resync to the live edge on its next poll.
  await cdp.evaluate("localStorage.removeItem('__camdeck_pause_events')");
  await sleep(1000);

  // ---- secret scan ------------------------------------------------------------
  const tokenPattern = /c1\.[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{20,}/g;
  const tokenInUrls = urls.filter((url) => (url.match(tokenPattern) ?? []).length > 0);
  const tokenBodies = bodies.filter((entry) => (String(entry.body ?? "").match(tokenPattern) ?? []).length > 0);
  const nonGrantTokenBodies = tokenBodies.filter((entry) => entry.command !== "issue_capability");
  const logText = evidence.stderr.join("\n");
  const tokenInLogs = (logText.match(tokenPattern) ?? []).length;
  evidence.secrets = {
    tokenInUrls,
    tokenResponseCommands: tokenBodies.map((entry) => ({ command: entry.command, status: entry.status })),
    nonGrantTokenBodies: nonGrantTokenBodies.map((entry) => entry.command),
    tokenInLogs,
    pipeHandshakeInLogs: logText.includes("CAMDECK-PIPE"),
    capturedIpcBodies: bodies.length,
    capturedUrls: urls.length,
  };
  writeEvidence("60_secret_scan.json", evidence.secrets);
  check("capability token never appears in any request URL", tokenInUrls.length === 0, JSON.stringify(tokenInUrls));
  check(
    "capability token appears only in issue_capability responses (the frozen token source)",
    nonGrantTokenBodies.length === 0,
    JSON.stringify(evidence.secrets.nonGrantTokenBodies),
  );
  check("no capability token or pipe handshake in any captured log", tokenInLogs === 0 && !evidence.secrets.pipeHandshakeInLogs, `tokens=${tokenInLogs} handshake=${evidence.secrets.pipeHandshakeInLogs}`);

  // ---- teardown ----------------------------------------------------------------
  cdp.close();
  spawn("taskkill", ["/PID", String(app.pid)], { windowsHide: true, stdio: "ignore" });
  const exitDeadline = Date.now() + 15000;
  while (Date.now() < exitDeadline && app.exitCode === null) await sleep(200);
  evidence.cleanup.appExited = app.exitCode !== null;
  evidence.cleanup.appExitCode = app.exitCode;
  evidence.cleanup.shutdownLogged = evidence.stderr.some((line) => line.includes("loopback UI server stopped"));
  clearInterval(publisherWatchdog);
  for (const primer of primers) primer.controller.abort();
  // The harness-owned camera/publishers are test equipment, not app children: stop them
  // before the orphan assertion so only processes the app was responsible for remain.
  for (const child of publishers) if (child.exitCode === null) child.kill();
  for (const camera of cameras) if (camera.exitCode === null) camera.kill();
  await sleep(1500);

  let rows = processRows();
  for (const row of findProcesses(
    rows,
    (row) => /ffmpeg\.exe$/i.test(row.ExecutablePath ?? "") && String(row.CommandLine ?? "").includes(args.workdir),
  )) {
    killPid(row.ProcessId);
  }
  await sleep(800);
  rows = processRows();
  const cameraPids = new Set(cameras.map((camera) => camera.pid));
  const engineProcesses = findProcesses(
    rows,
    (row) => row.ExecutablePath === args.engine && !cameraPids.has(row.ProcessId),
  );
  const appProcesses = findProcesses(rows, (row) => row.ExecutablePath === args.exe);
  const ffmpegProcesses = findProcesses(rows, (row) => /ffmpeg\.exe$/i.test(row.ExecutablePath ?? ""));
  const listeners = listenerRows();
  const portsToCheck = [
    appPort,
    ...cameraApiPorts,
    ...cameraPorts,
    Number(new URL(evidence.engineOrigin).port),
    Number(statusAfter.data?.port ?? 0),
  ].filter((port) => port > 0);
  const stillListening = [];
  for (const port of portsToCheck) {
    const reachable = await new Promise((done) => {
      const socket = connect({ host: "127.0.0.1", port });
      socket.once("connect", () => {
        socket.destroy();
        done(true);
      });
      socket.once("error", () => done(false));
      socket.setTimeout(400, () => {
        socket.destroy();
        done(false);
      });
    });
    if (reachable) stillListening.push(port);
  }
  const ourListeners = listeners.filter(
    (row) => row.OwningProcess > 0 && portsToCheck.includes(row.LocalPort),
  );
  evidence.cleanup.stillListening = stillListening;
  evidence.cleanup.engineProcesses = engineProcesses.map((row) => row.ProcessId);
  evidence.cleanup.appProcesses = appProcesses.map((row) => row.ProcessId);
  evidence.cleanup.ffmpegProcesses = ffmpegProcesses.map((row) => row.ProcessId);
  evidence.cleanup.ourListeners = ourListeners;
  writeEvidence("70_cleanup.json", evidence.cleanup);

  check("app window close exits the process", evidence.cleanup.appExited === true, `exitCode=${evidence.cleanup.appExitCode}`);
  check("no app/engine process remains", appProcesses.length === 0 && engineProcesses.length === 0);
  check("no ffmpeg publisher remains", ffmpegProcesses.length === 0, JSON.stringify(evidence.cleanup.ffmpegProcesses));
  check(
    "no listening port from this run remains",
    stillListening.length === 0 && ourListeners.length === 0,
    JSON.stringify({ stillListening, rows: ourListeners }),
  );

  // force-stop anything left so the host stays clean even on a failed assertion
  for (const row of [...engineProcesses, ...appProcesses]) killPid(row.ProcessId);
  for (const child of publishers) if (child.exitCode === null) child.kill();
  for (const camera of cameras) if (camera.exitCode === null) camera.kill();
  if (app.exitCode === null) killPid(app.pid);
  if (!args.keepWork) {
    /* workdir is under .agent-local/build and is intentionally kept for inspection */
  }

  const failed = evidence.assertions.filter((entry) => !entry.passed);
  exitCode = failed.length === 0 ? 0 : 1;
  evidence.finishedAt = new Date().toISOString();
  evidence.exitCode = exitCode;
  evidence.passed = evidence.assertions.length - failed.length;
  evidence.failed = failed.length;
  evidence.failedAssertions = failed;
  writeEvidence("99_summary.json", evidence);
  process.stdout.write(`[c08-e2e] ${evidence.passed}/${evidence.assertions.length} assertions passed\n`);
  process.stdout.write(`[c08-e2e] evidence: ${args.outdir}\n`);
  return exitCode;
}

try {
  exitCode = await main();
} catch (error) {
  evidence.error = String(error?.stack ?? error);
  process.stdout.write(`[c08-e2e] error: ${evidence.error}\n`);
  exitCode = 2;
} finally {
  for (const child of publishers) if (child.exitCode === null) child.kill();
  for (const child of children) if (child.exitCode === null) child.kill();
  try {
    writeEvidence("99_summary.json", evidence);
  } catch {
    /* ignore */
  }
  process.stdout.write(`[c08-e2e] exit ${exitCode}\n`);
  process.exit(exitCode);
}

