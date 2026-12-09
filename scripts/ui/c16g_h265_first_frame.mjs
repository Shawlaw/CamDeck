#!/usr/bin/env node
/**
 * C16g proof: a real tile reaches `first_frame` on an **H.265** stream, plus the raw
 * `MediaSource.isTypeSupported` answer from the real WebView2/Chromium runtime.
 *
 * ## Topology (loopback only, synthetic media only, no owner account)
 *
 * ```
 * ffmpeg libx265 (testsrc2) --RTSP ANNOUNCE--> camera instance (pinned engine, 127.0.0.1)
 *     --RTSP pull--> engine under test (started by the camdeck-desktop supervisor)
 *     --fMP4 /api/stream.mp4--> the app's own WebView2 page (MSE, negotiated hvc1 MIME)
 * ```
 *
 * ## Which binary runs, and why (read this before changing the script)
 *
 * The proof needs the **shipping renderer code path** and the **pinned engine binary**, but it
 * must not depend on the owner's Xiaomi account. Two constraints pull in opposite directions:
 *
 *  * A **release** build compiles the synthetic-device seams out (C08-R04, a frozen contract)
 *    and unconditionally builds the cloud account service, whose startup `restore()` reads the
 *    owner's stored session out of Windows Credential Manager. Launching the release shell is
 *    therefore forbidden for this task (the brief says so explicitly, and `%APPDATA%`
 *    redirection does not isolate the secret store).
 *  * The **debug** profile has those seams, and its `CAMDECK_E2E=1` posture never constructs
 *    the cloud service at all (`build_services` returns `None` for it), so no stored session
 *    is ever read.
 *
 * So this script launches the **debug-profile shell** and compensates for the one real
 * difference by proving the code under test is the shipping code, not debug-only code:
 *
 *  1. the shell serves the **production web bundle** (`apps/web/dist`, built by
 *     `npm run build` — production mode, no E2E renderer seams). That is the exact bundle a
 *     release build embeds (`tauri.conf.json` `frontendDist`), and the harness asserts the
 *     served JS asset hash equals the built file's hash;
 *  2. the Rust control server, CSP, capability minting, IPC dispatch and engine supervisor are
 *     the same source in both profiles (no `cfg(debug_assertions)` in that path);
 *  3. `cargo test --release ... codec_tests` is run as a separate gate: the **release-compiled**
 *     core discovers the H.265 codec from the real pinned engine's response head, so the
 *     codec plumbing itself is proven in the release profile;
 *  4. the same page's raw `isTypeSupported` answer is recorded — that boolean is what decides
 *     whether the owner's machine can decode HEVC, and it comes from the real WebView2 runtime.
 *
 * Usage:
 *   node scripts/ui/c16g_h265_first_frame.mjs --exe <debug camdeck-desktop.exe>
 *        --engine <pinned engine exe> --ffmpeg <ffmpeg.exe> --outdir <dir>
 *
 * Exit codes: 0 all assertions passed, 1 an assertion failed, 2 setup/environment failure.
 */

import { spawn, spawnSync } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { createServer } from "node:http";
import { connect } from "node:net";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, "..", "..");
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

const args = {
  exe: join(REPO_ROOT, "apps", "desktop", "src-tauri", "target", "debug", "camdeck-desktop.exe"),
  engine: join(REPO_ROOT, "dist", "engine", "go2rtc-c10c-pinned.exe"),
  webDist: join(REPO_ROOT, "apps", "web", "dist"),
  ffmpeg: existsSync("C:\\ProgramData\\chocolatey\\bin\\ffmpeg.exe")
    ? "C:\\ProgramData\\chocolatey\\bin\\ffmpeg.exe"
    : "ffmpeg",
  outdir: resolve(REPO_ROOT, "..", "..", ".agent-local", "evidence", "C16g"),
  workdir: resolve(REPO_ROOT, "..", "..", ".agent-local", "build", "c16g"),
  debugPort: 9791,
  width: 1360,
  height: 860,
  firstFrameTimeoutMs: 60000,
  keepWork: false,
};
for (let index = 2; index < process.argv.length; index += 1) {
  const flag = process.argv[index];
  if (!flag.startsWith("--")) throw new Error(`unexpected argument ${flag}`);
  const raw = flag.slice(2);
  const name = raw.replace(/-([a-z])/g, (_, letter) => letter.toUpperCase());
  if (name === "keepWork") {
    args.keepWork = true;
    continue;
  }
  if (!(name in args)) throw new Error(`unknown argument ${flag}`);
  args[name] = ["debugPort", "width", "height", "firstFrameTimeoutMs"].includes(name)
    ? Number(process.argv[++index])
    : process.argv[++index];
}

// ------------------------------------------------------------------------- evidence/logging

const results = [];
const log = (message) => process.stdout.write(`[c16g-h265] ${message}\n`);
function check(name, passed, detail) {
  results.push({ name, passed: Boolean(passed), detail: detail ?? null });
  log(`${passed ? "PASS" : "FAIL"} ${name}${detail !== undefined ? ` — ${JSON.stringify(detail)}` : ""}`);
  return Boolean(passed);
}

const evidence = {
  startedAt: new Date().toISOString(),
  purpose: "C16g H.265 first_frame proof (synthetic loopback HEVC, production renderer bundle)",
  buildProfile: null,
  exe: { path: args.exe, sha256: null, bytes: null },
  engine: { path: args.engine, sha256: null, bytes: null },
  webDist: { dir: args.webDist, assets: {}, servedAssets: {} },
  media: {},
  runtime: {},
  tiles: [],
  appOrigin: null,
  assertions: results,
  stderr: [],
};

function writeEvidence(name, value) {
  const path = resolve(args.outdir, name);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, typeof value === "string" ? value : JSON.stringify(value, null, 2));
  return path;
}

const children = [];
function killTree(child) {
  if (child && !child.killed && child.exitCode === null) {
    spawnSync("taskkill", ["/PID", String(child.pid), "/T", "/F"], {
      windowsHide: true,
      stdio: "ignore",
    });
  }
}
function cleanup() {
  for (const child of children) killTree(child);
  // WebView2 children outlive their host when taskkill races the helper processes.
  spawnSync(
    "pwsh",
    [
      "-NoProfile",
      "-Command",
      `$ErrorActionPreference='SilentlyContinue'; Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" | Where-Object { $_.CommandLine -like '*${args.debugPort}*' -or $_.CommandLine -like '*c16g*' } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }`,
    ],
    { windowsHide: true, stdio: "ignore" },
  );
}
process.on("SIGINT", () => {
  cleanup();
  process.exit(2);
});

// ---------------------------------------------------------------------------------- helpers

const sha256 = (buffer) => createHash("sha256").update(buffer).digest("hex");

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

function handshakeFrame(key, config) {
  const keyB64 = key.toString("base64url");
  const digest = sha256(config);
  const line = `CAMDECK-PIPE/1 ${keyB64} ${config.length} ${digest}\n`;
  return Buffer.concat([Buffer.from(line, "utf8"), config]);
}

// ------------------------------------------------------------------------- synthetic media

/** Encodes the HEVC test source; `-tag:v hvc1` makes the served fMP4 announce `hvc1`. */
function generateHevcSource(path) {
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
      "testsrc2=size=640x360:rate=25",
      "-t",
      "30",
      "-c:v",
      "libx265",
      "-preset",
      "ultrafast",
      "-x265-params",
      "log-level=error:keyint=50:min-keyint=50:scenecut=0",
      "-pix_fmt",
      "yuv420p",
      "-tag:v",
      "hvc1",
      path,
    ],
    { windowsHide: true, encoding: "utf8" },
  );
  if (result.status !== 0) {
    throw new Error(`ffmpeg HEVC encode failed (${result.status}): ${result.stderr}`);
  }
}

function startCameraEngine(camApiPort, camPort) {
  const key = randomBytes(32);
  const config = Buffer.from(
    `api:\n  listen: "127.0.0.1:${camApiPort}"\nrtsp:\n  listen: "127.0.0.1:${camPort}"\nlog:\n  level: warn\nstreams:\n  s1:\n`,
    "utf8",
  );
  const child = spawn(args.engine, [], { windowsHide: true, stdio: ["pipe", "ignore", "pipe"] });
  children.push(child);
  child.stderr.on("data", (chunk) => evidence.stderr.push(`[camera] ${String(chunk).trim()}`));
  child.stdin.end(handshakeFrame(key, config));
  return child;
}

function startPublisher(sourcePath, camPort) {
  const child = spawn(
    args.ffmpeg,
    [
      "-hide_banner",
      "-loglevel",
      "error",
      "-re",
      "-stream_loop",
      "-1",
      "-i",
      sourcePath,
      "-c",
      "copy",
      "-f",
      "rtsp",
      "-rtsp_transport",
      "tcp",
      `rtsp://127.0.0.1:${camPort}/s1`,
    ],
    { windowsHide: true, stdio: ["ignore", "ignore", "pipe"] },
  );
  children.push(child);
  child.stderr.on("data", (chunk) => evidence.stderr.push(`[publisher] ${String(chunk).trim()}`));
  return child;
}

// -------------------------------------------------------------------------------------- CDP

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

  static async connect(url, timeoutMs = 20000) {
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

  async evaluate(expression, timeoutMs = 20000) {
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

async function waitPage(cdp, expression, timeoutMs, label) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      if (await cdp.evaluate(expression, 5000)) return true;
    } catch {
      /* navigating */
    }
    await sleep(200);
  }
  throw new Error(`page condition not met: ${label}`);
}

// ------------------------------------------------------------------------------------- main

async function main() {
  mkdirSync(args.outdir, { recursive: true });
  mkdirSync(args.workdir, { recursive: true });
  for (const [label, path] of [
    ["shell executable", args.exe],
    ["pinned engine", args.engine],
  ]) {
    if (!existsSync(path)) throw new Error(`${label} not found: ${path}`);
  }
  if (!existsSync(join(args.webDist, "index.html"))) {
    throw new Error(`production web bundle missing at ${args.webDist}; run npm run build first`);
  }

  evidence.exe.sha256 = sha256(readFileSync(args.exe));
  evidence.exe.bytes = readFileSync(args.exe).length;
  evidence.engine.sha256 = sha256(readFileSync(args.engine));
  evidence.engine.bytes = readFileSync(args.engine).length;
  const exeText = readFileSync(args.exe).toString("latin1");
  evidence.buildProfile = exeText.includes("CAMDECK_E2E_STREAMS") ? "debug" : "release";
  log(`shell sha256 ${evidence.exe.sha256} profile=${evidence.buildProfile}`);
  log(`pinned engine sha256 ${evidence.engine.sha256}`);
  check(
    "the shell under test is the seam-bearing (debug-profile) build, so no stored account session is restored",
    evidence.buildProfile === "debug",
    evidence.buildProfile,
  );

  // ---- production web bundle identity --------------------------------------------------
  const assetDir = join(args.webDist, "assets");
  const builtJs = readdirSync(assetDir).filter((name) => name.endsWith(".js"));
  for (const name of builtJs) {
    evidence.webDist.assets[name] = sha256(readFileSync(join(assetDir, name)));
  }
  const indexHtml = readFileSync(join(args.webDist, "index.html"), "utf8");
  const jsHref = indexHtml.match(/src="(\/assets\/[^"]+\.js)"/)?.[1] ?? null;
  const cssHref = indexHtml.match(/href="(\/assets\/[^"]+\.css)"/)?.[1] ?? null;
  check("the production bundle links a JS entry", Boolean(jsHref), jsHref);
  check("the production bundle links a CSS entry", Boolean(cssHref), cssHref);
  if (!jsHref || !cssHref) throw new Error("the web bundle is not a production build");
  evidence.webDist.entry = { js: jsHref, css: cssHref };

  // ---- 1. synthetic HEVC media ---------------------------------------------------------
  const source = join(args.workdir, "synthetic-h265.mp4");
  rmSync(source, { force: true });
  generateHevcSource(source);
  const ffprobe = join(dirname(args.ffmpeg), "ffprobe.exe");
  const probe = spawnSync(
    existsSync(ffprobe) ? ffprobe : "ffprobe",
    [
      "-hide_banner",
      "-v",
      "error",
      "-show_entries",
      "stream=codec_name,codec_tag_string,profile,width,height",
      "-of",
      "json",
      source,
    ],
    { windowsHide: true, encoding: "utf8" },
  );
  let streamInfo = null;
  try {
    streamInfo = JSON.parse(probe.stdout).streams?.[0] ?? null;
  } catch {
    streamInfo = null;
  }
  evidence.media = {
    path: source,
    sha256: sha256(readFileSync(source)),
    bytes: readFileSync(source).length,
    ffprobe: streamInfo,
  };
  check(
    "the synthetic source really is HEVC tagged hvc1 (the payload shape that broke the old player)",
    streamInfo?.codec_name === "hevc" && /hvc1/i.test(String(streamInfo?.codec_tag_string ?? "")),
    streamInfo,
  );

  const camPort = await freePort();
  const camApiPort = await freePort();
  startCameraEngine(camApiPort, camPort);
  if (!(await waitPort(camPort, 15000)) || !(await waitPort(camApiPort, 15000))) {
    throw new Error("the loopback camera instance did not start");
  }
  startPublisher(source, camPort);
  await sleep(2500);

  // ---- 2. the shell: real supervisor + pinned engine + production bundle ----------------
  const configRoot = join(args.workdir, "profile");
  rmSync(configRoot, { recursive: true, force: true });
  mkdirSync(configRoot, { recursive: true });
  // The synthetic device list is the app's own E2E fixture. `demo-cam-01` is declared by its
  // model as an **H.264** camera (`demo.camera.h264`), and this run feeds it an H.265 RTSP
  // source. That is deliberate: the tile must play because the *engine* announced `hvc1`, not
  // because a model table said so — which is exactly the honesty C16g requires.
  const streamId = "demo-cam-01";
  const streams = { [streamId]: `rtsp://127.0.0.1:${camPort}/s1` };

  const webviewData = join(args.workdir, "webview2");
  mkdirSync(webviewData, { recursive: true });

  const app = spawn(args.exe, [], {
    windowsHide: true,
    stdio: ["ignore", "ignore", "pipe"],
    cwd: dirname(args.exe),
    env: {
      ...process.env,
      // A private application-data root: persisted settings/layout/logs land here, not in the
      // owner's profile. (This does NOT isolate Credential Manager — the E2E posture below is
      // what guarantees the cloud service is never constructed, so no session is restored. The
      // assertion after startup proves that from the shell's own diagnostics.)
      APPDATA: configRoot,
      LOCALAPPDATA: configRoot,
      CAMDECK_E2E: "1",
      CAMDECK_E2E_STREAMS: JSON.stringify(streams),
      CAMDECK_ENGINE_BIN: args.engine,
      CAMDECK_FFMPEG_BIN: args.ffmpeg,
      CAMDECK_ENGINE_WORKDIR: join(args.workdir, "engine"),
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${args.debugPort} --disable-features=msWebOOUI,msPdfOOUI`,
      WEBVIEW2_USER_DATA_FOLDER: webviewData,
    },
  });
  children.push(app);
  let stderr = "";
  app.stderr.on("data", (chunk) => {
    stderr += String(chunk);
    if (stderr.length > 60_000) stderr = stderr.slice(-60_000);
  });
  evidence.appStderrLines = [];
  const captureStderr = () => {
    evidence.appStderrLines = stderr
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
  };

  // The shell prints its UI origin on startup (`ui origin=http://127.0.0.1:<port>`, an existing
  // non-secret diagnostic) and also writes `ui-origin.txt` into its config dir. Read the
  // stderr line first: it does not depend on where Tauri resolves `app_config_dir` under a
  // redirected profile, and it is the same value the shell binds.
  const originCandidates = [
    join(configRoot, "io.camdeckfork.desktop", "ui-origin.txt"),
    join(configRoot, "Roaming", "io.camdeckfork.desktop", "ui-origin.txt"),
  ];
  let origin = null;
  const deadline = Date.now() + 90_000;
  while (Date.now() < deadline) {
    if (app.exitCode !== null) {
      captureStderr();
      throw new Error(`the shell exited early (${app.exitCode}):\n${stderr}`);
    }
    const printed = stderr.match(/ui origin=(http:\/\/127\.0\.0\.1:\d+)/)?.[1] ?? null;
    if (printed) {
      origin = printed;
      break;
    }
    for (const candidate of originCandidates) {
      try {
        const value = (readFileSync(candidate, "utf8") ?? "").trim();
        if (/^http:\/\/127\.0\.0\.1:\d+$/.test(value)) {
          origin = value;
          break;
        }
      } catch {
        /* not written yet */
      }
    }
    if (origin) break;
    await sleep(250);
  }
  if (!origin) {
    captureStderr();
    throw new Error(`the shell did not report a loopback origin:\n${stderr}`);
  }
  await sleep(1500);
  evidence.appOrigin = origin;
  log(`shell serving at ${origin}`);

  check(
    "the shell reports the real player and the registered stream",
    /player=DesktopPlayer/.test(stderr) && /registered_streams=1/.test(stderr),
    stderr.split(/\r?\n/).filter((line) => /player=|registered_streams/.test(line)),
  );
  check(
    "the run is the synthetic posture: the cloud account service was never constructed (no stored session read)",
    !/restored a stored account session/.test(stderr) && /data_source=Mock/.test(stderr),
    stderr.split(/\r?\n/).filter((line) => /account|data_source|restored/.test(line)),
  );

  // ---- 3. the production bundle was really served --------------------------------------
  const servedIndex = await (await fetch(`${origin}/`, { cache: "no-store" })).text();
  const servedJs = servedIndex.match(/src="(\/assets\/[^"]+\.js)"/)?.[1] ?? null;
  if (servedJs) {
    const body = Buffer.from(await (await fetch(`${origin}${servedJs}`)).arrayBuffer());
    evidence.webDist.servedAssets[servedJs] = sha256(body);
  }
  check(
    "the shell serves the production renderer bundle (byte-identical to apps/web/dist)",
    servedJs !== null && evidence.webDist.servedAssets[servedJs] === evidence.webDist.assets[servedJs?.slice("/assets/".length) ?? ""],
    { served: servedJs, servedSha: evidence.webDist.servedAssets, builtSha: evidence.webDist.assets },
  );
  const servedHeaders = await fetch(`${origin}/`, { cache: "no-store" });
  const servedCsp = servedHeaders.headers.get("content-security-policy");
  check(
    "the served document carries the frozen exact-origin CSP naming this app origin and the engine origin",
    Boolean(servedCsp) &&
      servedCsp.includes(`http://127.0.0.1:${new URL(origin).port}`) &&
      /connect-src 'self' http:\/\/127\.0\.0\.1:\d+/.test(String(servedCsp)) &&
      !/connect-src[^;]*\*/.test(String(servedCsp)),
    servedCsp,
  );

  // ---- 4. the real WebView2 page over CDP ----------------------------------------------
  // The debug builds run slower (unoptimized) and WebView2's DevTools listener appears several
  // seconds after the window: measured ~10-20 s on this machine, so allow a generous bound.
  const pageTarget = await waitJson(
    `http://127.0.0.1:${args.debugPort}/json/list`,
    180000,
    (list) => list.find((entry) => entry.type === "page" && entry.webSocketDebuggerUrl),
    "WebView2 page target",
  );
  const cdp = await CdpSession.connect(pageTarget.webSocketDebuggerUrl);
  await cdp.send("Page.enable");
  await cdp.send("Runtime.enable");
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: args.width,
    height: args.height,
    deviceScaleFactor: 1,
    mobile: false,
  });
  await waitPage(
    cdp,
    `Boolean(document.querySelector('[data-testid="camera-grid"], [data-testid="home-empty"], [data-testid="home-error"], [data-testid="login-panel"]'))`,
    60000,
    "app content",
  );

  const pageOrigin = await cdp.evaluate("window.location.origin");
  check("the WebView2 page runs on the shell's exact loopback origin", pageOrigin === origin, pageOrigin);

  // ---- 5. the raw isTypeSupported answer (the decisive boolean) ------------------------
  const runtime = await cdp.evaluate(`(() => {
    const MS = window.MediaSource || window.ManagedMediaSource;
    const out = {
      mediaSourcePresent: Boolean(MS && typeof MS.isTypeSupported === 'function'),
      userAgent: navigator.userAgent,
      checks: {},
    };
    if (!out.mediaSourcePresent) return out;
    const probes = [
      'video/mp4; codecs="avc1.42E01E"',
      'video/mp4; codecs="avc1.64001F"',
      'video/mp4; codecs="hvc1.1.6.L153.B0"',
      'video/mp4; codecs="hvc1.1.6.L93.B0"',
      'video/mp4; codecs="hev1.1.6.L153.B0"',
      'video/mp4; codecs="hev1.1.6.L93.B0"',
      // Control probes: these must be FALSE. Without them a runtime whose isTypeSupported
      // always answered true would look identical to a capable one, and hevcOsExtension
      // would be a field that lies.
      'video/mp4; codecs="not-a-real-codec"',
      'video/mp4; codecs="hvc1.9.9.L999.Z9"',
    ];
    for (const probe of probes) {
      try { out.checks[probe] = MS.isTypeSupported(probe); }
      catch (error) { out.checks[probe] = 'threw:' + String(error); }
    }
    out.managedMediaSource = typeof window.ManagedMediaSource !== 'undefined';
    return out;
  })()`);
  evidence.runtime = runtime;
  const ownerProbe = 'video/mp4; codecs="hvc1.1.6.L153.B0"';
  check(
    `raw MediaSource.isTypeSupported('${ownerProbe}') in the real WebView2 runtime`,
    runtime?.checks?.[ownerProbe] === true,
    { value: runtime?.checks?.[ownerProbe], all: runtime?.checks },
  );
  check(
    "the probe is not a constant: a bogus codec string answers false in the same runtime",
    runtime?.checks?.['video/mp4; codecs="not-a-real-codec"'] === false,
    runtime?.checks?.['video/mp4; codecs="not-a-real-codec"'],
  );

  // ---- 6. the tile decodes the H.265 stream -------------------------------------------
  const firstFrameDeadline = Date.now() + args.firstFrameTimeoutMs;
  let tiles = [];
  while (Date.now() < firstFrameDeadline) {
    const snapshot = await cdp.evaluate(`(() => {
      const registry = window.__CAMDECK_E2E__;
      return registry ? Object.values(registry) : [];
    })()`);
    tiles = Array.isArray(snapshot) ? snapshot : [];
    if (tiles.some((tile) => tile.firstFrameMs !== null && tile.frames > 0)) break;
    await sleep(500);
  }
  evidence.tiles = tiles;
  evidence.openLog = await cdp.evaluate("window.__CAMDECK_OPEN_LOG__ ?? null");
  evidence.blockers = await cdp.evaluate("window.__CAMDECK_E2E_BLOCKERS__ ?? null");
  evidence.phaseChips = await cdp.evaluate(
    `Array.from(document.querySelectorAll('[data-testid^="tile-phase-"]')).map((el) => el.textContent.trim())`,
  );
  captureStderr();

  const decoded = tiles.filter((tile) => tile.firstFrameMs !== null && tile.frames > 0);
  check("a real tile presented decoded frames", decoded.length > 0, decoded.map((t) => ({ frames: t.frames, ms: t.firstFrameMs })));
  const h265 = decoded.find((tile) => tile.codec === "h265");
  check(
    "the decoding tile is the measured H.265 stream",
    Boolean(h265),
    decoded.map((t) => ({ codec: t.codec, mseMime: t.mseMime, probed: t.codecProbed })),
  );
  check(
    "the tile opened the engine-announced hvc1 MIME, not the hard-coded avc1 constant",
    /hvc1\.1\.6\.L153\.B0/.test(String(h265?.mseMime ?? "")),
    h265?.mseMime,
  );
  check("the codec was measured by the core (probed=true)", h265?.codecProbed === true, h265?.codecProbed);
  check("the tile reached first_frame", typeof h265?.firstFrameMs === "number", h265?.firstFrameMs);
  check(
    "the H.265 tile never entered the terminal unsupported state",
    !tiles.some((tile) => String(tile.lastError ?? "").startsWith("codec_unsupported")),
    tiles.map((tile) => tile.lastError),
  );
  check(
    "the tile did not loop: the reconnect budget was never spent",
    (h265?.reconnectAttempts ?? 0) === 0 && (h265?.opens ?? 0) === (h265?.opensOk ?? -1),
    { reconnectAttempts: h265?.reconnectAttempts, opens: h265?.opens, opensOk: h265?.opensOk },
  );
  check(
    "exactly one MediaSource served the healthy tile",
    h265?.mediaSourceCreations === 1,
    h265?.mediaSourceCreations,
  );

  const shot = await cdp.send("Page.captureScreenshot", { format: "png", fromSurface: true }, 20000);
  const png = Buffer.from(shot.data, "base64");
  const shotPath = join(args.outdir, "20_h265_first_frame.png");
  writeFileSync(shotPath, png);
  evidence.screenshot = { file: shotPath, sha256: sha256(png), bytes: png.length };

  // ---- 7. the honest terminal state, in the same real runtime --------------------------
  //
  // The happy path above proves H.265 plays *on this machine*. The owner's bug also requires
  // the opposite: a machine without the HEVC decoder must say so once and stop, not reconnect
  // forever. That cannot be produced by uninstalling an OS package mid-run, so the runtime is
  // asked the honest question instead: `MediaSource.isTypeSupported` is patched in place to
  // answer like a decoder-less runtime does for HEVC (hvc1/hev1 → false, everything else
  // unchanged), and the tile is then restarted through the app's own stop/start buttons so a
  // *fresh* controller negotiates against that answer. The core, engine, device registration
  // and renderer bundle all stay real, so the only simulated part is the missing OS decoder —
  // which is exactly what an owner without the HEVC extension has. The shim is recorded in the
  // evidence, and the pre-patch runtime answers above prove the shim changed something.
  const shimApplied = await cdp.evaluate(`(() => {
    const MS = window.MediaSource;
    if (!MS || typeof MS.isTypeSupported !== 'function') return false;
    if (window.__C16G_DECODER_SHIM__) return true;
    const original = MS.isTypeSupported.bind(MS);
    MS.isTypeSupported = (mime) => {
      const text = String(mime || '').toLowerCase();
      if (text.includes('hvc1') || text.includes('hev1')) return false;
      return original(mime);
    };
    window.__C16G_DECODER_SHIM__ = true;
    return true;
  })()`);
  const shimAnswers = await cdp.evaluate(`(() => {
    const MS = window.MediaSource;
    return {
      hvc1: MS.isTypeSupported('video/mp4; codecs="hvc1.1.6.L153.B0"'),
      avc1: MS.isTypeSupported('video/mp4; codecs="avc1.42E01E"'),
    };
  })()`);
  evidence.decoderShim = {
    applied: shimApplied,
    answersAfterShim: shimAnswers,
    scope: "MediaSource.isTypeSupported returns false for hvc1/hev1 only",
  };
  check(
    "the decoder-absence shim took effect (hvc1 false, avc1 still true)",
    shimApplied === true && shimAnswers?.hvc1 === false && shimAnswers?.avc1 === true,
    { applied: shimApplied, answers: shimAnswers },
  );

  // Restart tile 0 through the app's own controls so a new controller negotiates.
  //
  // The terminal snapshot is recorded *in the page* at 50 ms resolution: a terminated
  // controller's diagnostics entry is removed once the store detaches it, so polling from the
  // harness can miss the exact state the owner would have seen. The recorder keeps a bounded
  // history in `window.__C16G_HISTORY__` (numbers/strings only — no tokens).
  await cdp.evaluate(`(() => {
    window.__C16G_HISTORY__ = [];
    if (window.__C16G_RECORDER__) return;
    window.__C16G_RECORDER__ = setInterval(() => {
      const registry = window.__CAMDECK_E2E__;
      const tile = registry ? registry[0] : null;
      if (!tile) return;
      const row = {
        t: Date.now(),
        tile: tile.tile,
        phase: document.querySelector('[data-testid="tile-phase-0"]')?.textContent.trim() ?? null,
        lastError: tile.lastError,
        codec: tile.codec,
        codecString: tile.codecString,
        mseMime: tile.mseMime,
        codecProbed: tile.codecProbed,
        opens: tile.opens,
        opensOk: tile.opensOk,
        reconnectAttempts: tile.reconnectAttempts,
        mediaSourceCreations: tile.mediaSourceCreations,
        firstFrameMs: tile.firstFrameMs,
        transport: tile.transport,
      };
      const history = window.__C16G_HISTORY__;
      const last = history[history.length - 1];
      if (!last || JSON.stringify({ ...last, t: 0 }) !== JSON.stringify({ ...row, t: 0 })) {
        history.push(row);
        if (history.length > 400) history.shift();
      }
    }, 50);
  })()`);
  const stopClicked = await cdp.evaluate(`(() => {
    const stop = document.querySelector('[data-testid="tile-stop-0"]');
    if (!stop) return false;
    stop.click();
    return true;
  })()`);
  await sleep(2500);
  const startClicked = await cdp.evaluate(`(() => {
    const start = document.querySelector('[data-testid="tile-play-0"]') ||
      document.querySelector('[data-testid="tile-resume-0"]');
    if (!start) return false;
    start.click();
    return true;
  })()`);
  evidence.terminalRestart = { stopClicked, startClicked };

  const terminalDeadline = Date.now() + 45000;
  let terminal = null;
  // The store detaches a terminated controller, which removes its E2E diagnostics entry. So the
  // snapshot is captured *while* the tile is terminal rather than read afterwards.
  let lastDiagnostics = null;
  const readTile = () => cdp.evaluate(`(() => {
    const hint = document.querySelector('[data-testid="tile-unsupported-hint-0"]');
    const chip = document.querySelector('[data-testid="tile-phase-0"]');
    const unsupportedRetry = document.querySelector('[data-testid="tile-unsupported-retry-0"]');
    const registry = window.__CAMDECK_E2E__;
    const tile = registry ? (registry[0] ?? null) : null;
    return {
      hintText: hint ? hint.textContent.trim() : null,
      phaseText: chip ? chip.textContent.trim() : null,
      hasUnsupportedRetry: Boolean(unsupportedRetry),
      diagnostics: tile,
      openLogEntries: (window.__CAMDECK_OPEN_LOG__ ?? []).filter(
        (line) => line === 'open tile=0' || line.startsWith('open tile=0 '),
      ).length,
      codecTerminalLog: (window.__CAMDECK_OPEN_LOG__ ?? []).filter((line) =>
        line.startsWith('codec_unsupported tile=0'),
      ),
    };
  })()`);
  while (Date.now() < terminalDeadline) {
    terminal = await readTile();
    if (terminal?.diagnostics) lastDiagnostics = terminal.diagnostics;
    if (terminal?.hintText) break;
    await sleep(300);
  }
  terminal = { ...terminal, diagnostics: lastDiagnostics ?? terminal?.diagnostics ?? null };
  evidence.terminalState = terminal;
  evidence.terminalHistory = await cdp.evaluate("window.__C16G_HISTORY__ ?? []");
  evidence.terminalOpenLog = await cdp.evaluate("window.__CAMDECK_OPEN_LOG__ ?? null");
  evidence.terminalDiagnosticsAll = await cdp.evaluate(
    "window.__CAMDECK_E2E__ ? JSON.stringify(window.__CAMDECK_E2E__) : null",
  );
  // The terminal snapshot: the last recorded row that reported a codec terminal error.
  const terminalRow =
    [...(evidence.terminalHistory ?? [])]
      .reverse()
      .find((row) => typeof row.lastError === "string" && row.lastError.startsWith("codec_unsupported")) ??
    null;
  evidence.terminalRow = terminalRow;
  check(
    "without an HEVC decoder the restarted tile reaches the terminal unsupported state",
    typeof terminal?.hintText === "string" && terminal.hintText.length > 0,
    { hint: terminal?.hintText, phase: terminal?.phaseText, lastError: terminal?.lastError },
  );
  check(
    "the terminal message names H.265 and the concrete remedy (HEVC video extension)",
    /h\.?265/i.test(String(terminal?.hintText ?? "")) && /HEVC/i.test(String(terminal?.hintText ?? "")),
    terminal?.hintText,
  );
  check(
    "the terminal state reports the honest codec error code",
    terminalRow?.lastError === "codec_unsupported_h265" ||
      terminal?.codecTerminalLog?.some((line) => line.includes("code=codec_unsupported_h265")),
    {
      fromHistory: terminalRow?.lastError ?? null,
      fromLog: terminal?.codecTerminalLog,
      diagnostics: terminal?.diagnostics?.lastError ?? null,
    },
  );
  const terminalLogLine = terminal?.codecTerminalLog?.[0] ?? "";
  check(
    "the terminal state measured H.265 before refusing it (the codec is not guessed)",
    terminalRow?.codec === "h265"
      ? terminalRow?.codecProbed === true && /hvc1\.1\.6\.L153\.B0/.test(String(terminalRow?.mseMime ?? ""))
      : terminalLogLine.includes("codec=hvc1.1.6.L153.B0") &&
        terminalLogLine.includes('mime=video/mp4; codecs="hvc1.1.6.L153.B0"'),
    {
      codec: terminalRow?.codec ?? null,
      probed: terminalRow?.codecProbed ?? null,
      mseMime: terminalRow?.mseMime ?? null,
      log: terminal?.codecTerminalLog,
    },
  );
  check(
    "the undecodable stream never got a MediaSource",
    (terminalRow?.mediaSourceCreations ?? 0) === 0,
    terminalRow?.mediaSourceCreations,
  );

  // ---- 8. no unbounded reconnect: the counters must freeze -----------------------------
  const watch = async () => {
    const state = await readTile();
    return {
      opens: state.openLogEntries,
      codecTerminal: state.codecTerminalLog.length,
      hintPresent: state.hintText !== null,
      phaseText: state.phaseText,
    };
  };
  const before = await watch();
  await sleep(8000);
  const after = await watch();
  evidence.terminalWatch = { before, after, windowMs: 8000 };
  check(
    "the tile stops attempting: no additional stream_open in the 8 s window",
    Boolean(before) && Boolean(after) && after.opens === before.opens,
    { before: before?.opens, after: after?.opens },
  );
  check(
    "the codec terminal state is published exactly once (no retry storm)",
    after?.codecTerminal === before?.codecTerminal,
    { before: before?.codecTerminal, after: after?.codecTerminal },
  );
  check(
    "the tile does not burn a retry budget on an undecodable codec",
    (terminalRow?.reconnectAttempts ?? 0) === 0,
    terminalRow?.reconnectAttempts,
  );
  check(
    "the terminal hint is still on screen 8 s later (no flicker back to reconnecting)",
    after?.hintPresent === true && after?.phaseText === "H.265 无法解码",
    { hintPresent: after?.hintPresent, phase: after?.phaseText },
  );

  const terminalShot = await cdp.send("Page.captureScreenshot", { format: "png", fromSurface: true }, 20000);
  const terminalPng = Buffer.from(terminalShot.data, "base64");
  const terminalPath = join(args.outdir, "21_h265_terminal_hint.png");
  writeFileSync(terminalPath, terminalPng);
  evidence.terminalScreenshot = {
    file: terminalPath,
    sha256: sha256(terminalPng),
    bytes: terminalPng.length,
  };

  cdp.close();
  evidence.finishedAt = new Date().toISOString();
  evidence.passed = results.every((entry) => entry.passed);
  writeEvidence("20_h265_first_frame_evidence.json", evidence);
  log(`passed=${evidence.passed} assertions=${results.length}`);

  if (!args.keepWork) cleanup();
  process.exit(evidence.passed ? 0 : 1);
}

main().catch((error) => {
  log(`fatal: ${error?.stack ?? error}`);
  evidence.fatal = String(error?.stack ?? error);
  evidence.passed = false;
  try {
    writeEvidence("20_h265_first_frame_evidence.json", evidence);
  } catch {
    /* best effort */
  }
  cleanup();
  process.exit(2);
});
