#!/usr/bin/env node
/**
 * C16d end-to-end proof: the real page loads its stylesheet, and the post-login home states
 * are styled rather than broken.
 *
 * Why this script exists: the owner's first-paint request for `/assets/index-*.css` failed
 * (the loopback server dropped it), so the page rendered with **no CSS** — raw buttons and
 * text. A `curl` returning 200 on retry does not prove the page is styled; only a real
 * browser rendering the real document does. This script therefore asserts, inside a
 * headless Edge page driven over CDP:
 *
 *  1. `document.styleSheets.length > 0` — the stylesheet was fetched, parsed and adopted;
 *  2. a **computed** style that can only come from that stylesheet (`body` background and
 *     `font-family`, plus a panel's `border-radius`), not a browser default;
 *  3. every `link[rel=stylesheet]` request got a 2xx response, checked from CDP network
 *     events, so a dropped first-paint CSS request is a hard failure;
 *  4. the styled empty and refused-device-list states render with their evidence, and a
 *     screenshot of each is written as an artifact.
 *
 * It runs against the committed mock backend (same `POST /api/ipc` contract the Rust shell
 * implements) served by a Node loopback static server that mirrors the Rust server's asset
 * allowlist, CSP and `no-store` policy. No Rust process, no real account, no external host.
 *
 * Usage:
 *   node scripts/ui/c16d_first_paint.mjs --outdir <evidence dir>
 *
 * Exit codes: 0 = every assertion passed; 1 = an assertion failed; 2 = setup failure.
 */

import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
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
  outdir: resolve(REPO_ROOT, "..", "..", "..", ".agent-local", "evidence", "C16d"),
  edge: "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  width: 1440,
  height: 900,
  "debug-port": 9341,
};
for (let index = 2; index < process.argv.length; index += 1) {
  const flag = process.argv[index];
  if (!flag.startsWith("--")) throw new Error(`unexpected argument ${flag}`);
  const name = flag.slice(2);
  if (name === "width" || name === "height" || name === "debug-port") args[name] = Number(process.argv[++index]);
  else if (name in args) args[name] = process.argv[++index];
  else throw new Error(`unknown argument ${flag}`);
}

const results = [];
const log = (message) => process.stdout.write(`[c16d-e2e] ${message}\n`);
function check(name, passed, detail) {
  results.push({ name, passed: Boolean(passed), detail: detail ?? null });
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

/** Mirrors the Rust `build_csp` exactly (frozen ADR-0004 §3.8.1 list). */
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
        // Same allowlist as the Rust server: index.html, favicon.svg, /assets/*.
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
        else res.end(readFileSync(file));
      })
      .catch((error) => {
        res.writeHead(500, { "Content-Type": "text/plain" }).end(String(error));
      });
  });
  return new Promise((done, fail) => {
    server.once("error", fail);
    server.listen(0, "127.0.0.1", () => done({ server, port: server.address().port }));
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
    await sleep(150);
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
    await sleep(120);
  }
  throw new Error(`page condition not met: ${label}`);
}

// ------------------------------------------------------------------ main

const evidence = {
  startedAt: new Date().toISOString(),
  mode: "headless-edge-cdp-mock-backend",
  webDist: args["web-dist"],
  viewport: { width: args.width, height: args.height },
  assertions: results,
  stylesheets: null,
  computedStyles: null,
  cssRequests: [],
  screenshots: [],
  console: { errors: [], cspViolations: [] },
};

let edge = null;
let edgeProfile = null;
let mockServer = null;
let cdp = null;

function cleanup() {
  try {
    cdp?.close();
  } catch {
    /* ignore */
  }
  if (edge && !edge.killed) {
    spawn("taskkill", ["/PID", String(edge.pid), "/T", "/F"], { windowsHide: true, stdio: "ignore" });
  }
  try {
    mockServer?.server?.close();
  } catch {
    /* ignore */
  }
}

process.on("SIGINT", () => {
  cleanup();
  process.exit(2);
});
process.on("uncaughtException", (error) => {
  log(`uncaught: ${error?.stack ?? error}`);
  cleanup();
  process.exit(2);
});

async function main() {
  mkdirSync(args.outdir, { recursive: true });
  if (!existsSync(args.edge)) throw new Error(`Edge not found at ${args.edge}`);
  const indexHtml = join(args["web-dist"], "index.html");
  if (!existsSync(indexHtml)) throw new Error(`built UI not found at ${indexHtml} (run npm run build)`);

  // The committed UI must reference a real stylesheet: if the build ever stopped emitting a
  // CSS link, "styleSheets.length" would be 0 for a reason unrelated to the server fix.
  const html = readFileSync(indexHtml, "utf8");
  const cssHref = html.match(/href="(\/assets\/[^"]+\.css)"/)?.[1] ?? null;
  check("built index.html links a stylesheet", Boolean(cssHref), cssHref ?? "no <link rel=stylesheet>");

  const backend = createMockBackend({ scenario: "ready" });
  mockServer = await startStaticServer(args["web-dist"], backend);
  const origin = `http://127.0.0.1:${mockServer.port}`;
  log(`serving built UI at ${origin}`);

  edgeProfile = join(tmpdir(), `camdeck-c16d-edge-${process.pid}`);
  mkdirSync(edgeProfile, { recursive: true });
  edge = spawn(
    args.edge,
    [
      `--remote-debugging-port=${args["debug-port"]}`,
      `--user-data-dir=${edgeProfile}`,
      "--headless=new",
      "--disable-gpu",
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-extensions",
      "--disable-background-networking",
      "about:blank",
    ],
    { windowsHide: true, stdio: "ignore" },
  );

  const target = await waitJson(
    `http://127.0.0.1:${args["debug-port"]}/json/list`,
    30000,
    (list) => list.find((entry) => entry.type === "page" && entry.webSocketDebuggerUrl),
    "Edge page target",
  );
  cdp = await CdpSession.connect(target.webSocketDebuggerUrl);
  await cdp.send("Page.enable");
  await cdp.send("Runtime.enable");
  await cdp.send("Network.enable");
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: args.width,
    height: args.height,
    deviceScaleFactor: 1,
    mobile: false,
  });

  // Track every network response so a dropped/short CSS fetch is provable, not assumed.
  const responses = new Map();
  cdp.on("Network.responseReceived", (params) => {
    const url = params.response?.url ?? "";
    if (!url.includes("/assets/")) return;
    responses.set(url, { status: params.response.status, mime: params.response.mimeType });
  });
  cdp.on("Network.loadingFailed", (params) => {
    evidence.cssRequests.push({ failed: true, error: params.errorText, requestId: params.requestId });
  });
  cdp.on("Runtime.consoleAPICalled", (params) => {
    if (params.type !== "error") return;
    const text = params.args.map((arg) => arg.value ?? arg.description ?? "").join(" ");
    evidence.console.errors.push(text);
    if (/content security policy|refused to connect/i.test(text)) {
      evidence.console.cspViolations.push(text);
    }
  });

  const screenshot = async (name) => {
    const shot = await cdp.send("Page.captureScreenshot", { format: "png", fromSurface: true }, 20000);
    const buffer = Buffer.from(shot.data, "base64");
    const file = join(args.outdir, name);
    writeFileSync(file, buffer);
    const sha256 = createHash("sha256").update(buffer).digest("hex");
    evidence.screenshots.push({ file, sha256, bytes: buffer.length });
    log(`captured ${name} (${buffer.length} B, sha256 ${sha256.slice(0, 16)}…)`);
    return file;
  };

  const navigate = async (url, readyExpression, label) => {
    await cdp.send("Page.navigate", { url });
    await waitPage(cdp, readyExpression, 25000, label);
    // Let the tile state machine settle so the screenshot is representative.
    await sleep(1200);
  };

  // ---- 1. First paint: the stylesheet must be loaded, parsed and applied ----------------
  await navigate(
    `${origin}/`,
    `Boolean(document.querySelector('[data-testid="camera-grid"]'))`,
    "grid first paint",
  );

  const stylesheetInfo = await cdp.evaluate(`(() => {
    const sheets = [...document.styleSheets];
    const links = [...document.querySelectorAll('link[rel="stylesheet"]')].map((link) => link.href);
    return {
      count: sheets.length,
      hrefs: sheets.map((sheet) => sheet.href),
      links,
      // A cross-origin sheet exposes no cssRules; same-origin ones do. The count proves the
      // stylesheet is not just referenced but adopted with readable rules.
      ruleCounts: sheets.map((sheet) => {
        try { return sheet.cssRules.length; } catch { return -1; }
      }),
    };
  })()`);
  evidence.stylesheets = stylesheetInfo;
  check(
    "document.styleSheets.length > 0",
    stylesheetInfo.count > 0,
    `count=${stylesheetInfo.count} hrefs=${JSON.stringify(stylesheetInfo.hrefs)}`,
  );
  check(
    "the served stylesheet is the one the document links",
    Boolean(cssHref) && stylesheetInfo.hrefs.some((href) => href?.endsWith(cssHref)),
    JSON.stringify(stylesheetInfo.hrefs),
  );
  check(
    "the adopted stylesheet exposes its rules (same-origin, not blocked)",
    stylesheetInfo.ruleCounts.some((count) => count > 0),
    JSON.stringify(stylesheetInfo.ruleCounts),
  );

  // A computed style that cannot be a browser default: the design token background is
  // #0b0f14 (dark theme) and the font stack starts with "Segoe UI". If the stylesheet were
  // dropped, body would be transparent/white and the font would be the browser default.
  const computed = await cdp.evaluate(`(() => {
    const body = getComputedStyle(document.body);
    const app = document.querySelector('.app');
    const panel = document.querySelector('[data-testid="camera-grid"]');
    const panelStyle = panel ? getComputedStyle(panel) : null;
    return {
      bodyBackground: body.backgroundColor,
      bodyFont: body.fontFamily,
      appBackgroundImage: app ? getComputedStyle(app).backgroundImage : null,
      gridGap: panelStyle ? panelStyle.gap : null,
      cssVariable: getComputedStyle(document.documentElement).getPropertyValue('--bg').trim(),
    };
  })()`);
  evidence.computedStyles = computed;
  check(
    "a stylesheet value is actually applied (body background from the sheet)",
    computed.bodyBackground === "rgb(11, 15, 20)",
    `background=${computed.bodyBackground}`,
  );
  check(
    "the design-token font stack is applied",
    /Segoe UI/.test(computed.bodyFont ?? ""),
    `font=${computed.bodyFont}`,
  );
  check(
    "CSS custom properties resolve (--bg token)",
    computed.cssVariable === "#0b0f14",
    `--bg=${computed.cssVariable}`,
  );
  check(
    "the grid uses the sheet's layout rule (gap > 0)",
    computed.gridGap !== null && computed.gridGap !== "normal" && parseFloat(computed.gridGap) > 0,
    `gap=${computed.gridGap}`,
  );

  // The CSS request itself: a 2xx with the text/css MIME, from the network layer.
  const cssResponse = cssHref ? responses.get(`${origin}${cssHref}`) : null;
  evidence.cssRequests.push({ url: cssHref, response: cssResponse ?? null });
  check(
    "the stylesheet request returned 2xx text/css",
    cssResponse && cssResponse.status >= 200 && cssResponse.status < 300 && /css/.test(cssResponse.mime ?? ""),
    JSON.stringify(cssResponse),
  );
  check(
    "no stylesheet request failed (no dropped first-paint CSS)",
    !evidence.cssRequests.some((entry) => entry.failed === true),
    JSON.stringify(evidence.cssRequests),
  );

  await screenshot("30_first_paint_grid_styled.png");

  // ---- 2. Signed in, no cameras: the styled empty state -------------------------------
  backend.setScenario("empty");
  await navigate(
    `${origin}/`,
    `Boolean(document.querySelector('[data-testid="home-empty"]'))`,
    "empty state",
  );
  const emptyInfo = await cdp.evaluate(`(() => {
    const panel = document.querySelector('[data-testid="home-empty"]');
    if (!panel) return null;
    const style = getComputedStyle(panel);
    return {
      text: panel.textContent.replace(/\\s+/g, ' ').trim(),
      borderColor: style.borderColor,
      borderRadius: style.borderRadius,
      background: style.backgroundColor,
      gridPresent: Boolean(document.querySelector('[data-testid="camera-grid"]')),
      retry: Boolean(document.querySelector('[data-testid="home-retry"]')),
      signOut: Boolean(document.querySelector('[data-testid="home-signout"]')),
    };
  })()`);
  check("the empty state renders instead of an empty grid", emptyInfo !== null && emptyInfo.gridPresent === false);
  check(
    "the empty state is styled (sheet-driven radius/background, not browser default)",
    emptyInfo !== null && emptyInfo.borderRadius !== "0px" && emptyInfo.background !== "rgba(0, 0, 0, 0)",
    JSON.stringify({ radius: emptyInfo?.borderRadius, background: emptyInfo?.background }),
  );
  check("the empty state explains itself", /没有找到摄像头/.test(emptyInfo?.text ?? ""), emptyInfo?.text);
  check("the empty state offers retry and sign-out", Boolean(emptyInfo?.retry && emptyInfo?.signOut));
  await screenshot("31_home_empty_state.png");

  // ---- 3. Signed in, device list refused: the styled, actionable error state -----------
  backend.setScenario("cloud_rejected");
  await navigate(
    `${origin}/`,
    `Boolean(document.querySelector('[data-testid="home-error"]'))`,
    "error state",
  );
  const errorInfo = await cdp.evaluate(`(() => {
    const panel = document.querySelector('[data-testid="home-error"]');
    if (!panel) return null;
    const style = getComputedStyle(panel);
    const code = document.querySelector('[data-testid="home-cloud-code"]');
    const text = panel.textContent.replace(/\\s+/g, ' ').trim();
    return {
      text,
      code: code ? code.textContent.trim() : null,
      // The code must appear exactly once: a label that interpolates it and a value node
      // that repeats it would render "Cloud code: 70016 70016".
      codeOccurrences: (text.match(/70016/g) ?? []).length,
      borderColor: style.borderColor,
      borderRadius: style.borderRadius,
      gridPresent: Boolean(document.querySelector('[data-testid="camera-grid"]')),
      retry: Boolean(document.querySelector('[data-testid="home-retry"]')),
      signOut: Boolean(document.querySelector('[data-testid="home-signout"]')),
    };
  })()`);
  check("the error state renders instead of an empty or broken grid", errorInfo !== null && errorInfo.gridPresent === false);
  check("the error state shows the Xiaomi business code", errorInfo?.code === "70016", errorInfo?.code);
  check(
    "the business code is rendered exactly once (no duplicated label/value)",
    errorInfo?.codeOccurrences === 1,
    `occurrences=${errorInfo?.codeOccurrences} text=${errorInfo?.text}`,
  );
  check(
    "the error state is styled (danger accent border from the sheet)",
    errorInfo !== null && errorInfo.borderRadius !== "0px" && errorInfo.borderColor !== "",
    JSON.stringify({ radius: errorInfo?.borderRadius, border: errorInfo?.borderColor }),
  );
  check("the error state offers retry and sign-out", Boolean(errorInfo?.retry && errorInfo?.signOut));
  await screenshot("32_home_error_state.png");

  // ---- 4. R1: a failed *refresh* keeps the live wall mounted --------------------------
  // The high-gate regression: a transient `network` blip on a refresh unmounted the grid,
  // whose tile teardown closed every stream. A real browser is the only place that proves
  // the tiles and their <video> elements survive, so this drives a refresh failure over a
  // wall that is already up.
  backend.setScenario("ready");
  await navigate(
    `${origin}/`,
    `document.querySelectorAll('[data-testid^="device-row-"]').length > 0 && Boolean(document.querySelector('[data-testid="camera-grid"]'))`,
    "grid before refresh failure",
  );
  const beforeRefresh = await cdp.evaluate(`(() => {
    const tiles = [...document.querySelectorAll('[data-testid^="tile-"]')]
      .filter((node) => /^tile-\\d+$/.test(node.getAttribute('data-testid') || ''));
    return {
      tiles: tiles.length,
      videos: document.querySelectorAll('video').length,
      rows: document.querySelectorAll('[data-testid^="device-row-"]').length,
    };
  })()`);

  // Fail the next device-list call (the Refresh button path) while keeping the loaded data.
  await cdp.evaluate(`window.__C16D_IPCS__ = window.__C16D_IPCS__ || 0; true`);
  backend.failNextDeviceLists(1);
  const clicked = await cdp.evaluate(`(() => {
    const button = document.querySelector('[data-testid="refresh-devices"]');
    if (!button) return false;
    button.click();
    return true;
  })()`);
  check("the refresh button exists on the live grid", clicked);
  await sleep(1200);

  const afterRefresh = await cdp.evaluate(`(() => {
    const tiles = [...document.querySelectorAll('[data-testid^="tile-"]')]
      .filter((node) => /^tile-\\d+$/.test(node.getAttribute('data-testid') || ''));
    const banner = document.querySelector('[data-testid="banner-devices"]');
    return {
      tiles: tiles.length,
      videos: document.querySelectorAll('video').length,
      rows: document.querySelectorAll('[data-testid^="device-row-"]').length,
      gridPresent: Boolean(document.querySelector('[data-testid="camera-grid"]')),
      fullPageError: Boolean(document.querySelector('[data-testid="home-error"]')),
      bannerPresent: Boolean(banner),
      bannerText: banner ? banner.textContent.replace(/\\s+/g, ' ').trim() : null,
      bannerDismissible: Boolean(document.querySelector('[data-testid="banner-dismiss"]')),
      bannerRetry: Boolean(document.querySelector('[data-testid="banner-action-retry_devices"]')),
    };
  })()`);
  evidence.refreshFailure = { beforeRefresh, afterRefresh };

  check(
    "a failed refresh keeps the camera grid mounted (R1)",
    afterRefresh.gridPresent === true && afterRefresh.fullPageError === false,
    JSON.stringify(afterRefresh),
  );
  check(
    "a failed refresh keeps every tile and its <video> element (no teardown)",
    afterRefresh.tiles === beforeRefresh.tiles &&
      afterRefresh.tiles > 0 &&
      afterRefresh.videos >= beforeRefresh.videos,
    JSON.stringify({ before: beforeRefresh, after: afterRefresh }),
  );
  check(
    "a failed refresh keeps the device list on screen",
    afterRefresh.rows === beforeRefresh.rows && afterRefresh.rows > 0,
    JSON.stringify({ before: beforeRefresh.rows, after: afterRefresh.rows }),
  );
  check(
    "a failed refresh is reported as a dismissible banner with retry",
    afterRefresh.bannerPresent === true &&
      afterRefresh.bannerDismissible === true &&
      afterRefresh.bannerRetry === true,
    JSON.stringify(afterRefresh.bannerText != null ? { text: afterRefresh.bannerText } : afterRefresh),
  );
  await screenshot("36_refresh_failure_keeps_wall.png");

  // Dismissing it must not disturb the wall either.
  const dismissed = await cdp.evaluate(`(() => {
    const button = document.querySelector('[data-testid="banner-dismiss"]');
    if (!button) return false;
    button.click();
    return true;
  })()`);
  await sleep(400);
  const afterDismiss = await cdp.evaluate(`(() => ({
    gridPresent: Boolean(document.querySelector('[data-testid="camera-grid"]')),
    bannerPresent: Boolean(document.querySelector('[data-testid="banner-devices"]')),
    tiles: [...document.querySelectorAll('[data-testid^="tile-"]')]
      .filter((node) => /^tile-\\d+$/.test(node.getAttribute('data-testid') || '')).length,
  }))()`);
  evidence.refreshFailure.afterDismiss = afterDismiss;
  check("the refresh banner can be dismissed", dismissed);
  check(
    "dismissing the banner leaves the wall playing",
    afterDismiss.gridPresent === true &&
      afterDismiss.bannerPresent === false &&
      afterDismiss.tiles === beforeRefresh.tiles,
    JSON.stringify(afterDismiss),
  );

  // ---- 5. R2: the loading state is real ----------------------------------------------
  backend.setScenario("loading");
  await cdp.send("Page.navigate", { url: `${origin}/` });
  await waitPage(
    cdp,
    `Boolean(document.querySelector('[data-testid="home-loading"]'))`,
    15000,
    "loading state",
  );
  const loadingInfo = await cdp.evaluate(`(() => {
    const panel = document.querySelector('[data-testid="home-loading"]');
    const style = panel ? getComputedStyle(panel) : null;
    return {
      present: Boolean(panel),
      text: panel ? panel.textContent.replace(/\\s+/g, ' ').trim() : null,
      busy: panel ? panel.getAttribute('aria-busy') : null,
      radius: style ? style.borderRadius : null,
      gridPresent: Boolean(document.querySelector('[data-testid="camera-grid"]')),
    };
  })()`);
  evidence.loadingState = loadingInfo;
  check("the loading state renders (R2)", loadingInfo.present === true, JSON.stringify(loadingInfo));
  check(
    "the loading state uses the documented copy and is styled",
    /正在读取设备/.test(loadingInfo.text ?? "") &&
      loadingInfo.busy === "true" &&
      loadingInfo.radius !== "0px",
    JSON.stringify({ text: loadingInfo.text, busy: loadingInfo.busy, radius: loadingInfo.radius }),
  );
  check(
    "the loading state does not render an empty grid",
    loadingInfo.gridPresent === false,
    JSON.stringify(loadingInfo),
  );
  await screenshot("37_home_loading_state.png");

  check("no console error escaped a state change", evidence.console.errors.length === 0, JSON.stringify(evidence.console.errors));
  check("no CSP violation was reported", evidence.console.cspViolations.length === 0, JSON.stringify(evidence.console.cspViolations));

  evidence.finishedAt = new Date().toISOString();
  evidence.passed = results.every((entry) => entry.passed);
  writeFileSync(join(args.outdir, "33_first_paint_evidence.json"), JSON.stringify(evidence, null, 2));
  log(`wrote 33_first_paint_evidence.json`);

  cleanup();
  const failed = results.filter((entry) => !entry.passed);
  if (failed.length > 0) {
    log(`FAILED ${failed.length}/${results.length} assertions`);
    process.exit(1);
  }
  log(`PASSED ${results.length}/${results.length} assertions`);
  process.exit(0);
}

main().catch((error) => {
  log(`fatal: ${error?.stack ?? error}`);
  cleanup();
  process.exit(2);
});
