#!/usr/bin/env node
/**
 * C07 screenshot + mock-state harness (reproducible, no third-party dependencies).
 *
 * Technique reused from `scripts/poc/c03_measure.mjs` (C03): serve the built UI over
 * loopback, launch headless Edge with a DevTools endpoint, drive the page over CDP and
 * capture real PNG screenshots. What is different here:
 *
 *  * the UI talks to the same-origin mock backend on `POST /api/ipc` (the exact contract
 *    the Rust loopback control endpoint implements), so failure/recovery flows are real
 *    backend state changes, not DOM pokes;
 *  * every captured state asserts something behavioural (tile count, banner present/absent,
 *    keyboard effect, toast text, zero console errors);
 *  * the run records a network audit: every HTTP request must be loopback (no CDN, font,
 *    image or telemetry host), and the CSP is checked on the served HTML;
 *  * screenshots are written outside the repository (gitignored evidence root) and the
 *    script is committed.
 *
 * Usage:
 *   node scripts/ui/c07_screenshots.mjs
 *   node scripts/ui/c07_screenshots.mjs --outdir <dir> --web-dist apps/web/dist
 *
 * Exit codes: 0 = all scenarios + assertions passed; 1 = an assertion/scenario failed;
 * 2 = environment/setup failure; 3 = cleanup could not be verified.
 */

import { spawn } from "node:child_process";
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
  outdir:
    process.env.CAMDECK_EVIDENCE_DIR ??
    resolve(REPO_ROOT, "..", "..", "..", ".agent-local", "evidence", "C07"),
  edge: "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  width: 1440,
  height: 900,
  "include-16": false,
  keep: false,
};
for (let index = 2; index < process.argv.length; index += 1) {
  const flag = process.argv[index];
  if (!flag.startsWith("--")) throw new Error(`unexpected argument ${flag}`);
  const name = flag.slice(2);
  if (name in args && typeof args[name] === "boolean") args[name] = true;
  else if (name === "width" || name === "height") args[name] = Number(process.argv[++index]);
  else if (name in args) args[name] = process.argv[++index];
  else throw new Error(`unknown argument ${flag}`);
}

const log = (message) => process.stdout.write(`[c07-ui] ${message}\n`);

// ------------------------------------------------------------------ assertions

const results = [];
function check(name, passed, detail) {
  results.push({ name, passed: Boolean(passed), detail });
  log(`${passed ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
  return Boolean(passed);
}

// ------------------------------------------------------------------ static server

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".json": "application/json; charset=utf-8",
  ".png": "image/png",
  ".ico": "image/x-icon",
  ".woff2": "font/woff2",
};

const MOCK_ENGINE_ORIGIN = "http://127.0.0.1:39201";
// Mirrors the Rust `build_csp`: the frozen ADR-0004 §3.8.1 source list, with the exact
// runtime app origin plus the exact mock engine origin. No wildcard, no Tauri IPC origin,
// and no `data:` source (the favicon is served from /favicon.svg).
function buildCsp(appOrigin) {
  return (
    "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
    "img-src 'self'; " +
    `media-src 'self' blob: ${appOrigin} ${MOCK_ENGINE_ORIGIN}; ` +
    `connect-src 'self' ${appOrigin} ${MOCK_ENGINE_ORIGIN}; ` +
    "font-src 'self'; worker-src 'self'; object-src 'none'; " +
    "base-uri 'none'; frame-src 'none'; form-action 'none'"
  );
}

function withMetaCsp(html, csp) {
  const tag = `<meta http-equiv="Content-Security-Policy" content="${csp}">`;
  const index = html.indexOf("<head>");
  return index >= 0 ? `${html.slice(0, index + 6)}${tag}${html.slice(index + 6)}` : `${tag}${html}`;
}

function startStaticServer(webDist, backend) {
  const server = createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    serveMockRequest(backend, req, res)
      .then((handled) => {
        if (handled) return;
        if (req.method !== "GET" && req.method !== "HEAD") {
          res.writeHead(405, { "Content-Type": "text/plain" }).end("method not allowed");
          return;
        }
        const appOrigin = `http://127.0.0.1:${server.address().port}`;
        const csp = buildCsp(appOrigin);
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
      const res = await fetch(url, { cache: "no-store" });
      const json = await res.json();
      const found = predicate(json);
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
      /* page navigating */
    }
    await sleep(150);
  }
  throw new Error(`page condition not met: ${label}`);
}

// ------------------------------------------------------------------ main

const evidence = {
  startedAt: new Date().toISOString(),
  mode: "headless-edge-cdp-mock-backend",
  webDist: args["web-dist"],
  viewport: { width: args.width, height: args.height },
  scenarios: [],
  screenshots: [],
  assertions: results,
  network: { requests: [], external: [], apiCalls: 0 },
  console: { errors: [], warnings: [] },
  cspViolations: [],
  csp: null,
  environment: {},
};

let edge = null;
let mockServer = null;
let cdp = null;
let userDataDir = null;
let exitCode = 0;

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
      spawn("taskkill", ["/PID", String(edge.pid), "/T", "/F"], { windowsHide: true }).on(
        "error",
        () => {},
      );
    } catch {
      /* ignore */
    }
    edge = null;
  }
  if (mockServer) {
    await new Promise((done) => mockServer.close(done));
    mockServer = null;
  }
  if (userDataDir && !args.keep) {
    try {
      rmSync(userDataDir, { recursive: true, force: true });
    } catch {
      /* ignore */
    }
  }
}

async function main() {
  if (!existsSync(args["web-dist"])) {
    log(`web dist missing: ${args["web-dist"]} (run: npm run build --prefix apps/web)`);
    return 2;
  }
  if (!existsSync(args.edge)) {
    log(`Edge not found: ${args.edge}`);
    return 2;
  }
  mkdirSync(args.outdir, { recursive: true });

  const backend = createMockBackend({ scenario: "ready" });
  const { server, port } = await startStaticServer(args["web-dist"], backend);
  mockServer = server;
  const origin = `http://127.0.0.1:${port}`;
  backend.setOrigin(origin);
  evidence.environment.mockOrigin = origin;
  log(`mock server ${origin}`);

  // CSP + no CORS on the served document (same policy as the Rust loopback server).
  const indexResponse = await fetch(`${origin}/`, { cache: "no-store" });
  const indexHtml = await indexResponse.text();
  const csp = indexResponse.headers.get("content-security-policy");
  const expectedCsp = buildCsp(origin);
  evidence.csp = csp;
  check(
    "served CSP equals the frozen ADR-0004 source list",
    csp === expectedCsp,
    csp ? `${csp}` : "missing CSP",
  );
  check(
    "HTML carries the <meta> CSP copy",
    indexHtml.includes('http-equiv="Content-Security-Policy"') && indexHtml.includes(expectedCsp),
  );
  check(
    "favicon is served from /favicon.svg and no data: URI is used",
    indexHtml.includes('href="/favicon.svg"') && !indexHtml.includes("data:image"),
  );
  const favicon = await fetch(`${origin}/favicon.svg`, { cache: "no-store" });
  check(
    "serves /favicon.svg as an SVG",
    favicon.status === 200 && (favicon.headers.get("content-type") ?? "").includes("image/svg"),
    String(favicon.status),
  );
  check(
    "serves no CORS headers (same-origin only)",
    !indexResponse.headers.get("access-control-allow-origin"),
  );

  userDataDir = resolve(tmpdir(), `camdeck-c07-${process.pid}-${Date.now()}`);
  mkdirSync(userDataDir, { recursive: true });
  evidence.environment.edge = { path: args.edge, version: null };
  const debugPort = 9500 + Math.floor(Math.random() * 400);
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
      `--window-size=${args.width},${args.height}`,
      "--force-device-scale-factor=1",
      "about:blank",
    ],
    { stdio: "ignore", windowsHide: true },
  );
  // The version probe above is best-effort only; never fail the run on it.
  try {
    const { stdout } = await new Promise((done, fail) => {
      const proc = spawn(args.edge, ["--version"], { windowsHide: true });
      let out = "";
      proc.stdout.on("data", (chunk) => (out += chunk));
      proc.on("error", fail);
      proc.on("close", () => done({ stdout: out }));
    });
    evidence.environment.edge.version = stdout.trim();
  } catch {
    evidence.environment.edge.version = null;
  }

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
    width: args.width,
    height: args.height,
    deviceScaleFactor: 1,
    mobile: false,
  });
  cdp.on("Network.requestWillBeSent", (params) => {
    const url = params.request?.url ?? "";
    if (!url.startsWith("http")) return;
    evidence.network.requests.push({ method: params.request.method, url });
    if (url.startsWith(`${origin}/api/ipc`)) evidence.network.apiCalls += 1;
    if (!url.startsWith(origin)) evidence.network.external.push(url);
  });
  cdp.on("Runtime.consoleAPICalled", (params) => {
    if (params.type === "error") {
      const text = params.args.map((arg) => arg.value ?? arg.description ?? "").join(" ");
      evidence.console.errors.push(text);
      if (/content security policy|refused to connect/i.test(text)) evidence.cspViolations.push(text);
    }
  });
  cdp.on("Runtime.exceptionThrown", (params) => {
    evidence.console.errors.push(params.exceptionDetails?.text ?? "exception");
  });
  cdp.on("Log.entryAdded", (params) => {
    if (params.entry.level === "error") {
      evidence.console.errors.push(params.entry.text);
      if (/content security policy|refused to connect/i.test(params.entry.text)) {
        evidence.cspViolations.push(params.entry.text);
      }
    }
  });

  const screenshot = async (name) => {
    const shot = await cdp.send("Page.captureScreenshot", { format: "png", fromSurface: true }, 20000);
    const buffer = Buffer.from(shot.data, "base64");
    const file = join(args.outdir, name);
    writeFileSync(file, buffer);
    const sha256 = createHash("sha256").update(buffer).digest("hex");
    evidence.screenshots.push({ file, sha256, bytes: buffer.length });
    log(`captured ${name} (${buffer.length} B)`);
    return file;
  };

  let navigationSeq = 0;
  const navigateFresh = async (url) => {
    const token = `c07-nav-${(navigationSeq += 1)}`;
    // Mark the old document; the new document must not carry the token.
    await cdp.evaluate(`window.__C07_NAV_TOKEN__ = ${JSON.stringify(token)}`).catch(() => {});
    await cdp.send("Page.navigate", { url });
    await waitPage(
      cdp,
      `window.__C07_NAV_TOKEN__ === undefined && Boolean(document.querySelector('[data-testid="camera-grid"], [data-testid="banner-devices"], [data-testid="device-list-loading"]'))`,
      25000,
      "fresh document bootstrap",
    );
  };

  const reload = async (scenario) => {
    if (scenario) backend.setScenario(scenario);
    await navigateFresh(`${origin}/`);
    // Device rows prove the list arrived; the fixed wait covers the 500 ms per-tile
    // connect transition in the UI state machine before a screenshot is meaningful.
    await waitPage(cdp, "document.querySelectorAll('[data-testid^=\"device-row-\"]').length > 0", 12000, "device rows");
    await sleep(1600);
  };

  // Deterministic grid for failure/recovery screenshots: six demo cameras in a 9-grid
  // (the earlier layout-picker scenarios intentionally truncate slots).
  const primeLayout = async () => {
    const ids = ["demo-cam-01", "demo-cam-02", "demo-cam-03", "demo-cam-04", "demo-cam-05", "demo-cam-06"];
    const slots = [...ids, null, null, null];
    await backend.handle("layout_set", {
      layout: { grid: "nine", slots, fullscreenSlot: null },
    });
  };

  const click = async (selector) => {
    const ok = await cdp.evaluate(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return false;
      el.click();
      return true;
    })()`);
    check(`click ${selector}`, ok);
    await sleep(250);
  };

  const press = async ({ key, code, virtualKeyCode, modifiers = 0, text }) => {
    const base = { key, code, windowsVirtualKeyCode: virtualKeyCode, nativeVirtualKeyCode: virtualKeyCode, modifiers };
    await cdp.send("Input.dispatchKeyEvent", { type: "keyDown", ...base, ...(text ? { text } : {}) });
    await cdp.send("Input.dispatchKeyEvent", { type: "keyUp", ...base });
    await sleep(350);
  };

  const scenario = async (name) => {
    log(`scenario ${name}`);
    evidence.scenarios.push(name);
  };

  // 1. Loading state (device list request held by the mock backend).
  await scenario("loading");
  backend.setScenario("loading");
  await navigateFresh(`${origin}/`);
  await waitPage(cdp, "Boolean(document.querySelector('[data-testid=\"device-list-loading\"]'))", 15000, "device list skeleton");
  await screenshot("01_loading.png");

  // 2. Ready state: auto layout by camera count (6 cameras -> 9-grid).
  await scenario("ready-auto-grid");
  await reload("ready");
  check(
    "auto layout selects nine for six cameras",
    await cdp.evaluate("document.querySelectorAll('[data-testid=\"camera-grid\"] .tile').length === 9"),
  );
  await screenshot("02_grid_nine_auto.png");

  // 3. Manual 1-grid.
  await scenario("grid-one");
  await click('[data-testid="grid-size-one"]');
  check(
    "1-grid has one tile",
    await cdp.evaluate("document.querySelectorAll('[data-testid=\"camera-grid\"] .tile').length === 1"),
  );
  await screenshot("03_grid_one.png");

  // 4. Manual 4-grid.
  await scenario("grid-four");
  await click('[data-testid="grid-size-four"]');
  check(
    "4-grid has four tiles",
    await cdp.evaluate("document.querySelectorAll('[data-testid=\"camera-grid\"] .tile').length === 4"),
  );
  await screenshot("04_grid_four.png");

  // 5. 9-grid + capability-gated controls visible.
  await scenario("grid-nine");
  await click('[data-testid="grid-size-nine"]');
  check(
    "capability controls are gated",
    await cdp.evaluate(
      "Boolean(document.querySelector('[data-testid=\"tile-ptz-0\"]')) && !document.querySelector('[data-testid=\"tile-ptz-1\"]')",
    ),
  );
  await screenshot("05_grid_nine.png");

  // 6. Fork-only 16-grid: deferred/experimental; only a flag-on evidence build exposes it.
  if (args["include-16"]) {
    await scenario("grid-sixteen-flag-on-dev-only");
    await click('[data-testid="grid-size-sixteen"]');
    check(
      "flag-on build renders 16 tiles and the experimental badge",
      await cdp.evaluate(
        "document.querySelectorAll('[data-testid=\"camera-grid\"] .tile').length === 16 && document.querySelector('[data-testid=\"grid-size-sixteen\"]').textContent.includes('实验性')",
      ),
    );
    check(
      "flag-on build shows the deferred 16-grid notice",
      await cdp.evaluate("Boolean(document.querySelector('[data-testid=\"grid16-deferred-notice\"]'))"),
    );
    // Reload to capture the persisted 16-grid without the transient settings toast.
    await reload("ready");
    check(
      "flag-on 16-grid layout persists across a reload",
      await cdp.evaluate(
        "document.querySelectorAll('[data-testid=\"camera-grid\"] .tile').length === 16",
      ),
    );
    await screenshot("06_grid_sixteen_flag_on_dev_only.png");
  } else {
    await scenario("grid-sixteen-deferred");
    check(
      "default build exposes only 1/4/9 (16-up deferred)",
      await cdp.evaluate(
        "!document.querySelector('[data-testid=\"grid-size-sixteen\"]') && document.querySelectorAll('[data-testid^=\"grid-size-\"]').length === 3",
      ),
    );
    await press({ key: "4", code: "Digit4", virtualKeyCode: 52, modifiers: 2 });
    check(
      "Ctrl+4 is inert in the default build",
      await cdp.evaluate("document.querySelector('[data-testid=\"grid-size-nine\"]').getAttribute('aria-pressed') === 'true'"),
    );
  }

  // 7. Engine down banner.
  await scenario("engine-down");
  await primeLayout();
  await reload("engine_down");
  await waitPage(cdp, "Boolean(document.querySelector('[data-testid=\"banner-engine\"]'))", 15000, "engine banner");
  await screenshot("07_engine_down.png");

  // 8. Recovery: engine comes back, retry clears the banner.
  await scenario("engine-recovered");
  backend.setScenario("ready");
  await click('[data-testid="banner-action-retry_engine"]');
  await waitPage(cdp, "!document.querySelector('[data-testid=\"banner-engine\"]')", 15000, "engine banner cleared");
  await screenshot("08_engine_recovered.png");

  // 9. Tile failure -> retry -> recovered.
  await scenario("tile-error");
  await primeLayout();
  await reload("ready");
  await waitPage(cdp, "Boolean(document.querySelector('[data-testid=\"tile-retry-2\"]'))", 15000, "offline tile");
  await screenshot("09_tile_offline.png");
  await click('[data-testid="tile-retry-2"]');
  await waitPage(cdp, "document.querySelector('[data-testid=\"tile-phase-2\"]').textContent.includes('就绪')", 15000, "tile recovered");
  await screenshot("10_tile_recovered.png");

  // 10. Expired account session + re-login.
  await scenario("auth-expired");
  await primeLayout();
  await reload("auth_expired");
  await waitPage(cdp, "Boolean(document.querySelector('[data-testid=\"banner-auth\"]'))", 15000, "auth banner");
  await screenshot("11_auth_expired.png");
  await click('[data-testid="banner-action-relogin"]');
  await waitPage(cdp, "!document.querySelector('[data-testid=\"banner-auth\"]')", 15000, "auth banner cleared");

  // 11. Keyboard: Ctrl+3 switches to the 9-grid (real CDP key events).
  await scenario("keyboard-grid");
  await primeLayout();
  await reload("ready");
  await click('[data-testid="grid-size-four"]');
  await press({ key: "3", code: "Digit3", virtualKeyCode: 51, modifiers: 2 });
  check(
    "Ctrl+3 switches to the nine grid",
    await cdp.evaluate("document.querySelector('[data-testid=\"grid-size-nine\"]').getAttribute('aria-pressed') === 'true'"),
  );
  await screenshot("12_keyboard_grid_nine.png");

  // 12. Zoom clamp via Ctrl+= (real key events).
  await scenario("keyboard-zoom");
  for (let index = 0; index < 5; index += 1) {
    await press({ key: "=", code: "Equal", virtualKeyCode: 187, modifiers: 2 });
  }
  check(
    "zoom clamps at 140%",
    await cdp.evaluate("document.querySelector('[data-testid=\"zoom-value\"]').textContent.trim() === '140%'"),
  );
  await screenshot("13_zoom_140.png");

  // 13. Deferred capability action -> toast (honest C08 hand-off).
  await scenario("toast-deferred");
  await reload("ready");
  await click('[data-testid="tile-ptz-0"]');
  check(
    "deferred capability action shows a C08 toast",
    await cdp.evaluate(
      "[...document.querySelectorAll('.toast__message')].some((el) => el.textContent.includes('云台控制') && el.textContent.includes('C08'))",
    ),
  );
  await screenshot("14_toast_deferred.png");

  // 14. About page (pins from the repository, mock label, loopback origin).
  await scenario("about");
  await reload("ready");
  await click('[data-testid="nav-about"]');
  await waitPage(cdp, "Boolean(document.querySelector('[data-testid=\"about-view\"]'))", 10000, "about view");
  check(
    "about shows the fork notice and mock badge",
    await cdp.evaluate(
      "document.querySelector('[data-testid=\"about-fork-notice\"]').textContent.includes('独立 fork') && Boolean(document.querySelector('[data-testid=\"about-mock-badge\"]'))",
    ),
  );
  check(
    "about shows non-empty upstream and patch SHAs",
    await cdp.evaluate(
      "(document.querySelector('[data-testid=\"about-upstream-commit\"]').textContent.trim().length === 40) && (document.querySelector('[data-testid=\"about-patch-sha\"]').textContent.trim().length === 64)",
    ),
  );
  await screenshot("15_about.png");

  // 15. Settings page.
  await scenario("settings");
  await reload("ready");
  await click('[data-testid="nav-settings"]');
  check(
    "settings expose local-only preferences",
    await cdp.evaluate("Boolean(document.querySelector('[data-testid=\"settings-view\"]'))"),
  );
  await screenshot("16_settings.png");

  // 16. Shortcut dialog.
  await scenario("shortcuts");
  await reload("ready");
  await press({ key: "?", code: "Slash", virtualKeyCode: 191, modifiers: 8, text: "?" });
  check(
    "? opens the shortcut dialog",
    await cdp.evaluate("Boolean(document.querySelector('[data-testid=\"shortcuts-dialog\"]'))"),
  );
  await screenshot("17_shortcuts.png");
  await press({ key: "Escape", code: "Escape", virtualKeyCode: 27 });

  // 17. Reduced motion is honoured by the stylesheet.
  await cdp.send("Emulation.setEmulatedMedia", {
    features: [{ name: "prefers-reduced-motion", value: "reduce" }],
  });
  check(
    "prefers-reduced-motion is respected",
    await cdp.evaluate("window.matchMedia('(prefers-reduced-motion: reduce)').matches"),
  );
  await cdp.send("Emulation.setEmulatedMedia", { features: [] });

  // ---------------------------------------------------------------- audits

  check("no external network requests", evidence.network.external.length === 0);
  check(
    "the UI used the same-origin control API",
    evidence.network.apiCalls > 0,
    `${evidence.network.apiCalls} calls`,
  );
  check("no console errors", evidence.console.errors.length === 0, evidence.console.errors.join(" | "));

  // ---------------------------------------------------------------- CSP exact-origin probe
  // Another loopback port must be blocked; the exact engine origin must be permitted.
  // Console CSP messages are expected only in this section and are recorded separately.
  const foreign = createServer((req, res) => {
    res.writeHead(200, { "Content-Type": "text/plain" });
    res.end("foreign loopback service");
  });
  await new Promise((done) => foreign.listen(0, "127.0.0.1", done));
  const foreignPort = foreign.address().port;
  evidence.cspProbe = { foreignPort, engineOrigin: MOCK_ENGINE_ORIGIN };
  try {
    const beforeForeign = evidence.cspViolations.length;
    await cdp.evaluate(
      `fetch('http://127.0.0.1:${foreignPort}/').then(() => 'resolved', (error) => 'rejected:' + error)`,
    );
    await sleep(500);
    const foreignViolations = evidence.cspViolations.slice(beforeForeign);
    check(
      "CSP blocks a different loopback port",
      foreignViolations.some((text) => text.includes(`127.0.0.1:${foreignPort}`)),
      foreignViolations.join(" | ") || "no CSP violation recorded",
    );

    const beforeEngine = evidence.cspViolations.length;
    await cdp.evaluate(
      `fetch('${MOCK_ENGINE_ORIGIN}/').then(() => 'resolved', (error) => 'rejected:' + error)`,
    );
    await sleep(500);
    const engineViolations = evidence.cspViolations.slice(beforeEngine);
    check(
      "CSP permits the exact engine origin (no violation)",
      !engineViolations.some((text) => text.includes("127.0.0.1:39201")),
      engineViolations.join(" | ") || undefined,
    );
    evidence.cspProbe.violations = evidence.cspViolations;
  } finally {
    await new Promise((done) => foreign.close(done));
  }

  const failed = results.filter((result) => !result.passed);
  exitCode = failed.length === 0 ? 0 : 1;
  evidence.finishedAt = new Date().toISOString();
  evidence.exitCode = exitCode;
  evidence.passed = results.length - failed.length;
  evidence.failed = failed.length;
  writeFileSync(join(args.outdir, "summary.json"), JSON.stringify(evidence, null, 2));
  log(`wrote ${join(args.outdir, "summary.json")}`);
  log(`${evidence.passed}/${results.length} assertions passed`);
  return exitCode;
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
  writeFileSync(join(args.outdir, "summary.json"), JSON.stringify(evidence, null, 2));
  log(`exit ${code}`);
  process.exit(code);
}
