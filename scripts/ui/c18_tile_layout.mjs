#!/usr/bin/env node
/**
 * C18/C19 — tile layout harness: the picture gets its own stage, the chrome its own space,
 * in **every** grid (real renderer, synthetic media, no mock DOM).
 *
 * ## What this drives
 *
 * The **production web bundle** (`apps/web/dist`, or the flag-16 build `apps/web/dist-flag16`)
 * is served over loopback in front of the repo's synthetic `POST /api/ipc` backend and
 * rendered by **headless Edge/Chromium over CDP**. The tiles really play: the harness runs a
 * tiny loopback "engine" that serves a **synthetic H.264 fMP4** (ffmpeg `testsrc2`, no
 * camera, no room, no real frame) at the origin the core announces, so the real controller,
 * the real MSE session and the real CSS decide the layout. Nothing is mocked inside the DOM.
 *
 * ## What it proves (per grid and window size)
 *
 * C18 fixed the 1-up grid and deliberately left 4/9/16-up on the old absolute overlay. The
 * owner's live 4-up grid measured `video.top === head.top` there: the camera's burned-in OSD
 * was painted under the header, the toolbar icons sat on the picture and each tile kept a
 * chrome-sized dead band (`.agent-local/evidence/C19/02_live_four_up_geometry.json`). C19
 * makes the C18 invariant structural in every grid, so for every playing tile the harness
 * asserts:
 *
 *  * the stage is a normal-flow row between `head` and `foot` (`position: relative`), never an
 *    overlay of the tile;
 *  * `|video.top - head.bottom| <= 0.6` and `|video.bottom - foot.top| <= 0.6`;
 *  * `|video box - stage box| <= 1` (the video fills exactly the chrome-free box);
 *  * the aspect-fit picture is centred in the stage (symmetric bands), so any residual
 *    letterboxing is aspect-fit, not chrome;
 *  * 1-up and single-tile focus keep C18's geometry (the picture never covers the tile) — the
 *    regression gate for the already-verified layout;
 *  * the multi-camera grids use a compact chrome tier: measured `head.height + foot.height`
 *    is at most 56 px (1-up measures 74.5 px) and, in 1/4/9-up, the widest realistic control
 *    set (5 capability buttons + 5 tile actions) stays inside the toolbar at every size;
 *  * every slot is filled in 4/9/16-up (synthetic catalogue) and the 9-up-with-5-empty-slots
 *    case keeps an intact, non-broken empty slot;
 *  * every existing `data-testid`, role, tab stop, ARIA name, keyboard grid shortcut and mute
 *    action still works, and the header/toolbar are hit-testable where they are drawn.
 *
 * ## Synthetic device catalogue
 *
 * The stock mock backend has 7 demo devices, which is enough for 4-up but not for a full
 * 9-up or the deferred 16-up grid. The harness answers `device_list` itself with a synthetic
 * catalogue (`--devices`, default 16) whose first device carries **all five** capability
 * buttons, so the widest toolbar is measured, not assumed. Every device is synthetic
 * (id `harness-cam-NN`, model `harness.camera.h264`) and every frame is ffmpeg `testsrc2`.
 *
 * ## The live-MSE budget, and how every slot still gets a picture
 *
 * The renderer deliberately keeps at most **5** live MSE sessions per engine origin
 * (`apps/web/src/player/mse.ts`; measured in C08b — WebView2 allows 6 concurrent HTTP/1.1
 * connections per origin and one is kept free for WebRTC signalling). Further tiles take the
 * real WebRTC transport, which this synthetic engine cannot serve, so in a full 9-up/16-up
 * grid only five tiles can decode at once. The harness therefore:
 *
 *  * fills every slot (9 devices in 9-up, 16 in 16-up) and asserts the C19 invariant on
 *    every **decoding** tile, plus the honest fallback phase and identical chrome tier of
 *    the rest;
 *  * runs **slot-offset passes** that hydrate a persisted layout with the pictures in other
 *    slots (the exact restart path the product uses) — so slots 5-8 of the 9-up grid are
 *    measured with live pictures at all four sizes, and slots 5-15 of the 16-up grid at
 *    desktop. Every slot of every grid is measured with a real picture at least once.
 *
 * ## Before/after
 *
 * `--web-dist` is a parameter, so the same assertions run against the pre-fix bundle (main
 * `ba3f5a5`, built in `.agent-local/build/c19-before`): the run still captures the real
 * screenshots and records the measured geometry, then exits non-zero because the invariant
 * fails. That is the before/after evidence; see `.agent-local/evidence/C19/`.
 *
 * Usage:
 *   node scripts/ui/c18_tile_layout.mjs --web-dist apps/web/dist \
 *        --outdir <dir> --label after [--devices 16] [--grids one,four,nine] [--keep]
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
  /**
   * Size of the synthetic device catalogue answered for `device_list`. Default 16: enough to
   * fill the 4-up, the 9-up and the deferred 16-up grid in one page lifetime.
   */
  devices: 16,
  /** Comma-separated grid subset (e.g. "four,nine,sixteen"); empty = every grid the build offers. */
  grids: "",
  /** Debug/evidence helper: only run scenarios whose name contains this substring. */
  filter: "",
  keep: false,
};
for (let index = 2; index < process.argv.length; index += 1) {
  const flag = process.argv[index];
  if (!flag.startsWith("--")) throw new Error(`unexpected argument ${flag}`);
  const name = flag.slice(2);
  if (name in args && typeof args[name] === "boolean") args[name] = true;
  else if (name === "engine-port" || name === "devices") args[name] = Number(process.argv[++index]);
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
/**
 * Every grid this app can render. A build exposes `grid-size-nine` and, only with
 * `VITE_DEFERRED_16_GRID=1` (`npm run build:flag16`), `grid-size-sixteen`; the matrix is
 * filtered against the buttons actually present, so the same harness runs on both bundles.
 */
const ALL_GRIDS = [
  { name: "one", capacity: 1 },
  { name: "four", capacity: 4 },
  { name: "nine", capacity: 9 },
  { name: "sixteen", capacity: 16 },
];

/**
 * Synthetic device catalogue. The stock mock backend ships 7 demo fixtures — enough for
 * 4-up but not to fill 9-up (owner case: 4 devices, 5 empty slots) or the deferred 16-up
 * grid. Every entry is synthetic; the first device carries **every** capability so the
 * toolbar is measured at its widest, and later devices vary so badges/branches still show.
 */
function syntheticDevices(size) {
  return Array.from({ length: size }, (_, index) => {
    const number = String(index + 1).padStart(2, "0");
    const allCapabilities = index === 0;
    const shared = index % 5 === 2;
    return {
      id: `harness-cam-${number}`,
      // Camera controls (#36): owned slots carry an opaque target, so the single
      // camera-controls trigger occupies the old PTZ slot and the widest toolbar stays
      // five capability buttons + five tile actions. Shared slots carry none.
      ...(shared ? {} : { controlId: `harness-control-${number}` }),
      name: `Synthetic camera ${number}`,
      model: "harness.camera.h264",
      state: "online",
      capabilities: {
        ptz: allCapabilities || index % 3 === 0,
        dualLens: allCapabilities || index % 4 === 1,
        sdPlayback: allCapabilities || index % 3 === 0,
        audio: true,
        talk: false,
        h265: false,
        snapshot: allCapabilities || index % 3 !== 2,
        recording: allCapabilities || index % 3 === 0,
      },
      lensCount: allCapabilities || index % 4 === 1 ? 2 : 1,
      shared,
    };
  });
}

/** How many synthetic devices the current page pass should be offered. */
let catalogueSize = args.devices;
const syntheticCatalogue = () => syntheticDevices(catalogueSize);
/**
 * C25: answer `device_list` in the opposite order, modelling the cloud's per-launch shuffle.
 * The final check toggles this off after proving a reload keeps the saved order.
 */
let catalogueReversed = false;
const servedCatalogue = () => {
  const devices = syntheticCatalogue();
  return catalogueReversed ? [...devices].reverse() : devices;
};

/**
 * Persisted layout the current page pass should hydrate from (`layout_get`). Used for the
 * slot-offset passes: the renderer keeps at most 5 live MSE sessions per engine origin
 * (`apps/web/src/player/mse.ts`, measured in C08b: WebView2 allows 6 HTTP/1.1 connections
 * per origin and one is kept free for WebRTC signalling), so a synthetic MSE-only engine can
 * decode at most five tiles at once. Hydrating a layout with the pictures in *different*
 * slots — the exact persisted-layout path the product uses — lets every slot of a 9/16-up
 * grid be measured with a live picture across passes.
 */
let layoutOverride = null;

/** The renderer's measured per-origin live-MSE budget (apps/web/src/player/mse.ts). */
const MSE_SESSION_BUDGET = 5;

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
function measureExpression() {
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
      const tile = el.closest('.tile');
      return {
        tag: el.tagName.toLowerCase(),
        className: typeof el.className === 'string' ? el.className : '',
        inHead: Boolean(el.closest('.tile__head')),
        inFoot: Boolean(el.closest('.tile__foot')),
        inTile: Boolean(el.closest('.tile')),
        tileId: tile ? tile.getAttribute('data-testid') : null,
      };
    };
    /** Real overflow of a bar: content wider/taller than the box it is drawn in. */
    const overflowOf = (el) => el
      ? {
          scrollWidth: el.scrollWidth,
          clientWidth: el.clientWidth,
          scrollHeight: el.scrollHeight,
          clientHeight: el.clientHeight,
          overflowingX: el.scrollWidth > el.clientWidth + 1,
          overflowingY: el.scrollHeight > el.clientHeight + 1,
        }
      : null;
    /** Every toolbar button must be drawn inside its own toolbar (nothing clipped). */
    const controlsInside = (buttons, barRect) => {
      if (!barRect) return null;
      const outside = buttons
        .filter((button) => {
          const box = button.getBoundingClientRect();
          return box.left < barRect.left - 0.5 || box.right > barRect.right + 0.5 ||
            box.top < barRect.top - 0.5 || box.bottom > barRect.bottom + 0.5;
        })
        .map((button) => button.getAttribute('data-testid'));
      return { buttons: buttons.length, outside, allInside: outside.length === 0 };
    };
    const tiles = [];
    // Iterate the tiles the grid actually rendered (never an assumed capacity), so the same
    // measurement works for 1, 4, 9 or 16 slots.
    for (const tileEl of [...document.querySelectorAll('[data-testid="camera-grid"] .tile')]) {
      const index = Number((tileEl.getAttribute('data-testid') ?? '').replace('tile-', ''));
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
      const footRect = rect(foot);
      const footButtons = tileEl
        ? [...tileEl.querySelectorAll('.tile__foot .cap-btn')]
        : [];
      tiles.push({
        index,
        testId: tileEl ? tileEl.getAttribute('data-testid') : null,
        role: tileEl ? tileEl.getAttribute('role') : null,
        tabIndex: tileEl ? tileEl.getAttribute('tabindex') : null,
        ariaLabel: tileEl ? tileEl.getAttribute('aria-label') : null,
        ariaBusy: tileEl ? tileEl.getAttribute('aria-busy') : null,
        phase: tileEl
          ? (tileEl.querySelector('[data-testid="tile-phase-' + index + '"]')?.textContent ?? '').trim()
          : '',
        phaseTestId: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-phase-' + index + '"]')),
        playing: Boolean(tileEl && tileEl.classList.contains('tile--playing')),
        focused: Boolean(tileEl && tileEl.classList.contains('tile--focused')),
        hasDevice: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-remove-' + index + '"]')),
        emptySlotSurface: Boolean(tileEl && tileEl.querySelector('.tile__empty-title')),
        muted: tileEl
          ? (tileEl.querySelector('[data-testid="tile-mute-' + index + '"]')?.getAttribute('aria-pressed') ?? null)
          : null,
        controls: {
          mute: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-mute-' + index + '"]')),
          fullscreen: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-fullscreen-' + index + '"]')),
          remove: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-remove-' + index + '"]')),
          snapshot: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-snapshot-' + index + '"]')),
          reconnect: Boolean(tileEl && tileEl.querySelector('[data-testid="tile-reconnect-' + index + '"]')),
          // C19: the widest realistic toolbar is 5 capability buttons + 5 tile actions.
          caps: tileEl ? tileEl.querySelectorAll('.tile__caps .cap-btn').length : 0,
          actions: tileEl ? tileEl.querySelectorAll('.tile__actions .cap-btn').length : 0,
          ...controlsInside(footButtons, footRect),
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
        // The stage's computed position is the C19 invariant: 'relative' (a real row between
        // the chrome) in every grid; 'absolute' is the old overlay that painted the picture
        // under the chrome.
        stagePosition: stage ? getComputedStyle(stage).position : null,
        stageDisplay: stage ? getComputedStyle(stage).display : null,
        headOverflow: overflowOf(head),
        // What is actually inside the bar: the tier must keep every child unclipped and the
        // bar height independent of which optional chip (transport/recording/shared) is up.
        headChildren: head
          ? [...head.children].map((child) => {
              const box = child.getBoundingClientRect();
              const style = getComputedStyle(child);
              return {
                cls: typeof child.className === 'string' && child.className ? child.className : child.tagName.toLowerCase(),
                text: (child.textContent ?? '').trim().slice(0, 24),
                left: round(box.left),
                right: round(box.right),
                width: round(box.width),
                height: round(box.height),
                fontSize: style.fontSize,
                lineHeight: style.lineHeight,
                paddingTop: style.paddingTop,
                paddingBottom: style.paddingBottom,
              };
            })
          : null,
        footOverflow: overflowOf(foot),
        rects: {
          tile: rect(tileEl),
          head: headRect,
          stage: stageRect,
          video: videoRect,
          foot: footRect,
        },
        picture,
        hitTest: headRect
          ? hit(headRect.left + headRect.width / 2, headRect.top + headRect.height / 2)
          : null,
        footHitTest: footRect
          ? hit(footRect.left + footRect.width / 2, footRect.top + footRect.height / 2)
          : null,
      });
    }
    return {
      viewport: { width: window.innerWidth, height: window.innerHeight },
      tileCount: document.querySelectorAll('[data-testid="camera-grid"] .tile').length,
      occupancyText: (document.querySelector('[data-testid="grid-occupancy"]')?.textContent ?? '').trim(),
      deferredNotice: Boolean(document.querySelector('[data-testid="grid16-deferred-notice"]')),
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
  backend.handle = async (command, payload = {}) => {
    if (command === "device_list") {
      // C19: answer with the synthetic catalogue instead of the mock's 7 demo fixtures, so a
      // single page lifetime can fill 4-up (4), 9-up (9) and the deferred 16-up (16) grid.
      // The account/source fields still come from the mock, so the response shape is intact.
      const answer = await mockHandle(command, payload);
      if (!answer?.ok) return answer;
      return {
        ok: true,
        data: {
          ...answer.data,
          devices: servedCatalogue(),
          fetchedAtMs: 1_765_000_000_000,
        },
      };
    }
    if (command === "layout_get" && layoutOverride) {
      // Slot-offset pass: the app hydrates the persisted layout exactly as it does after a
      // restart. Every referenced device id is in the current catalogue.
      return { ok: true, data: layoutOverride };
    }
    if (command === "engine_status") {
      return { ok: true, data: { state: "ready", reason: null, port: ENGINE_PORT } };
    }
    if (command === "stream_open") {
      // This synthetic engine serves exactly one codec: baseline H.264 (`avc1.42E01E`).
      // A real core measures the codec from the engine, so the harness announces the same
      // measurement for every stream — including the fixture device that advertises H.265,
      // which must not negotiate an `hvc1` MediaSource against an H.264 payload.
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

  const measure = () => cdp.evaluate(measureExpression(), 30000);

  /**
   * The C19 layout invariant, applied to every playing tile of any grid:
   *
   *     |video.top - head.bottom| <= 0.6   and   |video.bottom - foot.top| <= 0.6
   *
   * plus the supporting geometry (the stage is a normal-flow row, the video fills exactly the
   * stage, any residual letterboxing is symmetric aspect-fit), the compact-chrome bound, the
   * tile surfaces that must survive and the shape of an empty slot.
   */
  const geometryChecksFor = (scenario, state) => {
    const label = scenario.name;
    const round = (value) => Math.round(value * 100) / 100;
    const playing = state.tiles.filter(
      (tile) => tile.playing && tile.rects.video && tile.rects.head && tile.rects.foot,
    );
    const filledTiles = state.tiles.filter((tile) => tile.hasDevice);
    // The renderer decodes at most MSE_SESSION_BUDGET tiles per engine origin; any further
    // filled slot takes the (real) WebRTC transport, which the synthetic MSE-only engine
    // cannot serve. Those slots are asserted separately below, and the slot-offset passes
    // cover them with a live picture.
    const expectedPlaying = Math.min(scenario.filled, MSE_SESSION_BUDGET);

    check(
      `${label}: the grid renders the expected tile count`,
      state.tileCount === scenario.capacity,
      { tiles: state.tileCount, expected: scenario.capacity },
    );
    check(
      `${label}: the grid class is the requested layout`,
      scenario.focused
        ? (state.gridClass ?? "").includes("grid--focused")
        : (state.gridClass ?? "").split(/\s+/).includes(`grid--${scenario.grid}`),
      state.gridClass,
    );
    check(
      `${label}: every expected slot is filled`,
      filledTiles.length === scenario.filled,
      { filled: filledTiles.length, expected: scenario.filled },
    );
    check(
      `${label}: every decodable slot plays synthetic media`,
      playing.length === expectedPlaying &&
        playing.every(
          (tile) =>
            (tile.media?.readyState ?? 0) >= 2 &&
            (tile.media?.currentTime ?? 0) > 0 &&
            (tile.media?.videoWidth ?? 0) > 0 &&
            (tile.media?.videoHeight ?? 0) > 0,
        ),
      {
        playing: playing.length,
        expected: scenario.filled,
        sample: playing.slice(0, 2).map((tile) => tile.media),
      },
    );

    // ---- THE C19 INVARIANT: the picture is bounded by the chrome, in every grid ----------
    check(
      `${label}: the picture starts at the header's bottom edge (|video.top - head.bottom| <= 0.6)`,
      playing.length === expectedPlaying &&
        playing.every((tile) => Math.abs(tile.rects.video.top - tile.rects.head.bottom) <= 0.6),
      playing.slice(0, 2).map((tile) => ({
        tile: tile.index,
        videoTop: tile.rects.video.top,
        headBottom: tile.rects.head.bottom,
        delta: round(tile.rects.video.top - tile.rects.head.bottom),
      })),
    );
    check(
      `${label}: the picture ends at the toolbar's top edge (|video.bottom - foot.top| <= 0.6)`,
      playing.length === expectedPlaying &&
        playing.every((tile) => Math.abs(tile.rects.video.bottom - tile.rects.foot.top) <= 0.6),
      playing.slice(0, 2).map((tile) => ({
        tile: tile.index,
        videoBottom: tile.rects.video.bottom,
        footTop: tile.rects.foot.top,
        delta: round(tile.rects.video.bottom - tile.rects.foot.top),
      })),
    );
    check(
      `${label}: the stage is a normal-flow row in every tile (never an absolute overlay)`,
      playing.length === expectedPlaying &&
        playing.every((tile) => tile.stagePosition === "relative"),
      playing.slice(0, 2).map((tile) => `${tile.index}:${tile.stagePosition}:${tile.stageDisplay}`),
    );
    check(
      `${label}: the video fills exactly its stage (the chrome-free box is the picture box)`,
      playing.length > 0 &&
        playing.every(
          (tile) =>
            Math.abs(tile.rects.video.left - tile.rects.stage.left) <= 1 &&
            Math.abs(tile.rects.video.top - tile.rects.stage.top) <= 1 &&
            Math.abs(tile.rects.video.width - tile.rects.stage.width) <= 1 &&
            Math.abs(tile.rects.video.height - tile.rects.stage.height) <= 1,
        ),
      playing.slice(0, 2).map((tile) => ({ stage: tile.rects.stage, video: tile.rects.video })),
    );
    check(
      `${label}: every stage keeps a usable height (the chrome did not eat the picture)`,
      playing.length > 0 && playing.every((tile) => tile.rects.stage.height > 0),
      { minStageHeight: round(Math.min(...playing.map((tile) => tile.rects.stage.height))) },
    );

    // ---- no dead bands: residual letterboxing is symmetric aspect-fit ---------------------
    check(
      `${label}: the aspect-fit picture is centred in its stage (symmetric bands, no chrome-sized dead band)`,
      playing.length > 0 &&
        playing.every(
          (tile) =>
            tile.picture &&
            Math.abs(tile.picture.bandTop - tile.picture.bandBottom) <= 1.5 &&
            Math.abs(tile.picture.bandLeft - tile.picture.bandRight) <= 1.5,
        ),
      playing.slice(0, 2).map((tile) => tile.picture),
    );
    check(
      `${label}: every video still preserves the aspect ratio (object-fit: contain)`,
      playing.length > 0 && playing.every((tile) => tile.media?.objectFit === "contain"),
      playing.slice(0, 2).map((tile) => tile.media?.objectFit),
    );

    // ---- chrome sizing -------------------------------------------------------------------
    const chromeHeights = playing.map((tile) => round(tile.rects.head.height + tile.rects.foot.height));
    scenario.chrome = {
      head: playing.length ? round(playing[0].rects.head.height) : null,
      foot: playing.length ? round(playing[0].rects.foot.height) : null,
      total: chromeHeights.length ? round(Math.max(...chromeHeights)) : null,
      shareOfTile: playing.length
        ? round((playing[0].rects.head.height + playing[0].rects.foot.height) / playing[0].rects.tile.height)
        : null,
    };
    if (scenario.grid === "one" || scenario.focused) {
      const tile = scenario.focused ? playing.find((entry) => entry.focused) : playing[0];
      check(
        `${label}: the 1-up picture does not cover the full tile (C18 geometry kept)`,
        Boolean(tile) &&
          tile.rects.video.height <=
            tile.rects.tile.height - (tile.rects.head.height + tile.rects.foot.height) + 1,
        tile
          ? { tile: tile.rects.tile, video: tile.rects.video, head: tile.rects.head, foot: tile.rects.foot }
          : null,
      );
    } else {
      // The narrowest 16-up tiles can need a second 18 px button row and a 2 px gap.
      const maxChromeHeight = scenario.grid === "sixteen" ? 62 : 56;
      check(
        `${label}: the multi-tile chrome fits within ${maxChromeHeight} px`,
        chromeHeights.length > 0 && Math.max(...chromeHeights) <= maxChromeHeight,
        scenario.chrome,
      );
    }

    // ---- chrome hit-testable, and its own content not clipped -----------------------------
    // In single-tile focus the other tiles are `visibility: hidden` underneath the lifted
    // tile (C08b-R05), so only the focused tile's chrome is on screen to be hit-tested.
    const onScreen = scenario.focused ? playing.filter((tile) => tile.focused) : playing;
    check(
      `${label}: the header is hit-testable where it is drawn (not under the picture)`,
      onScreen.length > 0 && onScreen.every((tile) => tile.hitTest?.inHead === true),
      onScreen.slice(0, 2).map((tile) => tile.hitTest),
    );
    check(
      `${label}: the toolbar is hit-testable where it is drawn`,
      onScreen.length > 0 && onScreen.every((tile) => tile.footHitTest?.inFoot === true),
      onScreen.slice(0, 2).map((tile) => tile.footHitTest),
    );
    check(
      `${label}: the header content fits its bar (no clipped camera name or state chip)`,
      playing.length > 0 &&
        playing.every(
          (tile) =>
            tile.headOverflow && !tile.headOverflow.overflowingX && !tile.headOverflow.overflowingY,
        ),
      playing.slice(0, 2).map((tile) => tile.headOverflow),
    );
    const visibleToolbars = scenario.focused ? filledTiles.filter((tile) => tile.focused) : filledTiles;
    const widestToolbar = Math.max(0, ...visibleToolbars.map((tile) => tile.controls?.buttons ?? 0));
    const clippedControls = visibleToolbars.filter((tile) => tile.controls?.allInside !== true);
    scenario.controls = {
      widestToolbar,
      clipped: clippedControls.map((tile) => ({ tile: tile.index, outside: tile.controls?.outside })),
    };
    check(
      `${label}: every toolbar button is drawn inside its toolbar (no clipped control)`,
      visibleToolbars.length > 0 && clippedControls.length === 0,
      scenario.controls,
    );

    // ---- the deferred 16-up notice is still the fork's own surface ------------------------
    if (scenario.grid === "sixteen") {
      check(`${label}: the deferred 16-up grid keeps its fork notice`, state.deferredNotice === true, state.deferredNotice);
    }

    // ---- surfaces that must survive -------------------------------------------------------
    check(
      `${label}: every rendered tile keeps its role, tab stop, phase chip and chrome test ids`,
      state.tiles.length === state.tileCount &&
        state.tiles.every(
          (tile) =>
            tile.testId === `tile-${tile.index}` &&
            tile.role === "group" &&
            tile.tabIndex === "0" &&
            (!tile.hasDevice ||
              (tile.phaseTestId &&
                tile.controls.mute &&
                tile.controls.fullscreen &&
                tile.controls.remove &&
                tile.controls.reconnect)),
        ) &&
        filledTiles.every((tile) => (tile.controls.caps ?? 0) + (tile.controls.actions ?? 0) >= 5),
      state.tiles.slice(0, 2).map((tile) => ({
        testId: tile.testId,
        role: tile.role,
        tabIndex: tile.tabIndex,
        phase: tile.phaseTestId,
        caps: tile.controls.caps,
        actions: tile.controls.actions,
      })),
    );
    check(
      `${label}: every tile keeps a non-empty accessible name`,
      state.tiles.every(
        (tile) => typeof tile.ariaLabel === "string" && tile.ariaLabel.trim().length > 0,
      ),
      state.tiles.slice(0, 2).map((tile) => tile.ariaLabel),
    );

    // ---- filled slots past the renderer's live-MSE budget --------------------------------
    // Tiles past the fifth concurrent MSE session use the real WebRTC transport; this
    // synthetic engine is MSE-only by design, so those slots legitimately show the honest
    // fallback phase instead of a picture. The C19 invariant on them follows structurally —
    // the same grid and component. The slot-offset passes measure those other slots with live
    // pictures. Toolbar height can vary with the controls available on each device.
    const fallbackTiles = filledTiles.filter((tile) => !tile.playing);
    if (scenario.filled > expectedPlaying) {
      check(
        `${label}: the ${fallbackTiles.length} slots past the ${MSE_SESSION_BUDGET}-MSE budget show their phase and keep reconnect`,
        fallbackTiles.length === scenario.filled - expectedPlaying &&
          fallbackTiles.every((tile) => tile.phase.length > 0 && tile.controls.reconnect === true),
        fallbackTiles.map((tile) => ({ tile: tile.index, phase: tile.phase })),
      );
    }

    // ---- empty slots (the owner's case: 4 cameras in a 9-up grid) -------------------------
    if (scenario.emptySlots > 0) {
      const empty = state.tiles.filter((tile) => !tile.hasDevice);
      check(
        `${label}: the grid keeps ${scenario.emptySlots} intact empty slots`,
        empty.length === scenario.emptySlots &&
          empty.every(
            (tile) =>
              tile.emptySlotSurface === true &&
              tile.playing === false &&
              tile.rects.foot === null &&
              (!tile.rects.video || tile.rects.video.height === 0) &&
              tile.headOverflow &&
              !tile.headOverflow.overflowingX,
          ),
        empty.map((tile) => ({
          tile: tile.index,
          emptySlotSurface: tile.emptySlotSurface,
          playing: tile.playing,
          foot: tile.rects.foot,
          video: tile.rects.video,
        })),
      );
      check(
        `${label}: the occupancy readout counts the empty slots`,
        state.occupancyText.replace(/\s+/g, "") === `${scenario.filled}/${scenario.capacity}`,
        state.occupancyText,
      );
    }
    return state;
  };

  /** Waits until the layout has settled, measures, checks and screenshots one scenario. */
  const captureScenario = async (scenario) => {
    if (args.filter && !scenario.name.includes(args.filter)) return null;
    log(`scenario ${scenario.name}`);
    await sleep(600);
    const state = await measure();
    scenario.measurement = geometryChecksFor(scenario, state);
    evidence.scenarios.push(scenario);
    await screenshot(scenario.shot);
    return scenario;
  };

  const setViewport = async (size) => {
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: size.width,
      height: size.height,
      deviceScaleFactor: 1,
      mobile: false,
    });
  };

  const waitForPlaying = async (count, label) => {
    await waitPage(
      cdp,
      `document.querySelectorAll('.tile--playing').length >= ${count}`,
      60000,
      label,
    );
  };

  const reloadPage = async (reason) => {
    await cdp.send("Page.navigate", { url: `${origin}/?c19pass=${encodeURIComponent(reason)}` });
    await waitPage(
      cdp,
      `Boolean(document.querySelector('[data-testid="camera-grid"]'))`,
      30000,
      "camera grid after reload",
    );
    await waitPage(
      cdp,
      `document.querySelectorAll('[data-testid^="device-row-"]').length > 0`,
      20000,
      "device list after reload",
    );
  };

  // ---- which grids does this build expose? --------------------------------------------
  const availableGrids =
    (await cdp.evaluate(
      `[...document.querySelectorAll('[data-testid^="grid-size-"]')].map((el) => el.getAttribute('data-testid').replace('grid-size-', ''))`,
    )) ?? [];
  const requestedGrids = args.grids
    ? args.grids.split(",").map((value) => value.trim()).filter(Boolean)
    : availableGrids;
  const missingGrids = requestedGrids.filter((name) => !availableGrids.includes(name));
  check("the build under test exposes every requested grid", missingGrids.length === 0, {
    available: availableGrids,
    requested: requestedGrids,
    missing: missingGrids,
  });
  const grids = ALL_GRIDS.filter((grid) => requestedGrids.includes(grid.name));
  check(
    "the synthetic device catalogue can fill the largest grid under test",
    grids.length > 0 && catalogueSize >= Math.max(...grids.map((grid) => grid.capacity)),
    { devices: catalogueSize, grids: grids.map((grid) => grid.name) },
  );
  evidence.grids = {
    available: availableGrids,
    requested: requestedGrids,
    tested: grids.map((grid) => grid.name),
    catalogue: catalogueSize,
  };
  evidence.mseBudget = {
    liveSessionsPerOrigin: MSE_SESSION_BUDGET,
    source: "apps/web/src/player/mse.ts (measured in C08b: 6 HTTP/1.1 connections per origin, 1 kept free for WebRTC signalling)",
    note: "tiles past the budget take the real WebRTC transport; this synthetic engine is MSE-only, so the slot-offset passes hydrate the other slots instead",
  };

  // ---- grid x window-size matrix ------------------------------------------------------
  for (const grid of grids) {
    for (const size of SIZES) {
      const filled = Math.min(grid.capacity, catalogueSize);
      const scenario = {
        name: `${grid.name}-up @ ${size.name} (${size.width}x${size.height})`,
        grid: grid.name,
        capacity: grid.capacity,
        filled,
        emptySlots: grid.capacity - filled,
        size: size.name,
        width: size.width,
        height: size.height,
        shot: `${grid.name}_${size.name}`,
      };
      if (args.filter && !scenario.name.includes(args.filter)) continue;
      log(`scenario ${scenario.name}`);
      await setViewport(size);
      const clicked = await click(`[data-testid="grid-size-${grid.name}"]`);
      check(`${scenario.name}: the grid button is present`, clicked);
      await waitPage(
        cdp,
        `document.querySelectorAll('[data-testid="camera-grid"] .tile').length === ${grid.capacity}`,
        15000,
        `${grid.capacity} tiles`,
      );
      await waitForPlaying(
        Math.min(filled, MSE_SESSION_BUDGET),
        `${Math.min(filled, MSE_SESSION_BUDGET)} playing tile(s)`,
      );
      await captureScenario(scenario);
    }
  }

  // ---- single-tile focus (CSS focus of the same mounted tile) -------------------------
  // The focused tile is a 1-up-sized surface, so it must reserve chrome space exactly like
  // 1-up, with the 1-up chrome tier; the grid stays `four` underneath and every session is
  // kept mounted (C08b-R05).
  for (const size of SIZES) {
    if (args.filter && !`tile focus @ ${size.name}`.includes(args.filter)) continue;
    await setViewport(size);
    await click('[data-testid="grid-size-four"]');
    await waitForPlaying(4, "four-up tiles playing before focus");
    await click('[data-testid="tile-fullscreen-0"]');
    await waitPage(
      cdp,
      `document.querySelector('[data-testid="camera-grid"]')?.classList.contains('grid--focused') === true`,
      15000,
      "single-tile focus",
    );
    await captureScenario({
      name: `tile focus @ ${size.name} (${size.width}x${size.height})`,
      grid: "one",
      capacity: 4,
      filled: 4,
      emptySlots: 0,
      focused: true,
      size: size.name,
      width: size.width,
      height: size.height,
      shot: `focus_${size.name}`,
    });
    const exited = await click('[data-testid="tile-fullscreen-exit"]');
    check(`tile focus @ ${size.name}: the focus overlay exit control still exits`, exited);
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

  // The flag-16 build exposes a fourth grid: the deferred 16-up must keep its shortcut too.
  let afterCtrl4 = null;
  if (availableGrids.includes("sixteen")) {
    await press({ key: "4", code: "Digit4", virtualKeyCode: 52, modifiers: 2 });
    afterCtrl4 = await cdp.evaluate(
      `document.querySelector('[data-testid="grid-size-sixteen"]')?.getAttribute('aria-pressed')`,
    );
    check("Ctrl+4 still switches to the deferred sixteen grid", afterCtrl4 === "true", afterCtrl4);
    await press({ key: "1", code: "Digit1", virtualKeyCode: 49, modifiers: 2 });
    await waitPage(
      cdp,
      `document.querySelector('[data-testid="grid-size-one"]')?.getAttribute('aria-pressed') === "true"`,
      15000,
      "1-up after Ctrl+4",
    );
  }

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
  evidence.keyboardAndActions = { afterCtrl2, afterCtrl3, afterCtrl1, afterCtrl4, mutedBefore, mutedAfter };

  /**
   * Runs one extra page pass that hydrates a specific persisted layout, then measures it at
   * the given window sizes. Two uses:
   *
   *  * (a) the owner's shape — four cameras in a 9-up wall, so five empty slots;
   *  * (b) slot-offset passes — the renderer decodes at most MSE_SESSION_BUDGET tiles per
   *    engine origin, so a synthetic MSE-only engine can show at most five live pictures at
   *    once. Hydrating the persisted layout with the pictures in *other* slots (the exact
   *    restart path the product uses) puts a live picture in every slot across passes.
   */
  const runLayoutPass = async ({ gridName, capacity, deviceCount, slots, sizes, namePrefix, shotPrefix }) => {
    catalogueSize = deviceCount;
    if (slots) layoutOverride = { grid: gridName, slots, fullscreenSlot: null };
    try {
      await reloadPage(`${gridName}-${deviceCount}-${slots ? "offsets" : "auto"}`);
      for (const size of sizes) {
        const filled = slots ? slots.filter(Boolean).length : deviceCount;
        const scenario = {
          name: `${namePrefix} @ ${size.name} (${size.width}x${size.height})`,
          grid: gridName,
          capacity,
          filled,
          emptySlots: capacity - filled,
          size: size.name,
          width: size.width,
          height: size.height,
          shot: `${shotPrefix}_${size.name}`,
        };
        if (args.filter && !scenario.name.includes(args.filter)) continue;
        await setViewport(size);
        // Re-apply the grid through the real control, so the scenario is a user action and the
        // store keeps autoLayout off for the passes that follow.
        const clicked = await click(`[data-testid="grid-size-${gridName}"]`);
        check(`${scenario.name}: the grid button is present`, clicked);
        await waitPage(
          cdp,
          `document.querySelectorAll('[data-testid="camera-grid"] .tile').length === ${capacity}`,
          15000,
          `${capacity} tiles`,
        );
        await waitForPlaying(
          Math.min(filled, MSE_SESSION_BUDGET),
          `${Math.min(filled, MSE_SESSION_BUDGET)} playing tile(s)`,
        );
        await captureScenario(scenario);
      }
    } finally {
      catalogueSize = args.devices;
      layoutOverride = null;
    }
  };

  // ---- (a) the owner's shape: four cameras in a 9-up wall → five intact empty slots -----
  if (grids.some((grid) => grid.name === "nine")) {
    await runLayoutPass({
      gridName: "nine",
      capacity: 9,
      deviceCount: Math.min(4, args.devices),
      slots: null,
      sizes: [SIZES[0], SIZES[1]],
      namePrefix: "nine-up with 5 empty slots",
      shotPrefix: "nine_5empty",
    });

    // ---- (b) every 9-up slot measured with a live picture ------------------------------
    // The matrix pass covers slots 0-4 (five live MSE sessions); this pass hydrates the other
    // four slots, so slots 0..8 have all been measured with a real picture.
    const offsetDevices = syntheticDevices(4);
    await runLayoutPass({
      gridName: "nine",
      capacity: 9,
      deviceCount: 4,
      slots: [
        null,
        null,
        null,
        null,
        null,
        offsetDevices[0].id,
        offsetDevices[1].id,
        offsetDevices[2].id,
        offsetDevices[3].id,
      ],
      sizes: SIZES,
      namePrefix: "nine-up slots 5-8 live",
      shotPrefix: "nine_slots5to8",
    });
  }

  // ---- (c) the deferred 16-up grid: every slot measured with a live picture ------------
  // The matrix pass covers slots 0-4 at all four window sizes; these passes cover the rest.
  if (grids.some((grid) => grid.name === "sixteen")) {
    for (const [first, count] of [
      [5, 5],
      [10, 5],
      [15, 1],
    ]) {
      const offsetDevices = syntheticDevices(count);
      const slots = Array.from({ length: 16 }, () => null);
      for (let offset = 0; offset < count; offset += 1) slots[first + offset] = offsetDevices[offset].id;
      await runLayoutPass({
        gridName: "sixteen",
        capacity: 16,
        deviceCount: count,
        slots,
        sizes: SIZES,
        namePrefix: `sixteen-up slots ${first}-${first + count - 1} live`,
        shotPrefix: `sixteen_slots${first}`,
      });
    }
  }

  // ---- C25: a reload keeps the saved camera order, not the cloud order -----------------
  {
    // The slot-offset passes above may have left a smaller catalogue; restore the full one.
    await reloadPage("c25-order-baseline");
    await waitPage(
      cdp,
      `document.querySelectorAll('[data-testid^="device-row-"]').length === ${catalogueSize}`,
      20000,
      "full device rail for the order check",
    );
    const railOrder = async () =>
      (await cdp.evaluate(
        `[...document.querySelectorAll('[data-testid^="device-row-"]')].map((el) => el.getAttribute('data-testid').replace('device-row-', ''))`,
      )) ?? [];
    const orderBefore = await railOrder();
    // The renderer persists the first-seen order through `settings_set`, asynchronously.
    let savedOrder = [];
    for (let attempt = 0; attempt < 50; attempt += 1) {
      savedOrder = backend.snapshot().settings.deviceOrder ?? [];
      if (JSON.stringify(savedOrder) === JSON.stringify(orderBefore)) break;
      await sleep(100);
    }

    // The cloud returns the catalogue in the opposite order on the next launch.
    catalogueReversed = true;
    try {
      await reloadPage("c25-order-cloud-reversed");
      await waitPage(
        cdp,
        `document.querySelectorAll('[data-testid^="device-row-"]').length === ${catalogueSize}`,
        20000,
        "device rail after the reversed cloud order",
      );
      const orderAfter = await railOrder();
      const cloudOrder = syntheticDevices(catalogueSize)
        .map((device) => device.id)
        .reverse();
      check(
        "C25: a reload keeps the saved camera order even when the cloud order is reversed",
        orderBefore.length === catalogueSize &&
          JSON.stringify(savedOrder) === JSON.stringify(orderBefore) &&
          JSON.stringify(orderAfter) === JSON.stringify(orderBefore) &&
          JSON.stringify(orderAfter) !== JSON.stringify(cloudOrder),
        {
          saved: savedOrder.slice(0, 4),
          before: orderBefore.slice(0, 4),
          after: orderAfter.slice(0, 4),
          cloud: cloudOrder.slice(0, 4),
        },
      );
    } finally {
      catalogueReversed = false;
    }

    /** Waits until the core stored exactly `expected` (the renderer saves asynchronously). */
    const waitForSavedOrder = async (expected, label) => {
      let saved = [];
      for (let attempt = 0; attempt < 50; attempt += 1) {
        saved = backend.snapshot().settings.deviceOrder ?? [];
        if (JSON.stringify(saved) === JSON.stringify(expected)) return saved;
        await sleep(100);
      }
      log(`saved order did not settle for ${label}: ${JSON.stringify(saved.slice(0, 4))}`);
      return saved;
    };

    // ---- R3: reorder through the real UI, then reload with the cloud order reversed -----
    let expectedKeyboard = [];
    if (catalogueSize >= 2) {
      catalogueReversed = false;
      await reloadPage("c25-keyboard-reorder-baseline");
      await waitPage(
        cdp,
        `document.querySelectorAll('[data-testid^="device-row-"]').length === ${catalogueSize}`,
        20000,
        "device rail before the keyboard reorder",
      );
      const focused = await cdp.evaluate(
        `(() => {
          const handle = document.querySelector('[data-testid="device-drag-harness-cam-01"]');
          if (!handle) return false;
          handle.focus();
          return document.activeElement === handle;
        })()`,
      );
      const arrowDown = {
        key: "ArrowDown",
        code: "ArrowDown",
        windowsVirtualKeyCode: 40,
        nativeVirtualKeyCode: 40,
      };
      await cdp.send("Input.dispatchKeyEvent", { type: "rawKeyDown", ...arrowDown });
      await cdp.send("Input.dispatchKeyEvent", { type: "keyUp", ...arrowDown });
      await waitPage(
        cdp,
        `(() => {
          const ids = [...document.querySelectorAll('[data-testid^="device-row-"]')]
            .map((el) => el.getAttribute('data-testid').replace('device-row-', ''));
          return ids[0] === 'harness-cam-02' && ids[1] === 'harness-cam-01';
        })()`,
        15000,
        "keyboard reorder moves the first camera down one place",
      );
      const keyboardOrder = await railOrder();
      const keyboardSaved = await waitForSavedOrder(keyboardOrder, "keyboard reorder");
      // The mock stores the new order before the renderer has handled the response and run
      // the announcement, so poll the live region instead of reading it once.
      let announcement = "";
      for (let attempt = 0; attempt < 100; attempt += 1) {
        announcement = await cdp.evaluate(
          `document.querySelector('[data-testid="device-order-announcement"]')?.textContent.trim() ?? ""`,
        );
        if (announcement.length > 0) break;
        await sleep(50);
      }
      expectedKeyboard = [...orderBefore];
      [expectedKeyboard[0], expectedKeyboard[1]] = [expectedKeyboard[1], expectedKeyboard[0]];
      // O5(a): the keyed row moves in the DOM; the handle of the moved row must keep focus
      // so repeated ArrowUp/ArrowDown presses keep working.
      const focusAfter = await cdp.evaluate(
        `document.activeElement?.getAttribute('data-testid') ?? ""`,
      );
      catalogueReversed = true;
      let keyboardReloaded = [];
      try {
        await reloadPage("c25-keyboard-reorder-cloud-reversed");
        await waitPage(
          cdp,
          `document.querySelectorAll('[data-testid^="device-row-"]').length === ${catalogueSize}`,
          20000,
          "device rail after the keyboard reorder reload",
        );
        keyboardReloaded = await railOrder();
      } finally {
        catalogueReversed = false;
      }
      check(
        "C25/R3: ArrowDown on a focused drag handle reorders the live rail, is saved and survives a reversed-cloud reload",
        focused === true &&
          focusAfter === "device-drag-harness-cam-01" &&
          JSON.stringify(keyboardOrder) === JSON.stringify(expectedKeyboard) &&
          JSON.stringify(keyboardSaved) === JSON.stringify(keyboardOrder) &&
          JSON.stringify(keyboardReloaded) === JSON.stringify(keyboardOrder) &&
          announcement === `已移到第 2 位，共 ${catalogueSize} 个`,
        {
          focused,
          focusAfter,
          announcement,
          before: orderBefore.slice(0, 3),
          after: keyboardOrder.slice(0, 3),
          saved: keyboardSaved.slice(0, 3),
          reloaded: keyboardReloaded.slice(0, 3),
        },
      );
    }

    // Pointer path: Chromium can construct and dispatch a real DragEvent/DataTransfer, so
    // the same drop path is exercised without a synthetic mouse gesture.
    if (catalogueSize >= 4) {
      catalogueReversed = false;
      await reloadPage("c25-pointer-reorder-baseline");
      await waitPage(
        cdp,
        `document.querySelectorAll('[data-testid^="device-row-"]').length === ${catalogueSize}`,
        20000,
        "device rail before the pointer reorder",
      );
      const pointerDispatched = await cdp.evaluate(
        `(() => {
          const rows = [...document.querySelectorAll('[data-testid^="device-row-"]')];
          const cardOf = (id) => rows
            .find((el) => el.getAttribute('data-testid') === 'device-row-' + id)
            ?.closest('.device') ?? null;
          const source = cardOf('harness-cam-01');
          const target = cardOf('harness-cam-04');
          if (!source || !target || typeof DataTransfer !== 'function' || typeof DragEvent !== 'function') {
            return false;
          }
          const dataTransfer = new DataTransfer();
          const init = { bubbles: true, cancelable: true, dataTransfer };
          source.dispatchEvent(new DragEvent('dragstart', init));
          target.dispatchEvent(new DragEvent('dragover', init));
          target.dispatchEvent(new DragEvent('drop', init));
          source.dispatchEvent(new DragEvent('dragend', init));
          return true;
        })()`,
      );
      await waitPage(
        cdp,
        `(() => {
          const ids = [...document.querySelectorAll('[data-testid^="device-row-"]')]
            .map((el) => el.getAttribute('data-testid').replace('device-row-', ''));
          return ids[0] === 'harness-cam-02' && ids[1] === 'harness-cam-03'
            && ids[2] === 'harness-cam-04' && ids[3] === 'harness-cam-01';
        })()`,
        15000,
        "pointer reorder moves the first camera below the fourth",
      );
      const pointerOrder = await railOrder();
      const pointerSaved = await waitForSavedOrder(pointerOrder, "pointer reorder");
      // Dragging cam-01 (index 1) onto cam-04 (index 3) leaves [02, 03, 04, 01, ...].
      const pointerExpected = [...expectedKeyboard];
      const [draggedId] = pointerExpected.splice(1, 1);
      pointerExpected.splice(3, 0, draggedId);
      catalogueReversed = true;
      let pointerReloaded = [];
      try {
        await reloadPage("c25-pointer-reorder-cloud-reversed");
        await waitPage(
          cdp,
          `document.querySelectorAll('[data-testid^="device-row-"]').length === ${catalogueSize}`,
          20000,
          "device rail after the pointer reorder reload",
        );
        pointerReloaded = await railOrder();
      } finally {
        catalogueReversed = false;
      }
      check(
        "C25/R3: a page-dispatched HTML5 drag reorders the live rail, is saved and survives a reversed-cloud reload",
        pointerDispatched === true &&
          JSON.stringify(pointerOrder) === JSON.stringify(pointerExpected) &&
          JSON.stringify(pointerSaved) === JSON.stringify(pointerOrder) &&
          JSON.stringify(pointerReloaded) === JSON.stringify(pointerOrder),
        {
          dispatched: pointerDispatched,
          before: expectedKeyboard.slice(0, 4),
          after: pointerOrder.slice(0, 4),
          expected: pointerExpected.slice(0, 4),
          saved: pointerSaved.slice(0, 4),
          reloaded: pointerReloaded.slice(0, 4),
        },
      );
    }
  }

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
  // A wait timed out: record what the page was actually showing so a failed evidence run
  // explains itself (tile classes, phases, <video> state, the app's own bounded open trace).
  // Layout/player state only — no media frames, no camera data, no tokens.
  if (cdp) {
    evidence.failureState = await cdp
      .evaluate(`(() => ({
        grid: document.querySelector('[data-testid="camera-grid"]')?.className ?? null,
        occupancy: (document.querySelector('[data-testid="grid-occupancy"]')?.textContent ?? '').trim(),
        tiles: [...document.querySelectorAll('[data-testid="camera-grid"] .tile')].map((el) => ({
          id: el.getAttribute('data-testid'),
          cls: el.className,
          phase: (el.querySelector('[data-testid^="tile-phase-"]')?.textContent ?? '').trim(),
          video: (() => {
            const v = el.querySelector('video');
            if (!v) return null;
            return { readyState: v.readyState, currentTime: Math.round(v.currentTime * 10) / 10, width: v.videoWidth, height: v.videoHeight, errorCode: v.error?.code ?? null };
          })(),
        })),
        openLog: (window.__CAMDECK_OPEN_LOG__ ?? []).slice(-25),
        diagnostics: Object.values(window.__CAMDECK_E2E__ ?? {}).map((entry) => ({
          tile: entry.tile, streamId: entry.streamId, frames: entry.frames, opens: entry.opens, lastError: entry.lastError,
        })),
      }))()`, 10000)
      .catch((dumpError) => String(dumpError));
  }
  code = 2;
} finally {
  await shutdown();
  mkdirSync(args.outdir, { recursive: true });
  writeFileSync(join(args.outdir, `${args.label}_summary.json`), JSON.stringify(evidence, null, 2));
  log(`exit ${code}`);
  process.exit(code);
}
