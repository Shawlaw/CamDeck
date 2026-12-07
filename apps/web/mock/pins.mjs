// Build pins for the browser mock backend.
//
// The mock must not invent SHAs: it reads the same repository pin files the Rust build
// script reads, so the About page in the screenshot harness shows the real evaluated
// upstream/engine SHAs (and `tests/ipc-contract.spec.ts` compares these values with the
// Rust-generated contract fixture).
//
// This file is Node-only (reads the filesystem); it is never bundled into the web app.

import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
export const REPO_ROOT = resolve(HERE, "../../..");

export const APP_VERSION = "0.1.0-dev.1";
export const APP_NAME = "CamDeck Fork";
export const APP_CHANNEL = "mock-preview";

function parseAssignments(text) {
  const values = {};
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#") || line.startsWith("[")) continue;
    const match = /^("?[A-Za-z0-9_./-]+"?)\s*=\s*"([^"]*)"/.exec(line);
    if (match) values[match[1]] = match[2];
  }
  return values;
}

function countFeatureMatrix(text) {
  const lines = text.split(/\r?\n/).filter((line) => line.trim().length > 0);
  const header = lines.shift().split("\t");
  const stateIndex = header.indexOf("upstream_state");
  const targetIndex = header.indexOf("port_target");
  if (stateIndex < 0 || targetIndex < 0) {
    throw new Error("feature-matrix.tsv is missing upstream_state/port_target columns");
  }
  const counts = {
    total: 0,
    implemented: 0,
    absent: 0,
    deferred: 0,
    required: 0,
    notApplicable: 0,
  };
  for (const line of lines) {
    const cells = line.split("\t");
    if (cells.length <= Math.max(stateIndex, targetIndex)) {
      throw new Error("feature-matrix.tsv row is truncated");
    }
    counts.total += 1;
    if (cells[stateIndex].startsWith("implemented")) counts.implemented += 1;
    else counts.absent += 1;
    if (cells[targetIndex] === "required") counts.required += 1;
    else if (cells[targetIndex] === "deferred") counts.deferred += 1;
    else if (cells[targetIndex] === "not-applicable") counts.notApplicable += 1;
    else throw new Error(`unexpected port_target ${cells[targetIndex]}`);
  }
  return counts;
}

/** Reads the repository pins and returns the About payload fields (without dataSource). */
export function readPins() {
  const lockText = readFileSync(resolve(REPO_ROOT, "tools.lock.toml"), "utf8");
  const lock = parseAssignments(lockText);
  const pick = (key) => {
    const value = lock[key] ?? lock[`"${key}"`];
    if (!value) throw new Error(`tools.lock.toml is missing the pin ${key}`);
    return value;
  };
  const patchBytes = readFileSync(resolve(REPO_ROOT, "engine_patch/go2rtc_camdeck.patch"));
  const patchSha256 = createHash("sha256").update(patchBytes).digest("hex");
  const patchLockSha256 = pick("engine_patch/go2rtc_camdeck.patch");
  const baseCommit = pick("engine_base_commit");
  const baseCommitFile = readFileSync(resolve(REPO_ROOT, "engine_patch/BASE_COMMIT"), "utf8").trim();
  const features = countFeatureMatrix(
    readFileSync(resolve(REPO_ROOT, "docs/upstream/feature-matrix.tsv"), "utf8"),
  );
  return {
    appName: APP_NAME,
    appVersion: APP_VERSION,
    appChannel: APP_CHANNEL,
    upstream: {
      repository: pick("camdeck_repository"),
      tag: pick("camdeck_baseline_tag"),
      commit: pick("camdeck_baseline_commit"),
      recordedAt: pick("recorded_at"),
    },
    engine: {
      repository: pick("engine_repository"),
      baseCommit,
      baseCommitFile,
      baseCommitMatchesLock: baseCommit === baseCommitFile,
      patchPath: "engine_patch/go2rtc_camdeck.patch",
      patchSha256,
      patchLockSha256,
      patchHashMatchesLock: patchSha256 === patchLockSha256,
      license: pick("engine_license"),
    },
    features: {
      total: features.total,
      implemented: features.implemented,
      absent: features.absent,
      deferred: features.deferred,
      required: features.required,
      notApplicable: features.notApplicable,
      gridSixteenForkOnly: true,
    },
    player: {
      primary: "MSE H.264 (fMP4 fetch -> MediaSource)",
      fallback: "WebRTC H.264 (bounded, once per open)",
      audio: "WebRTC PCMA/PCMU audio-only consumer, muted by default",
      nativeBackend: false,
      adr: "docs/adr/0004-player-decision.md",
      integratedBy: "C08",
    },
  };
}
