#!/usr/bin/env node
/**
 * C16d live proof against the **real release binary**: first-paint requests are never dropped.
 *
 * The unit/integration tests prove the fix in-process; this script proves it against the
 * shipping artifact the owner runs:
 *
 *  1. launch `dist/try/camdeck-desktop.exe` (pinned engine next to it, production paths);
 *  2. wait for `%APPDATA%\io.camdeckfork.desktop\ui-origin.txt`;
 *  3. fire the renderer's first-paint set **concurrently** (index + CSS + JS + favicon, so
 *     more than the 8 connections the brief requires), several rounds;
 *  4. assert every response is 200 with the expected MIME and a non-empty body — in
 *     particular the stylesheet, which is what the owner's page lost;
 *  5. drive a real headless Edge at the app's origin over CDP and assert
 *     `document.styleSheets.length > 0` plus an applied computed style, then screenshot it.
 *
 * No account, token or real cloud call: the app runs signed out, and the assets are the
 * bundled ones. The owner's own running instance is untouched (this launches its own copy on
 * a loopback port allocated by the app itself).
 *
 * Usage:
 *   node scripts/ui/c16d_live_first_paint.mjs --exe dist/try/camdeck-desktop.exe --outdir <dir>
 *
 * Exit codes: 0 = every assertion passed; 1 = an assertion failed; 2 = setup failure.
 */

import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, "..", "..");
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

const args = {
  exe: join(REPO_ROOT, "dist", "try", "camdeck-desktop.exe"),
  outdir: resolve(REPO_ROOT, "..", "..", "..", ".agent-local", "evidence", "C16d"),
  edge: "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  rounds: 5,
  connections: 12,
  "debug-port": 9343,
  width: 1440,
  height: 900,
};
for (let index = 2; index < process.argv.length; index += 1) {
  const flag = process.argv[index];
  if (!flag.startsWith("--")) throw new Error(`unexpected argument ${flag}`);
  const name = flag.slice(2);
  if (["rounds", "connections", "debug-port", "width", "height"].includes(name)) {
    args[name] = Number(process.argv[++index]);
  } else if (name in args) args[name] = process.argv[++index];
  else throw new Error(`unknown argument ${flag}`);
}

const results = [];
const log = (message) => process.stdout.write(`[c16d-live] ${message}\n`);
function check(name, passed, detail) {
  results.push({ name, passed: Boolean(passed), detail: detail ?? null });
  log(`${passed ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
  return Boolean(passed);
}

const evidence = {
  startedAt: new Date().toISOString(),
  mode: "release-binary-live-first-paint",
  exe: args.exe,
  exeSha256: null,
  origin: null,
  rounds: [],
  edge: null,
  screenshots: [],
  assertions: results,
};

let app = null;
let edge = null;
let edgeProfile = null;
let cdp = null;

function cleanup() {
  try {
    cdp?.close();
  } catch {
    /* ignore */
  }
  for (const process of [edge, app]) {
    if (process && !process.killed) {
      spawnSync("taskkill", ["/PID", String(process.pid), "/T", "/F"], {
        windowsHide: true,
        stdio: "ignore",
      });
    }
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

// ------------------------------------------------------------------ CDP (minimal)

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

async function waitPage(cdp, expression, timeoutMs = 25000, label = expression) {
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

async function main() {
  mkdirSync(args.outdir, { recursive: true });
  if (!existsSync(args.exe)) throw new Error(`release exe not found at ${args.exe}`);
  evidence.exeSha256 = createHash("sha256").update(readFileSync(args.exe)).digest("hex");
  log(`exe ${args.exe} sha256 ${evidence.exeSha256}`);

  // The app records its origin here; remove any stale value from an earlier launch so the
  // wait below can only see *this* process's port.
  const configDir = join(process.env.APPDATA ?? "", "io.camdeckfork.desktop");
  const originFile = join(configDir, "ui-origin.txt");
  try {
    if (existsSync(originFile)) writeFileSync(originFile, "");
  } catch {
    /* ignore */
  }

  app = spawn(args.exe, [], {
    windowsHide: true,
    stdio: ["ignore", "ignore", "pipe"],
    cwd: dirname(args.exe),
  });
  let stderr = "";
  app.stderr?.on("data", (chunk) => {
    stderr += String(chunk);
    if (stderr.length > 20_000) stderr = stderr.slice(-20_000);
  });

  // Wait for the origin, then confirm the process is still alive (an early exit is a
  // build/packaging failure, not a first-paint result).
  let origin = null;
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    if (app.exitCode !== null) {
      throw new Error(`the app exited early (code ${app.exitCode}):\n${stderr}`);
    }
    try {
      const candidate = (readFileSync(originFile, "utf8") ?? "").trim();
      if (/^http:\/\/127\.0\.0\.1:\d+$/.test(candidate)) {
        origin = candidate;
        break;
      }
    } catch {
      /* not written yet */
    }
    await sleep(200);
  }
  if (!origin) throw new Error(`the app did not report a loopback origin:\n${stderr}`);
  evidence.origin = origin;
  log(`app serving at ${origin} (pid ${app.pid})`);

  // ---- 1. Concurrent first-paint burst against the real Rust server --------------------
  const indexHtml = await (await fetch(`${origin}/`, { cache: "no-store" })).text();
  const cssHref = indexHtml.match(/href="(\/assets\/[^"]+\.css)"/)?.[1] ?? null;
  const jsHref = indexHtml.match(/src="(\/assets\/[^"]+\.js)"/)?.[1] ?? null;
  check("the release app serves a document that links a stylesheet", Boolean(cssHref), cssHref ?? "none");
  check("the release app serves a document that links a script", Boolean(jsHref), jsHref ?? "none");
  if (!cssHref || !jsHref) throw new Error("bundled index.html is not a built UI");

  const target = (path) =>
    path === "/" ? { path: "/", mime: "text/html" } : path.endsWith(".css")
      ? { path, mime: "text/css" }
      : path.endsWith(".js")
        ? { path, mime: "text/javascript" }
        : { path, mime: "image/svg" };

  for (let round = 1; round <= args.rounds; round += 1) {
    // Repeat the CSS request more often than the others: it is the one that was dropped,
    // and a test that only asks once per round would under-sample the losing race.
    const plan = [];
    while (plan.length < args.connections) {
      plan.push(target("/"), target(cssHref), target(cssHref), target(jsHref), target("/favicon.svg"));
    }
    const selected = plan.slice(0, args.connections);

    const started = Date.now();
    // Fire all of them at the same time: this is the first-paint shape (the browser issues
    // these together), not a sequential loop.
    const responses = await Promise.all(
      selected.map(async (entry) => {
        try {
          const response = await fetch(`${origin}${entry.path}`, { cache: "no-store" });
          const body = await response.arrayBuffer();
          return {
            path: entry.path,
            status: response.status,
            mime: response.headers.get("content-type") ?? "",
            bytes: body.byteLength,
            expectedMime: entry.mime,
          };
        } catch (error) {
          return { path: entry.path, error: String(error), expectedMime: entry.mime };
        }
      }),
    );
    const elapsedMs = Date.now() - started;
    evidence.rounds.push({ round, elapsedMs, responses });

    const failed = responses.filter(
      (entry) =>
        entry.error !== undefined ||
        entry.status !== 200 ||
        entry.bytes === 0 ||
        !entry.mime.toLowerCase().includes(entry.expectedMime),
    );
    check(
      `round ${round}: all ${responses.length} concurrent first-paint requests answered 200 with the right MIME and a body`,
      failed.length === 0,
      failed.length === 0 ? `${elapsedMs} ms` : JSON.stringify(failed),
    );
    const cssResponses = responses.filter((entry) => entry.path.endsWith(".css"));
    check(
      `round ${round}: every stylesheet request succeeded (${cssResponses.length}/${cssResponses.length})`,
      cssResponses.every((entry) => entry.status === 200 && entry.bytes > 1000),
      JSON.stringify(cssResponses.map((entry) => ({ status: entry.status, bytes: entry.bytes }))),
    );
  }

  // ---- 2. Real browser render of the real app, over CDP -------------------------------
  if (!existsSync(args.edge)) throw new Error(`Edge not found at ${args.edge}`);
  edgeProfile = join(tmpdir(), `camdeck-c16d-live-edge-${process.pid}`);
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
  const pageTarget = await waitJson(
    `http://127.0.0.1:${args["debug-port"]}/json/list`,
    30000,
    (list) => list.find((entry) => entry.type === "page" && entry.webSocketDebuggerUrl),
    "Edge page target",
  );
  cdp = await CdpSession.connect(pageTarget.webSocketDebuggerUrl);
  await cdp.send("Page.enable");
  await cdp.send("Runtime.enable");
  await cdp.send("Network.enable");
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: args.width,
    height: args.height,
    deviceScaleFactor: 1,
    mobile: false,
  });

  const responses = new Map();
  const failures = [];
  cdp.on("Network.responseReceived", (params) => {
    const url = params.response?.url ?? "";
    if (!url.includes("/assets/")) return;
    responses.set(url, { status: params.response.status, mime: params.response.mimeType });
  });
  cdp.on("Network.loadingFailed", (params) => failures.push(params.errorText));

  await cdp.send("Page.navigate", { url: `${origin}/` });
  // Signed out: the QR login panel is the expected signed-out view on a live build.
  await waitPage(
    cdp,
    `Boolean(document.querySelector('[data-testid="login-panel"], [data-testid="camera-grid"], [data-testid="home-empty"], [data-testid="home-error"]'))`,
    30000,
    "app content",
  );
  await sleep(900);

  const rendered = await cdp.evaluate(`(() => {
    const sheets = [...document.styleSheets];
    const body = getComputedStyle(document.body);
    const panel = document.querySelector('[data-testid="login-panel"]');
    const card = panel ? getComputedStyle(panel.firstElementChild ?? panel) : null;
    return {
      sheetCount: sheets.length,
      sheetHrefs: sheets.map((sheet) => sheet.href),
      ruleCounts: sheets.map((sheet) => { try { return sheet.cssRules.length; } catch { return -1; } }),
      bodyBackground: body.backgroundColor,
      bodyFont: body.fontFamily,
      cssVariable: getComputedStyle(document.documentElement).getPropertyValue('--bg').trim(),
      panelRadius: card ? card.borderRadius : null,
      panelBackground: card ? card.backgroundColor : null,
      title: document.title,
      view: document.querySelector('[data-testid="login-panel"]') ? 'login'
        : document.querySelector('[data-testid="camera-grid"]') ? 'grid'
        : document.querySelector('[data-testid="home-empty"]') ? 'empty'
        : document.querySelector('[data-testid="home-error"]') ? 'error' : 'unknown',
    };
  })()`);
  evidence.edge = { rendered, assetResponses: Object.fromEntries(responses), failures };

  check("the release page loaded a stylesheet", rendered.sheetCount > 0, `count=${rendered.sheetCount}`);
  check(
    "the release page's stylesheet exposes rules (adopted, not blocked)",
    rendered.ruleCounts.some((count) => count > 0),
    JSON.stringify(rendered.ruleCounts),
  );
  check(
    "the release page has an applied computed style (body background from the sheet)",
    rendered.bodyBackground === "rgb(11, 15, 20)",
    `background=${rendered.bodyBackground}`,
  );
  check(
    "the design-token font stack is applied in the release page",
    /Segoe UI/.test(rendered.bodyFont ?? ""),
    `font=${rendered.bodyFont}`,
  );
  check(
    "the --bg design token resolves in the release page",
    rendered.cssVariable === "#0b0f14",
    `--bg=${rendered.cssVariable}`,
  );
  check(
    "no asset request failed in the real render",
    failures.length === 0,
    JSON.stringify(failures),
  );
  const cssResponse = cssHref ? responses.get(`${origin}${cssHref}`) : null;
  check(
    "the stylesheet request from the real page returned 2xx text/css",
    cssResponse && cssResponse.status >= 200 && cssResponse.status < 300 && /css/.test(cssResponse.mime ?? ""),
    JSON.stringify(cssResponse),
  );

  const shot = await cdp.send("Page.captureScreenshot", { format: "png", fromSurface: true }, 20000);
  const buffer = Buffer.from(shot.data, "base64");
  const file = join(args.outdir, "34_release_first_paint_styled.png");
  writeFileSync(file, buffer);
  evidence.screenshots.push({
    file,
    sha256: createHash("sha256").update(buffer).digest("hex"),
    bytes: buffer.length,
  });
  log(`captured 34_release_first_paint_styled.png (${buffer.length} B)`);

  evidence.finishedAt = new Date().toISOString();
  evidence.passed = results.every((entry) => entry.passed);
  evidence.appStderrTail = stderr.split("\n").filter(Boolean).slice(-8);
  writeFileSync(join(args.outdir, "35_live_first_paint_evidence.json"), JSON.stringify(evidence, null, 2));
  log("wrote 35_live_first_paint_evidence.json");

  cleanup();
  const failedAssertions = results.filter((entry) => !entry.passed);
  if (failedAssertions.length > 0) {
    log(`FAILED ${failedAssertions.length}/${results.length} assertions`);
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
