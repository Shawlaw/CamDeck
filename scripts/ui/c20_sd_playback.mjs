/**
 * C20 — SD playback usability harness (real renderer, production bundle, synthetic media).
 *
 * What this drives
 * ----------------
 * The **production web bundle** (`apps/web/dist`) is served over loopback in front of the
 * repo's synthetic `POST /api/ipc` backend and rendered by **headless Edge over CDP**. The
 * tiles really play: a tiny loopback "engine" serves synthetic H.264 fMP4 (ffmpeg
 * `testsrc2`, no camera, no room, no real frame). Two streams are generated at **different
 * resolutions** (live 320x180, SD playback 480x270); accepting an `sd_seek` switches the
 * engine's mode for that one stream, and accepting `sd_live` switches it back — exactly the
 * in-place content switch that produced the owner's "picture got enlarged" defect.
 *
 * What it proves
 * --------------
 * * In single-tile focus the SD drawer is above the focused tile and its overlay
 *   (`elementFromPoint` at the drawer centre hits the drawer), it is docked to the right
 *   without covering the exit-fullscreen control, and it fits 960x640; its controls are
 *   reachable by Tab.
 * * After an accepted seek the engine sees a **second** `/api/stream.mp4` consumer for that
 *   stream **before** the first closes, and exactly one remains afterwards
 *   (make-before-break: the engine closes the camera when the last consumer leaves).
 * * The tile's natural `videoWidth`/`videoHeight` become the playback stream's, frames keep
 *   advancing, the tile never shows a connecting/error phase, and the old picture stays on
 *   screen until the replacement arrives.
 * * Returning to live does the same in reverse.
 * * The renderer's per-origin MSE session count returns to its baseline, the temporary
 *   replacement exception is bounded to +1, and an unrelated extra session is still refused
 *   (the budget unit test in `apps/web/tests/mse-session.spec.ts` proves the refusal).
 *
 * Usage:
 *   node scripts/ui/c20_sd_playback.mjs --web-dist apps/web/dist \
 *        --engine-port <free high port> --outdir <evidence>/harness [--keep]
 *
 * Exit codes: 0 = every assertion passed, 1 = an assertion failed, 2 = setup/environment.
 */
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  createReadStream,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, extname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { createMockBackend, serveMockRequest } from "../../apps/web/mock/ipc-server.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, "..", "..");
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

const args = {
  "web-dist": join(REPO_ROOT, "apps", "web", "dist"),
  outdir: resolve(REPO_ROOT, "..", "..", ".agent-local", "evidence", "SD-usability", "harness"),
  label: "after",
  edge: "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  ffmpeg: existsSync("C:\\ProgramData\\chocolatey\\bin\\ffmpeg.exe")
    ? "C:\\ProgramData\\chocolatey\\bin\\ffmpeg.exe"
    : "ffmpeg",
  "engine-port": 39320,
  "media-dir": resolve(tmpdir(), "camdeck-c20-media"),
  /** Artificial first-byte delay for a playback-mode response, so the staging window is observable. */
  "playback-delay-ms": 600,
  keep: false,
};
for (let index = 2; index < process.argv.length; index += 1) {
  const flag = process.argv[index];
  if (!flag.startsWith("--")) throw new Error(`unexpected argument ${flag}`);
  const name = flag.slice(2);
  if (name in args && typeof args[name] === "boolean") args[name] = true;
  else if (name === "engine-port" || name === "playback-delay-ms") args[name] = Number(process.argv[++index]);
  else if (name in args) args[name] = process.argv[++index];
  else throw new Error(`unknown argument ${flag}`);
}

const log = (message) => process.stdout.write(`[c20-sd] ${message}\n`);

// ------------------------------------------------------------------ assertions

const results = [];
function check(name, passed, detail) {
  results.push({ name, passed: Boolean(passed), detail: detail ?? null });
  log(`${passed ? "PASS" : "FAIL"} ${name}${detail !== undefined ? ` — ${JSON.stringify(detail)}` : ""}`);
  return Boolean(passed);
}

const DEFAULT_WINDOW = { width: 1360, height: 860 };
const MIN_WINDOW = { width: 960, height: 640 };

// ------------------------------------------------------------------ static server + CSP

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".ico": "image/x-icon",
  ".json": "application/json",
};

/** Mirrors the Rust `build_csp`: the frozen exact-origin list plus this run's engine origin. */
function buildCsp(appOrigin, engineOrigin) {
  return (
    "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
    "img-src 'self'; " +
    `media-src 'self' blob: ${appOrigin} ${engineOrigin}; ` +
    `connect-src 'self' ${appOrigin} ${engineOrigin}; ` +
    "font-src 'self'; worker-src 'self'; object-src 'none'; " +
    "base-uri 'none'; frame-src 'none'; form-action 'none'"
  );
}

function withMetaCsp(html, csp) {
  const tag = `<meta http-equiv="Content-Security-Policy" content="${csp}">`;
  const index = html.indexOf("<head>");
  return index >= 0 ? `${html.slice(0, index + 6)}${tag}${html.slice(index + 6)}` : `${tag}${html}`;
}

function startStaticServer({ webDist, backend, engineOrigin }) {
  const server = createServer((req, res) => {
    req.on("error", () => {});
    res.on("error", () => {});
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    serveMockRequest(backend, req, res)
      .then((handled) => {
        if (handled) return;
        if (req.method !== "GET" && req.method !== "HEAD") {
          res.writeHead(405, { "Content-Type": "text/plain" }).end("method not allowed");
          return;
        }
        const appOrigin = `http://127.0.0.1:${server.address().port}`;
        const csp = buildCsp(appOrigin, engineOrigin);
        let path = decodeURIComponent(url.pathname);
        if (path === "/") path = "/index.html";
        if (path === "/favicon.ico") {
          res.writeHead(404, { "Content-Type": "text/plain" }).end("not found");
          return;
        }
        const allowed =
          path === "/index.html" ||
          path === "/favicon.svg" ||
          (path.startsWith("/assets/") && !path.includes(".."));
        if (!allowed) {
          res.writeHead(404, { "Content-Type": "text/plain" }).end("not found");
          return;
        }
        const file = join(webDist, path.slice(1));
        if (!existsSync(file) || !statSync(file).isFile()) {
          res.writeHead(404, { "Content-Type": "text/plain" }).end("not found");
          return;
        }
        const headers = {
          "Content-Type": MIME[extname(file)] ?? "application/octet-stream",
          "Content-Security-Policy": csp,
          "X-Content-Type-Options": "nosniff",
          "Referrer-Policy": "no-referrer",
          "Cross-Origin-Opener-Policy": "same-origin",
          "Cross-Origin-Resource-Policy": "same-origin",
          "Cache-Control": "no-store",
        };
        if (path === "/index.html") {
          const html = withMetaCsp(readFileSync(file, "utf8"), csp);
          const body = Buffer.from(html, "utf8");
          res.writeHead(200, { ...headers, "Content-Length": body.length });
          if (req.method === "HEAD") res.end();
          else res.end(body);
          return;
        }
        res.writeHead(200, { ...headers, "Content-Length": statSync(file).size });
        if (req.method === "HEAD") res.end();
        else createReadStream(file).pipe(res);
      })
      .catch((error) => {
        res.writeHead(500, { "Content-Type": "text/plain" }).end(String(error));
      });
  });
  return new Promise((resolveServer, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () =>
      resolveServer({ server, port: server.address().port, origin: `http://127.0.0.1:${server.address().port}` }),
    );
  });
}

// ------------------------------------------------------------------ synthetic media + engine

/** Encodes one synthetic fMP4 at the requested size (ffmpeg `testsrc2`, never a camera). */
function generateSyntheticMedia(mediaDir, name, size) {
  mkdirSync(mediaDir, { recursive: true });
  const path = join(mediaDir, name);
  if (existsSync(path) && statSync(path).size > 1024) return path;
  rmSync(path, { force: true });
  const result = spawnSync(
    args.ffmpeg,
    [
      "-hide_banner",
      "-loglevel",
      "error",
      "-y",
      "-f",
      "lavfi",
      "-i",
      `testsrc2=size=${size}:rate=10`,
      "-t",
      "300",
      "-c:v",
      "libx264",
      "-preset",
      "ultrafast",
      "-profile:v",
      "baseline",
      "-level",
      "3.0",
      "-crf",
      "40",
      "-pix_fmt",
      "yuv420p",
      "-movflags",
      "frag_keyframe+empty_moov+default_base_moof",
      "-f",
      "mp4",
      path,
    ],
    { windowsHide: true, encoding: "utf8" },
  );
  if (result.status !== 0) throw new Error(`ffmpeg synthetic fMP4 encode failed: ${result.stderr}`);
  return path;
}

/**
 * The loopback media origin the core announces.
 *
 * `/api/stream.mp4?src=<streamId>` serves the media for that stream's **current mode**
 * (`live` 320x180 or `playback` 480x270). Every consumer is logged with its mode and the
 * active count, which is the engine-side proof of make-before-break.
 */
function startSyntheticEngine({ media, port, originRef }) {
  const modes = new Map();
  const consumers = [];
  const active = new Map();
  let nextId = 1;
  const cors = () => ({
    "Access-Control-Allow-Origin": originRef.value ?? "null",
    "Access-Control-Allow-Methods": "GET, OPTIONS",
    "Access-Control-Allow-Headers": "X-CamDeck-Capability, Content-Type",
    "Access-Control-Allow-Credentials": "false",
    "Access-Control-Max-Age": "600",
    "Vary": "Origin",
  });
  const server = createServer((req, res) => {
    req.on("error", () => {});
    res.on("error", () => {});
    if (req.method === "OPTIONS") {
      res.writeHead(204, cors());
      res.end();
      return;
    }
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    if (url.pathname === "/api/webrtc") {
      res.writeHead(200, {
        ...cors(),
        "Content-Type": "text/plain; charset=utf-8",
        "Cache-Control": "no-store",
      });
      res.end("synthetic-c20-engine: this harness serves MSE only (no WebRTC answer)\n");
      return;
    }
    if (url.pathname !== "/api/stream.mp4") {
      res.writeHead(404, { ...cors(), "Content-Type": "text/plain" }).end("not found");
      return;
    }
    const streamId = url.searchParams.get("src") ?? "";
    const mode = modes.get(streamId) ?? "live";
    const id = nextId++;
    const nowActive = (active.get(streamId) ?? 0) + 1;
    active.set(streamId, nowActive);
    consumers.push({ id, streamId, mode, event: "open", active: nowActive, at: Date.now() });
    res.writeHead(200, {
      ...cors(),
      "Content-Type": 'video/mp4; codecs="avc1.42E01E"',
      "Cache-Control": "no-store",
      "X-CamDeck-Synthetic-Media": "c20-sd-harness",
      "X-CamDeck-Synthetic-Mode": mode,
    });
    const write = () => {
      if (res.destroyed) return;
      consumers.push({ id, streamId, mode, event: "first_bytes", active: nowActive, at: Date.now() });
      res.write(media[mode]);
    };
    if (mode === "playback" && args["playback-delay-ms"] > 0) {
      setTimeout(write, args["playback-delay-ms"]);
    } else {
      write();
    }
    req.on("close", () => {
      const remaining = Math.max(0, (active.get(streamId) ?? 1) - 1);
      active.set(streamId, remaining);
      consumers.push({ id, streamId, mode, event: "close", active: remaining, at: Date.now() });
      try {
        res.destroy();
      } catch {
        /* already gone */
      }
    });
  });
  return new Promise((resolveServer, reject) => {
    server.once("error", reject);
    server.listen(port, "127.0.0.1", () =>
      resolveServer({
        server,
        port,
        consumers,
        modes,
        setMode(streamId, mode) {
          modes.set(streamId, mode);
        },
        modeOf(streamId) {
          return modes.get(streamId) ?? "live";
        },
        activeOf(streamId) {
          return active.get(streamId) ?? 0;
        },
        eventsFor(streamId) {
          return consumers.filter((entry) => entry.streamId === streamId);
        },
      }),
    );
  });
}

// ------------------------------------------------------------------ CDP

class CdpSession {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 1;
    this.pending = new Map();
    this.handlers = new Map();
    ws.addEventListener("message", (event) => this.onMessage(event.data));
    ws.addEventListener("close", () => {
      for (const entry of this.pending.values()) entry.reject(new Error("CDP socket closed"));
      this.pending.clear();
    });
  }

  static async connect(url, timeoutMs = 15000) {
    const ws = new WebSocket(url);
    await new Promise((done, fail) => {
      const timer = setTimeout(() => fail(new Error(`CDP connect timeout: ${url}`)), timeoutMs);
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

  on(method, handler) {
    if (!this.handlers.has(method)) this.handlers.set(method, []);
    this.handlers.get(method).push(handler);
  }

  onMessage(raw) {
    let message;
    try {
      message = JSON.parse(typeof raw === "string" ? raw : String(raw));
    } catch {
      return;
    }
    if (message.id) {
      const entry = this.pending.get(message.id);
      if (!entry) return;
      this.pending.delete(message.id);
      clearTimeout(entry.timer);
      if (message.error) entry.reject(new Error(`${entry.method}: ${message.error.message}`));
      else entry.resolve(message.result);
      return;
    }
    for (const handler of this.handlers.get(message.method) ?? []) handler(message.params);
  }

  send(method, params = {}, timeoutMs = 30000) {
    const id = this.nextId++;
    return new Promise((done, fail) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        fail(new Error(`${method}: CDP timeout after ${timeoutMs} ms`));
      }, timeoutMs);
      this.pending.set(id, { resolve: done, reject: fail, timer, method });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async evaluate(expression, timeoutMs = 15000) {
    const result = await this.send(
      "Runtime.evaluate",
      { expression, awaitPromise: true, returnByValue: true, userGesture: true },
      timeoutMs + 3000,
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

async function waitJson(url, timeoutMs, predicate, label) {
  const deadline = Date.now() + timeoutMs;
  let last = null;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(url, { cache: "no-store" });
      const found = predicate(await response.json());
      if (found) return found;
      last = "no matching target";
    } catch (error) {
      last = String(error);
    }
    await sleep(200);
  }
  throw new Error(`${label} not ready after ${timeoutMs} ms (${last})`);
}

async function waitPage(cdp, expression, timeoutMs = 20000, label = expression) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      if (await cdp.evaluate(expression, 5000)) return true;
    } catch {
      /* navigating */
    }
    await sleep(100);
  }
  throw new Error(`page condition not met: ${label}`);
}

// ------------------------------------------------------------------ main

const evidence = {
  startedAt: new Date().toISOString(),
  label: args.label,
  mode: "headless-edge-cdp + synthetic dual-resolution H.264 engine + mock IPC backend",
  webDist: resolve(args["web-dist"]),
  engineOrigin: `http://127.0.0.1:${args["engine-port"]}`,
  screenshots: [],
  assertions: results,
  console: { errors: [] },
  network: { external: [], failures: [] },
  consumers: [],
};

let edge = null;
let staticServer = null;
let engineServer = null;
let backend = null;
let cdp = null;
let userDataDir = null;
const originRef = { value: null };
const ENGINE_PORT = args["engine-port"];
const ENGINE_ORIGIN = `http://127.0.0.1:${ENGINE_PORT}`;
const BASE = new Date(2023, 10, 14, 10, 0, 0).getTime();
const SEGMENTS = [
  { startMs: BASE, endMs: BASE + 300_000, durationMs: 300_000, kind: 1 },
  { startMs: BASE + 600_000, endMs: BASE + 900_000, durationMs: 300_000, kind: 1 },
];

function sha256(buffer) {
  return createHash("sha256").update(buffer).digest("hex");
}

function syntheticDevices(size) {
  return Array.from({ length: size }, (_, index) => {
    const number = String(index + 1).padStart(2, "0");
    return {
      id: `harness-cam-${number}`,
      controlId: `harness-control-${number}`,
      name: `Synthetic camera ${number}`,
      model: "harness.camera.h264",
      state: "online",
      capabilities: {
        ptz: false,
        dualLens: false,
        sdPlayback: true,
        audio: false,
        talk: false,
        h265: false,
        snapshot: false,
        recording: false,
      },
      lensCount: 1,
      shared: false,
    };
  });
}

async function shutdown() {
  if (cdp) {
    try {
      await cdp.send("Browser.close", {}, 3000);
    } catch {
      /* ignore */
    }
    cdp.close();
    cdp = null;
  }
  if (edge && !edge.killed) {
    try {
      spawn("taskkill", ["/PID", String(edge.pid), "/T", "/F"], { windowsHide: true }).on("error", () => {});
    } catch {
      /* ignore */
    }
    edge = null;
  }
  for (const entry of [staticServer, engineServer?.server]) {
    if (entry) await new Promise((done) => entry.close(done));
  }
  staticServer = null;
  engineServer = null;
  if (userDataDir && !args.keep) {
    try {
      rmSync(userDataDir, { recursive: true, force: true });
    } catch {
      /* ignore */
    }
  }
}

async function main() {
  const webDist = resolve(args["web-dist"]);
  if (!existsSync(join(webDist, "index.html"))) {
    log(`web dist missing: ${webDist} (run: npm run build --prefix apps/web)`);
    return 2;
  }
  if (!existsSync(args.edge)) {
    log(`Edge not found: ${args.edge}`);
    return 2;
  }
  mkdirSync(args.outdir, { recursive: true });

  // ---- synthetic media: two resolutions, never a camera frame -------------------------
  const livePath = generateSyntheticMedia(resolve(args["media-dir"]), "c20-live-320x180.mp4", "320x180");
  const playbackPath = generateSyntheticMedia(resolve(args["media-dir"]), "c20-playback-480x270.mp4", "480x270");
  const media = { live: readFileSync(livePath), playback: readFileSync(playbackPath) };
  evidence.media = {
    live: { path: livePath, size: "320x180", bytes: media.live.length, sha256: sha256(media.live) },
    playback: { path: playbackPath, size: "480x270", bytes: media.playback.length, sha256: sha256(media.playback) },
    kind: "ffmpeg testsrc2 baseline H.264 fragmented MP4 (synthetic; not a camera)",
  };
  check(
    "the served media are synthetic test patterns with different resolutions",
    media.live.length > 1024 && media.playback.length > 1024 && evidence.media.live.sha256 !== evidence.media.playback.sha256,
    { live: evidence.media.live.sha256, playback: evidence.media.playback.sha256 },
  );

  engineServer = await startSyntheticEngine({ media, port: ENGINE_PORT, originRef });
  log(`synthetic engine ${ENGINE_ORIGIN}`);

  // ---- mock IPC backend with synthetic devices and a synthetic timeline ---------------
  backend = createMockBackend({ scenario: "ready" });
  const mockHandle = backend.handle.bind(backend);
  backend.handle = async (command, payload = {}) => {
    if (command === "device_list") {
      const answer = await mockHandle(command, payload);
      if (!answer?.ok) return answer;
      return {
        ok: true,
        data: { ...answer.data, devices: syntheticDevices(8), fetchedAtMs: 1_765_000_000_000 },
      };
    }
    if (command === "engine_status") {
      return { ok: true, data: { state: "ready", reason: null, port: ENGINE_PORT } };
    }
    if (command === "stream_open") {
      await mockHandle(command, payload);
      return {
        ok: true,
        data: {
          streamId: payload.streamId,
          tile: payload.tile,
          transport: payload.transport ?? "mse",
          accepted: true,
          codec: {
            family: "h264",
            codecString: "avc1.42E01E",
            mseMime: 'video/mp4; codecs="avc1.42E01E"',
            probed: true,
          },
        },
      };
    }
    if (command === "sd_timeline") {
      const answer = await mockHandle(command, payload);
      if (!answer?.ok) return answer;
      return {
        ok: true,
        data: { streamId: payload.streamId, days: ["2023-11-14"], segments: SEGMENTS },
      };
    }
    if (command === "sd_seek") {
      // Delay the acknowledgement so the "seeking" state is observable, then switch this
      // one stream's content to the playback resolution before the replacement attaches.
      await sleep(500);
      const answer = await mockHandle(command, payload);
      if (answer?.ok) {
        engineServer.setMode(payload.streamId, "playback");
        return {
          ok: true,
          data: {
            ...answer.data,
            timestampMs: payload.timestampMs,
            fileStartMs: payload.timestampMs,
            offsetMs: 0,
            accepted: true,
          },
        };
      }
      return answer;
    }
    if (command === "sd_live") {
      await sleep(500);
      const answer = await mockHandle(command, payload);
      if (answer?.ok) engineServer.setMode(payload.streamId, "live");
      return answer;
    }
    return mockHandle(command, payload);
  };

  const started = await startStaticServer({ webDist, backend, engineOrigin: ENGINE_ORIGIN });
  staticServer = started.server;
  const origin = started.origin;
  originRef.value = origin;
  backend.setOrigin(origin);
  evidence.appOrigin = origin;
  log(`app served at ${origin}`);

  // ---- headless Edge over CDP ---------------------------------------------------------
  userDataDir = resolve(tmpdir(), `camdeck-c20-${process.pid}-${Date.now()}`);
  mkdirSync(userDataDir, { recursive: true });
  const debugPort = 9950 + Math.floor(Math.random() * 150);
  edge = spawn(
    args.edge,
    [
      "--headless=new",
      `--remote-debugging-port=${debugPort}`,
      "--remote-debugging-address=127.0.0.1",
      `--user-data-dir=${userDataDir}`,
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-extensions",
      "--disable-background-networking",
      "--disable-sync",
      "--disable-component-update",
      "--disable-default-apps",
      "--mute-audio",
      "--autoplay-policy=no-user-gesture-required",
      `--window-size=${DEFAULT_WINDOW.width},${DEFAULT_WINDOW.height}`,
      "--force-device-scale-factor=1",
      "about:blank",
    ],
    { stdio: "ignore", windowsHide: true },
  );
  const target = await waitJson(
    `http://127.0.0.1:${debugPort}/json/list`,
    30000,
    (list) => list.find((entry) => entry.type === "page" && entry.webSocketDebuggerUrl),
    "Edge page target",
  );
  cdp = await CdpSession.connect(target.webSocketDebuggerUrl);
  await cdp.send("Page.enable");
  await cdp.send("Runtime.enable");
  await cdp.send("Network.enable");
  await cdp.send("Log.enable");
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: DEFAULT_WINDOW.width,
    height: DEFAULT_WINDOW.height,
    deviceScaleFactor: 1,
    mobile: false,
  });
  const viewport = async (width, height) => {
    await cdp.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    await sleep(400);
  };

  cdp.on("Runtime.consoleAPICalled", (params) => {
    if (params.type !== "error") return;
    evidence.console.errors.push(params.args.map((arg) => arg.value ?? arg.description ?? "").join(" "));
  });
  cdp.on("Runtime.exceptionThrown", (params) => {
    evidence.console.errors.push(params.exceptionDetails?.text ?? "exception");
  });
  cdp.on("Log.entryAdded", (params) => {
    if (params.entry.level === "error") {
      evidence.console.errors.push(params.entry.text);
      evidence.network.failures.push({ text: params.entry.text });
    }
  });
  cdp.on("Network.requestWillBeSent", (params) => {
    const url = params.request?.url ?? "";
    if (!url.startsWith("http")) return;
    if (!url.startsWith(origin) && !url.startsWith(ENGINE_ORIGIN)) evidence.network.external.push(url);
  });

  const screenshot = async (name) => {
    const shot = await cdp.send("Page.captureScreenshot", { format: "png", fromSurface: true }, 20000);
    const buffer = Buffer.from(shot.data, "base64");
    const file = join(args.outdir, `${args.label}_${name}.png`);
    writeFileSync(file, buffer);
    evidence.screenshots.push({ file, sha256: sha256(buffer), bytes: buffer.length });
    log(`captured ${file}`);
  };
  const click = async (selector) => {
    const clicked = await cdp.evaluate(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return false;
      el.click();
      return true;
    })()`);
    await sleep(350);
    return clicked;
  };
  const pressTab = async () => {
    const key = { key: "Tab", code: "Tab", windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 };
    await cdp.send("Input.dispatchKeyEvent", { type: "keyDown", ...key });
    await cdp.send("Input.dispatchKeyEvent", { type: "keyUp", ...key });
    await sleep(120);
  };

  // ---- in-page sampler: phases, natural sizes, element visibility, MSE budget ---------
  await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
    source: `(() => {
      const origin = ${JSON.stringify(ENGINE_ORIGIN)};
      window.__C20__ = { samples: [], running: false, timer: null };
      window.__C20_START__ = () => {
        window.__C20__.samples = [];
        window.__C20__.running = true;
        window.__C20__.timer = setInterval(() => {
          const tiles = [...document.querySelectorAll('[data-testid="camera-grid"] .tile')].map((tile) => {
            const index = Number((tile.getAttribute('data-testid') || '').replace('tile-', ''));
            return {
              index,
              phase: (tile.querySelector('[data-testid="tile-phase-' + index + '"]')?.textContent || '').trim(),
              videos: [...tile.querySelectorAll('video')].map((video) => ({
                testid: video.getAttribute('data-testid'),
                cls: typeof video.className === 'string' ? video.className : '',
                staged: (typeof video.className === 'string' ? video.className : '').includes('tile__video--replacement'),
                width: video.videoWidth,
                height: video.videoHeight,
                display: getComputedStyle(video).display,
                opacity: getComputedStyle(video).opacity,
                currentTime: Math.round(video.currentTime * 1000) / 1000,
              })),
            };
          });
          const diagnostics = window.__CAMDECK_E2E__?.[0] ?? null;
          window.__C20__.samples.push({
            t: Math.round(performance.now()),
            tiles,
            e2e: diagnostics ? {
              phase: diagnostics.phase,
              frames: diagnostics.frames,
              replacements: diagnostics.replacements,
              lastReplacement: diagnostics.lastReplacement,
              videoWidth: diagnostics.videoWidth,
              videoHeight: diagnostics.videoHeight,
            } : null,
            slots: window.__CAMDECK_MSE_SLOTS__ ? window.__CAMDECK_MSE_SLOTS__(origin) : null,
            replacementSlots: window.__CAMDECK_MSE_REPLACEMENTS__ ? window.__CAMDECK_MSE_REPLACEMENTS__(origin) : null,
          });
        }, 20);
      };
      window.__C20_STOP__ = () => {
        window.__C20__.running = false;
        if (window.__C20__.timer) clearInterval(window.__C20__.timer);
        window.__C20__.timer = null;
        return window.__C20__.samples;
      };
    })();`,
  });
  await cdp.send("Page.navigate", { url: `${origin}/` });
  await waitPage(cdp, `Boolean(document.querySelector('[data-testid="camera-grid"]'))`, 30000, "camera grid");
  await waitPage(cdp, `document.querySelectorAll('[data-testid^="device-row-"]').length > 0`, 20000, "device list");
  // Boot diagnostics (names/codes only): if the player never starts, this says why without
  // guessing. It is also useful evidence for a failed run.
  await sleep(2000);
  const bootState = await cdp.evaluate(`(() => ({
    blockers: window.__CAMDECK_E2E_BLOCKERS__ ?? null,
    tilePhases: [...document.querySelectorAll('[data-testid^="tile-phase-"]')].map((el) => el.textContent.trim()),
    playbackEnabled: Boolean(window.__CAMDECK_E2E__),
    engineLog: (window.__CAMDECK_OPEN_LOG__ ?? []).slice(0, 12),
    engineStatus: document.querySelector('[data-testid^="engine-pill-"]')?.getAttribute('data-testid') ?? null,
  }))()`);
  log(`boot: ${JSON.stringify(bootState)}`);
  log(`console errors: ${JSON.stringify(evidence.console.errors.slice(0, 3))}`);
  log(`network external: ${JSON.stringify(evidence.network.external.slice(0, 3))}`);
  log(`engine consumers: ${JSON.stringify(engineServer.consumers.slice(0, 8))}`);
  await waitPage(cdp, `document.querySelectorAll('.tile--playing').length > 0`, 45000, "first playing tile");
  await sleep(1200);
  log("a tile is playing synthetic live media");

  /** Displayed video for one tile (the one with a natural size and a visible box). */
  const tileState = () =>
    cdp.evaluate(`(() => {
      const tile = document.querySelector('[data-testid="tile-0"]');
      const videos = tile ? [...tile.querySelectorAll('video')] : [];
      const displayed = videos.find((video) => getComputedStyle(video).display !== 'none' && video.videoWidth > 0)
        ?? videos.find((video) => getComputedStyle(video).display !== 'none') ?? null;
      const diagnostics = window.__CAMDECK_E2E__?.[0] ?? null;
      return {
        videos: videos.map((video) => ({
          testid: video.getAttribute('data-testid'),
          width: video.videoWidth,
          height: video.videoHeight,
          display: getComputedStyle(video).display,
          opacity: getComputedStyle(video).opacity,
          currentTime: video.currentTime,
          staged: (typeof video.className === 'string' ? video.className : '').includes('tile__video--replacement'),
        })),
        displayed: displayed ? { width: displayed.videoWidth, height: displayed.videoHeight, currentTime: displayed.currentTime } : null,
        diagnostics: diagnostics ? { phase: diagnostics.phase, frames: diagnostics.frames, videoWidth: diagnostics.videoWidth, videoHeight: diagnostics.videoHeight, replacements: diagnostics.replacements, lastReplacement: diagnostics.lastReplacement } : null,
        slots: window.__CAMDECK_MSE_SLOTS__ ? window.__CAMDECK_MSE_SLOTS__(${JSON.stringify(ENGINE_ORIGIN)}) : null,
        replacementSlots: window.__CAMDECK_MSE_REPLACEMENTS__ ? window.__CAMDECK_MSE_REPLACEMENTS__(${JSON.stringify(ENGINE_ORIGIN)}) : null,
      };
    })()`);

  /** Dispatch a real input/change pair on the drawer's range slider (component path). */
  const dragSlider = async (timestampMs, commit) => {
    return cdp.evaluate(`(() => {
      const input = document.querySelector('[data-testid="sd-position"]');
      if (!input) return false;
      input.value = String(${Number(timestampMs)});
      input.dispatchEvent(new Event('input', { bubbles: true }));
      ${commit ? "input.dispatchEvent(new Event('change', { bubbles: true }));" : ""}
      return true;
    })()`);
  };

  const waitDisplayedWidth = async (width, timeoutMs = 15000) => {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const state = await tileState();
      if (state.displayed?.width === width) return state;
      await sleep(80);
    }
    return tileState();
  };

  // ================================================================ scenario 1: one tile
  await viewport(MIN_WINDOW.width, MIN_WINDOW.height);
  await click('[data-testid="grid-size-one"]');
  await sleep(600);
  const liveState = await waitDisplayedWidth(320);
  check(
    "1-up: the tile starts on the live 320x180 synthetic stream",
    liveState.displayed?.width === 320 && liveState.displayed?.height === 180,
    liveState.displayed,
  );
  check(
    "1-up: the MSE session budget baseline is one session for the one tile",
    liveState.slots === 1,
    { slots: liveState.slots },
  );
  const liveStreamId = "harness-cam-01";

  // Enter single-tile focus, then open the SD drawer **from inside fullscreen** (the owner's
  // reported defect: the panel was rendered underneath the focused tile).
  await click('[data-testid="tile-fullscreen-0"]');
  await waitPage(cdp, `document.querySelector('[data-testid="camera-grid"]').classList.contains('grid--focused')`, 10000, "focused grid");
  await click('[data-testid="tile-sd-0"]');
  await waitPage(cdp, `Boolean(document.querySelector('[data-testid="sd-drawer"]'))`, 10000, "SD drawer");
  await sleep(500);
  const drawerState = await cdp.evaluate(`(() => {
    const drawer = document.querySelector('[data-testid="sd-drawer"]');
    const tile = document.querySelector('[data-testid="tile-0"]');
    const exit = document.querySelector('[data-testid="tile-fullscreen-exit"]');
    const rect = drawer.getBoundingClientRect();
    const exitRect = exit.getBoundingClientRect();
    const centre = document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2);
    const atExit = document.elementFromPoint(exitRect.left + exitRect.width / 2, exitRect.top + exitRect.height / 2);
    const overlaps = !(rect.right <= exitRect.left || rect.left >= exitRect.right || rect.bottom <= exitRect.top || rect.top >= exitRect.bottom);
    return {
      viewport: { width: window.innerWidth, height: window.innerHeight },
      drawer: { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom, width: rect.width, height: rect.height },
      tile: {
        left: tile.getBoundingClientRect().left,
        top: tile.getBoundingClientRect().top,
        width: tile.getBoundingClientRect().width,
        height: tile.getBoundingClientRect().height,
        zIndex: getComputedStyle(tile).zIndex,
      },
      drawerZ: getComputedStyle(drawer).zIndex,
      overlayZ: getComputedStyle(document.querySelector('.grid__focus-overlay')).zIndex,
      className: drawer.className,
      overflowY: getComputedStyle(drawer).overflowY,
      hitsDrawer: Boolean(centre && centre.closest('[data-testid="sd-drawer"]')),
      exitHitsExit: Boolean(atExit && atExit.closest('[data-testid="tile-fullscreen-exit"]')),
      exitOverlapped: overlaps,
      activeTestId: document.activeElement?.getAttribute('data-testid') ?? null,
    };
  })()`);
  check(
    "focus mode: the drawer is rendered above the focused tile and its overlay (elementFromPoint hits the drawer)",
    drawerState.hitsDrawer && Number(drawerState.drawerZ) > Number(drawerState.tile.zIndex),
    { drawerZ: drawerState.drawerZ, tileZ: drawerState.tile.zIndex, overlayZ: drawerState.overlayZ, hit: drawerState.hitsDrawer },
  );
  check(
    "focus mode: the drawer is docked on the right without covering the exit-fullscreen control",
    drawerState.className.includes("sd-drawer--focused") &&
      drawerState.drawer.left > drawerState.tile.left + drawerState.tile.width * 0.4 &&
      drawerState.exitOverlapped === false &&
      drawerState.exitHitsExit === true,
    {
      drawer: drawerState.drawer,
      tile: drawerState.tile,
      className: drawerState.className,
      exitHitsExit: drawerState.exitHitsExit,
      exitOverlapped: drawerState.exitOverlapped,
    },
  );
  check(
    "minimum window 960x640: the drawer fits on screen and its content scrolls instead of being clipped",
    drawerState.viewport.width === 960 &&
      drawerState.viewport.height === 640 &&
      drawerState.drawer.left >= 0 &&
      drawerState.drawer.top >= 0 &&
      drawerState.drawer.right <= 960.5 &&
      drawerState.drawer.bottom <= 640.5 &&
      drawerState.overflowY === "auto",
    drawerState.drawer,
  );
  check(
    "keyboard: opening the drawer moves focus into it",
    drawerState.activeTestId === "sd-drawer",
    drawerState.activeTestId,
  );
  const tabStops = [];
  for (let step = 0; step < 6; step += 1) {
    await pressTab();
    tabStops.push(
      await cdp.evaluate(`(() => {
        const active = document.activeElement;
        return {
          testid: active?.getAttribute?.('data-testid') ?? null,
          inDrawer: Boolean(active && active.closest('[data-testid="sd-drawer"]')),
        };
      })()`),
    );
  }
  check(
    "keyboard: every Tab stop from the drawer stays inside its controls (close, day, segments, slider, seek/live)",
    tabStops.length === 6 && tabStops.every((entry) => entry.inDrawer === true),
    tabStops,
  );
  await screenshot("01_focus_drawer_live");

  // Dragging only previews: no request, a target-time bubble follows the thumb.
  const seekTarget = BASE + 615_000;
  const consumersBefore = engineServer.eventsFor(liveStreamId).length;
  await dragSlider(seekTarget, false);
  await sleep(300);
  const preview = await cdp.evaluate(`(() => {
    const bubble = document.querySelector('[data-testid="sd-preview-time"]');
    return {
      bubble: bubble ? bubble.textContent.trim() : null,
      status: (document.querySelector('[data-testid="sd-status"]')?.textContent ?? '').trim(),
    };
  })()`);
  check(
    "drag preview: the target time is shown next to the thumb and no media consumer was opened yet",
    Boolean(preview.bubble && preview.bubble.includes("10:10:15")) &&
      engineServer.eventsFor(liveStreamId).length === consumersBefore,
    { preview, consumersBefore, consumersAfter: engineServer.eventsFor(liveStreamId).length },
  );
  await screenshot("02_focus_drag_preview");

  // Release: one seek, visible seeking state while the ack/replacement runs.
  await cdp.evaluate(`window.__C20_START__()`);
  await dragSlider(seekTarget, true);
  await waitPage(cdp, `Boolean(document.querySelector('[data-testid="sd-seeking"]'))`, 4000, "seeking state");
  await screenshot("03_focus_seeking");
  const playingAfterSeek = await waitDisplayedWidth(480, 20000);
  await waitPage(
    cdp,
    `(() => { const d = window.__CAMDECK_E2E__?.[0]; return Boolean(d && d.replacements >= 1 && d.phase === 'ready'); })()`,
    15000,
    "replacement swap",
  );
  await sleep(600);
  const samplesAfterSeek = await cdp.evaluate(`window.__C20_STOP__()`);
  evidence.samplesOneSeek = samplesAfterSeek;
  const playingState = await tileState();
  check(
    "after seek: the tile's natural size becomes the playback stream's (480x270)",
    playingState.displayed?.width === 480 && playingState.displayed?.height === 270,
    { displayed: playingState.displayed, diagnostics: playingState.diagnostics },
  );
  const framesAtSeek = samplesAfterSeek.map((sample) => sample.e2e?.frames ?? 0);
  check(
    "after seek: frames keep advancing across the swap",
    Math.max(...framesAtSeek) > Math.min(...framesAtSeek),
    { min: Math.min(...framesAtSeek), max: Math.max(...framesAtSeek) },
  );
  const badPhases = [...new Set(samplesAfterSeek.map((sample) => sample.tiles?.[0]?.phase).filter(Boolean))]
    .filter((phase) => /connecting|error|reconnecting|stalled|unsupported/i.test(phase));
  check(
    "after seek: the tile never shows a connecting, error, reconnecting, stalled or unsupported phase during the swap",
    badPhases.length === 0,
    { phases: [...new Set(samplesAfterSeek.map((sample) => sample.tiles?.[0]?.phase))] },
  );
  const stagingSamples = samplesAfterSeek.filter((sample) =>
    (sample.tiles?.[0]?.videos ?? []).some((video) => video.staged),
  );
  const oldPictureKept = stagingSamples.some((sample) => {
    const videos = sample.tiles?.[0]?.videos ?? [];
    const staged = videos.find((video) => video.staged);
    const displayed = videos.find((video) => video.display !== "none" && video.width > 0);
    return Boolean(staged && displayed && displayed.width === 320);
  });
  check(
    "after seek: the old 320x180 picture stays displayed while the replacement is still staging",
    stagingSamples.length > 0 && oldPictureKept,
    {
      stagingSamples: stagingSamples.length,
      sampleCount: samplesAfterSeek.length,
      videoCounts: [...new Set(samplesAfterSeek.map((sample) => sample.tiles?.[0]?.videos?.length ?? 0))],
      first: samplesAfterSeek[0]?.tiles?.[0] ?? null,
      last: samplesAfterSeek[samplesAfterSeek.length - 1]?.tiles?.[0] ?? null,
      sample: stagingSamples[0]?.tiles?.[0]?.videos ?? null,
    },
  );
  const eventList = engineServer.eventsFor(liveStreamId);
  const playbackOpen = eventList.find((entry) => entry.event === "open" && entry.mode === "playback");
  const firstCloseAfterOpen = playbackOpen
    ? eventList.find((entry) => entry.event === "close" && entry.at >= playbackOpen.at)
    : null;
  check(
    "after seek: the engine sees a second consumer for the same stream before the first closes",
    Boolean(playbackOpen && firstCloseAfterOpen && playbackOpen.at <= firstCloseAfterOpen.at) &&
      eventList.some((entry) => entry.event === "open" && entry.active === 2),
    { events: eventList },
  );
  check(
    "after seek: exactly one consumer remains afterwards",
    engineServer.activeOf(liveStreamId) === 1,
    { active: engineServer.activeOf(liveStreamId) },
  );
  check(
    "after seek: the temporary MSE replacement slot was used and the session count returned to its baseline",
    playingState.slots === 1 && playingState.replacementSlots === 0 && samplesAfterSeek.some((sample) => sample.slots === 2),
    {
      slots: playingState.slots,
      replacementSlots: playingState.replacementSlots,
      sampledSlots: [...new Set(samplesAfterSeek.map((sample) => sample.slots))],
    },
  );
  check(
    "after seek: the old consumer stayed attached until the replacement had received its media (decoder restart path)",
    (() => {
      const events = engineServer.eventsFor(liveStreamId);
      const playbackOpen = events.find((entry) => entry.event === "open" && entry.mode === "playback");
      const playbackBytes = events.find(
        (entry) => entry.event === "first_bytes" && entry.mode === "playback",
      );
      const oldClose = events.find((entry) => entry.event === "close" && entry.mode === "live");
      return Boolean(
        playbackOpen && playbackBytes && oldClose &&
          playbackOpen.at <= playbackBytes.at && playbackBytes.at <= oldClose.at,
      );
    })(),
    {
      events: engineServer.eventsFor(liveStreamId).map((entry) => ({
        event: entry.event,
        mode: entry.mode,
        active: entry.active,
      })),
    },
  );
  await screenshot("04_focus_playing_back");

  // Return to live: same make-before-break in reverse.
  await cdp.evaluate(`window.__C20_START__()`);
  const consumersBeforeLive = engineServer.eventsFor(liveStreamId).length;
  await click('[data-testid="sd-live"]');
  await waitPage(cdp, `Boolean(document.querySelector('[data-testid="sd-closing"]'))`, 5000, "returning state");
  await screenshot("05_focus_returning_live");
  const liveAgain = await waitDisplayedWidth(320, 20000);
  const samplesAfterLive = await cdp.evaluate(`window.__C20_STOP__()`);
  evidence.samplesOneLive = samplesAfterLive;
  await waitPage(cdp, `!document.querySelector('[data-testid="sd-drawer"]')`, 10000, "drawer closed");
  const liveEvents = engineServer.eventsFor(liveStreamId).slice(consumersBeforeLive);
  const liveOpen = liveEvents.find((entry) => entry.event === "open" && entry.mode === "live");
  const playbackClose = liveEvents.find((entry) => entry.event === "close" && entry.mode === "playback");
  check(
    "return to live: the tile's natural size returns to 320x180",
    liveAgain.displayed?.width === 320 && liveAgain.displayed?.height === 180,
    liveAgain.displayed,
  );
  check(
    "return to live: a fresh live consumer opens before the playback consumer closes, and one remains",
    Boolean(liveOpen && playbackClose) &&
      liveOpen.at <= playbackClose.at &&
      liveEvents.some((entry) => entry.event === "open" && entry.active === 2) &&
      engineServer.activeOf(liveStreamId) === 1,
    { events: liveEvents, active: engineServer.activeOf(liveStreamId) },
  );
  check(
    "return to live: the MSE session count returns to its baseline after the second swap",
    liveAgain.slots === 1 && liveAgain.replacementSlots === 0,
    { slots: liveAgain.slots, replacementSlots: liveAgain.replacementSlots },
  );
  await screenshot("06_focus_live_restored");

  // Leave focus, return to a four-tile wall for the multi-tile scenario.
  await click('[data-testid="tile-fullscreen-exit"]');
  await sleep(300);

  // ================================================================ scenario 2: several tiles
  await viewport(DEFAULT_WINDOW.width, DEFAULT_WINDOW.height);
  await click('[data-testid="grid-size-four"]');
  await waitPage(cdp, `document.querySelectorAll('[data-testid="camera-grid"] .tile').length === 4`, 10000, "four tiles");
  // The four-up layout may still be opening its fresh sessions; wait for four decoded frames.
  const fourDeadline = Date.now() + 45000;
  let fourDebug = null;
  while (Date.now() < fourDeadline) {
    fourDebug = await cdp.evaluate(`(() => ({
      tiles: [...document.querySelectorAll('[data-testid="camera-grid"] .tile')].map((tile) => {
        const index = Number((tile.getAttribute('data-testid') || '').replace('tile-', ''));
        const videos = [...tile.querySelectorAll('video')].map((video) => ({
          w: video.videoWidth, d: getComputedStyle(video).display, cls: typeof video.className === 'string' ? video.className : '',
        }));
        return { index, phase: (tile.querySelector('[data-testid="tile-phase-' + index + '"]')?.textContent || '').trim(), playing: tile.classList.contains('tile--playing'), videos };
      }),
      diagnostics: Object.values(window.__CAMDECK_E2E__ ?? {}).map((entry) => ({ tile: entry.tile, phase: entry.phase, transport: entry.transport, frames: entry.frames })),
      blockers: window.__CAMDECK_E2E_BLOCKERS__ ?? null,
    }))()`);
    const ready =
      fourDebug.tiles.every((tile) => tile.playing) &&
      fourDebug.tiles.every((tile) => tile.videos.some((video) => video.d === "block" && video.w === 320));
    if (ready) break;
    await sleep(500);
  }
  if (!(fourDebug && fourDebug.tiles.every((tile) => tile.playing))) {
    log(`four-up debug: ${JSON.stringify(fourDebug)}`);
  }
  await sleep(800);
  const fourBaseline = await tileState();
  evidence.fourBaseline = fourBaseline;
  check(
    "four-up: all four tiles decode the live stream and the budget baseline is four MSE sessions",
    fourBaseline.slots === 4,
    { slots: fourBaseline.slots },
  );
  const perTileFramesBefore = await cdp.evaluate(
    `Object.fromEntries([...document.querySelectorAll('[data-testid="camera-grid"] .tile')].map((tile) => {
      const index = Number((tile.getAttribute('data-testid') || '').replace('tile-', ''));
      return [index, window.__CAMDECK_E2E__?.[index]?.frames ?? 0];
    }))`,
  );
  const otherStreams = ["harness-cam-02", "harness-cam-03", "harness-cam-04"];
  const othersBefore = Object.fromEntries(otherStreams.map((stream) => [stream, engineServer.eventsFor(stream).length]));

  await click('[data-testid="tile-sd-0"]');
  await waitPage(cdp, `Boolean(document.querySelector('[data-testid="sd-drawer"]'))`, 10000, "SD drawer in four-up");
  await cdp.evaluate(`window.__C20_START__()`);
  await dragSlider(BASE + 620_000, true);
  const fourAfter = await waitDisplayedWidth(480, 20000);
  await waitPage(
    cdp,
    `(() => { const d = window.__CAMDECK_E2E__?.[0]; return Boolean(d && d.replacements >= 1); })()`,
    15000,
    "four-up replacement",
  );
  await sleep(600);
  const fourSamples = await cdp.evaluate(`window.__C20_STOP__()`);
  evidence.samplesFourSeek = fourSamples;
  const fourState = await tileState();
  const perTileFramesAfter = await cdp.evaluate(
    `Object.fromEntries([...document.querySelectorAll('[data-testid="camera-grid"] .tile')].map((tile) => {
      const index = Number((tile.getAttribute('data-testid') || '').replace('tile-', ''));
      return [index, {
        frames: window.__CAMDECK_E2E__?.[index]?.frames ?? 0,
        phase: window.__CAMDECK_E2E__?.[index]?.phase ?? null,
        width: window.__CAMDECK_E2E__?.[index]?.videoWidth ?? null,
      }];
    }))`,
  );
  const othersQuiet = otherStreams.every(
    (stream) => engineServer.eventsFor(stream).length === othersBefore[stream],
  );
  check(
    "four-up: only the seeking tile's stream gets a replacement consumer; the other three streams are untouched",
    othersQuiet,
    { before: othersBefore, after: Object.fromEntries(otherStreams.map((stream) => [stream, engineServer.eventsFor(stream).length])) },
  );
  check(
    "four-up: the seeking tile switches to 480x270 while every other tile keeps decoding 320x180",
    fourState.displayed?.width === 480 &&
      perTileFramesAfter[0]?.width === 480 &&
      [1, 2, 3].every((tile) => perTileFramesAfter[tile]?.width === 320 && perTileFramesAfter[tile]?.phase === "ready"),
    { tile0: fourState.displayed, tiles: perTileFramesAfter },
  );
  check(
    "four-up: every other tile's frames keep advancing during the swap",
    [1, 2, 3].every((tile) => (perTileFramesAfter[tile]?.frames ?? 0) > (perTileFramesBefore[tile] ?? 0)),
    { before: perTileFramesBefore, after: perTileFramesAfter },
  );
  check(
    "four-up: the replacement used one bounded above-budget session and returned to the four-session baseline",
    fourState.slots === 4 &&
      fourState.replacementSlots === 0 &&
      fourSamples.some((sample) => sample.slots === 5),
    { slots: fourState.slots, sampled: [...new Set(fourSamples.map((sample) => sample.slots))] },
  );
  await screenshot("07_four_up_playing_back");

  await click('[data-testid="sd-live"]');
  await waitPage(cdp, `!document.querySelector('[data-testid="sd-drawer"]')`, 15000, "four-up drawer closed");
  const fourLive = await waitDisplayedWidth(320, 20000);
  await sleep(600);
  const fourLiveState = await tileState();
  check(
    "four-up: returning to live restores all four tiles at 320x180 with one consumer per stream",
    fourLive.displayed?.width === 320 &&
      fourLiveState.slots === 4 &&
      otherStreams.every((stream) => engineServer.activeOf(stream) === 1) &&
      engineServer.activeOf(liveStreamId) === 1,
    { tile0: fourLive.displayed, slots: fourLiveState.slots },
  );
  await screenshot("08_four_up_live_restored");

  check(
    "no external network request was made (loopback app + engine only)",
    evidence.network.external.length === 0,
    evidence.network.external,
  );
  check(
    "the renderer logged no console errors during the run",
    evidence.console.errors.length === 0,
    evidence.console.errors.slice(0, 5),
  );

  evidence.consumers = engineServer.consumers;
  evidence.finishedAt = new Date().toISOString();
  evidence.passed = results.filter((entry) => entry.passed).length;
  evidence.failed = results.filter((entry) => !entry.passed).length;
  writeFileSync(join(args.outdir, `${args.label}_sd_playback.json`), `${JSON.stringify(evidence, null, 2)}\n`);
  log(`assertions: ${evidence.passed} passed, ${evidence.failed} failed`);
  return evidence.failed === 0 ? 0 : 1;
}

let exitCode = 2;
try {
  exitCode = await main();
} catch (error) {
  log(`fatal: ${error instanceof Error ? error.stack ?? error.message : String(error)}`);
  exitCode = 2;
} finally {
  await shutdown();
}
process.exit(exitCode);
