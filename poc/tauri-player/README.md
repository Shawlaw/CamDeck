# C03 playback PoC — `poc/tauri-player`

Minimal **Tauri 2 + Vue 3 + TypeScript** experiment used to measure whether a WebView2
player is viable for CamDeck Fork. It is not the product app: C07 owns the real UI and
C08 the integration. Everything here is synthetic/loopback only.

Two ways to run the same page and the same test code path:

1. **inside the Tauri shell** (`src-tauri/`, system WebView2), and
2. **served as static files to headless Edge** by `scripts/poc/c03_measure.mjs`, which
   drives it over the DevTools protocol (the only reliable automated path on this
   machine because the interactive desktop session is not usable for pixel capture).

## Layout

```
poc/tauri-player/
  web/                        Vite + Vue 3 + TS frontend
    src/config.ts             config from Tauri command or /poc-config.json
    src/probe/codec.ts        MediaSource / canPlayType / MediaCapabilities probe
    src/player/mse.ts         go2rtc fMP4 over MediaSource + SourceBuffer
    src/player/webrtc.ts      go2rtc WebRTC offer/answer + remote track
    src/player/media.ts       shared frame/RMS/quality measurement helpers
    src/probe/runner.ts       JSON test-plan runner, grid runner, sink POST
    src/App.vue               probe page and N-tile grid page, window.__POC__ API
  src-tauri/                  minimal Tauri 2 shell
    src/main.rs               poc_config command, navigation locked to bundled assets
    tauri.conf.json           CSP, no plugins, NSIS bundle target
    capabilities/default.json core:default only (no fs/shell/http/process)
```

Nothing is fetched from a CDN: the build emits local assets only, the CSP restricts
`media-src`/`connect-src` to `'self'`, `blob:` and `http://127.0.0.1:*`.

## Build

```powershell
# 1. static frontend (also the Tauri `frontendDist`)
cd poc/tauri-player/web
npm ci            # package-lock.json is committed
npm run typecheck # vue-tsc --noEmit
npm run build     # -> web/dist/ (gitignored)

# 2. window/installer icon (generated, not committed)
python scripts/poc/make_icon.py poc/tauri-player/src-tauri/icons

# 3. Tauri shell (own workspace; the root Cargo workspace ignores it)
cd poc/tauri-player/src-tauri
cargo build --release
# -> target/release/camdeck-poc-player.exe
```

## Run the measurements

```powershell
# headless Edge: codec probe + MSE/WebRTC matrix + 1/4/9 grid + CPU/RSS + screenshots
node scripts/poc/c03_measure.mjs `
  --engine .agent-local/build/c03/bin/go2rtc.exe `
  --web-dist poc/tauri-player/web/dist `
  --outdir .agent-local/evidence/C03 `
  --work .agent-local/build/c03/run

# the real Tauri shell in this (headless) Windows session
node scripts/poc/c03_measure.mjs --tauri-exe poc/tauri-player/src-tauri/target/release/camdeck-poc-player.exe `
  --engine .agent-local/build/c03/bin/go2rtc.exe `
  --outdir .agent-local/evidence/C03 `
  --work .agent-local/build/c03/run-tauri
```

The harness starts the synthetic RTSP producers, a loopback "camera" engine and the
engine under test, serves the page plus the `/result` sink, launches headless Edge with a
fresh profile, drives the page over CDP and always kills and verifies every process it
started (`99_cleanup.json`). See `docs/poc/tauri-player-report.md` for the measured
results.

Two environment details matter when reproducing:

- the generated engine config sets `api.origin: "*"` so the page (a different loopback
  origin) may read CORS responses; the CamDeck-patched engine still rejects any
  non-loopback `Origin`/`Host`, and the Tauri bundled origin (`http://tauri.localhost`)
  is rejected with **403** — a measured C08 integration finding, not worked around here;
- headless Chrome's `HeadlessChrome/… Safari/…` user agent is treated as Safari by
  go2rtc and redirected to HLS, so the harness pins the real Edge UA in `edgeArgs()`.

## Installer

```powershell
cd poc/tauri-player/src-tauri
npx @tauri-apps/cli@2 build --bundles msi
# -> target/release/bundle/msi/<product>_<version>_x64_en-US.msi
```

`bundle.windows.webviewInstallMode` is `skip`: the installer assumes the system WebView2
runtime and does not bundle it, matching the product size budget (C04 design target).

## Tauri-shell configuration (environment variables)

The shell has no settings UI; `poc_config` reads the harness setup from the environment:

| Variable | Meaning |
|---|---|
| `C03_ENGINE_BASE` | engine API origin, default `http://127.0.0.1:19840` |
| `C03_SINK` | harness origin; the page POSTs its JSON result to `<sink>/result` |
| `C03_PLAN` | JSON probe plan (same schema as the headless plan) |
| `C03_AUTO` | `1` = run the plan once the page is ready |
| `C03_RUN_ID` | label recorded in the result |
| `C03_PAGE_URL` | **measurement-only** override: load the same page from a loopback `http://127.0.0.1:<port>` origin (the harness static server) instead of the bundled assets. Only `http` + `127.0.0.1`/`localhost` is accepted; not the shipping posture (see `docs/poc/tauri-player-report.md` §7). |

With none of them set the app opens the probe page with a small default plan and shows
the results; it never loads remote content.
