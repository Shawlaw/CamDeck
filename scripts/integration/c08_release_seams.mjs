#!/usr/bin/env node
/**
 * C08-R04 release seam proof.
 *
 * The developer/evidence seams (`CAMDECK_E2E`, `CAMDECK_MOCK_SCENARIO`,
 * `CAMDECK_ENGINE_BIN`, `CAMDECK_E2E_STREAMS`, `CAMDECK_FFMPEG_BIN`,
 * `CAMDECK_ENGINE_WORKDIR`, `CAMDECK_UI_PORT`, `CAMDECK_CAPABILITY_TTL_SECS`) are
 * compiled out of release builds. This script proves it twice:
 *
 *  1. static: the release executable (and the production web bundle) contain none of the
 *     seam names / the renderer fault-injection key;
 *  2. dynamic: launching the release executable with every seam set has no effect — the
 *     listener port is random (not the requested one), no engine is spawned from
 *     `CAMDECK_ENGINE_BIN`, no synthetic streams are registered, and the data source is not
 *     the mock one.
 *
 * Usage:
 *   node scripts/integration/c08_release_seams.mjs \
 *     [--exe <release exe>] [--engine <engine exe for the sentinel copy>] \
 *     [--web-dist apps/web/dist] [--outdir <dir>] [--ui-port 53999]
 *
 * Exit codes: 0 proof passed, 1 assertion failed, 2 setup failure, 3 cleanup failure.
 */

import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, "..", "..");
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

const args = {
  exe: resolve(REPO_ROOT, "apps", "desktop", "src-tauri", "target", "release", "camdeck-desktop.exe"),
  engine: resolve(REPO_ROOT, "..", "..", "build", "c08e", "bin", "go2rtc-min.exe"),
  webDist: resolve(REPO_ROOT, "apps", "web", "dist"),
  outdir: resolve(REPO_ROOT, "..", "..", "evidence", "C08", "seams"),
  uiPort: 53999,
};
for (let index = 2; index < process.argv.length; index += 1) {
  const flag = process.argv[index];
  if (!flag.startsWith("--")) throw new Error(`unexpected argument ${flag}`);
  const name = flag
    .slice(2)
    .replace(/-([a-z])/g, (_, letter) => letter.toUpperCase());
  if (!(name in args)) throw new Error(`unknown argument ${flag}`);
  args[name] = name === "uiPort" ? Number(process.argv[++index]) : process.argv[++index];
}

const SEAM_NAMES = [
  "CAMDECK_E2E",
  "CAMDECK_E2E_STREAMS",
  "CAMDECK_ENGINE_BIN",
  "CAMDECK_ENGINE_WORKDIR",
  "CAMDECK_FFMPEG_BIN",
  "CAMDECK_MOCK_SCENARIO",
  "CAMDECK_UI_PORT",
  "CAMDECK_CAPABILITY_TTL_SECS",
];
const RENDERER_SEAMS = ["__camdeck_force_mse_fail", "__camdeck_pause_events"];

const evidence = { startedAt: new Date().toISOString(), assertions: [], static: {}, dynamic: {}, cleanup: {} };
let exitCode = 2;
let child = null;
let sentinelPath = null;

function check(name, passed, detail) {
  evidence.assertions.push({ name, passed: Boolean(passed), detail });
  process.stdout.write(`[c08-seams] ${passed ? "PASS" : "FAIL"} ${name}${detail ? ` — ${detail}` : ""}\n`);
  return Boolean(passed);
}

function writeEvidence(name, value) {
  const path = resolve(args.outdir, name);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, typeof value === "string" ? value : JSON.stringify(value, null, 2));
  return path;
}

function containsAscii(bytes, needle) {
  const haystack = bytes.toString("latin1");
  return haystack.includes(needle);
}

function processRows() {
  const result = spawnSync(
    "pwsh",
    ["-NoProfile", "-Command", "Get-CimInstance Win32_Process | Select-Object ProcessId,Name,ExecutablePath | ConvertTo-Json -Compress"],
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

function portListening(port) {
  const result = spawnSync(
    "pwsh",
    [
      "-NoProfile",
      "-Command",
      `$ErrorActionPreference='SilentlyContinue'; if (Get-NetTCPConnection -State Listen -LocalPort ${port} -LocalAddress 127.0.0.1) { 'yes' } else { 'no' }`,
    ],
    { windowsHide: true, encoding: "utf8" },
  );
  return (result.stdout ?? "").trim() === "yes";
}

async function main() {
  if (!existsSync(args.exe)) {
    process.stdout.write(`[c08-seams] missing release exe ${args.exe}\n`);
    return 2;
  }
  mkdirSync(args.outdir, { recursive: true });
  const exeBytes = readFileSync(args.exe);
  evidence.static.exe = {
    path: args.exe,
    bytes: exeBytes.length,
    sha256: createHash("sha256").update(exeBytes).digest("hex"),
    foundSeams: SEAM_NAMES.filter((name) => containsAscii(exeBytes, name)),
  };
  check(
    "release executable contains no developer/evidence seam names",
    evidence.static.exe.foundSeams.length === 0,
    JSON.stringify(evidence.static.exe.foundSeams),
  );

  const webAssetsDir = join(args.webDist, "assets");
  const webAssets = existsSync(webAssetsDir)
    ? readdirSync(webAssetsDir).filter((name) => name.endsWith(".js"))
    : [];
  const rendererSeamHits = [];
  for (const name of webAssets) {
    const bytes = readFileSync(join(webAssetsDir, name));
    for (const seam of RENDERER_SEAMS) {
      if (containsAscii(bytes, seam)) rendererSeamHits.push(`${name}:${seam}`);
    }
  }
  evidence.static.web = { dist: args.webDist, assets: webAssets.length, rendererSeamHits };
  check(
    "production web bundle has no renderer fault-injection/event-pause seam",
    webAssets.length > 0 && rendererSeamHits.length === 0,
    JSON.stringify(rendererSeamHits),
  );

  // Dynamic proof: sentinel engine copy that must never be spawned from the environment.
  const sentinelDir = mkdtempSync(join(tmpdir(), "camdeck-c08-seam-"));
  sentinelPath = join(sentinelDir, "c08-sentinel-engine.exe");
  if (args.engine && existsSync(args.engine)) copyFileSync(args.engine, sentinelPath);
  const streams = JSON.stringify({ "demo-cam-01": "rtsp://127.0.0.1:1/s1" });

  child = spawn(args.exe, [], {
    windowsHide: true,
    env: {
      ...process.env,
      CAMDECK_E2E: "1",
      CAMDECK_E2E_STREAMS: streams,
      CAMDECK_ENGINE_BIN: sentinelPath,
      CAMDECK_ENGINE_WORKDIR: sentinelDir,
      CAMDECK_FFMPEG_BIN: "C:\\ProgramData\\chocolatey\\bin\\ffmpeg.exe",
      CAMDECK_MOCK_SCENARIO: "nine",
      CAMDECK_UI_PORT: String(args.uiPort),
      CAMDECK_CAPABILITY_TTL_SECS: "2",
    },
  });
  const stderr = [];
  child.stderr.on("data", (chunk) => stderr.push(String(chunk)));
  const deadline = Date.now() + 20000;
  while (Date.now() < deadline && !stderr.join("").includes("window created")) await sleep(200);
  await sleep(1200);
  const text = stderr.join("");
  evidence.dynamic.stderr = text.split(/\r?\n/).filter(Boolean);
  const originLine = evidence.dynamic.stderr.find((line) => line.includes("ui origin="));
  const origin = originLine ? originLine.split("ui origin=")[1].split(" ")[0] : null;
  const port = origin ? Number(new URL(origin).port) : 0;
  evidence.dynamic.origin = origin;
  evidence.dynamic.requestedPort = args.uiPort;

  check(
    "release build serves a random loopback port (CAMDECK_UI_PORT ignored)",
    port > 0 && port !== args.uiPort,
    `origin=${origin} requested=${args.uiPort}`,
  );
  check(
    "release build does not auto-start an engine from CAMDECK_ENGINE_BIN",
    !text.includes("engine origin="),
    evidence.dynamic.stderr.filter((line) => line.includes("engine")).join(" | ") || "no engine line",
  );
  check(
    "release build registers no synthetic streams (CAMDECK_E2E_STREAMS ignored)",
    /streams=0/.test(text),
    evidence.dynamic.stderr.filter((line) => line.includes("streams=")).join(" | ") || "no streams line",
  );
  check(
    "release build does not use the synthetic device posture (CAMDECK_E2E ignored)",
    /data_source=Live|data_source=Unavailable|data_source=LiveData/i.test(text) ||
      !/data_source=Mock/.test(text),
    evidence.dynamic.stderr.filter((line) => line.includes("data_source")).join(" | "),
  );
  const sentinelProcesses = processRows().filter(
    (row) => String(row.ExecutablePath ?? "").toLowerCase() === sentinelPath.toLowerCase(),
  );
  check(
    "sentinel engine executable was never spawned",
    sentinelProcesses.length === 0,
    JSON.stringify(sentinelProcesses),
  );
  check(
    "no listener on the requested UI port",
    portListening(args.uiPort) === false,
    `port ${args.uiPort}`,
  );

  // Teardown: close the release app (the window would block; kill is the test teardown).
  spawnSync("taskkill", ["/PID", String(child.pid), "/F"], { windowsHide: true, stdio: "ignore" });
  await sleep(2000);
  const remaining = processRows().filter(
    (row) => String(row.ExecutablePath ?? "").toLowerCase() === args.exe.toLowerCase(),
  );
  const sentinelRemaining = processRows().filter(
    (row) => String(row.ExecutablePath ?? "").toLowerCase() === sentinelPath.toLowerCase(),
  );
  evidence.cleanup = {
    appRemaining: remaining.map((row) => row.ProcessId),
    sentinelRemaining: sentinelRemaining.map((row) => row.ProcessId),
    requestedPortListening: portListening(args.uiPort),
  };
  check("release app process exited and no engine sentinel remains", remaining.length === 0 && sentinelRemaining.length === 0, JSON.stringify(evidence.cleanup));

  const failed = evidence.assertions.filter((entry) => !entry.passed);
  exitCode = failed.length === 0 ? 0 : 1;
  evidence.finishedAt = new Date().toISOString();
  evidence.exitCode = exitCode;
  evidence.passed = evidence.assertions.length - failed.length;
  evidence.failed = failed.length;
  writeEvidence("99_release_seams.json", evidence);
  process.stdout.write(`[c08-seams] ${evidence.passed}/${evidence.assertions.length} assertions passed\n`);
  return exitCode;
}

try {
  exitCode = await main();
} catch (error) {
  evidence.error = String(error?.stack ?? error);
  process.stdout.write(`[c08-seams] error: ${evidence.error}\n`);
  exitCode = 2;
} finally {
  if (child && child.exitCode === null) spawnSync("taskkill", ["/PID", String(child.pid), "/F"], { windowsHide: true, stdio: "ignore" });
  try {
    writeEvidence("99_release_seams.json", evidence);
  } catch {
    /* ignore */
  }
  process.stdout.write(`[c08-seams] exit ${exitCode}\n`);
  process.exit(exitCode);
}
