#!/usr/bin/env node
/**
 * C18 — 1-up tile layout harness (real renderer, synthetic media, no mock DOM).
 *
 * ## What this drives
 *
 * The **production web bundle** (`apps/web/dist`) is served over loopback in front of the
 * repo's synthetic `POST /api/ipc` backend (the same mock the C07 harness uses) and rendered
 * by **headless Edge/Chromium over CDP**. The tiles really play: the harness runs a tiny
 * loopback "engine" that serves a **synthetic H.264 fMP4** (ffmpeg `testsrc2`, no camera, no
 * room, no real frame) at the origin the core announces, so the real controller, the real
 * MSE session and the real CSS decide the layout. Nothing is mocked inside the DOM.
 *
 * ## What it proves (per grid and window size)
 *
 * The owner's 1-up defects were geometric: `.tile__video` was `position: absolute; inset: 0`
 * as a direct child of the `.tile`, so the picture owned the whole tile — the header floated
 * on the video's own letterbox band, the toolbar was painted over the picture, the camera's
 * burned-in timestamp/OSD reached into the header row and the bottom letterbox band was the
 * tile's unused height.
 *
 * For every captured state the harness measures the real boxes and asserts:
 *
 *  * 1-up: `stage` is a normal-flow row between `head` and `foot`, and the `<video>` box is
 *    the stage box — never the tile box (`video.height <= tile.height - head.height - foot.height`),
 *    so the picture starts below the header (no OSD/timestamp collision) and above the
 *    toolbar;
 *  * 1-up: the aspect-fit picture is centred inside the stage (symmetric bands), i.e. there
 *    is no chrome-sized dead band;
 *  * 4/9-up: the stage is still the absolute overlay those grids already had (the picture
 *    covers the tile, chrome on top) — the fix must not restyle them;
 *  * every grid: chrome is hit-testable at its own place, and the existing test ids, roles,
 *    keyboard grid shortcuts and mute action still work.
 *
 * ## Before/after
 *
 * `--web-dist` is a parameter, so the same assertions run against the pre-fix bundle
 * (base commit `cb3039a`, built in a separate worktree): the run still captures the real
 * screenshots and records the measured geometry, then exits non-zero because the invariant
 * fails. That is the before/after evidence; see `.agent-local/evidence/C18/`.
 *
 * Usage:
 *   node scripts/ui/c18_tile_layout.mjs --web-dist apps/web/dist \
 *        --outdir <dir> --label after [--keep]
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
  outdir: resolve(REPO_ROOT, "..", "..", ".agent-local", "evidence", "C18", "run"),
  label: "after",
  edge: "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  ffmpeg: existsSync("C:\\ProgramData\\chocolatey\\bin\\ffmpeg.exe")
    ? "C:\\ProgramData\\chocolatey\\bin\\ffmpeg.exe"
    : "ffmpeg",
  // Deliberately NOT 39201: that port is the mock backend's documented sentinel
  // (`MOCK_ENGINE_PORT`), which the store refuses to dial. This is a real local media origin.
  "engine-port": 39202,
  "media-dir": resolve(tmpdir(), "camdeck-c18-media"),
  /** Debug/evidence helper: only run scenarios whose name contains this substring. */
  filter: "",
  keep: false,
};
for (let index = 2; index < process.argv.length; index += 1) {
  const flag = process.argv[index];
  if (!flag.startsWith("--")) throw new Error(`unexpected argument ${flag}`);
  const name = flag.slice(2);
  if (name in args && typeof args[name] === "boolean") args[name] = true;
  else if (name === "engine-port") args[name] = Number(process.argv[++index]);
  else if (name in args) args[name] = process.argv[++index];
  else throw new Error(`unknown argument ${flag}`);
}

const log = (message) => process.stdout.write(`[c18-layout] ${message}\n`);

// ------------------------------------------------------------------ assertions

const results = [];
function check(name, passed, detail) {
  results.push({ name, passed: Boolean(passed), detail: detail ?? null });
  log(`${passed ? "PASS" : "FAIL"} ${name}${detail !== undefined ? ` — ${JSON.stringify(detail)}` : ""}`);
  return Boolean(passed);
}

// ------------------------------------------------------------------ window sizes

/** `min_inner_size` in `apps/desktop/src-tauri/src/main.rs` is 960x640. */
const MIN_WINDOW = { width: 960, height: 640 };
const DEFAULT_WINDOW = { width: 1360, height: 860 };
const SIZES = [
  { name: "desktop", width: DEFAULT_WINDOW.width, height: DEFAULT_WINDOW.height },
  { name: "minimum", width: MIN_WINDOW.width, height: MIN_WINDOW.height },
  { name: "narrow", width: MIN_WINDOW.width, height: 900 },
  { name: "tall", width: MIN_WINDOW.width, height: 1180 },
];
const GRIDS = [
  { name: "one", capacity: 1 },
  { name: "four", capacity: 4 },
  { name: "nine", capacity: 9 },
];

// ------------------------------------------------------------------ static server + CSP

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".ico": "image/x-icon",
};

/**
 * Mirrors the Rust `build_csp`: the frozen ADR-0004 §3.8.1 source list plus the exact
 * runtime app origin and the exact synthetic engine origin (never a wildcard). The harness
 * also asserts the served policy equals this string, so the evidence run cannot silently
 * weaken the frozen contract.
 */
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
    server.listen(0, "127.0.0.1", () => resolveServer({ server, port: server.address().port }));
  });
}

// ------------------------------------------------------------------ synthetic media engine

/** Encodes a 5 minute 320x180 baseline H.264 fMP4. Synthetic test pattern only. */
function generateSyntheticMedia(mediaDir) {
  mkdirSync(mediaDir, { recursive: true });
  const path = join(mediaDir, "c18-synthetic-h264.mp4");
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
      "testsrc2=size=320x180:rate=10",
      "-t",
      "300",
      "-c:v",
      "libx264",
      "-preset",
      "ultrafast",
      // The mock backend announces `avc1.42E01E` (baseline, level 3.0); the payload must be
      // decodable under exactly that MIME or MSE would reject it.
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
 * The loopback media origin the core announces. Serves the synthetic fMP4 on the exact
 * player path (`/api/stream.mp4?src=<streamId>`) with the same exact-origin CORS posture the
 * Rust engine uses (the page origin is passed per request via `originRef`).
 */
function startSyntheticEngine({ mediaPath, port, originRef }) {
  const media = readFileSync(mediaPath);
  const server = createServer((req, res) => {
    // A teardown aborts the media GET; an EPIPE on the closed socket is expected, not a run
    // failure.
    req.on("error", () => {});
    res.on("error", () => {});
    const pageOrigin = originRef.value;
    const cors = {
      "Access-Control-Allow-Origin": pageOrigin ?? "null",
      "Access-Control-Allow-Methods": "GET, OPTIONS",
      "Access-Control-Allow-Headers": "X-CamDeck-Capability, Content-Type",
      "Access-Control-Allow-Credentials": "false",
      "Access-Control-Max-Age": "600",
      "Vary": "Origin",
    };
    if (req.method === "OPTIONS") {
      res.writeHead(204, cors);
      res.end();
      return;
    }
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    if (url.pathname === "/api/webrtc") {
      // The player has one permitted WebRTC fallback. This synthetic engine only offers the
      // MSE stream, so it refuses the signalling exchange with a clean, documented 200 that
      // is not SDP (`not_sdp`): the controller treats that as a transient `webrtc_` error and
      // reconnects over MSE. A 404 would be logged by the browser as a failed resource and
      // would make the console-error audit meaningless.
      webrtcRefusals.push({ method: req.method, src: url.searchParams.get("src") });
      res.writeHead(200, {
        ...cors,
        "Content-Type": "text/plain; charset=utf-8",
        "Cache-Control": "no-store",
        "X-CamDeck-Synthetic-Media": "c18-layout-harness: webrtc not offered",
      });
      res.end("synthetic-c18-engine: this harness serves MSE only (no WebRTC answer)\n");
      return;
    }
    if (url.pathname !== "/api/stream.mp4") {
      engineUnknownPaths.push({ path: url.pathname, method: req.method });
      res.writeHead(404, { ...cors, "Content-Type": "text/plain" }).end("not found");
      return;
    }
    // A live stream, not a download: the body is sent without a length and the response is
    // deliberately never ended, exactly like the engine's unbounded `/api/stream.mp4`
    // consumer. Ending it would make the player reopen the reader and re-append from t=0,
    // which is an artefact of the harness, not of the app.
    res.writeHead(200, {
      ...cors,
      "Content-Type": 'video/mp4; codecs="avc1.42E01E"',
      "Cache-Control": "no-store",
      "X-CamDeck-Synthetic-Media": "c18-layout-harness",
    });
    res.write(media);
    req.on("close", () => {
      try {
        res.destroy();
      } catch {
        /* already gone */
      }
    });
  });
  return new Promise((resolveServer, reject) => {
    server.once("error", reject);
    server.listen(port, "127.0.0.1", () => resolveServer({ server, port }));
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
    await sleep(150);
  }
  throw new Error(`page condition not met: ${label}`);
}

// ------------------------------------------------------------------ page measurements

/**
 * Measures one grid state in the live page. Every number is a real `getBoundingClientRect`
 * from Chromium's layout of the production component tree.
 */
function measureExpression(capacity) {
  return `(() => {
    const round = (value) => Math.round(value * 100) / 100;
    const rect = (el) => {
      if (!el) return null;
      const box = el.getBoundingClientRect();
      return {
        left: round(box.left), top: round(box.top), right: round(box.right),
        bottom: round(box.bottom), width: round(box.width), height: round(box.height),
      };
    };
    const hit = (x, y) => {
      const el = document.elementFromPoint(x, y);
      if (!el) return null;
      const tile = el.closest('[data-testid^="tile-"]');
      return {
        tag: el.tagName.toLowerCase(),
        className: typeof el.className === 'string' ? el.className : '',
        inHead: Boolean(el.closest('.tile__head')),
        inFoot: Boolean(el.closest('.tile__foot')),
        inTile: Boolean(el.closest('.tile')),
        tileId: tile ? tile.getAttribute('data-testid') : null,
      };
    };
    const tiles = [];
    for (let index = 0; index < ${capacity}; index += 1) {
      const tileEl = document.querySelector('[data-testid="tile-' + index + '"]');
      const head = tileEl ? tileEl.querySelector('.tile__head') : null;
      const stage = tileEl ? tileEl.querySelector('.tile__stage') : null;
      const video = tileEl ? tileEl.querySelector('[data-testid="tile-video-' + index + '"]') : null;
      const foot = tileEl ? tileEl.querySelector('.tile__foot') : null;
      const videoRect = rect(video);
      const stageRect = rect(stage);
      const headRect = rect(head);
      const picture = (() => {
        if (!video || !videoRect || !video.videoWidth || !videoRect.width) return null;
        const scale = Math.min(videoRect.width / video.videoWidth, videoRect.height / video.videoHeight);
        const width = video.videoWidth * scale;
        const height = video.videoHeight * scale;
        return {
          width: round(width), height: round(height),
          bandLeft: round((videoRect.width - width) / 2),
          bandRight: round((videoRect.width - width) / 2),
          bandTop: round((videoRect.height - height) / 2),
          bandBottom: round((videoRect.height - height) / 2),
          aspect: round(video.videoWidth / video.videoHeight),
        };
      })();
      tiles.push({
        index,
        testId: tileEl ? tileEl.getAttribute('data-testid') : null,
        role: tileEl ? tileEl.getAttribute('role') : null,
        tabIndex: tileEl ? tileEl.getAttribute('tabindex') : null,
        phase: tileEl
          ? (tileEl.querySelector('[data-testid="tile-phase-' + index + '"]')?.textContent ?? '').trim()
          : '',
        phaseTestId: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-phase-' + index + '"]')),
        playing: Boolean(tileEl && tileEl.classList.contains('tile--playing')),
        hasDevice: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-remove-' + index + '"]')),
        muted: tileEl
          ? (tileEl.querySelector('[data-testid="tile-mute-' + index + '"]')?.getAttribute('aria-pressed') ?? null)
          : null,
        controls: {
          mute: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-mute-' + index + '"]')),
          fullscreen: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-fullscreen-' + index + '"]')),
          remove: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-remove-' + index + '"]')),
          snapshot: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-snapshot-' + index + '"]')),
        },
        media: video
          ? {
              src: video.currentSrc ? 'blob' : (video.getAttribute('src') || null),
              readyState: video.readyState,
              currentTime: round(video.currentTime),
              videoWidth: video.videoWidth,
              videoHeight: video.videoHeight,
              display: getComputedStyle(video).display,
              objectFit: getComputedStyle(video).objectFit,
            }
          : null,
        rects: {
          tile: rect(tileEl),
          head: headRect,
          stage: stageRect,
          video: videoRect,
          foot: rect(foot),
        },
        picture,
        hitTest: headRect
          ? hit(headRect.left + headRect.width / 2, headRect.top + headRect.height / 2)
          : null,
        footHitTest: tileEl && tileEl.querySelector('.tile__foot')
          ? hit(
              tileEl.querySelector('.tile__foot').getBoundingClientRect().left +
                tileEl.querySelector('.tile__foot').getBoundingClientRect().width / 2,
              tileEl.querySelector('.tile__foot').getBoundingClientRect().top +
                tileEl.querySelector('.tile__foot').getBoundingClientRect().height / 2,
            )
          : null,
      });
    }
    return {
      viewport: { width: window.innerWidth, height: window.innerHeight },
      tileCount: document.querySelectorAll('[data-testid="camera-grid"] .tile').length,
      // Renderer-side diagnostics: the player trace (bounded) and the per-tile controller
      // snapshot. Both are the app's own diagnostic surfaces; no tokens, no media frames.
      openLog: (window.__CAMDECK_OPEN_LOG__ ?? []).slice(-40),
      diagnostics: Object.values(window.__CAMDECK_E2E__ ?? {}).map((entry) => ({
        tile: entry.tile,
        streamId: entry.streamId,
        transport: entry.transport,
        frames: entry.frames,
        firstFrameMs: entry.firstFrameMs,
        lastError: entry.lastError,
        opens: entry.opens,
        opensOk: entry.opensOk,
        reconnectAttempts: entry.reconnectAttempts,
        readerReopens: entry.readerReopens,
        mediaSourceCreations: entry.mediaSourceCreations,
        videoWidth: entry.videoWidth,
        videoHeight: entry.videoHeight,
      })),
      gridClass: document.querySelector('[data-testid="camera-grid"]')?.className ?? null,
      gridButtons: [...document.querySelectorAll('[data-testid^="grid-size-"]')].map((el) => ({
        testId: el.getAttribute('data-testid'),
        pressed: el.getAttribute('aria-pressed'),
        text: (el.textContent ?? '').trim(),
      })),
      tiles,
    };
  })()`;
}

// ------------------------------------------------------------------ main

const evidence = {
  startedAt: new Date().toISOString(),
  label: args.label,
  mode: "headless-edge-cdp + synthetic loopback H.264 engine + mock IPC backend",
  webDist: resolve(args["web-dist"]),
  engineOrigin: `http://127.0.0.1:${args["engine-port"]}`,
  screenshots: [],
  scenarios: [],
  assertions: results,
  console: { errors: [], warnings: [] },
  network: { external: [], engineRequests: 0 },
  csp: null,
};

let edge = null;
let staticServer = null;
let engineServer = null;
let backend = null;
let cdp = null;
let userDataDir = null;
const originRef = { value: null };
const ENGINE_PORT = args["engine-port"];
const engineUnknownPaths = [];
const webrtcRefusals = [];

function sha256(buffer) {
  return createHash("sha256").update(buffer).digest("hex");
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
  for (const server of [staticServer, engineServer]) {
    if (server) await new Promise((done) => server.close(done));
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

  // ---- synthetic media and the loopback engine origin ---------------------------------
  const mediaPath = generateSyntheticMedia(resolve(args["media-dir"]));
  const media = readFileSync(mediaPath);
  evidence.media = {
    path: mediaPath,
    sha256: sha256(media),
    bytes: media.length,
    kind: "ffmpeg testsrc2 320x180 10fps baseline H.264 fragmented MP4 (synthetic; not a camera)",
  };
  check(
    "the media served to the renderer is the synthetic test pattern, not a captured frame",
    media.length > 1024 && existsSync(mediaPath),
    { bytes: media.length, sha256: evidence.media.sha256 },
  );

  const started = await startSyntheticEngine({ mediaPath, port: ENGINE_PORT, originRef });
  engineServer = started.server;
  log(`synthetic engine ${evidence.engineOrigin}`);

  // ---- mock IPC backend, with the engine port the mock reports ------------------------
  // The stock mock backend announces its sentinel port 39201, which the store deliberately
  // refuses to dial ("never dialed" mock build). This run announces the real local synthetic
  // media origin instead, so the shipping player path runs against synthetic media.
  backend = createMockBackend({ scenario: "ready" });
  const mockHandle = backend.handle.bind(backend);
  backend.handle = (command, payload = {}) => {
    if (command === "engine_status") {
      return { ok: true, data: { state: "ready", reason: null, port: ENGINE_PORT } };
    }
    if (command === "stream_open") {
      // This synthetic engine serves exactly one codec: baseline H.264 (`avc1.42E01E`).
      // A real core measures the codec from the engine, so the harness announces the same
      // measurement for every stream — including the fixture device that advertises H.265,
      // which must not negotiate an `hvc1` MediaSource against an H.264 payload.
      const answer = mockHandle(command, payload);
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
    return mockHandle(command, payload);
  };

  const { server, port } = await startStaticServer({
    webDist,
    backend,
    engineOrigin: evidence.engineOrigin,
  });
  staticServer = server;
  const origin = `http://127.0.0.1:${port}`;
  originRef.value = origin;
  backend.setOrigin(origin);
  evidence.appOrigin = origin;
  evidence.csp = buildCsp(origin, evidence.engineOrigin);
  log(`app served at ${origin}`);

  const indexResponse = await fetch(`${origin}/`, { cache: "no-store" });
  const servedCsp = indexResponse.headers.get("content-security-policy");
  check(
    "served CSP equals the frozen exact-origin list plus this synthetic engine origin",
    servedCsp === evidence.csp,
    servedCsp,
  );
  check(
    "the served document carries the same CSP in its <meta> copy",
    (await indexResponse.text()).includes(evidence.csp),
  );

  // ---- headless Edge over CDP ---------------------------------------------------------
  userDataDir = resolve(tmpdir(), `camdeck-c18-${process.pid}-${Date.now()}`);
  mkdirSync(userDataDir, { recursive: true });
  const debugPort = 9800 + Math.floor(Math.random() * 150);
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

  cdp.on("Runtime.consoleAPICalled", (params) => {
    if (params.type !== "error") return;
    const text = params.args.map((arg) => arg.value ?? arg.description ?? "").join(" ");
    evidence.console.errors.push(text);
  });
  cdp.on("Runtime.exceptionThrown", (params) => {
    evidence.console.errors.push(params.exceptionDetails?.text ?? "exception");
  });
  cdp.on("Log.entryAdded", (params) => {
    if (params.entry.level === "error") evidence.console.errors.push(params.entry.text);
  });
  cdp.on("Network.requestWillBeSent", (params) => {
    const url = params.request?.url ?? "";
    if (!url.startsWith("http")) return;
    if (url.startsWith(evidence.engineOrigin)) evidence.network.engineRequests += 1;
    else if (!url.startsWith(origin)) evidence.network.external.push(url);
  });
  cdp.on("Network.responseReceived", (params) => {
    const status = params.response?.status ?? 0;
    if (status < 400) return;
    evidence.network.failures ??= [];
    evidence.network.failures.push({
      status,
      url: params.response?.url ?? null,
      type: params.type ?? null,
    });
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

  const press = async ({ key, code, virtualKeyCode, modifiers = 0 }) => {
    const base = { key, code, windowsVirtualKeyCode: virtualKeyCode, nativeVirtualKeyCode: virtualKeyCode, modifiers };
    await cdp.send("Input.dispatchKeyEvent", { type: "keyDown", ...base });
    await cdp.send("Input.dispatchKeyEvent", { type: "keyUp", ...base });
    await sleep(400);
  };

  // ---- load the real page -------------------------------------------------------------
  // Page-side trace recorder: the app's own bounded player trace (`__CAMDECK_OPEN_LOG__`) is
  // captured as it is written, so a startup-time event cannot be evicted before the harness
  // reads it. Observer only — it does not touch the DOM or the app.
  await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
    source: `(() => {
      window.__C18_TRACE__ = [];
      let seen = 0;
      setInterval(() => {
        const log = window.__CAMDECK_OPEN_LOG__;
        if (!Array.isArray(log)) return;
        for (let index = seen; index < log.length; index += 1) {
          window.__C18_TRACE__.push({ t: Date.now(), m: log[index] });
        }
        seen = log.length;
      }, 20);
    })();`,
  });
  await cdp.send("Page.navigate", { url: `${origin}/` });
  await waitPage(
    cdp,
    `Boolean(document.querySelector('[data-testid="camera-grid"]'))`,
    30000,
    "camera grid",
  );
  await waitPage(
    cdp,
    `document.querySelectorAll('[data-testid^="device-row-"]').length > 0`,
    20000,
    "device list",
  );
  // Give the auto layout + player sessions time to reach the first decoded frame.
  await waitPage(
    cdp,
    `document.querySelectorAll('.tile--playing').length > 0`,
    45000,
    "first playing tile",
  );
  log("a tile is playing synthetic media");

  const measure = () => cdp.evaluate(measureExpression(9), 20000);

  const geometryChecksFor = (scenario, state) => {
    const label = scenario.name;
    check(
      `${label}: the grid renders the expected tile count`,
      state.tileCount === scenario.capacity,
      { tiles: state.tileCount, expected: scenario.capacity },
    );
    if (scenario.grid === "one" || scenario.focused) {
      const tile = state.tiles[0];
      const rects = tile?.rects ?? {};
      // The invariant the C18 test guards: the picture must not own the tile.
      if (!tile || !rects.head || !rects.foot || !rects.video) {
        check(`${label}: the 1-up tile has head/video/foot boxes`, false, {
          head: Boolean(rects.head),
          video: Boolean(rects.video),
          foot: Boolean(rects.foot),
        });
      } else {
        const chromeHeight = rects.head.height + rects.foot.height;
        check(
          `${label}: the 1-up picture does not cover the full tile (chrome has its own space)`,
          rects.video.height <= rects.tile.height - chromeHeight + 1,
          {
            tile: rects.tile,
            video: rects.video,
            head: rects.head,
            foot: rects.foot,
            chromeHeight: Math.round(chromeHeight * 100) / 100,
          },
        );
        check(
          `${label}: the picture starts below the header row (no OSD/timestamp collision)`,
          rects.video.top >= rects.head.bottom - 0.5,
          { videoTop: rects.video.top, headBottom: rects.head.bottom },
        );
        check(
          `${label}: the picture ends above the toolbar`,
          rects.video.bottom <= rects.foot.top + 0.5,
          { videoBottom: rects.video.bottom, footTop: rects.foot.top },
        );
        check(
          `${label}: the picture fills a real stage, not an overlay`,
          Boolean(rects.stage) &&
            Math.abs(rects.video.left - rects.stage.left) <= 1 &&
            Math.abs(rects.video.top - rects.stage.top) <= 1 &&
            Math.abs(rects.video.width - rects.stage.width) <= 1 &&
            Math.abs(rects.video.height - rects.stage.height) <= 1,
          { stage: rects.stage, video: rects.video },
        );
        check(
          `${label}: the video really plays synthetic media`,
          tile.playing === true &&
            (tile.media?.readyState ?? 0) >= 2 &&
            (tile.media?.currentTime ?? 0) > 0 &&
            (tile.media?.videoWidth ?? 0) > 0,
          tile.media,
        );
        const picture = tile.picture;
        check(
          `${label}: the aspect-fit picture is centred in the stage (no chrome-sized dead band)`,
          Boolean(picture) &&
            Math.abs(picture.bandTop - picture.bandBottom) <= 1.5 &&
            Math.abs(picture.bandLeft - picture.bandRight) <= 1.5,
          picture,
        );
        check(
          `${label}: the header is hit-testable where it is drawn (not under the picture)`,
          Boolean(tile.hitTest?.inHead),
          tile.hitTest,
        );
        check(
          `${label}: the toolbar is hit-testable where it is drawn`,
          Boolean(tile.footHitTest?.inFoot),
          tile.footHitTest,
        );
      }
    } else {
      // 4-up / 9-up must keep the multi-camera overlay look: picture covers the tile, chrome
      // is painted on top of it and stays hit-testable/legible.
      const playingTiles = state.tiles.filter((tile) => tile.playing);
      const devices = state.tiles.filter((tile) => tile.hasDevice);
      // The tile's 1px border sits outside the picture box, hence the 2px tolerance.
      const covered = playingTiles.filter(
        (tile) =>
          tile.rects.video &&
          tile.rects.tile &&
          Math.abs(tile.rects.video.width - tile.rects.tile.width) <= 2.5 &&
          Math.abs(tile.rects.video.height - tile.rects.tile.height) <= 2.5,
      );
      check(
        `${label}: the multi-camera grids keep their unchanged overlay stage`,
        playingTiles.length > 0 && covered.length === playingTiles.length,
        { covered: covered.length, playing: playingTiles.length },
      );
      check(
        `${label}: the chrome stays hit-testable above the overlay picture`,
        playingTiles.length > 0 && playingTiles.every((tile) => tile.hitTest?.inHead === true),
        playingTiles.slice(0, 2).map((tile) => tile.hitTest),
      );
      check(
        `${label}: the toolbar stays hit-testable above the overlay picture`,
        playingTiles.length > 0 && playingTiles.every((tile) => tile.footHitTest?.inFoot === true),
        playingTiles.slice(0, 2).map((tile) => tile.footHitTest),
      );
      check(
        `${label}: the multi-camera tiles still play synthetic media`,
        playingTiles.length > 0 && !state.tiles.some((tile) => /重连|Reconnect/i.test(tile.phase)),
        {
          playing: playingTiles.length,
          devices: devices.length,
          phases: state.tiles.map((tile) => tile.phase).filter(Boolean),
        },
      );
      check(
        `${label}: offline/error devices still show their honest phase`,
        state.tiles
          .filter((tile) => tile.hasDevice && !tile.playing)
          .every((tile) => tile.phase.length > 0),
        state.tiles.filter((tile) => tile.hasDevice && !tile.playing).map((tile) => tile.phase),
      );
    }
    const renderedTiles = state.tiles.filter((tile) => tile.testId !== null);
    check(
      `${label}: every rendered tile keeps its role, tab stop and chrome test ids`,
      renderedTiles.length === state.tileCount &&
        renderedTiles.every(
          (tile) =>
            tile.testId === `tile-${tile.index}` &&
            tile.role === "group" &&
            tile.tabIndex === "0" &&
            // Empty slots have no device, so the phase chip is correctly absent there.
            (!tile.hasDevice || tile.phaseTestId),
        ),
      renderedTiles.slice(0, 3).map((tile) => ({
        testId: tile.testId,
        role: tile.role,
        tabIndex: tile.tabIndex,
        phase: tile.phaseTestId,
      })),
    );
    return state;
  };

  // ---- grid x window-size matrix ------------------------------------------------------
  for (const grid of GRIDS) {
    for (const size of SIZES) {
      const scenario = {
        name: `${grid.name}-up @ ${size.name} (${size.width}x${size.height})`,
        grid: grid.name,
        capacity: grid.capacity,
        size: size.name,
        width: size.width,
        height: size.height,
      };
      log(`scenario ${scenario.name}`);
      if (args.filter && !scenario.name.includes(args.filter)) continue;
      await cdp.send("Emulation.setDeviceMetricsOverride", {
        width: size.width,
        height: size.height,
        deviceScaleFactor: 1,
        mobile: false,
      });
      const clicked = await click(`[data-testid="grid-size-${grid.name}"]`);
      check(`${scenario.name}: the grid button is present`, clicked);
      await waitPage(
        cdp,
        `document.querySelectorAll('[data-testid="camera-grid"] .tile').length === ${grid.capacity}`,
        15000,
        `${grid.capacity} tiles`,
      );
      if (grid.name === "one") {
        await waitPage(
          cdp,
          `document.querySelector('[data-testid="tile-0"]')?.classList.contains('tile--playing') === true`,
          30000,
          "1-up tile playing",
        );
      } else {
        await sleep(900);
      }
      const state = await measure();
      scenario.measurement = geometryChecksFor(scenario, state);
      evidence.scenarios.push(scenario);
      await screenshot(`${grid.name}_${size.name}`);
    }
  }

  // ---- single-tile focus (CSS focus of the same mounted tile) -------------------------
  // The focused tile is a 1-up-sized surface, so it must reserve chrome space exactly like
  // 1-up; the grid stays `four` underneath and every session is kept mounted.
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: DEFAULT_WINDOW.width,
    height: DEFAULT_WINDOW.height,
    deviceScaleFactor: 1,
    mobile: false,
  });
  await click('[data-testid="grid-size-four"]');
  await waitPage(
    cdp,
    `document.querySelector('[data-testid="tile-0"]')?.classList.contains('tile--playing') === true`,
    30000,
    "four-up tile playing before focus",
  );
  await click('[data-testid="tile-fullscreen-0"]');
  await waitPage(
    cdp,
    `document.querySelector('[data-testid="camera-grid"]')?.classList.contains('grid--focused') === true`,
    15000,
    "single-tile focus",
  );
  await sleep(500);
  {
    const scenario = {
      name: "tile focus @ desktop (1360x860)",
      grid: "one",
      capacity: 4,
      focused: true,
      size: "desktop",
      width: DEFAULT_WINDOW.width,
      height: DEFAULT_WINDOW.height,
    };
    const state = await measure();
    scenario.measurement = geometryChecksFor(scenario, state);
    evidence.scenarios.push(scenario);
    await screenshot("focus_desktop");
    const exited = await click('[data-testid="tile-fullscreen-exit"]');
    check("the focus overlay exit control still exits the focused tile", exited);
    await waitPage(
      cdp,
      `document.querySelector('[data-testid="camera-grid"]')?.classList.contains('grid--focused') === false`,
      15000,
      "focus exited",
    );
  }

  // ---- keyboard path + toolbar action still work --------------------------------------
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: DEFAULT_WINDOW.width,
    height: DEFAULT_WINDOW.height,
    deviceScaleFactor: 1,
    mobile: false,
  });
  await click('[data-testid="grid-size-one"]');
  // The app's documented map (apps/web/src/lib/keyboard.ts): Ctrl+1 = 1-up, Ctrl+2 = 4-up,
  // Ctrl+3 = 9-up, Ctrl+4 = 16-up (deferred, inert in this build).
  await press({ key: "2", code: "Digit2", virtualKeyCode: 50, modifiers: 2 });
  const afterCtrl2 = await cdp.evaluate(
    `document.querySelector('[data-testid="grid-size-four"]')?.getAttribute('aria-pressed')`,
  );
  check("Ctrl+2 still switches to the four grid from 1-up", afterCtrl2 === "true", afterCtrl2);
  await press({ key: "3", code: "Digit3", virtualKeyCode: 51, modifiers: 2 });
  const afterCtrl3 = await cdp.evaluate(
    `document.querySelector('[data-testid="grid-size-nine"]')?.getAttribute('aria-pressed')`,
  );
  check("Ctrl+3 still switches to the nine grid", afterCtrl3 === "true", afterCtrl3);
  await press({ key: "1", code: "Digit1", virtualKeyCode: 49, modifiers: 2 });
  const afterCtrl1 = await cdp.evaluate(
    `document.querySelector('[data-testid="grid-size-one"]')?.getAttribute('aria-pressed')`,
  );
  check("Ctrl+1 still switches back to 1-up", afterCtrl1 === "true", afterCtrl1);

  await waitPage(
    cdp,
    `document.querySelector('[data-testid="tile-0"]')?.classList.contains('tile--playing') === true`,
    30000,
    "1-up playing after keyboard switching",
  );
  const mutedBefore = await cdp.evaluate(
    `document.querySelector('[data-testid="tile-mute-0"]')?.getAttribute('aria-pressed')`,
  );
  await click('[data-testid="tile-mute-0"]');
  const mutedAfter = await cdp.evaluate(
    `document.querySelector('[data-testid="tile-mute-0"]')?.getAttribute('aria-pressed')`,
  );
  check(
    "the 1-up toolbar mute action still toggles aria-pressed",
    mutedBefore !== null && mutedAfter !== null && mutedBefore !== mutedAfter,
    { before: mutedBefore, after: mutedAfter },
  );
  evidence.keyboardAndActions = { afterCtrl2, afterCtrl3, afterCtrl1, mutedBefore, mutedAfter };

  // ---- audits -------------------------------------------------------------------------
  check(
    "no external network requests (loopback only)",
    evidence.network.external.length === 0,
    evidence.network.external,
  );
  check(
    "the renderer fetched the synthetic media from the loopback engine origin",
    evidence.network.engineRequests > 0,
    `${evidence.network.engineRequests} requests`,
  );
  check(
    "no console errors",
    evidence.console.errors.length === 0,
    { errors: evidence.console.errors.slice(0, 5), httpFailures: evidence.network.failures ?? [], engineUnknownPaths },
  );
  check(
    "the synthetic engine received no unexpected request path",
    engineUnknownPaths.length === 0,
    engineUnknownPaths.slice(0, 5),
  );
  evidence.engine = {
    webrtcRefusals,
    unknownPaths: engineUnknownPaths,
    note: "MSE-only synthetic engine: a WebRTC fallback signalling request is answered with a non-SDP 200 and the player reconnects over MSE",
  };

  evidence.console.errors = evidence.console.errors ?? [];
  evidence.pageTrace = await cdp.evaluate("window.__C18_TRACE__ ?? []", 10000).catch(() => []);

  const failed = results.filter((result) => !result.passed);
  evidence.finishedAt = new Date().toISOString();
  evidence.passed = results.length - failed.length;
  evidence.failed = failed.length;
  evidence.exitCode = failed.length === 0 ? 0 : 1;
  writeFileSync(join(args.outdir, `${args.label}_summary.json`), JSON.stringify(evidence, null, 2));
  log(`${evidence.passed}/${results.length} assertions passed, exit ${evidence.exitCode}`);
  return evidence.exitCode;
}

let code = 2;
try {
  code = await main();
} catch (error) {
  log(`harness error: ${error?.stack ?? error}`);
  evidence.error = String(error?.stack ?? error);
  code = 2;
} finally {
  await shutdown();
  mkdirSync(args.outdir, { recursive: true });
  writeFileSync(join(args.outdir, `${args.label}_summary.json`), JSON.stringify(evidence, null, 2));
  log(`exit ${code}`);
  process.exit(code);
}
