# Player device test plan — C14 input (Windows x64 gating, macOS arm64 claim-gating)

- Status: **PLAN — must be executed before any 1.0 / macOS player claim**
- Owner/executor: the repository owner (or a person the owner explicitly authorizes), on the owner's
  own hardware and account. C14 consumes this checklist and writes the verdict.
- Frozen architecture under test: `docs/adr/0004-player-decision.md` (ADR-0004) — MSE H.264 primary,
  WebRTC H.264 fallback, WebRTC audio-only (PCMA/PCMU), mute default, no native/mpv backend,
  same-origin loopback control API (`POST /api/ipc`, empty Tauri capability set), exact-origin engine
  CORS with `X-CamDeck-Capability` preflight.
- Thresholds are C04 proposals; the owner may change them explicitly before the run, but a changed
  threshold must be recorded in the run report with the reason. A failed threshold blocks the
  corresponding release claim, not the architecture.
- Repair round 1 (C04-R01…R10) added D0 integration-precondition evidence, D2b fallback fault
  injection, D5 token-TTL reconnect, D6 multi-unmute and the corresponding T18/T19/T20 items; repair
  round 2 (C04-R2-01…R2-04) expanded the same-origin control-API contract; repair round 3 aligned
  with the implemented C07 shell (`task/c07-ui`, head `d80d3c5`) — control API `/api/ipc`, empty Tauri
  capabilities, programmatic window order, and the C07 16-grid experimental presentation; lead-approved
  repair round 4 (C04-R4-01/R4-02/R4-04) adds the **exact final CSP source-list + cross-port CSP-block
  assertion**, the **C07↔C08 contract-fixture drift test**, and the **`events_poll`
  backlog/overflow + sequence-continuity** assertions to B9/D0.6. The measurement/authorization rules
  are unchanged.

---

## 0. Authorization and privacy rules — read before touching a camera

> **This plan must not be run on a shared/family account or on a camera/account you do not own
> without the owner's explicit written authorization.** Use a dedicated Xiaomi/Mi Home account where
> possible (a separate account avoids shared-account streaming limits and keeps the evidence scoped).
> The owner's authorization must name: date/time window, account, camera models, who runs the test,
> and where the evidence stays.

Non-negotiable:

1. **No real video/audio leaves the test machine.** Evidence is de-identified metrics only. Do not
   upload real media, device IDs (DID/UID), home addresses, tokens or screenshots of real camera feeds
   to public CI, issues, PRs, chat or any LLM. No telemetry upload.
2. **No screenshot of a real feed is part of the evidence.** Visual sanity checks are done live and
   recorded as a human observation note; the machine-readable evidence is numbers. (Synthetic fixtures
   may be screenshotted, as C03 did.)
3. **Tokens and credentials never appear** in argv, environment, logs, evidence files or the run
   report. If a token ever appears in a log, quarantine/delete the file and record the incident; do not
   paste it anywhere.
4. Test only cameras whose field of view does not capture third parties' private space beyond what the
   owner has consented to. If in doubt, stop.
5. Use the owner's normal network; do not port-forward the camera, expose the engine, or add a public
   STUN/TURN. If the camera needs cloud P2P to stream, that is expected business egress and must be
   recorded de-identified (hostnames/regions only).
6. Stop and record BLOCKED rather than estimating a metric. An honest BLOCKED is acceptable; an
   invented number is not (AGENTS.md: never mark verified without command, exit code and artifact).

---

## 1. What "PASS" means

- Each numbered item below has a **Result** of `PASS`, `FAIL` or `BLOCKED`.
- `PASS` requires: the command/procedure was executed on the exact artifact whose source commit has a
  green CI run for that SHA (C11), raw samples were saved, the threshold was met, and the evidence file
  exists and hashes into the run manifest.
- `FAIL` on a gating item blocks the 1.0 release claim for the affected capability.
- `BLOCKED` (e.g. no macOS hardware, no HEVC extension, no H.265 camera) blocks the corresponding
  claim and must say exactly what was missing — it does not get converted into an assumption.
- A `PASS` does not authorize a release: C15/owner authorization is separate.

---

## 2. Prerequisites

### 2.1 Hardware and accounts

| Item | Requirement |
|---|---|
| Windows x64 reference machine | Windows 11 x64 (and one run on Windows 10 22H2 for WebView2 support), 8C/16T or better (record if weaker), 16 GB RAM, GPU with H.264 hardware decode, wired 1 Gbps LAN to the camera network; system WebView2 runtime installed (record version) |
| Second weaker Windows machine (optional but recommended) | 4C/8T, 8 GB RAM, integrated GPU — used to record the low-end behaviour, not to set thresholds |
| macOS arm64 machine | Apple Silicon (M1 or newer), macOS version recorded; only needed for D15 |
| Camera(s) | at least one H.264 model and one H.265 model (ideally 2.5K/4MP with main + substream); record model, firmware, stream profiles, audio codec. No DID/UID in evidence (redact) |
| Account | dedicated Xiaomi/Mi Home account owned by the test owner; 2FA available; no shared/family account unless the owner explicitly authorizes it |
| Disk | ≥ 5 GB free for evidence, recordings, soak CSV |

### 2.2 Artifacts under test

| Artifact | Source | Required record |
|---|---|---|
| App installer/exe | C11 build on the exact commit under test; record commit SHA + CI run | file size + SHA-256 |
| Engine sidecar | C10/C02 builder output for the same commit, or the pinned C02 build | size + SHA-256 |
| Synthetic pre-check | C03 harness (`scripts/poc/c03_measure.mjs` + `poc/tauri-player/`) | summary JSON exit code |
| **C08 integration evidence (B9 precondition)** | C08 production-config integration test: loopback UI + same-origin control API (`POST /api/ipc`, typed envelopes, exact Host/Origin/cross-site checks, POST/JSON/64 KiB/allowlist, no CORS) with empty Tauri capabilities + C08 supervisor/player inventory extension + polled directive channel (`engine_status`/`events_poll`) + programmatic window-after-server order + exact-origin engine CORS + `OPTIONS` preflight with `X-CamDeck-Capability` + **exact final CSP source list** (no `http://127.0.0.1:*`, no `http://ipc.localhost`) + runtime-port navigation lock + **C07↔C08 fixture drift test** | report path + exit code + runtime app/engine ports and control-API inventory used; must show `/api/ipc` works while Tauri `invoke` is denied, foreign Origin/cross-site 403, exact Host, typed errors/limits, **the emitted CSP source list equals ADR-0004 §3.8.1 and a fetch to a different loopback port is CSP-blocked**, window created after the server, engine media preflight succeeds, navigation pinning, **contract-fixture drift test passes (`apps/web/tests/fixtures/ipc_contract.json` + `ipc_contract.rs` + `ipc-contract.spec.ts`)**, and **`events_poll` backlog/overflow + sequence-continuity assertions for all three event kinds** |
| Dev-only build (fault/TTL/stats hooks) | C08 `--features dev` build; never shipped | build SHA-256 + hook list |
| C14 runner | **to be built by C14** on the C03 measurement primitives (see §3) | runner commit + smoke test result |

### 2.3 Tools (record versions in the environment file)

- PowerShell 7 (`$PSVersionTable`), `Get-Process`, `Get-Counter`, `Get-NetTCPConnection`,
  `Get-NetUDPEndpoint`, `Get-AppxPackage`, `Get-FileHash`.
- `ffmpeg`/`ffprobe` 8.x for recording validation and (synthetic pre-check only) volumedetect.
- Browser/DevTools not required on the production app; C14 runner attaches only if the build exposes
  the dev metrics hook (§3.1).
- macOS: `system_profiler`, `sw_vers`, `top`, `vm_stat`, `powermetrics` (sudo), `hdiutil`, `shasum`.

### 2.4 Synthetic pre-check on the test machine (always run first)

This validates the machine and the harness before involving a real account/camera (loopback only, no
real media):

```powershell
# engine: pinned C02/C03 build (21,406,720 B, sha256 9baef1a3…)
node scripts/poc/c03_measure.mjs --engine .agent-local/build/c03/bin/go2rtc.exe `
  --web-dist poc/tauri-player/web/dist `
  --outdir .agent-local/evidence/C14/precheck-headless --work .agent-local/build/c14/precheck `
  --reps 3 --seconds 10 --grid-seconds 10
# expected: exit 0, summary scenario probe/grid_1/grid_4/grid_9, cleanup verifiedNoStartedPidAlive=true

node scripts/poc/c03_measure.mjs --tauri-exe poc/tauri-player/src-tauri/target/release/camdeck-poc-player.exe `
  --engine .agent-local/build/c03/bin/go2rtc.exe `
  --outdir .agent-local/evidence/C14/precheck-shell --work .agent-local/build/c14/precheck-tauri `
  --tauri-timeout 150
# expected: exit 0, tauriShell.pass=true
```

If the pre-check fails on the test machine, fix the environment before the real-device run; do not
attribute the failure to the camera.

---

## 3. Evidence capture requirements

### 3.1 The C14 runner (must exist before the gating run)

C03 measured the PoC page from outside. The product app cannot be driven that way without hooks, so
C14 must build a runner and C08 must expose **dev-only** test seams:

1. **C08 requirement (prerequisite):** a dev-only build (`--features dev`, never shipped) that
   provides:
   - a local `PlaybackStats` export (JSONL or on-demand JSON dump) containing at least: tile index,
     stream id (app-internal, not a DID), transport (`mse`/`webrtc`), `first_frame_ms`,
     `presented_frames`, `decoded_frames`, `dropped_frames`, `width`/`height`, `audio_state`,
     `audio_energy`, `audio_consumer_open`, `fallback_count`, `fell_back_from`/`fell_back_to`/
     `fell_back_reason`, `last_error`, `capability_expires_at`; no tokens/URLs/DIDs;
   - **fault injection for each fallback trigger** in ADR §3.3 (source-open timeout,
     `addSourceBuffer` failure, append/quota failure, fMP4 HTTP 5xx, no-first-frame), selectable per
     tile/per run through a dev-only CLI/env switch, with the injected reason surfacing in the
     `FellBack` event;
   - a **short token-TTL override** (dev-only, e.g. 5 s) so T20 can test expiry without waiting 300 s;
   - the normal production build must not expose any of these.
   If C08 cannot provide them, C14 marks the affected items `BLOCKED` (or `confidence: low` for
   manually observable UX only); it must not be presented as equivalent to instrumented evidence.
2. **C08 integration evidence must be attached first (B9):** production-config synthetic test proving
   the same-origin control API (`POST /api/ipc` on the loopback UI origin) works from the page while
   `__TAURI_INTERNALS__.invoke` is denied; the control-API hardening holds (foreign Origin and
   cross-site 403, exact `Host`, POST only, `application/json`, 64 KiB bound, command allowlist, typed
   `IpcError`, unknown command denied, no CORS headers); the main window is created **after** the
   asset/control server exists (no auto-created `tauri.conf.json` window); every ADR §5.1 command C14
   needs is dispatchable; the polled directive channel (`engine_status`/C08's `events_poll`) delivers
   `engine-status`/`player-directive`/`session-revoked` with **strictly increasing sequence numbers,
   no duplicates, truncation/cursor continuity, terminal stickiness and resync-on-gap**, including a
   **backlog/overflow test**; the **emitted CSP source list equals ADR-0004 §3.8.1** (exact app/engine
   origins; no `http://127.0.0.1:*`; no `http://ipc.localhost`), a `fetch` to a **different loopback
   port is CSP-blocked** (and navigation there is blocked), and the run has no Tauri IPC use; the
   preflighted engine media requests with `X-CamDeck-Capability` succeed; and the **C07↔C08 contract
   fixture drift test** (`apps/web/tests/fixtures/ipc_contract.json` + `ipc_contract.rs` +
   `ipc-contract.spec.ts`) passes for the extended inventory. Without this attachment the device run is
   not evidence for the integration route.
3. **C14 runner:** a script (Node or PowerShell) that starts the app through the normal production
   path (supervisor + engine), opens the requested layout, triggers the actions (including dev fault
   injection and short TTL), collects process-tree CPU/RSS samples (same method as
   `scripts/poc/c03_measure.mjs`), collects the C08 stats events, writes one JSON per item plus a CSV
   of raw samples, and seals the directory with a SHA-256 manifest. It must reuse the C03 measurement
   primitives (frame counter, `getVideoPlaybackQuality`, `RTCPeerConnection.getStats`, process-tree
   sampler) rather than duplicate them.
4. **Synthetic smoke of the runner** must pass before any real camera is configured.

### 3.2 Environment JSON (write once per machine, include every item)

```json
{
  "run_id": "c14-<date>-<machine>",
  "os": {"caption": "...", "version": "...", "build": "..."},
  "cpu": {"name": "...", "cores": 0, "logical": 0},
  "ram_gb": 0,
  "gpu": {"name": "...", "driver": "..."},
  "webview2_runtime": "...",
  "hevc_extension": {"present": true, "version": "2.5.48.0", "status": "Ok"},
  "display": {"resolution": "...", "scaling": "..."},
  "network": {"wired": true, "link_speed": "1Gbps"},
  "app": {"version": "...", "git_head": "...", "installer_sha256": "...", "exe_sha256": "..."},
  "engine": {"sha256": "...", "size_bytes": 0},
  "ci": {"workflow_run_url_or_id": "...", "commit_sha": "..."},
  "session": {"type": "console|rdp", "active": true, "audio_output": "..."}
}
```

### 3.3 Per-item evidence format

One JSON file per checklist item (`T2.json`, `T5.json`, …) plus a raw CSV where sampling is involved:

```json
{
  "item": "T2",
  "title": "1-up H.264 MSE first frame",
  "run_id": "...",
  "build": {"git_head": "...", "installer_sha256": "...", "engine_sha256": "..."},
  "camera": {"model": "...", "firmware": "...", "stream": "main", "codec": "H.264",
             "profile": "recorded from engine /api/streams", "resolution": "1920x1080",
             "fps": 25, "audio": "PCMA/8000", "did": "<redacted>"},
  "procedure": "short text or command",
  "samples": [{"attempt": 1, "first_frame_ms": 0.0, "presented_frames": 0, "dropped": 0}],
  "summary": {"p50": 0.0, "p95": 0.0, "n": 0},
  "threshold": {"p50": 750, "p95": 1500},
  "result": "PASS|FAIL|BLOCKED",
  "notes": "..."
}
```

Rules: raw samples always stored (not just summary); no tokens; no real imagery; stream/DID fields are
app-internal ids or redacted; screenshots of the UI are allowed only when no real feed is visible
(e.g. app on the empty/error screen) — otherwise omit.

### 3.4 Evidence directory layout

```
.agent-local/evidence/C14/<run_id>/
  environment.json
  manifest.json            # sha256 of every file, generated last
  precheck/                # synthetic pre-check outputs
  integration/             # C08 B9 evidence (control-API/preflight/CSP/nav-pinning) attached as precondition
  logs/                    # redacted app/engine logs (no tokens/URLs with credentials)
  D0_authorization.md
  T1.json ... T20.json     # T18 fallback switch (D2b), T19 multi-unmute, T20 token TTL
  raw/                     # CSVs: cpu_rss_*.csv, soak_*.csv, audio_*.csv, fallback_*.csv
  recordings/              # validation output only (ffprobe JSON / hashes), not the video
  report.md                # C14 run report: result per item + blockers
```

---

## 4. Checklist

Legend: **G** = gating for the Windows 1.0 claim; **G-mac** = gating for a macOS claim; **X** =
exploratory / decision input (not a release gate by itself).

### D0 — Authorization and environment (G)

1. Record the owner authorization in `D0_authorization.md` (date, account, camera models, executor,
   evidence location, no-upload statement).
2. Fill `environment.json` (§3.2). Record HEVC extension presence and WebView2 runtime version.
3. Confirm the app/engine hashes match the C11 build for the commit under test; record the CI run for
   that exact SHA. If the CI run is for another SHA, stop — it is not evidence (AGENTS.md).
4. Install the app on the reference machine using the normal installer; record installed sizes.
5. Configure the dedicated account and only the test cameras. No shared/family account unless
   explicitly authorized.
6. **Attach the C08 B9 integration evidence** (§2.2/§3.1 item 2) and the dev-only build:
   production-config loopback UI + same-origin control API (`/api/ipc`, empty Tauri capabilities) +
   C08's supervisor/player inventory extension + polled directive channel + programmatic
   window-after-server order, `OPTIONS` preflight with `X-CamDeck-Capability`, **exact final CSP
   source list** (no loopback wildcard, no IPC origin; cross-port fetch CSP-blocked), the
   C07↔C08 contract-fixture drift test, `events_poll` backlog/overflow + sequence-continuity
   assertions, navigation pinned to the runtime app port, and the dev fault/TTL hooks. Record the app
   port, engine port, control-API inventory, the full CSP string/source list and hook switches used
   for the run; if any is missing the affected items are BLOCKED, not estimated.

### D1 — Startup, idle, and install size (G for startup/idle; size blocks only the size claim, T1/T17)

- Procedure: 5 cold starts (fully exit + stop engine between runs), measure wall time from process
  start to interactive window with a scripted timestamp (`Start-Process` time → app’s own
  `window-ready` log event, or the C14 runner’s first probe response). Then leave the app idle with no
  tile for 10 min and sample CPU/RSS every 5 s.
- Tool: C14 runner or PowerShell `Measure-Command`; `Get-Process`/`Get-Counter` for idle.
- Metrics: cold-start p50/p95; idle CPU mean/peak; idle RSS mean/peak; engine idle RSS.
- Threshold: p50 ≤ 3 s, p95 ≤ 5 s; idle CPU ≤ 2 % of one core mean; idle RSS ≤ 400 MB app tree, engine
  ≤ 60 MB. **Size (T17, blocks the size claim only):** full installer (app + engine) ≤ 15 MB; record
  both raw and compressed bytes.
- Evidence: `T1.json`, `raw/startup.csv`, `raw/idle.csv`; installer file hash + size.

### D2 — 1-up H.264 live playback (G, T2/T3/T4/T6)

- Procedure: open one H.264 camera in the main grid. Wait for steady state 10 s, then measure a 60 s
  window. Repeat 20× (open/close between attempts, 2 s gap). Record codec/profile/resolution/fps and
  audio codec from the engine status (redacted).
- Tool: C14 runner with C08 dev stats; process-tree sampler; `MediaCapabilities` probe result exported
  by the renderer.
- Metrics: first frame from fMP4 fetch start (T2); open→first frame incl. engine (T3); presented fps,
  dropped frames, stalls (T4); app + engine CPU/RSS (T6).
- Threshold: T2 p50 ≤ 750 ms / p95 ≤ 1500 ms; T3 p50 ≤ 2500 ms / p95 ≤ 5000 ms; ≥ 0.9× source fps;
  drops ≤ 5 % after warm-up; no stall > 2 s; 1-up CPU ≤ 25 % of one core mean; 1-up RSS recorded;
  hardware decode evidenced (GPU decode counter or WebView2 `powerEfficient` + GPU utilisation,
  explicitly labelled if not provable). 9-up resource thresholds are checked in D3.
- Evidence: `T2.json`, `T3.json`, `T4.json`, `T6.json`, `raw/cpu_rss_1up.csv`.

### D2b — Fallback trigger and switch (G for the fallback claim, T18; C04-R03)

The WebRTC transport itself is measured (C03); the **MSE→WebRTC trigger and switch are not**. This
item exists only because of that gap.

- Procedure: with one H.264 tile playing, use the dev-only fault injection (§3.1 item 1) to trigger each
  ADR §3.3 trigger once per run, 5 trials per trigger: (i) `sourceopen` timeout; (ii)
  `addSourceBuffer` failure; (iii) append/quota failure; (iv) fMP4 HTTP 5xx; (v) no first frame while
  the engine reports an active consumer. Then run the negative controls: (vi) a 401/403 capability
  rejection and (vii) an H.265 `CodecUnsupported` case must **not** fall back.
- Tool: C14 runner + C08 dev fault hook + C08 stats events; process/consumer counts from the core.
- Metrics per attempt: `FellBack {from, to, reason}` count, fallback first frame, second-fallback
  count, engine consumer count before/after, orphan count, error shown for negative controls.
- Threshold: exactly one `FellBack` per open with `from=mse`, `to=webrtc`, `reason` matching the
  injected fault; fallback first frame within the T3 envelope; **no** second fallback; negative
  controls do not fall back; 5/5 per trigger; no orphan consumer or peer; no crash.
- Evidence: `T18.json`, `raw/fallback_*.csv`, event-log excerpt (redacted).

### D3 — 4-up and 9-up grid (G for 9-up claim, T5/T6)

- Procedure: open 4 tiles (4 cameras or 4 views if fewer cameras — record which), wait 10 s, measure
  60 s; repeat 3×. Then 9 tiles, same. Record per-tile first-frame times (catches the 6-then-3 start
  tail seen in C03).
- Tool: C14 runner; per-tile stats from the C08 export; process sampler; GPU utilisation via
  `Get-Counter '\GPU Engine(*)\Utilization Percentage'` (Windows 11; record the counter path used) or
  `dxdiag`/vendor tool if available — label it explicitly when GPU utilisation cannot be attributed to
  the app.
- Metrics: per-tile first frame; per-tile fps/drops; total CPU/RSS; time until all tiles have first
  frame.
- Threshold: 4-up each tile ≥ 20 fps (1080p), 9-up each tile ≥ 20 fps; drops ≤ 5 %; **all 9 tiles first
  frame ≤ 8 s** (C03 saw 11.07 s on the test host — this threshold intentionally fails the old cap and
  forces a decision); CPU/RSS per T6. If 9-up misses the threshold, record the failure — do not lower
  the threshold mid-run without the owner’s written approval.
- Evidence: `T5.json`, `T6.json`, per-tile CSV in `raw/grid_*.csv`.

### D4 — 16-up exploratory (X, B12)

- Procedure: only if the UI allows 16 tiles; same as D3. Purpose: decide whether 16-up is feasible at
  all (DESIGN lists it; upstream never had it; C07 shows it only as an explicitly labelled
  experimental/deferred layout with placeholders per ADR-0004 §3.6). The exploratory run may place
  live streams in 16-up; that must not be done in any other item or any 1.0 artifact. This is NOT a
  release gate.
- Metrics/threshold: record per-tile fps/first frame; no pass/fail gate. Recommendation to the owner:
  keep 16-up out of 1.0 unless all 16 reach ≥ 15 fps with ≤ 10 % drops on the reference machine.
- Evidence: `T16up.json` (exploratory) with the layout-labelling state recorded.

### D5 — Reconnect, resilience and token TTL (G, T7/T20; partial C04-R10)

- Procedure: with one tile playing, (a) block the camera for 10 s (power off camera / disable its
  switch port / temporary firewall rule — record which), then restore; (b) restart the engine via the
  app’s normal engine-restart path if available; (c) lock/unlock the Windows session. Each scenario
  5×. Measure time from restore to first presented frame; check no orphan engine/ffmpeg processes and
  no duplicated tiles.
- **Token-TTL scenario (T20):** using the dev short-TTL build (§3.1 item 1), wait past the TTL (e.g. 5 s)
  with a tile playing, then force a reconnect (network drop or engine restart). Verify: the reopen
  obtains a **fresh** token and plays; the old token is not reused; an expired token on a **new**
  request is rejected (HTTP 401 observed in engine logs/dev probe) and the renderer performs exactly
  one refresh, not a loop. Also verify an established long-lived fMP4 response keeps playing past the
  TTL (establishment-only semantics, ADR §3.2) — that is the accepted behaviour, not a bug.
- Tool: C14 runner timestamps + dev short-TTL override + C08 stats (`capability_expires_at`,
  `last_error`); engine dev log for the 401 (redacted, no token). `Get-Process` after each scenario;
  `Get-NetTCPConnection` to confirm no stuck consumers.
- Threshold: recovery first frame ≤ 10 s p50 / ≤ 30 s p95, 5/5 trials, zero orphans, zero crashes,
  UI shows reconnecting state (not a silent black tile); every reopen carries a fresh token; expired
  request rejected 401 with exactly one refresh, no retry loop; established response outlives TTL as
  specified.
- Evidence: `T7.json`, `T20.json`, `raw/reconnect.csv`, post-run process listing.

### D6 — Audio, mute and multi-unmute (G, T8/T19; C04-R09)

- Procedure (single-tile audio): normal desktop session with speakers/headphones (NOT headless/RDP —
  C03 could not prove audibility there). Confirm the app starts **muted** and that no audio consumer
  exists (engine consumer count / C08 stats `audio_state=muted`). Unmute one tile; confirm decoded
  audio energy > 0 and audible output. A/V sync: preferred method is a synthetic beep+flash test feed
  (staged, no real household scene) recorded at the same instant; if that is not possible, compare
  the C08 stats' audio-start and first-frame timestamps and record the method used. Then switch tile,
  change layout, reconnect: mute state must persist. Re-mute: confirm audio consumer closed.
- **Multi-unmute scenario (T19):** repeat at 1/4/9 tiles with **all** such tiles unmuted. Record per
  tile: `audio_consumer_open`, engine audio-consumer count, decoded energy, dropouts, and per-tile A/V
  drift. Verify unmuting tile k does not mute another tile; closing a tile closes its consumer; no
  duplicate consumers.
- Tool: C14 runner + C08 stats; a test tone/synthetic audio fixture where possible; `RTCPeerConnection
  .getStats()` audio energy (C03 method); engine consumer snapshot from the core; external `ffmpeg -af
  volumedetect` on a loopback capture only if it can be done without real media leaving the machine
  (optional).
- Threshold: default muted = no audio consumer/decode; unmute audible within 1 s; energy > 0; A/V drift
  ≤ 500 ms at 1-up; mute state survives all transitions above. Multi-unmute: consumer count equals the
  number of unmuted tiles (no leaks/duplicates), every tile energy > 0, no dropout > 0.5 s in 60 s,
  per-tile drift ≤ 500 ms; if multi-unmute fails, record FAIL and the product falls back to a
  C07-enforced concurrent-unmute cap (T19/B14).
- Evidence: `T8.json`, `T19.json`, `raw/audio.csv`; human observation note ("audible, no clipping").

### D7 — H.265 / HEVC (G for the H.265 claim, T9)

- Procedure: record `Get-AppxPackage Microsoft.HEVCVideoExtension` (present/version/status). Probe the
  renderer codec support (`hvc1`/`hev1`) via the C08 dev probe. Play one H.265 camera 1-up for 60 s;
  repeat 5×. Then 4-up H.265 (if enough H.265 cameras). If the extension is absent, verify the app
  shows an explicit unsupported state (no spinner/black tile/crash) and record the message.
- Tool: `Get-AppxPackage`; C14 runner + C08 probe; process sampler.
- Threshold: if supported → first frame ≤ 2 s, ≥ 25 fps, drops ≤ 5 %, no crash; if absent →
  unsupported state is explicit and the app remains usable. Either way the result is recorded as a
  conditional feature; **8.8 fps / 47 % drops (C03 test host) is a FAIL** for the H.265 claim.
- Evidence: `T9.json`, `raw/cpu_rss_h265.csv`, extension probe output.

### D8 — PTZ (G, T10)

- Procedure: on a PTZ-capable camera, while the tile is playing, send left/right/up/down from the UI
  and from the joystick; measure ack and visible motion. Repeat 5×. Confirm the tile keeps playing and
  the player does not restart.
- Tool: UI + timestamps; PTZ API log (redacted).
- Threshold: ack ≤ 1 s, visible motion ≤ 2 s, no player restart, no error state.
- Evidence: `T10_ptz.json` (human observation + timing samples).

### D9 — Dual-lens (G if a dual-lens device is available, T10)

- Procedure: enable the second lens on a dual-lens model; measure switch time to first frame; verify
  both streams show the correct lens (live observation), old tile closed (no duplicated audio/consumer),
  and switching back works. Repeat 3×.
- Threshold: switch ≤ 2 s to first frame; no orphan consumer; no double audio.
- Evidence: `T10_dual_lens.json`.

### D10 — Snapshot (G, T11)

- Procedure: with a tile playing (1-up and 9-up), take a snapshot; record latency, file path, size,
  resolution, JPEG validity (`ffprobe`/image decode), and that the file opens in the OS viewer. Repeat
  3×.
- Threshold: ≤ 1 s; native stream resolution; valid JPEG; no zero-byte file; works at 9-up.
- Evidence: `T11.json`; store snapshot **hash/size/resolution only**, not the real image.

### D11 — Recording (G, T12)

- Procedure: record 10 min from one H.264 tile while playing; stop; validate with `ffprobe` (duration,
  codec, streams, moov) and play the file in an external player. Repeat at least once during a network
  blip. If the camera is H.265, record the actual container/codec and whether the app promises in-app
  playback (per ADR-0004 it does not).
- Tool: app recording UI; `ffprobe -v error -show_format -show_streams <file>`; `ffmpeg -v error -i
  <file> -f null -` for decode validation.
- Threshold: duration within ±1 s of 10 min; valid MP4, no corrupt boxes; non-zero; playable
  externally; no orphan ffmpeg process.
- Evidence: `T12.json`; ffprobe JSON + file size/hash only (not the recording).

### D12 — SD-card playback, timeline, seek, speeds (G for SD claim, T13)

- Procedure: on a camera with an SD card: open playback; load the day timeline (measure load time);
  seek to 3 different timestamps (measure seek→first frame); play at 1x, 4x, 16x (measure position
  drift over 60 s at 1x and that 4x/16x advance); pause/resume; stop playback and confirm it returns to
  live. Repeat 3×.
- Tool: C14 runner + app UI; engine `/api/xiaomi/playback` is driven by the Rust core (C08) — record
  the resulting player stats only.
- Threshold: timeline ≤ 2 s; seek ≤ 3 s p95 to first frame; 1x/4x/16x work; drift ≤ 2 s per 60 s at 1x;
  stop→live ≤ 3 s.
- Evidence: `T13.json`, `raw/sd_*.csv`.

### D13 — Cloud event / doorbell clip probe (X, B11)

- Procedure: if the account has doorbell/cloud-event cameras, open one event clip. This path was
  **not** decided by ADR-0004 (HLS). Record whether it plays, and if not, what the app shows. This is a
  decision input, not a pass/fail gate for the player architecture.
- Output: a short note into `T_exploratory_cloud_events.json` plus a recommendation; a follow-up
  decision is required before 1.0 if the feature is in scope.

### D14 — 24 h soak (G, T14)

- Procedure: leave a 4-up (preferred) or 9-up layout running for 24 h with the app foreground or
  minimised as the owner would use it; sample every 5 s: per-process CPU, WorkingSet64, PrivateBytes
  for app tree + engine; record crashes, orphan processes, tile error events, and network reconnects.
  Include a Windows lock/unlock and one camera power cycle during the run (record timestamps). For the
  last hour of the soak, unmute one tile and keep it unmuted to record the long-run WebRTC audio
  consumer behaviour alongside the video soak; record its energy/dropouts in a separate
  `raw/soak_audio.csv` (the C14 runner should own this sampling).
- Tool (skeleton; run in a separate PowerShell):
  ```powershell
  $out = "C14\raw\soak_$(Get-Date -Format yyyyMMdd_HHmmss).csv"
  "ts,proc,pid,cpu_s,ws_bytes,private_bytes" | Set-Content $out
  while ((Get-Date) -lt $end) {
    foreach ($p in Get-Process camdeck-fork,go2rtc -ErrorAction SilentlyContinue) {
      "{0},{1},{2},{3},{4},{5}" -f (Get-Date -Format o),$p.ProcessName,$p.Id,$p.CPU,$p.WorkingSet64,$p.PrivateMemorySize64 | Add-Content $out
    }
    Start-Sleep -Seconds 5
  }
  ```
  (adjust process names to the real app/engine; the C14 runner should own this sampling.)
- Threshold: RSS at 24 h ≤ 1.25× RSS at 1 h after warm-up; no sustained growth > 5 MB/h; 0 crashes;
  0 orphans after exit; no tile stuck > 60 s without an error event; CPU steady (±50 % of the 1 h
  mean).
- Evidence: `T14.json`, `raw/soak_*.csv` (24 h CSV may be large — keep, do not trim); event log.

### D15 — macOS arm64 runtime (G-mac, T15)

Must be executed on real Apple Silicon. Windows results do not transfer.

- Procedure: install the DMG build; run the same probe matrix (codec probe HTML or C08 dev probe) in
  WKWebView; then 1-up H.264, 4-up, 9-up with a real camera; audio/mute; 1 h soak (24 h optional);
  engine start/stop; keychain secret store smoke (C05 evidence is Windows-only — macOS backend is
  BLOCKED, ADR-0002); record WebKit version, macOS version, hardware.
- Tool: macOS build from C11; `system_profiler SPHardwareDataType`; `sw_vers`; `top -l`; `vm_stat`;
  `log show --last 1h --predicate 'process == "camdeck-fork"'`; C14 runner (Node works on macOS).
- Threshold: engine runs; WKWebView codec probe recorded; H.264 live 1/4/9 meets the T2–T5 thresholds
  on macOS (same thresholds unless the owner approves macOS-specific ones); audio audible; DMG
  ≤ 20 MB; no claim until this passes.
- Evidence: `T15.json`, environment JSON, DMG hash/size, logs redacted.

### D16 — Network egress and security-relevant player behaviour (G, T16)

- Procedure: during a 30 min 4-up session, snapshot network state every 10 s:
  `Get-NetTCPConnection -OwningProcess <app/engine pids>` and `Get-NetUDPEndpoint -OwningProcess ...`;
  record non-loopback remote endpoints (de-identify addresses to CIDR/region). Confirm the engine config
  has `ice_servers: []` and no external STUN/TURN; confirm no telemetry endpoints. Also verify no
  capability token or credential URL appears in app logs: grep the redacted logs for the capability
  token prefix, for the credential field names listed in `docs/upstream/credential-flow.md`, and for
  `http://` URLs containing user-info.
- Threshold: no external STUN/TURN; only required Xiaomi service/P2P endpoints + loopback; no
  analytics/telemetry; zero secret-pattern hits in logs.
- Evidence: `T16.json`, `raw/net_*.csv` (de-identified).

### D17 — Bundled installer size and integrity (G, T17)

- Procedure: from the C11 CI artifact for the tested SHA, measure the final Windows installer and the
  macOS DMG; install and record installed size; verify the SHA-256 against CI attestation/hash.
- Threshold: Windows x64 installer ≤ 15 MB, macOS arm64 DMG ≤ 20 MB (system WebView2/WebKit excluded);
  hashes match the CI artifact.
- Evidence: `T17.json` with sizes/hashes; installed file list (top 20 by size).

### D18 — Evidence sealing and report (G)

1. Generate `manifest.json` with SHA-256 for every evidence file (sorted paths), including the
   `integration/` directory (C08 B9 evidence) and every `T*.json`/CSV.
2. Write `report.md`: one row per item (including D2b/T18, D5/T20, D6/T19) with result, threshold,
   measured summary, evidence filename; list every BLOCKED item with the missing prerequisite; list
   deviations from this plan.
3. State explicitly in the report: which release claims are supported, which are not, and that the
   report is not a release authorization.
4. Keep the evidence local; share only the de-identified report if the owner decides to.

---

## 5. Decision rules

- **1.0 Windows player claim** requires: D0–D3 **including D2b**, D5–D8 **including the D5 token-TTL
  scenario**, D10–D12, D14, D16, D17, D18 all PASS (D4, D13 are decision inputs; D9 only if a
  dual-lens device is in scope).
- **Fallback claim** requires D2b PASS (plus the C08 fault-injection evidence in T18); the bare
  WebRTC-transport measurement is not sufficient (C04-R03).
- **Audio/multi-unmute claim** requires D6 PASS including T19; if multi-unmute fails, C07 must
  restrict concurrent unmute and the reduced claim is recorded (C04-R09).
- **Reconnect/token claim** requires D5/T20 PASS (C04-R10).
- **H.265 claim** requires D7 PASS on target hardware; otherwise H.265 is shipped as a conditional
  feature with an explicit unsupported state and excluded from the claim (owner decision).
- **macOS claim** requires D15 PASS; until then macOS support must not be claimed in README/release
  notes.
- The **B9 integration precondition** (D0.6) must be attached for any gating item; without it the
  player evidence covers the C03 loopback configuration only, not production control-API/CORS/CSP.
- The 1.0 artifact must not place live streams in the 16-up layout; 16-up is exploratory D4 only and
  cannot support a release claim (the 16 layout may appear only with its experimental/deferred label
  and placeholders).
- Any FAIL/BLOCKED that affects a gating item blocks the corresponding claim; do not re-run until the
  environment is fixed, and do not substitute synthetic numbers for real-device numbers.
- Thresholds are re-openable by the owner before the run. If they are changed, record old/new values
  and the reason in `report.md`.

## 6. Cleanup

- Close the app and confirm the engine/sidecar and any ffmpeg children are gone
  (`Get-Process go2rtc,ffmpeg,camdeck*` empty), no leftover loopback listeners.
- Delete any accidental token/credential-containing logs before sealing evidence.
- Restore network/firewall changes made for D5; remove temporary firewall rules.
- Shut down or re-arm the test cameras/account as the owner directed.
- Do not push real-device evidence to the repository; `.agent-local/` stays gitignored.
