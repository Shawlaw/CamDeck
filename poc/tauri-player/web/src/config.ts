import type { PocConfig } from "./types";

// The page runs in two modes with one code path:
//   * inside the Tauri shell  -> config is provided by the Rust `poc_config` command
//     (env vars C03_SINK / C03_PLAN / C03_AUTO set by the measurement harness);
//   * served by the harness   -> config is fetched from /poc-config.json on the
//     same loopback origin as the sink.
// No remote resource is ever contacted.

export async function loadConfig(): Promise<PocConfig> {
  // Tauri 2 injects __TAURI_INTERNALS__ into the webview even when it navigates
  // to an external loopback page, but the ACL only allows app commands for the
  // bundled origin. Use IPC only on the bundled origin; a loopback-served page
  // (used by the C03 measurement harness) reads /poc-config.json instead.
  const bundledOrigin =
    window.location.protocol === "tauri:" ||
    window.location.hostname === "tauri.localhost";
  const tauri = (window as any).__TAURI_INTERNALS__;
  if (tauri && bundledOrigin && typeof tauri.invoke === "function") {
    const cfg = (await tauri.invoke("poc_config")) as PocConfig;
    if (!cfg || typeof cfg.engineBase !== "string") {
      throw new Error("poc_config returned no engineBase");
    }
    const plan = cfg.plan;
    if (plan && !plan.engineBase) plan.engineBase = cfg.engineBase;
    return { ...cfg, shell: "tauri" };
  }

  const res = await fetch("./poc-config.json", { cache: "no-store" });
  if (!res.ok) {
    throw new Error(`poc-config.json: HTTP ${res.status}`);
  }
  const cfg = (await res.json()) as PocConfig;
  if (cfg.plan && !cfg.plan.engineBase) cfg.plan.engineBase = cfg.engineBase;
  return { ...cfg, shell: bundledOrigin ? "tauri" : "browser" };
}

export function pageParams(): { mode: string; service: string } {
  const query = new URLSearchParams(window.location.search);
  const hash = new URLSearchParams(window.location.hash.replace(/^#\/?/, ""));
  const first = (key: string, fallback: string) =>
    query.get(key) ?? hash.get(key) ?? fallback;
  return { mode: first("mode", "probe"), service: first("service", "unknown") };
}
