#!/usr/bin/env node
/**
 * C16d live device-list probe: what the real release binary reports for a refused list.
 *
 * The owner's defect was that `device_list {refresh:true}` returned
 * `{"code":"cloud","detail":{"reason":"rejected"}}` with no reason. This script drives the
 * release binary's real control API and records, verbatim:
 *
 *  * the typed error envelope the renderer would receive (now carrying the fine-grained
 *    class and, when the cloud sends one, the business code + message);
 *  * the one-line redacted diagnostics entry the same failure appends.
 *
 * It performs **no sign-in**. It reads whatever session the app restored from Windows
 * Credential Manager on this machine, and it never prints a token or account id: the
 * `account_session_status` response is passed through a redactor that replaces `accountId`.
 *
 * Usage:
 *   node scripts/ui/c16d_device_probe.mjs --exe dist/try/camdeck-desktop.exe --outdir <dir>
 *
 * Exit codes: 0 = probe completed (whatever the verdict); 2 = setup failure.
 */

import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, "..", "..");
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

const args = {
  exe: join(REPO_ROOT, "dist", "try", "camdeck-desktop.exe"),
  outdir: resolve(REPO_ROOT, "..", "..", "..", ".agent-local", "evidence", "C16d"),
};
for (let index = 2; index < process.argv.length; index += 1) {
  const flag = process.argv[index];
  if (!flag.startsWith("--")) throw new Error(`unexpected argument ${flag}`);
  const name = flag.slice(2);
  if (name in args) args[name] = process.argv[++index];
  else throw new Error(`unknown argument ${flag}`);
}

const log = (message) => process.stdout.write(`[c16d-probe] ${message}\n`);

/** Replaces any account id so evidence never carries one. */
function redact(value) {
  return JSON.parse(
    JSON.stringify(value, (key, entry) =>
      key === "accountId" ? "<redacted>" : entry,
    ),
  );
}

async function control(origin, command, payload) {
  const response = await fetch(`${origin}/api/ipc`, {
    method: "POST",
    headers: { "Content-Type": "application/json", Origin: origin },
    body: JSON.stringify({ command, payload }),
  });
  const text = await response.text();
  try {
    return redact(JSON.parse(text));
  } catch {
    return { unparsed: text.slice(0, 400) };
  }
}

let app = null;

function cleanup() {
  if (app && !app.killed) {
    spawnSync("taskkill", ["/PID", String(app.pid), "/T", "/F"], {
      windowsHide: true,
      stdio: "ignore",
    });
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
  if (!existsSync(args.exe)) throw new Error(`release exe not found at ${args.exe}`);

  const configDir = join(process.env.APPDATA ?? "", "io.camdeckfork.desktop");
  const originFile = join(configDir, "ui-origin.txt");
  const diagFile = join(configDir, "device-diagnostics.log");
  try {
    if (existsSync(originFile)) writeFileSync(originFile, "");
  } catch {
    /* ignore */
  }
  // Record the diagnostics length first so the report can name only the lines this run added.
  const diagBefore = existsSync(diagFile) ? readFileSync(diagFile, "utf8").split("\n").length : 0;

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

  let origin = null;
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    if (app.exitCode !== null) throw new Error(`the app exited early:\n${stderr}`);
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
  log(`app serving at ${origin} (pid ${app.pid})`);

  const status = await control(origin, "account_session_status", {});
  const list = await control(origin, "device_list", { refresh: true });
  // Give the diagnostics sink a moment to flush (it writes synchronously, but be safe).
  await sleep(400);

  const diagLines = existsSync(diagFile)
    ? readFileSync(diagFile, "utf8").split("\n").filter(Boolean)
    : [];
  const newLines = diagLines.slice(Math.max(0, diagBefore - 1));

  const report = {
    capturedAt: new Date().toISOString(),
    exe: args.exe,
    note: [
      "No sign-in was performed. This probe reused the account session the app restored",
      "from Windows Credential Manager on this machine. No token, ssecurity, cookie or",
      "account id is recorded: accountId is redacted below, and the diagnostics line is",
      "names/codes-only by construction.",
    ].join(" "),
    accountSessionStatus: status,
    deviceList: list,
    diagnostics: {
      file: diagFile,
      linesAddedByThisRun: newLines,
    },
  };

  // Human-readable siblings for the summary.
  const md = [
    "# C16d live device-list probe (release binary)",
    "",
    `Captured: ${report.capturedAt}`,
    `Exe: \`${args.exe}\``,
    "",
    report.probeNote ?? report.note,
    "",
    "## `account_session_status`",
    "",
    "```json",
    JSON.stringify(status, null, 2),
    "```",
    "",
    "## `device_list {refresh:true}`",
    "",
    "```json",
    JSON.stringify(list, null, 2),
    "```",
    "",
    "## `device-diagnostics.log` lines added by this run",
    "",
    "```",
    newLines.length > 0 ? newLines.join("\n") : "(none)",
    "```",
    "",
  ].join("\n");

  writeFileSync(join(args.outdir, "46_live_control_probe.json"), JSON.stringify(report, null, 2));
  writeFileSync(join(args.outdir, "46_live_control_probe.txt"), md);
  log("wrote 46_live_control_probe.json / .txt");
  log(
    `device_list -> ${JSON.stringify(list.error ?? list.data ?? list).slice(0, 240)}`,
  );
  log(`diagnostics added: ${newLines.length > 0 ? newLines.join(" | ") : "(none)"}`);

  cleanup();
  process.exit(0);
}

main().catch((error) => {
  log(`fatal: ${error?.stack ?? error}`);
  cleanup();
  process.exit(2);
});
