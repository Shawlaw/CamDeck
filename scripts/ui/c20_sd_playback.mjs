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
 * * Returning to live does the same in reverse. When the tile is showing video (playing, ready)
 *   the drawer closes as soon as the engine acknowledges `sd_live` (C23/R1): the decoder swap
 *   continues in the background and its failure is recorded in the `player replacement`
 *   diagnostics line only, never shown as a failed return. Because the replacement reservation is
 *   global per engine origin, such background swaps are queued and any later seek (on any tile)
 *   waits for the queue head (C23-R01).
 * * The renderer's per-origin MSE session count returns to its baseline, the temporary
 *   replacement exception is bounded to +1, and an unrelated extra session is still refused
 *   (the budget unit test in `apps/web/tests/mse-session.spec.ts` proves the refusal).
 * * C24: the two honest post-seek failures are driven end to end in the renderer. A synthetic
 *   engine whose producer stays `seeking=true` (no recording frames) makes the drawer say
 *   "回放未开始"; a producer that is playing while the renderer's replacement request is
 *   rejected makes it say the camera started playback and only the picture swap failed. Each
 *   run sends exactly one seek (never a fallback to a file start), keeps the old picture and
 *   sends exactly one `sd_live` on close. The status reply is derived per stream from the
 *   synthetic producer, never from one backend-wide flag.
 * * C25: the engine's two definite two-step-seek failures (`playback_start_timeout` and
 *   `playback_position_timeout`) are answered by the mock IPC backend exactly as the core now
 *   reports them (504/422). The drawer shows the specific message (including that the picture
 *   may take a few seconds to return), starts no decoder replacement, makes no
 *   `sd_playback_status` query, shows no accepted position or playhead, and closing sends no
 *   `sd_live`. On the real engine the failure closes the camera client; go2rtc re-dials inside
 *   the same stream while the consumer stays attached, so the tile keeps its frozen last frame
 *   until live frames return. This synthetic engine does not model that close, so its frames keep
 *   advancing; the harness proves only the renderer's decisions and requests.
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
  /** `stream:live|playback` → "hang" | "no-frame" | "reject" (review-round regressions). */
  const behaviors = new Map();
  /**
   * C24: the engine-side playback producer per stream — the state `GET /api/xiaomi/playback`
   * serializes for the read-only status command. It is deliberately separate from the media
   * transport below: `is_playback`/`seeking` describe what the camera fed the engine, while a
   * /api/stream.mp4 request can fail on its own (the renderer's replacement transport).
   */
  const producers = new Map();
  /**
   * C24: how the synthetic camera answers an accepted seek: "playing" (a recording keyframe
   * arrived, the engine clears `seeking`) or "seeking" (the owner's camera: the command was
   * accepted but no recording frame ever arrived).
   */
  const seekOutcomes = new Map();
  const consumers = [];
  const active = new Map();
  let nextId = 1;
  const liveProducer = () => ({ playback: false, seeking: false, speed: 1, positionOffsetMs: null });
  const playbackProducer = (outcome) => {
    const seeking = outcome === "seeking";
    return { playback: true, seeking, speed: 1, positionOffsetMs: seeking ? null : 0 };
  };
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
    const behavior = behaviors.get(`${streamId}:${mode}`) ?? "normal";
    const id = nextId++;
    const nowActive = (active.get(streamId) ?? 0) + 1;
    active.set(streamId, nowActive);
    consumers.push({ id, streamId, mode, event: "open", active: nowActive, at: Date.now() });
    const closeRecord = () => {
      const remaining = Math.max(0, (active.get(streamId) ?? 1) - 1);
      active.set(streamId, remaining);
      consumers.push({ id, streamId, mode, event: "close", active: remaining, at: Date.now() });
    };
    if (behavior === "reject") {
      res.writeHead(503, { ...cors(), "Cache-Control": "no-store" });
      res.end("synthetic replacement rejected for the review regression\n");
      closeRecord();
      return;
    }
    res.writeHead(200, {
      ...cors(),
      "Content-Type": 'video/mp4; codecs="avc1.42E01E"',
      "Cache-Control": "no-store",
      "X-CamDeck-Synthetic-Media": "c20-sd-harness",
      "X-CamDeck-Synthetic-Mode": mode,
    });
    req.on("close", () => {
      closeRecord();
      try {
        res.destroy();
      } catch {
        /* already gone */
      }
    });
    if (behavior === "hang") {
      // Accept the connection and never send a response body (review regression C20-F2).
      return;
    }
    if (behavior === "no-frame") {
      // A response head and bytes that can never form a frame (review regression C20-F2).
      setTimeout(() => {
        if (!res.destroyed) {
          consumers.push({ id, streamId, mode, event: "first_bytes", active: nowActive, at: Date.now() });
          res.write(Buffer.from("synthetic-c20: this is not fragmented MP4\n"));
        }
      }, 150);
      return;
    }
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
        /** C24: script whether the synthetic camera supplies a recording keyframe after a seek. */
        setSeekOutcome(streamId, outcome) {
          seekOutcomes.set(streamId, outcome);
        },
        /** C24: the accepted seek entered playback (status is derived from this, never `mode`). */
        beginPlayback(streamId) {
          producers.set(streamId, playbackProducer(seekOutcomes.get(streamId) ?? "playing"));
        },
        /** C24: `sd_live` acknowledged; the producer is live again. */
        endPlayback(streamId) {
          producers.delete(streamId);
        },
        /** C24: the document `sd_playback_status` must report for one stream. */
        playbackStateOf(streamId) {
          return {
            active: (active.get(streamId) ?? 0) > 0,
            ...(producers.get(streamId) ?? liveProducer()),
          };
        },
        activeOf(streamId) {
          return active.get(streamId) ?? 0;
        },
        eventsFor(streamId) {
          return consumers.filter((entry) => entry.streamId === streamId);
        },
        /** Review-round regression seam: make one stream/mode hang, no-frame or reject. */
        setBehavior(streamId, mode, behavior) {
          behaviors.set(`${streamId}:${mode}`, behavior);
        },
        clearBehaviors() {
          behaviors.clear();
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

/**
 * C20-F4: a page condition that belongs to a **new feature**. On an older bundle it must become
 * a recorded failure, never a fatal abort: every check stays evaluable and the run exits 1 with
 * the complete failure list instead of 2 at the first missing prerequisite.
 */
async function waitPageSoft(cdp, expression, timeoutMs = 20000, label = expression) {
  try {
    await waitPage(cdp, expression, timeoutMs, label);
    return true;
  } catch {
    log(`soft miss: ${label}`);
    return false;
  }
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
  console: { errors: [], expected: [] },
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
  const ipcCalls = {
    sd_seek: 0,
    sd_live: 0,
    sd_playback_status: 0,
    /** C24: requested seek targets in order, so "no automatic second/fallback seek" is provable. */
    sdSeekTargets: [],
  };
  const mockHandle = backend.handle.bind(backend);
  backend.handle = async (command, payload = {}) => {
    if (command === "sd_seek") {
      ipcCalls.sd_seek += 1;
      ipcCalls.sdSeekTargets.push(Number(payload.timestampMs));
    }
    if (command === "sd_live") ipcCalls.sd_live += 1;
    if (command === "sd_playback_status") ipcCalls.sd_playback_status += 1;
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
        // C24: the engine-side producer starts on the same acknowledgement. Whether the
        // synthetic camera supplies the first recording keyframe is scripted per stream.
        engineServer.beginPlayback(payload.streamId);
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
      if (answer?.ok) {
        engineServer.setMode(payload.streamId, "live");
        engineServer.endPlayback(payload.streamId);
      }
      return answer;
    }
    if (command === "sd_playback_status") {
      // C24-R03: derive the reply from the queried stream's own producer state. A single
      // backend-wide status would let a seek on camera A flip camera B's answer. `mode` alone
      // is not enough: case A below has an accepted seek with no recording frames (seeking),
      // while case B has the engine's producer playing and a failing renderer transport.
      backend.setSdPlaybackStatus(engineServer.playbackStateOf(payload.streamId));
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
  await waitPageSoft(cdp, `Boolean(document.querySelector('[data-testid="sd-seeking"]'))`, 4000, "seeking state");
  await screenshot("03_focus_seeking");
  const playingAfterSeek = await waitDisplayedWidth(480, 20000);
  await waitPageSoft(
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
  await waitPageSoft(cdp, `Boolean(document.querySelector('[data-testid="sd-closing"]'))`, 5000, "returning state");
  await screenshot("05_focus_returning_live");
  const liveAgain = await waitDisplayedWidth(320, 20000);
  const samplesAfterLive = await cdp.evaluate(`window.__C20_STOP__()`);
  evidence.samplesOneLive = samplesAfterLive;
  await waitPageSoft(cdp, `!document.querySelector('[data-testid="sd-drawer"]')`, 10000, "drawer closed");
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
  await waitPageSoft(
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
  // C24-R03: the status adapter must answer from the queried stream's own producer state, not
  // from one backend-wide value. A is playing back; B is still live in the same engine.
  const perStreamStatusBefore = ipcCalls.sd_playback_status;
  const statusPlaying = await backend.handle("sd_playback_status", { streamId: liveStreamId });
  const statusLive = await backend.handle("sd_playback_status", { streamId: otherStreams[0] });
  check(
    "C24-R03: one sd_playback_status call describes the queried stream only (A playback, B live)",
    perStreamStatusBefore + 2 === ipcCalls.sd_playback_status &&
      statusPlaying.ok === true &&
      statusPlaying.data?.streamId === liveStreamId &&
      statusPlaying.data?.active === true &&
      statusPlaying.data?.playback === true &&
      statusPlaying.data?.seeking === false &&
      statusPlaying.data?.positionOffsetMs === 0 &&
      statusLive.ok === true &&
      statusLive.data?.streamId === otherStreams[0] &&
      statusLive.data?.active === true &&
      statusLive.data?.playback === false &&
      statusLive.data?.seeking === false &&
      statusLive.data?.positionOffsetMs === null &&
      engineServer.modeOf(liveStreamId) === "playback" &&
      engineServer.modeOf(otherStreams[0]) === "live",
    {
      playing: statusPlaying,
      live: statusLive,
      modes: { [liveStreamId]: engineServer.modeOf(liveStreamId), [otherStreams[0]]: engineServer.modeOf(otherStreams[0]) },
    },
  );
  await screenshot("07_four_up_playing_back");

  await click('[data-testid="sd-live"]');
  await waitPageSoft(cdp, `!document.querySelector('[data-testid="sd-drawer"]')`, 15000, "four-up drawer closed");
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

  // ================================================================ review round 1 regressions
  // C20-F1 repeated swaps + reconnect/stop-play, C20-F2 hung/no-frame replacement, C23/R1
  // best-effort return to live. All waits that need a *new* feature are soft so an older bundle
  // still evaluates every check and exits 1 with the complete failure list (C20-F4).
  const reloadToOneTile = async () => {
    await cdp.send("Page.navigate", { url: `${origin}/` });
    await waitPage(cdp, `Boolean(document.querySelector('[data-testid="camera-grid"]'))`, 30000, "grid after reload");
    await waitPage(cdp, `document.querySelectorAll('[data-testid^="device-row-"]').length > 0`, 20000, "devices after reload");
    await waitPage(cdp, `document.querySelectorAll('.tile--playing').length > 0`, 45000, "playing after reload");
    await click('[data-testid="grid-size-one"]');
    await sleep(600);
    return waitDisplayedWidth(320, 20000);
  };
  const videoSnapshot = () =>
    cdp.evaluate(`(() => {
      const tile = document.querySelector('[data-testid="tile-0"]');
      if (!tile) return { count: 0, visible: 0, replacement: 0, testids: [], width: 0 };
      const videos = [...tile.querySelectorAll('video')];
      return {
        count: videos.length,
        visible: videos.filter((video) => getComputedStyle(video).display !== 'none').length,
        replacement: videos.filter((video) => String(video.className || '').includes('tile__video--replacement')).length,
        testids: videos.map((video) => video.getAttribute('data-testid')).filter(Boolean),
        width: videos.find((video) => getComputedStyle(video).display !== 'none')?.videoWidth ?? 0,
      };
    })()`);
  const drawerUiState = () =>
    cdp.evaluate(`(() => {
      const drawer = document.querySelector('[data-testid="sd-drawer"]');
      return {
        open: Boolean(drawer),
        seeking: Boolean(document.querySelector('[data-testid="sd-seeking"]')),
        closing: Boolean(document.querySelector('[data-testid="sd-closing"]')),
        status: (document.querySelector('[data-testid="sd-status"]')?.textContent ?? '').trim(),
        message: (document.querySelector('[data-testid="sd-message"]')?.textContent ?? '').trim() || null,
        accepted: (document.querySelector('[data-testid="sd-accepted"]')?.textContent ?? '').trim() || null,
        playhead: Boolean(document.querySelector('[data-testid="sd-playhead"]')),
        liveButton: Boolean(document.querySelector('[data-testid="sd-live"]')),
        seekDisabled: Boolean(document.querySelector('[data-testid="sd-seek"]')?.disabled),
        retrySwap: Boolean(document.querySelector('[data-testid="sd-retry-swap"]')),
        closeDisabled: Boolean(document.querySelector('[data-testid="sd-close"]')?.disabled),
      };
    })()`);
  const drawerGone = async (timeoutMs = 15000) =>
    waitPageSoft(cdp, `!document.querySelector('[data-testid="sd-drawer"]')`, timeoutMs, "drawer gone");
  /** C24: waits for the replacement to settle and the drawer's one status query to finish. */
  const waitSdFailureClassified = async (statusCallsBefore, timeoutMs = 25000) => {
    const deadline = Date.now() + timeoutMs;
    let ui = null;
    while (Date.now() < deadline) {
      ui = await drawerUiState();
      if (
        ui.open &&
        !ui.seeking &&
        !ui.closing &&
        ui.message !== null &&
        ipcCalls.sd_playback_status >= statusCallsBefore + 1
      ) {
        return ui;
      }
      await sleep(200);
    }
    return ui;
  };
  /**
   * C25: waits for a seek failure the engine decided itself. Unlike a picture-swap failure there
   * is no `sd_playback_status` query to wait for — the message appears with the error response.
   */
  const waitSdDefiniteFailure = async (expected, timeoutMs = 10000) => {
    const deadline = Date.now() + timeoutMs;
    let ui = null;
    while (Date.now() < deadline) {
      ui = await drawerUiState();
      if (ui.open && !ui.seeking && !ui.closing && ui.message?.includes(expected)) return ui;
      await sleep(150);
    }
    return ui;
  };
  const reopenOneTileDrawer = async () => {
    await click('[data-testid="tile-sd-0"]');
    return waitPageSoft(cdp, `Boolean(document.querySelector('[data-testid="sd-drawer"]'))`, 8000, "drawer open");
  };
  const closeDrawerIfPossible = async () => {
    if ((await drawerUiState()).open) {
      await click('[data-testid="sd-close"]');
      if (!(await drawerGone(12000))) await reloadToOneTile();
    }
  };

  // ---- C20-F1: three seek/live swaps, then reconnect and stop/play --------------------
  await reloadToOneTile();
  let completedSwaps = 0;
  for (let swap = 0; swap < 3; swap += 1) {
    if (!(await reopenOneTileDrawer())) break;
    await dragSlider(BASE + 620_000 + swap * 1_000, true);
    const afterSeek = await waitDisplayedWidth(480, 15000);
    if (afterSeek.displayed?.width === 480) completedSwaps += 1;
    await click('[data-testid="sd-live"]');
    await drawerGone(15000);
    await waitDisplayedWidth(320, 15000);
  }
  check(
    "C20-F1: three seek→live cycles each swap the decoder picture (the ordinary repeated path)",
    completedSwaps === 3,
    { completedSwaps },
  );
  await click('[data-testid="tile-fullscreen-exit"]').catch(() => false);
  await click('[data-testid="tile-reconnect-0"]');
  await waitPageSoft(
    cdp,
    `(() => { const d = window.__CAMDECK_E2E__?.[0]; return Boolean(d && d.phase === 'ready' && d.videoWidth === 320); })()`,
    20000,
    "F1 reconnect ready",
  );
  await sleep(500);
  const f1Reconnect = await videoSnapshot();
  const f1FramesA = (await tileState()).diagnostics?.frames ?? 0;
  const f1FramesDeadline = Date.now() + 6000;
  let f1FramesB = f1FramesA;
  while (Date.now() < f1FramesDeadline && f1FramesB <= f1FramesA) {
    await sleep(250);
    f1FramesB = (await tileState()).diagnostics?.frames ?? 0;
  }
  check(
    "C20-F1 after repeated swaps + reconnect: exactly one visible tile-video remains, it decodes the live stream and frames advance",
    f1Reconnect.count === 1 &&
      f1Reconnect.visible === 1 &&
      f1Reconnect.replacement === 0 &&
      f1Reconnect.testids.length === 1 &&
      f1Reconnect.testids[0] === "tile-video-0" &&
      f1Reconnect.width === 320 &&
      f1FramesB > f1FramesA,
    { video: f1Reconnect, frames: [f1FramesA, f1FramesB] },
  );
  await screenshot("09_review_f1_after_reconnect");

  // Stop-then-play is the other ordinary recovery path. The stopped phase removes the
  // diagnostics entry, so wait on the DOM control that only exists in the stopped state.
  await click('[data-testid="tile-stop-0"]');
  const stopped = await waitPageSoft(
    cdp,
    `Boolean(document.querySelector('[data-testid="tile-play-0"]'))`,
    8000,
    "F1 stopped",
  );
  if (stopped) await click('[data-testid="tile-play-0"]');
  await waitPageSoft(
    cdp,
    `(() => { const d = window.__CAMDECK_E2E__?.[0]; return Boolean(d && d.phase === 'ready' && d.videoWidth === 320); })()`,
    20000,
    "F1 resumed",
  );
  await sleep(500);
  const f1Resume = await videoSnapshot();
  check(
    "C20-F1 after repeated swaps + stop-then-play: the resumed controller decodes into the visible Vue element (no hidden target)",
    stopped && f1Resume.count === 1 && f1Resume.visible === 1 && f1Resume.width === 320,
    { stopped, ...f1Resume },
  );

  // ---- C20-F2: replacement that never answers headers ----------------------------------
  await reloadToOneTile();
  const f2Baseline = await tileState();
  engineServer.setBehavior(liveStreamId, "playback", "hang");
  await reopenOneTileDrawer();
  await dragSlider(BASE + 630_000, true);
  const f2Deadline = Date.now() + 13_000;
  let f2Hang = null;
  while (Date.now() < f2Deadline) {
    f2Hang = await cdp.evaluate(`(() => {
      const d = window.__CAMDECK_E2E__?.[0] ?? null;
      const drawer = document.querySelector('[data-testid="sd-drawer"]');
      return {
        replacing: d?.replacing ?? null,
        seeking: Boolean(document.querySelector('[data-testid="sd-seeking"]')),
        slots: window.__CAMDECK_MSE_SLOTS__ ? window.__CAMDECK_MSE_SLOTS__(${JSON.stringify(ENGINE_ORIGIN)}) : null,
        replacementSlots: window.__CAMDECK_MSE_REPLACEMENTS__ ? window.__CAMDECK_MSE_REPLACEMENTS__(${JSON.stringify(ENGINE_ORIGIN)}) : null,
        width: (() => { const tile = document.querySelector('[data-testid="tile-0"]'); const videos = tile ? [...tile.querySelectorAll('video')] : []; return videos.find((video) => getComputedStyle(video).display !== 'none')?.videoWidth ?? 0; })(),
        drawerOpen: Boolean(drawer),
      };
    })()`);
    if (f2Hang.replacing === false && !f2Hang.seeking && f2Hang.drawerOpen) break;
    await sleep(200);
  }
  check(
    "C20-F2: a replacement whose engine never answers headers resolves within the absolute bound, releases the reservation and keeps the old picture",
    f2Hang?.replacing === false &&
      f2Hang?.seeking === false &&
      f2Hang?.slots === f2Baseline.slots &&
      f2Hang?.replacementSlots === 0 &&
      f2Hang?.width === 320,
    { hang: f2Hang, baseline: f2Baseline },
  );
  await screenshot("10_review_f2_hung_replacement");
  engineServer.clearBehaviors();
  // Recovery: on the reviewed head this drawer cannot close (both exits wait on the hung swap),
  // so a reload is the honest way to continue and still evaluate the remaining checks.
  if (!(await drawerGone(1000))) await reloadToOneTile();
  else {
    await waitDisplayedWidth(320, 15000);
  }
  // A later seek works again (the leaked reservation used to answer sd.replaceBusy).
  const f2SeekBaseline = ipcCalls.sd_seek;
  const reopenedForRetry = await reopenOneTileDrawer();
  if (reopenedForRetry) {
    await dragSlider(BASE + 631_000, true);
    const afterFailureSeek = await waitDisplayedWidth(480, 20000);
    check(
      "C20-F2: after the failed replacement a later seek still swaps the picture (budget is not leaked)",
      afterFailureSeek.displayed?.width === 480 && ipcCalls.sd_seek === f2SeekBaseline + 1,
      { displayed: afterFailureSeek.displayed, seeks: ipcCalls.sd_seek - f2SeekBaseline },
    );
    await closeDrawerIfPossible();
  } else {
    check("C20-F2: after the failed replacement a later seek still swaps the picture (budget is not leaked)", false, { reopenedForRetry });
  }

  // ---- C20-F2b: response head accepted but no frame ever arrives ------------------------
  await reloadToOneTile();
  engineServer.setBehavior(liveStreamId, "playback", "no-frame");
  await reopenOneTileDrawer();
  await dragSlider(BASE + 635_000, true);
  const f2bDeadline = Date.now() + 13_000;
  let f2b = null;
  while (Date.now() < f2bDeadline) {
    f2b = await cdp.evaluate(`(() => {
      const d = window.__CAMDECK_E2E__?.[0] ?? null;
      return {
        replacing: d?.replacing ?? null,
        seeking: Boolean(document.querySelector('[data-testid="sd-seeking"]')),
        replacementSlots: window.__CAMDECK_MSE_REPLACEMENTS__ ? window.__CAMDECK_MSE_REPLACEMENTS__(${JSON.stringify(ENGINE_ORIGIN)}) : null,
        width: (() => { const tile = document.querySelector('[data-testid="tile-0"]'); const videos = tile ? [...tile.querySelectorAll('video')] : []; return videos.find((video) => getComputedStyle(video).display !== 'none')?.videoWidth ?? 0; })(),
      };
    })()`);
    if (f2b.replacing === false && !f2b.seeking) break;
    await sleep(200);
  }
  check(
    "C20-F2: a replacement that answers but never delivers a frame is bounded, cleaned up and keeps the old picture",
    f2b?.replacing === false && f2b?.seeking === false && f2b?.replacementSlots === 0 && f2b?.width === 320,
    f2b,
  );
  engineServer.clearBehaviors();
  await closeDrawerIfPossible();

  // ================================================================ C24: two honest failures
  // The earlier harness only proved successful playback. These two runs exercise the owner's
  // failure paths end to end in the production renderer, with the synthetic engine's producer
  // state and its media transport kept independent and explicit:
  //  A. `sd_seek` accepted, the camera supplies no recording keyframe (`seeking=true`), the
  //     replacement request hangs, and the drawer must say playback never started.
  //  B. `sd_seek` accepted, the engine's recording producer is playing (`seeking=false`), but
  //     the renderer's replacement request is rejected; the drawer must blame only the picture
  //     swap. In both runs exactly one seek is sent and there is no fallback to a file start.

  // ---- C24-A: acknowledged seek, but the engine is still seeking (no recording frames) ----
  await reloadToOneTile();
  engineServer.setSeekOutcome(liveStreamId, "seeking");
  engineServer.setBehavior(liveStreamId, "playback", "hang");
  const caseATarget = BASE + 660_000;
  const caseAStatusBefore = ipcCalls.sd_playback_status;
  const caseASeeksBefore = ipcCalls.sd_seek;
  await reopenOneTileDrawer();
  await dragSlider(caseATarget, true);
  const caseAUi = await waitSdFailureClassified(caseAStatusBefore);
  const caseAEngine = engineServer.playbackStateOf(liveStreamId);
  const caseAAfter = await tileState();
  const caseAFramesA = caseAAfter.diagnostics?.frames ?? 0;
  await sleep(800);
  const caseAFramesB = (await tileState()).diagnostics?.frames ?? 0;
  check(
    "C24-A: seeking=true is classified as 'playback not started', not as a picture-swap failure (one status query, old live picture kept)",
    caseAUi?.open === true &&
      caseAUi?.message?.includes("摄像头没有从该位置开始回放") === true &&
      caseAUi?.message?.includes("摄像头已开始回放") === false &&
      caseAUi?.status === "回放未开始" &&
      caseAUi?.playhead === false &&
      caseAUi?.accepted === "—" &&
      caseAUi?.liveButton === true &&
      caseAUi?.retrySwap === false &&
      caseAUi?.closeDisabled === false &&
      ipcCalls.sd_playback_status === caseAStatusBefore + 1 &&
      ipcCalls.sd_seek === caseASeeksBefore + 1 &&
      ipcCalls.sdSeekTargets[ipcCalls.sdSeekTargets.length - 1] === caseATarget &&
      caseAEngine.active === true &&
      caseAEngine.playback === true &&
      caseAEngine.seeking === true &&
      caseAEngine.positionOffsetMs === null &&
      caseAAfter.displayed?.width === 320 &&
      caseAAfter.diagnostics?.phase === "ready" &&
      caseAFramesB > caseAFramesA,
    {
      ui: caseAUi,
      engine: caseAEngine,
      display: caseAAfter.displayed,
      phase: caseAAfter.diagnostics?.phase,
      frames: [caseAFramesA, caseAFramesB],
      seeks: ipcCalls.sdSeekTargets.slice(caseASeeksBefore),
      statusQueries: ipcCalls.sd_playback_status - caseAStatusBefore,
    },
  );
  await screenshot("12_c24_seeking_not_started");
  const caseALiveCallsBefore = ipcCalls.sd_live;
  const caseALiveBefore = engineServer.modeOf(liveStreamId);
  await click('[data-testid="sd-live"]');
  const caseAClosed = await drawerGone(8000);
  const caseAEngineLive = engineServer.playbackStateOf(liveStreamId);
  check(
    "C24-A: return-to-live stays armed and sends exactly one sd_live (the old live picture remains)",
    caseAClosed &&
      caseALiveBefore === "playback" &&
      ipcCalls.sd_live === caseALiveCallsBefore + 1 &&
      engineServer.modeOf(liveStreamId) === "live" &&
      caseAEngineLive.playback === false &&
      caseAEngineLive.positionOffsetMs === null,
    { closed: caseAClosed, liveCalls: ipcCalls.sd_live - caseALiveCallsBefore, engine: caseAEngineLive },
  );
  engineServer.clearBehaviors();

  // ---- C24-B: recording is playing, but the renderer's replacement request is rejected ----
  await reloadToOneTile();
  engineServer.setSeekOutcome(liveStreamId, "playing");
  engineServer.setBehavior(liveStreamId, "playback", "reject");
  const caseBTarget = BASE + 670_000;
  const caseBConsumerStart = engineServer.eventsFor(liveStreamId).length;
  const caseBConsoleBefore = evidence.console.errors.length;
  const caseBStatusBefore = ipcCalls.sd_playback_status;
  const caseBSeekBefore = ipcCalls.sd_seek;
  await reopenOneTileDrawer();
  await dragSlider(caseBTarget, true);
  const caseBUi = await waitSdFailureClassified(caseBStatusBefore);
  const caseBEngine = engineServer.playbackStateOf(liveStreamId);
  const caseBAfter = await tileState();
  const caseBFramesA = caseBAfter.diagnostics?.frames ?? 0;
  await sleep(800);
  const caseBFramesB = (await tileState()).diagnostics?.frames ?? 0;
  // The renderer's rejected request must not have received a recorded frame: the producer is
  // playing engine-side, but this consumer's transport was refused. That is the exact split
  // C24-B models, and the status reply above reports only the producer.
  const caseBMedia = engineServer.eventsFor(liveStreamId).slice(caseBConsumerStart);
  check(
    "C24-B: playback=true/seeking=false keeps the 'camera started playback, picture swap failed' copy and the confirmed position",
    caseBUi?.open === true &&
      caseBUi?.message?.includes("摄像头已开始回放，但画面切换失败") === true &&
      caseBUi?.message?.includes("摄像头没有从该位置开始回放") === false &&
      caseBUi?.status?.startsWith("回放中") === true &&
      caseBUi?.playhead === true &&
      caseBUi?.accepted !== null &&
      caseBUi?.accepted !== "—" &&
      caseBUi?.liveButton === true &&
      caseBUi?.retrySwap === false &&
      ipcCalls.sd_playback_status === caseBStatusBefore + 1 &&
      ipcCalls.sd_seek === caseBSeekBefore + 1 &&
      ipcCalls.sdSeekTargets[ipcCalls.sdSeekTargets.length - 1] === caseBTarget &&
      caseBEngine.active === true &&
      caseBEngine.playback === true &&
      caseBEngine.seeking === false &&
      caseBEngine.positionOffsetMs === 0 &&
      caseBAfter.displayed?.width === 320 &&
      caseBAfter.diagnostics?.phase === "ready" &&
      caseBFramesB > caseBFramesA &&
      caseBMedia.some((entry) => entry.event === "open" && entry.mode === "playback") &&
      !caseBMedia.some((entry) => entry.event === "first_bytes" && entry.mode === "playback"),
    {
      ui: caseBUi,
      engine: caseBEngine,
      display: caseBAfter.displayed,
      phase: caseBAfter.diagnostics?.phase,
      frames: [caseBFramesA, caseBFramesB],
      seeks: ipcCalls.sdSeekTargets.slice(caseBSeekBefore),
      statusQueries: ipcCalls.sd_playback_status - caseBStatusBefore,
      media: caseBMedia,
    },
  );
  await screenshot("13_c24_playing_swap_failed");
  const caseBLiveCallsBefore = ipcCalls.sd_live;
  await click('[data-testid="sd-live"]');
  const caseBClosed = await drawerGone(8000);
  const caseBEngineLive = engineServer.playbackStateOf(liveStreamId);
  check(
    "C24-B: leaving the failed swap returns to live once and the engine producer is live again",
    caseBClosed &&
      ipcCalls.sd_live === caseBLiveCallsBefore + 1 &&
      engineServer.modeOf(liveStreamId) === "live" &&
      caseBEngineLive.playback === false &&
      caseBEngineLive.positionOffsetMs === null,
    { closed: caseBClosed, liveCalls: ipcCalls.sd_live - caseBLiveCallsBefore, engine: caseBEngineLive },
  );
  // The deliberately rejected replacement request makes Edge log one 503 resource error. It is
  // part of C24-B's fixture, so move it to the expected list instead of hiding a broad class of
  // failures; every other console error still fails the final check.
  await sleep(500);
  const caseBErrors = evidence.console.errors.splice(caseBConsoleBefore);
  const expectedCaseBErrors = caseBErrors.filter((text) => /status of 503/.test(text));
  const unexpectedCaseBErrors = caseBErrors.filter((text) => !/status of 503/.test(text));
  evidence.console.errors.push(...unexpectedCaseBErrors);
  evidence.console.expected.push(...expectedCaseBErrors);
  check(
    "C24-B: the deliberate replacement rejection is the only console error it caused",
    expectedCaseBErrors.length === 1 && unexpectedCaseBErrors.length === 0,
    { expected: expectedCaseBErrors, unexpected: unexpectedCaseBErrors },
  );
  engineServer.clearBehaviors();

  // ================================================================ C25: definite seek failures
  // The engine's bounded two-step seek decides two failures itself, closes the camera client and
  // then restores the pre-seek playback flags when it answers:
  //  * 504 `playback_start_timeout` — the camera did not start playback even at the start of
  //    the recording;
  //  * 422 `playback_position_timeout` — playback started, but the chosen position never
  //    delivered a recording keyframe.
  // The drawer must name the reason, make no status guess, start no decoder replacement, and
  // close without sending a cleanup `sd_live`. On the real engine the camera client is closed and
  // go2rtc re-dials inside the same stream: the consumer response does not end, no new
  // ftyp/moov arrives and the tile keeps its frozen last frame until live frames return (C17
  // stall chip if the freeze crosses 12 s). This synthetic engine does not close its media stream
  // on the scripted IPC failure, so its frames keep advancing; the checks below therefore only
  // prove that the renderer issues no extra request, not how a real tile recovers.
  const runDefiniteSeekFailure = async ({ reason, expected, forbidden, screenshotName, target }) => {
    await reloadToOneTile();
    await reopenOneTileDrawer();
    backend.setSdSeekFailure({
      code: "invalid_argument",
      detail: { field: "sd", reason },
    });
    const seeksBefore = ipcCalls.sd_seek;
    const statusBefore = ipcCalls.sd_playback_status;
    const liveBefore = ipcCalls.sd_live;
    await dragSlider(target, true);
    const ui = await waitSdDefiniteFailure(expected);
    const after = await tileState();
    const framesA = after.diagnostics?.frames ?? 0;
    await sleep(800);
    const framesB = (await tileState()).diagnostics?.frames ?? 0;
    check(
      `C25: ${reason} is a definite failure with its own message, no status query, no replacement, and the harness does not model the post-failure camera re-dial (frames keep advancing)`,
      ui?.open === true &&
        ui?.message?.includes(expected) === true &&
        ui?.message?.includes("画面恢复可能需要几秒") === true &&
        ui?.message?.includes(forbidden) === false &&
        ui?.status === "实时" &&
        ui?.accepted === "—" &&
        ui?.playhead === false &&
        ui?.liveButton === false &&
        ui?.retrySwap === false &&
        ui?.seekDisabled === false &&
        ui?.closeDisabled === false &&
        ipcCalls.sd_seek === seeksBefore + 1 &&
        ipcCalls.sdSeekTargets[ipcCalls.sdSeekTargets.length - 1] === target &&
        ipcCalls.sd_playback_status === statusBefore &&
        engineServer.modeOf(liveStreamId) === "live" &&
        engineServer.activeOf(liveStreamId) === 1 &&
        after.displayed?.width === 320 &&
        after.diagnostics?.phase === "ready" &&
        framesB > framesA,
      {
        ui,
        display: after.displayed,
        phase: after.diagnostics?.phase,
        frames: [framesA, framesB],
        seeks: ipcCalls.sdSeekTargets.slice(seeksBefore),
        statusQueries: ipcCalls.sd_playback_status - statusBefore,
        engine: { mode: engineServer.modeOf(liveStreamId), active: engineServer.activeOf(liveStreamId) },
      },
    );
    await screenshot(screenshotName);
    await click('[data-testid="sd-close"]');
    const closed = await drawerGone(8000);
    check(
      `C25: closing after ${reason} sends no sd_live (the engine already closed its camera client and restored the live flags)`,
      closed && ipcCalls.sd_live === liveBefore,
      { closed, liveCalls: ipcCalls.sd_live - liveBefore },
    );
    backend.setSdSeekFailure(null);
  };

  await runDefiniteSeekFailure({
    reason: "playback_start_timeout",
    expected: "摄像头没有开始回放（即使从这段录像的开头）",
    forbidden: "摄像头已从这段录像的开头开始回放，但无法跳到所选位置",
    screenshotName: "14_c25_playback_start_timeout",
    target: BASE + 680_000,
  });
  await runDefiniteSeekFailure({
    reason: "playback_position_timeout",
    expected: "摄像头已从这段录像的开头开始回放，但无法跳到所选位置",
    forbidden: "摄像头没有开始回放（即使从这段录像的开头）",
    screenshotName: "15_c25_playback_position_timeout",
    target: BASE + 690_000,
  });

  // ---- C23/R1: live acknowledged with a playing tile → drawer closes at once ------------
  // Owner's 2026-12-11 09:17 run: `sd live accepted`, the camera then sent no media on the
  // current connection, the engine re-dialled (live came back through the OLD decoder) while the
  // renderer's replacement waited 10 s for a first frame that never came and failed with
  // `start_timeout` — yet the drawer said "已返回实时，但画面切换失败" although the picture was
  // already live, and the user had waited for a swap that was not needed. The new contract: with
  // a playing, ready tile the drawer closes the moment `sd_live` is acknowledged and the failed
  // background swap is diagnostics only. The synthetic engine reproduces the 10 s timeout with
  // the "hang" behaviour: the existing picture keeps playing while the replacement never gets
  // response headers. (The not-playing variant of the old C20-F3 contract is covered at the
  // store level in apps/web/tests/sd-live-return.spec.ts and sd-replacement-f3.spec.ts; the
  // harness cannot express it because any tile action on a drawer tile closes the drawer first.)
  await reloadToOneTile();
  await reopenOneTileDrawer();
  await dragSlider(BASE + 640_000, true);
  await waitDisplayedWidth(480, 20000);
  const liveCallsBefore = ipcCalls.sd_live;
  const f3Before = await tileState();
  const f3BeforePlaying = await cdp.evaluate(
    `document.querySelector('[data-testid="tile-0"]')?.classList.contains('tile--playing') ?? false`,
  );
  engineServer.setBehavior(liveStreamId, "live", "hang");
  const f3ClickedAt = Date.now();
  await click('[data-testid="sd-live"]');
  const f3Closed = await drawerGone(8000);
  const f3CloseMs = Date.now() - f3ClickedAt;
  const f3AfterClose = await cdp.evaluate(`(() => ({
    drawer: Boolean(document.querySelector('[data-testid="sd-drawer"]')),
    error: (document.querySelector('[data-testid="sd-message"]')?.textContent ?? "").trim() || null,
    retrySwap: Boolean(document.querySelector('[data-testid="sd-retry-swap"]')),
    liveButton: Boolean(document.querySelector('[data-testid="sd-live"]')),
  }))()`);
  check(
    "C23-R1: after an acknowledged return to live with a playing tile the drawer closes at once (no failed-return error) and sd_live is sent once",
    f3Before.displayed?.width === 480 &&
      f3Before.diagnostics?.phase === "ready" &&
      f3BeforePlaying &&
      f3Closed &&
      f3CloseMs < 5000 &&
      ipcCalls.sd_live === liveCallsBefore + 1 &&
      !f3AfterClose.drawer &&
      f3AfterClose.error === null &&
      !f3AfterClose.retrySwap &&
      !f3AfterClose.liveButton,
    { drawer: f3AfterClose, closeMs: f3CloseMs, liveCalls: ipcCalls.sd_live - liveCallsBefore, before: f3Before.diagnostics, playing: f3BeforePlaying },
  );
  await screenshot("11_review_c23_live_swap_background");
  // The background swap reaches its 10 s bound and fails while the tile keeps its picture; the
  // failed candidate must release its extra consumer and the temporary MSE reservation.
  const f3SwapDeadline = Date.now() + 14000;
  let f3Swap = null;
  while (Date.now() < f3SwapDeadline) {
    f3Swap = await tileState();
    if (f3Swap.diagnostics?.lastReplacement === "failed" && f3Swap.diagnostics?.phase === "ready") break;
    await sleep(250);
  }
  const f3FramesA = (await tileState()).diagnostics?.frames ?? 0;
  await sleep(800);
  const f3End = await tileState();
  const f3FramesB = f3End.diagnostics?.frames ?? 0;
  engineServer.clearBehaviors();
  check(
    "C23-R1: the tile keeps its picture while the failed background swap releases its consumer and MSE slot (diagnostics only)",
    f3Swap?.diagnostics?.lastReplacement === "failed" &&
      f3Swap?.diagnostics?.phase === "ready" &&
      f3End.displayed?.width === f3Before.displayed?.width &&
      f3End.diagnostics?.phase === "ready" &&
      f3FramesB > f3FramesA &&
      f3End.slots === f3Before.slots &&
      f3End.replacementSlots === 0 &&
      engineServer.activeOf(liveStreamId) === 1,
    {
      swap: f3Swap?.diagnostics,
      end: f3End.displayed,
      slots: [f3Before.slots, f3End.slots],
      replacementSlots: f3End.replacementSlots,
      frames: [f3FramesA, f3FramesB],
      active: engineServer.activeOf(liveStreamId),
    },
  );

  // ---- C23-R01: the replacement reservation is global per engine origin -----------------
  // Reviewer probe (C23-review/renderer-probes/run.log line 11): with tile A's closed-drawer
  // return-to-live still attaching, a seek on tile B was sent immediately, the engine entered
  // playback, and B's replacement was then refused by the single above-budget reservation —
  // surfacing `sd.replaceBusy` after the seek had already been applied. The fixed store waits
  // for the whole background queue (any tile) before sending `sd_seek`, so B's picture swaps
  // once A's swap has settled.
  await reloadToOneTile();
  await click('[data-testid="grid-size-four"]');
  await waitPage(cdp, `document.querySelectorAll('[data-testid="camera-grid"] .tile').length === 4`, 10000, "four tiles for C23-R01");
  const r01TilesLive = await waitPageSoft(
    cdp,
    `(() => {
      const d0 = window.__CAMDECK_E2E__?.[0] ?? null;
      const d1 = window.__CAMDECK_E2E__?.[1] ?? null;
      return Boolean(d0 && d1 && d0.phase === 'ready' && d0.videoWidth === 320 && d1.phase === 'ready' && d1.videoWidth === 320);
    })()`,
    30000,
    "two review tiles live",
  );
  await sleep(400);
  // A (tile 0) plays back, then returns to live while its picture is showing: the drawer closes
  // and A's decoder refresh holds the global replacement reservation (hung live fetch).
  await click('[data-testid="tile-sd-0"]');
  await waitPage(cdp, `Boolean(document.querySelector('[data-testid="sd-position"]'))`, 10000, "A timeline");
  await dragSlider(BASE + 650_000, true);
  const r01AActive = await waitPageSoft(
    cdp,
    `(() => window.__CAMDECK_E2E__?.[0]?.videoWidth === 480)()`,
    20000,
    "A playing back",
  );
  engineServer.setBehavior(liveStreamId, "live", "hang");
  await click('[data-testid="sd-live"]');
  const r01Awaiting = await waitPageSoft(
    cdp,
    `(() => !document.querySelector('[data-testid="sd-drawer"]') && window.__CAMDECK_MSE_REPLACEMENTS__(${JSON.stringify(ENGINE_ORIGIN)}) === 1)()`,
    8000,
    "A closed with its background swap holding the reservation",
  );
  const r01SeeksBefore = ipcCalls.sd_seek;
  // B (tile 1) seeks while A's swap is attaching: the store must wait, not send `sd_seek`.
  await click('[data-testid="tile-sd-1"]');
  await waitPage(cdp, `Boolean(document.querySelector('[data-testid="sd-position"]'))`, 10000, "B timeline");
  await dragSlider(BASE + 651_000, true);
  await sleep(1200);
  const r01Waiting = await cdp.evaluate(`(() => ({
    seeking: Boolean(document.querySelector('[data-testid="sd-seeking"]')),
    error: (document.querySelector('[data-testid="sd-message"]')?.textContent ?? "").trim() || null,
    width: window.__CAMDECK_E2E__?.[1]?.videoWidth ?? null,
    replacementSlots: window.__CAMDECK_MSE_REPLACEMENTS__(${JSON.stringify(ENGINE_ORIGIN)}),
  }))()`);
  check(
    "C23-R01: a seek on another tile waits for the closed drawer's in-flight swap instead of racing the global reservation",
    r01TilesLive &&
      r01AActive &&
      r01Awaiting &&
      ipcCalls.sd_seek === r01SeeksBefore &&
      r01Waiting.error === null &&
      r01Waiting.seeking &&
      r01Waiting.width === 320 &&
      r01Waiting.replacementSlots === 1,
    { awaiting: r01Awaiting, active: r01AActive, seeks: ipcCalls.sd_seek - r01SeeksBefore, waiting: r01Waiting },
  );
  // A's swap times out; B's queued seek is then sent exactly once and B's picture swaps.
  const r01Deadline = Date.now() + 20000;
  let r01End = null;
  while (Date.now() < r01Deadline) {
    r01End = await cdp.evaluate(`(() => {
      const d0 = window.__CAMDECK_E2E__?.[0] ?? null;
      return {
        aFailed: Boolean(d0 && d0.lastReplacement === 'failed' && !d0.replacing),
        bWidth: window.__CAMDECK_E2E__?.[1]?.videoWidth ?? null,
        error: (document.querySelector('[data-testid="sd-message"]')?.textContent ?? "").trim() || null,
        replacementSlots: window.__CAMDECK_MSE_REPLACEMENTS__(${JSON.stringify(ENGINE_ORIGIN)}),
      };
    })()`);
    r01End.seeks = ipcCalls.sd_seek - r01SeeksBefore;
    if (r01End.aFailed && r01End.bWidth === 480 && r01End.seeks === 1) break;
    await sleep(250);
  }
  engineServer.clearBehaviors();
  await sleep(600);
  const r01Final = await cdp.evaluate(`(() => ({
    bWidth: window.__CAMDECK_E2E__?.[1]?.videoWidth ?? null,
    error: (document.querySelector('[data-testid="sd-message"]')?.textContent ?? "").trim() || null,
    replacementSlots: window.__CAMDECK_MSE_REPLACEMENTS__(${JSON.stringify(ENGINE_ORIGIN)}),
  }))()`);
  check(
    "C23-R01: the queued seek is sent exactly once after A's swap and B's picture swaps without sd.replaceBusy",
    r01End?.aFailed === true &&
      r01End?.seeks === 1 &&
      r01Final.bWidth === 480 &&
      r01Final.error === null &&
      r01Final.replacementSlots === 0,
    { end: r01End, final: r01Final },
  );
  await screenshot("12_review_c23_global_reservation");
  if ((await drawerUiState()).open) {
    await click('[data-testid="sd-close"]');
    await drawerGone(15000);
  }
  await click('[data-testid="grid-size-one"]');
  await sleep(600);

  check(
    "no external network request was made (loopback app + engine only)",
    evidence.network.external.length === 0,
    evidence.network.external,
  );
  // C24-B's deliberately rejected replacement request logs exactly one 503 resource error and
  // was moved to `console.expected`; anything else here is unexpected.
  const unexpectedConsole = evidence.console.errors;
  check(
    "the renderer logged no unexpected console errors during the run",
    unexpectedConsole.length === 0,
    unexpectedConsole.slice(0, 5),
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
