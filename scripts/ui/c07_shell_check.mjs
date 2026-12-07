#!/usr/bin/env node
/**
 * C07 real-shell check: runs the built Tauri app in this Windows session, proves the
 * shipping origin strategy and the renderer→core channel against the actual WebView2,
 * captures a real screenshot, and verifies shutdown leaves no process/listener behind.
 *
 * This is deliberately a *shell* check, not a media test: C07 has no player (C08).
 *
 * What it proves (each recorded as a pass/fail assertion):
 *  1. the UI is served from `http://127.0.0.1:<port>/`, not `tauri://`;
 *  2. the loopback asset server serves HTML with the strict CSP and no CORS headers;
 *  3. the same-origin control API works inside WebView2 (`/api/ipc` typed envelope);
 *  4. a page at the loopback origin cannot call Tauri app commands (C04 finding — the
 *     capability set is empty by design), while the control API succeeds;
 *  5. navigation away from the loopback origin is blocked;
 *  6. closing the window runs shutdown and the loopback port is released.
 *
 * Usage:
 *   node scripts/ui/c07_shell_check.mjs [--exe <path>] [--outdir <dir>] [--scenario ready]
 *
 * Exit codes: 0 pass, 1 assertion failure, 2 environment/setup failure, 3 cleanup failure.
 */

import { spawn } from "node:child_process";
import { createServer } from "node:http";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, "..", "..");
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

const args = {
  exe: resolve(
    REPO_ROOT,
    "apps",
    "desktop",
    "src-tauri",
    "target",
    "debug",
    "camdeck-desktop.exe",
  ),
  outdir:
    process.env.CAMDECK_EVIDENCE_DIR ??
    resolve(REPO_ROOT, "..", "..", "..", ".agent-local", "evidence", "C07"),
  scenario: "ready",
  debugPort: 9733,
};
for (let index = 2; index < process.argv.length; index += 1) {
  const flag = process.argv[index];
  if (!flag.startsWith("--")) throw new Error(`unexpected argument ${flag}`);
  const name = flag.slice(2);
  if (!(name in args)) throw new Error(`unknown argument ${flag}`);
  args[name] = name === "debugPort" ? Number(process.argv[++index]) : process.argv[++index];
}

const log = (message) => process.stdout.write(`[c07-shell] ${message}\n`);
const evidence = {
  startedAt: new Date().toISOString(),
  exe: args.exe,
  scenario: args.scenario,
  assertions: [],
  stderr: [],
  origin: null,
  webview: {},
  screenshot: null,
  cleanup: {},
};
let exitCode = 2;
let child = null;

/** The frozen ADR-0004 §3.8.1 source list, with the exact mock engine origin. */
function frozenCsp(appOrigin) {
  return (
    "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
    "img-src 'self'; " +
    `media-src 'self' blob: ${appOrigin} http://127.0.0.1:39201; ` +
    `connect-src 'self' ${appOrigin} http://127.0.0.1:39201; ` +
    "font-src 'self'; worker-src 'self'; object-src 'none'; " +
    "base-uri 'none'; frame-src 'none'; form-action 'none'"
  );
}

function check(name, passed, detail) {
  evidence.assertions.push({ name, passed: Boolean(passed), detail });
  log(`${passed ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}`);
  return Boolean(passed);
}

/**
 * Windows loopback + Node's keep-alive pool occasionally hands a closed socket to the
 * next request (the server answers `Connection: close`); retry the same request a few
 * times so a transient reset cannot masquerade as an application failure.
 */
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

  send(method, params = {}, timeoutMs = 20000) {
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

  async evaluate(expression, timeoutMs = 15000) {
    const result = await this.send(
      "Runtime.evaluate",
      { expression, awaitPromise: true, returnByValue: true, userGesture: true },
      timeoutMs + 3000,
    );
    if (result.exceptionDetails) {
      throw new Error(`page exception: ${result.exceptionDetails.exception?.description ?? result.exceptionDetails.text}`);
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

async function waitCdp(port, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(`http://127.0.0.1:${port}/json/list`, { cache: "no-store" });
      const targets = await response.json();
      const page = targets.find((target) => target.type === "page" && target.webSocketDebuggerUrl);
      if (page) return page;
    } catch {
      /* not ready */
    }
    await sleep(250);
  }
  throw new Error("WebView2 CDP target not available");
}

async function shutdown() {
  const pid = child?.pid;
  if (pid && child.exitCode === null) {
    try {
      spawn("taskkill", ["/PID", String(pid), "/T", "/F"], { windowsHide: true, stdio: "ignore" });
    } catch {
      /* ignore */
    }
    await sleep(600);
  }
  evidence.cleanup.pid = pid ?? null;
  evidence.cleanup.processAlive = false;
  if (pid) {
    try {
      process.kill(pid, 0);
      evidence.cleanup.processAlive = true;
    } catch {
      evidence.cleanup.processAlive = false;
    }
  }
  if (evidence.origin) {
    const port = Number(new URL(evidence.origin).port);
    try {
      await fetch(`http://127.0.0.1:${port}/`, { signal: AbortSignal.timeout(500) });
      evidence.cleanup.portClosed = false;
    } catch {
      evidence.cleanup.portClosed = true;
    }
  }
}

async function main() {
  if (!existsSync(args.exe)) {
    log(`missing exe ${args.exe}; run: cargo build --features mock-backend`);
    return 2;
  }
  mkdirSync(args.outdir, { recursive: true });

  child = spawn(args.exe, [], {
    windowsHide: true,
    env: {
      ...process.env,
      CAMDECK_MOCK_SCENARIO: args.scenario,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${args.debugPort} --disable-features=msWebOOUI,msPdfOOUI`,
    },
  });
  child.stderr.on("data", (chunk) => {
    for (const line of String(chunk).split(/\r?\n/)) {
      if (line.trim()) evidence.stderr.push(line.trim());
    }
  });
  evidence.cspViolations = [];

  // 1. Origin line from the shell.
  const deadline = Date.now() + 20000;
  while (Date.now() < deadline && !evidence.origin) {
    const line = evidence.stderr.find((entry) => entry.includes("ui origin="));
    if (line) evidence.origin = line.split("ui origin=")[1].split(" ")[0];
    else await sleep(150);
  }
  check("shell logs a loopback origin", Boolean(evidence.origin?.startsWith("http://127.0.0.1:")), evidence.origin);
  if (!evidence.origin) return 2;

  // The origin log is printed right after bind; the accept loop may need a few ms. Wait
  // for the first successful HTTP response before asserting anything about the server.
  const readyDeadline = Date.now() + 15000;
  let serverReady = false;
  while (Date.now() < readyDeadline && !serverReady) {
    try {
      const probe = await fetch(`${evidence.origin}/`, { cache: "no-store" });
      serverReady = probe.ok;
    } catch {
      /* not listening yet */
    }
    if (!serverReady) await sleep(150);
  }
  check("loopback server is accepting requests", serverReady);

  // 2. Asset server: HTML + CSP, no CORS.
  const indexResponse = await fetchRetry(`${evidence.origin}/`, { cache: "no-store" });
  const html = await indexResponse.text();
  evidence.webview.indexStatus = indexResponse.status;
  check(
    "UI is served from the loopback HTTP origin",
    indexResponse.status === 200 && html.includes('id="app"'),
  );
  const csp = indexResponse.headers.get("content-security-policy");
  const expectedCsp = frozenCsp(evidence.origin);
  evidence.csp = { served: csp, expected: expectedCsp };
  check(
    "CSP equals the frozen ADR-0004 source list",
    csp === expectedCsp,
    csp ?? "missing CSP",
  );
  check(
    "CSP has no data:, loopback wildcard or Tauri IPC source",
    Boolean(csp) &&
      !csp.includes("data:") &&
      !csp.includes("127.0.0.1:*") &&
      !csp.includes("ipc.localhost"),
  );
  check(
    "HTML carries the <meta> CSP copy",
    html.includes('http-equiv="Content-Security-Policy"') && html.includes(expectedCsp),
  );
  check(
    "favicon is served from /favicon.svg and no data: URI is used",
    html.includes('href="/favicon.svg"') && !html.includes("data:image"),
  );
  const faviconResponse = await fetchRetry(`${evidence.origin}/favicon.svg`, { cache: "no-store" });
  check(
    "serves /favicon.svg as an SVG",
    faviconResponse.status === 200 &&
      (faviconResponse.headers.get("content-type") ?? "").includes("image/svg"),
    String(faviconResponse.status),
  );
  check(
    "no CORS headers on the UI origin",
    !indexResponse.headers.get("access-control-allow-origin"),
  );

  // 3. Control API over HTTP (outside the WebView).
  const envelope = await fetchRetry(`${evidence.origin}/api/ipc`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ command: "app_origin", payload: {} }),
  }).then((response) => response.json());
  check(
    "same-origin control API answers typed envelopes",
    envelope.ok === true && envelope.data?.origin === evidence.origin,
    JSON.stringify(envelope).slice(0, 160),
  );
  const foreignOrigin = await fetchRetry(`${evidence.origin}/api/ipc`, {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: "http://tauri.localhost" },
    body: JSON.stringify({ command: "app_origin", payload: {} }),
  });
  check("control API rejects a foreign Origin", foreignOrigin.status === 403, String(foreignOrigin.status));

  // 4. WebView2: page origin, control API, Tauri IPC denial (C04 finding).
  const target = await waitCdp(args.debugPort, 30000);
  const cdp = await CdpSession.connect(target.webSocketDebuggerUrl);
  await cdp.send("Page.enable");
  await cdp.send("Runtime.enable");
  await cdp.send("Log.enable");
  const recordViolation = (text) => {
    if (/content security policy/i.test(text) || /refused to (connect|load|execute)/i.test(text)) {
      evidence.cspViolations.push(text);
    }
  };
  cdp.on("Log.entryAdded", (params) => recordViolation(params.entry?.text ?? ""));
  cdp.on("Runtime.consoleAPICalled", (params) => {
    for (const arg of params.args ?? []) recordViolation(String(arg.value ?? arg.description ?? ""));
  });
  await sleep(1500);
  const pageOrigin = await cdp.evaluate("location.origin");
  evidence.webview.pageOrigin = pageOrigin;
  check("WebView2 page runs on the loopback origin", pageOrigin === evidence.origin, pageOrigin);

  const pageState = await cdp.evaluate(`(async () => {
    const response = await fetch('/api/ipc', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ command: 'device_list', payload: { refresh: true } }),
    });
    const body = await response.json();
    return {
      httpStatus: response.status,
      ok: body.ok,
      source: body.data?.source ?? null,
      devices: body.data?.devices?.length ?? null,
      hasTauriInternals: typeof window.__TAURI_INTERNALS__ === 'object',
      deviceRows: document.querySelectorAll('[data-testid^="device-row-"]').length,
      tiles: document.querySelectorAll('.tile').length,
      title: document.title,
    };
  })()`);
  evidence.webview.pageState = pageState;
  check(
    "typed control API works inside WebView2",
    pageState.httpStatus === 200 && pageState.ok === true && pageState.source === "mock",
    JSON.stringify(pageState),
  );

  let tauriInvokeRejected = false;
  let tauriInvokeError = null;
  const violationsBeforeInvoke = evidence.cspViolations.length;
  if (pageState.hasTauriInternals) {
    const invokeResult = await cdp.evaluate(
      `(async () => {
        try {
          await window.__TAURI_INTERNALS__.invoke('app_origin', { payload: {} });
          return { ok: true, error: null };
        } catch (error) {
          return { ok: false, error: String(error) };
        }
      })()`,
    );
    tauriInvokeRejected = invokeResult?.ok === false;
    tauriInvokeError = invokeResult?.error ?? null;
    evidence.webview.tauriInvokeError = tauriInvokeError;
    // No `#[tauri::command]` is registered by design (ADR-0004 freezes the same-origin
    // control channel). This assertion proves there is no app-command path and names the
    // actual error; it does not claim an ACL-denial posture.
    check(
      "loopback page has no Tauri app-command path (no app commands registered)",
      tauriInvokeRejected &&
        typeof tauriInvokeError === "string" &&
        /not allowed|not found|unknown|denied/i.test(tauriInvokeError),
      tauriInvokeError ?? "invoke unexpectedly succeeded",
    );
  } else {
    check("Tauri IPC bridge is not required by the renderer", true, "no __TAURI_INTERNALS__");
  }

  // Normal UI operation must not produce CSP violations. The deliberate probes below are
  // isolated so their expected console messages cannot mask a real regression here.
  check(
    "no CSP violations during normal UI operation",
    violationsBeforeInvoke === 0,
    evidence.cspViolations.slice(0, violationsBeforeInvoke).join(" | ") || undefined,
  );

  // Player bridge + shutdown commands (C08 hand-off surface; the real token minting and
  // player stats collection land in C08, this build answers through the mock backend).
  const postControl = async (command, payload) => {
    let lastError = null;
    for (let attempt = 0; attempt < 4; attempt += 1) {
      try {
        const response = await fetchRetry(`${evidence.origin}/api/ipc`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ command, payload }),
        });
        return await response.json();
      } catch (error) {
        lastError = error;
        await sleep(250);
      }
    }
    throw new Error(`control ${command} failed: ${lastError}`);
  };

  const capability = await postControl("issue_capability", {
    streamId: "demo-cam-01",
    scope: "playback",
  });
  check(
    "issue_capability returns a typed, one-stream grant",
    capability.ok === true &&
      capability.data?.scope === "playback" &&
      typeof capability.data?.token === "string" &&
      capability.data.token.startsWith("mock-capability-"),
  );
  const rejectedCapability = await postControl("issue_capability", {
    streamId: "../etc/passwd",
    scope: "playback",
  });
  check(
    "issue_capability validates the stream id",
    rejectedCapability.ok === false && rejectedCapability.error?.code === "invalid_argument",
  );
  const stats = await postControl("report_player_stats", {
    stats: {
      transport: "mse",
      firstFrameMs: 430,
      presentedFrames: 300,
      decodedFrames: 305,
      droppedFrames: 2,
      width: 1920,
      height: 1080,
      audioState: "muted",
      audioEnergy: 0,
      capabilityExpiresAtMs: null,
      fallbackCount: 0,
    },
  });
  check("report_player_stats accepts a bounded sample", stats.ok === true && stats.data?.accepted === true);
  const rejectedStats = await postControl("report_player_stats", {
    stats: {
      transport: "mse",
      firstFrameMs: 430,
      presentedFrames: 300,
      decodedFrames: 305,
      droppedFrames: 2,
      width: 1920,
      height: 1080,
      audioState: "muted",
      audioEnergy: 0,
      capabilityExpiresAtMs: null,
      fallbackCount: 5,
    },
  });
  check(
    "report_player_stats rejects an out-of-range sample",
    rejectedStats.ok === false && rejectedStats.error?.code === "invalid_argument",
  );

  // 5. Navigation lock: a remote navigation must be refused.
  await cdp.evaluate("window.location.href = 'https://example.invalid/'").catch(() => {});
  await sleep(900);
  const afterNavigation = await cdp.evaluate("location.origin").catch(() => null);
  check(
    "navigation away from the loopback origin is blocked",
    afterNavigation === evidence.origin,
    afterNavigation ?? "page gone",
  );
  await sleep(400);

  // CSP exact-origin probe: another loopback port must be blocked, the exact mock engine
  // origin must be permitted (a connection error is fine; a CSP error is not).
  const foreign = createServer((request, response) => {
    response.writeHead(200, { "Content-Type": "text/plain" });
    response.end("foreign loopback service");
  });
  await new Promise((done) => foreign.listen(0, "127.0.0.1", done));
  const foreignPort = foreign.address().port;
  evidence.cspProbe = { foreignPort, engineOrigin: "http://127.0.0.1:39201" };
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
      "fetch('http://127.0.0.1:39201/').then(() => 'resolved', (error) => 'rejected:' + error)",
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

  // 6. Real shell screenshot (WebView2 may return JPEG even when PNG is requested; keep
  //    the real encoding in the evidence filename so the artifact is not mislabelled).
  const finalPage = await cdp.evaluate(
    "({ href: location.href, title: document.title, body: (document.body?.innerText ?? '').slice(0, 160) })",
  );
  evidence.webview.finalPage = finalPage;
  check(
    "the shell still shows the app UI after the probes",
    typeof finalPage?.body === "string" &&
      finalPage.body.includes("CamDeck Fork") &&
      finalPage.href.startsWith(evidence.origin),
    JSON.stringify(finalPage),
  );
  const shot = await cdp.send("Page.captureScreenshot", { format: "png", fromSurface: true }, 20000);
  const buffer = Buffer.from(shot.data, "base64");
  const extension = buffer[0] === 0xff && buffer[1] === 0xd8 ? "jpg" : "png";
  const screenshotPath = resolve(args.outdir, "shell", `00_real_tauri_shell.${extension}`);
  mkdirSync(dirname(screenshotPath), { recursive: true });
  writeFileSync(screenshotPath, buffer);
  evidence.screenshot = {
    file: screenshotPath,
    encoding: extension,
    sha256: createHash("sha256").update(buffer).digest("hex"),
    bytes: buffer.length,
  };
  check("captured a real-shell screenshot", buffer.length > 1000, `${buffer.length} B (${extension})`);

  // The `shutdown` command releases engine/player resources without stopping the UI
  // server; run it after the screenshot so the captured shell shows the live UI.
  const shutdownResponse = await postControl("shutdown", {});
  check(
    "shutdown releases resources and acknowledges",
    shutdownResponse.ok === true && shutdownResponse.data?.accepted === true,
  );

  // 7. Graceful window close. `taskkill` without `/F` posts WM_CLOSE to the app window,
  //    which must run the CloseRequested shutdown path (engine seam + loopback server).
  cdp.close();
  spawn("taskkill", ["/PID", String(child.pid)], { windowsHide: true, stdio: "ignore" });
  const closeDeadline = Date.now() + 10000;
  while (Date.now() < closeDeadline && child.exitCode === null) await sleep(200);
  evidence.cleanup.exited = child.exitCode !== null;
  evidence.cleanup.exitCode = child.exitCode;
  evidence.cleanup.shutdownLogged = evidence.stderr.some((line) =>
    line.includes("loopback UI server stopped"),
  );
  check(
    "window close runs shutdown and exits the app",
    evidence.cleanup.exited === true && evidence.cleanup.shutdownLogged === true,
    `exited=${evidence.cleanup.exited} log=${evidence.cleanup.shutdownLogged}`,
  );
  if (child.exitCode === null) {
    log("app did not exit on WM_CLOSE; forcing termination to verify cleanup");
  }

  await shutdown();
  check("no app process remains", evidence.cleanup.processAlive === false);
  check("loopback port released", evidence.cleanup.portClosed === true);

  const failed = evidence.assertions.filter((entry) => !entry.passed);
  exitCode = failed.length === 0 ? 0 : 1;
  evidence.finishedAt = new Date().toISOString();
  evidence.exitCode = exitCode;
  evidence.passed = evidence.assertions.length - failed.length;
  evidence.failed = failed.length;
  writeFileSync(resolve(args.outdir, "shell", "shell-check.json"), JSON.stringify(evidence, null, 2));
  log(`${evidence.passed}/${evidence.assertions.length} assertions passed`);
  log(`evidence: ${resolve(args.outdir, "shell")}`);
  return exitCode;
}

try {
  exitCode = await main();
} catch (error) {
  log(`shell check error: ${error?.stack ?? error}`);
  evidence.error = String(error?.stack ?? error);
  exitCode = 2;
} finally {
  await shutdown().catch(() => {});
  mkdirSync(resolve(args.outdir, "shell"), { recursive: true });
  writeFileSync(resolve(args.outdir, "shell", "shell-check.json"), JSON.stringify(evidence, null, 2));
  log(`exit ${exitCode}`);
  process.exit(exitCode);
}
