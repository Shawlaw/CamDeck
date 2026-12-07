# C03 — Tauri 2 / WebView2 playback PoC (measured evidence pack)

- Status: **PASS_WITH_FINDINGS** — synthetic playback measured on the host; one blocking
  integration finding (the bundled Tauri origin cannot call the engine directly), HEVC
  support is conditional, and the macOS runtime is BLOCKED (see §11).
- Task: C03 (Tauri WebView playback PoC), branch `task/c03-poc`, base `48d101a`
- Date: 2026-12-07
- Machine: `Windows 11 Pro 10.0.28000`, AMD Ryzen 7 3700X (8C/16T), NVIDIA GeForce GTX 1070
  (ANGLE/D3D11), system Microsoft.HEVCVideoExtension `2.5.48.0` installed
- Evidence: `<repo>/.agent-local/evidence/C03/` (gitignored); every number below maps to a
  file in the index in §13. Raw values, not estimates: see `summary.json` and `70_tauri_shell.json`.
- Out of scope: real cameras/accounts (synthetic media only), production UI (C07), integration
  (C08), engine trimming (C10), macOS hardware, 4K streams.

This pack exists to let C04 decide the player architecture. It does **not** decide it: §12 lists
the numeric inputs and the open questions, not a verdict.

---

## 1. What was built and how it was measured

| Deliverable | Path |
|---|---|
| Minimal Tauri 2 shell (Rust, own Cargo workspace, no plugins) | `poc/tauri-player/src-tauri/` |
| Vue 3 + TS frontend: probe page, N-tile grid page, MSE/WebRTC players | `poc/tauri-player/web/` |
| Headless Edge + CDP measurement harness, synthetic RTSP producers, CPU/RSS sampler, sink | `scripts/poc/c03_measure.mjs` |
| Generated window/installer icon (source script, no committed binary) | `scripts/poc/make_icon.py` |

The page is one code path in two shells: inside Tauri (system WebView2) and served as static
files to headless Edge 158 (same Chromium engine family). The harness starts the synthetic
RTSP sources, a loopback "camera" go2rtc fixture and the go2rtc engine under test, serves the
built page plus `/poc-config.json` and the `/result` JSON sink, drives the page over the
DevTools protocol and kills/verifies every process it started.

Headless automation was used because the brief expected a disconnected desktop. **At
measurement time the desktop session was actually active** (`qwinsta`: `rdp-tcp#0 … session 1
Active`, `console 9 Conn`) and `CopyFromScreen` succeeded (`90_copyfromscreen_probe.png`,
1470x923). The harness still does not depend on a visible desktop: all page pixels come from
DevTools `Page.captureScreenshot`, and all numbers from in-page APIs + process sampling. The
real Tauri shell was therefore also measured inside this session (§11).

### Environment (from `00_environment.json`)

| Item | Value |
|---|---|
| OS | Windows 11 Pro `10.0.28000`, x64 |
| CPU / logical processors | AMD Ryzen 7 3700X 8-Core / 16 |
| GPU / WebGL renderer | NVIDIA GeForce GTX 1070 — `ANGLE (NVIDIA, NVIDIA GeForce GTX 1070 (0x00001B81) Direct3D11 vs_5_0 ps_5_0, D3D11)` |
| Edge (headless measurement browser) | `msedge.exe` product version `158.0.4370.61` (was `158.0.4370.33` at C03 start; the browser self-updated during the session) |
| WebView2 runtimes installed | `158.0.4370.33`, `158.0.4370.45`, `158.0.4370.61` |
| HEVC system extension | `Microsoft.HEVCVideoExtension 2.5.48.0` (Ok) |
| Node / npm | `v25.8.1` / `11.21.0` |
| Rust / Cargo | `1.95.0` (`x86_64-pc-windows-msvc`) |
| Tauri | crates `tauri 2.13.0` / `wry 0.58.2`; CLI `@tauri-apps/cli 2.13.0` |
| ffmpeg / ffprobe | `8.0.1-essentials_build` (gyan.dev) |
| Session at measurement | RDP session 1 Active, console session 9 Conn; `CopyFromScreen` OK |
| Network fixture | loopback only (`127.0.0.1`), no STUN/TURN, no token/account, synthetic media |

### Engine under test (from `00_environment.json`, `provenance.json`)

| Item | Value |
|---|---|
| Binary | `.agent-local/build/c03/bin/go2rtc.exe` (gitignored) |
| Size / SHA-256 | `21,406,720` bytes / `9baef1a3cd4754f0d09c54c5a0fa0cb552802a22d2c0121b5834f17bb1b0ecc0` — identical to the C02 pin |
| Source | go2rtc `e220416fd477324be6d4e85491b1b2903a8bf4ee` (v1.10.0) + CamDeck patch `b0362b9a…` (unmodified, C02) |
| Build command | `C:\Python314\python.exe scripts/engine/build_engine.py --target windows/amd64 --clone .agent-local/build/c02/src/upstream-clone --work .agent-local/build/c03/work --output .agent-local/build/c03/bin/go2rtc.exe --provenance .agent-local/build/c03/provenance.json` → **exit 0**, `git apply --check` 0, go build 1.6 s, pin verification ok |
| Run configuration | `02_engine_config.yaml`: API/RTSP/WebRTC on `127.0.0.1`, `webrtc.ice_servers: []`, ICE `filters.loopback/nets udp4`, `api.origin: "*"` (CORS for the webview origin; see §7 and §11.8) |
| Synthetic sources | ffmpeg `testsrc2` H.264 (2.54 MB/10 s) and H.265 (0.70 MB/10 s) 640x360@30, G.711 A-law sine 440 Hz 8 kHz mono (mean −21.1 dB), pushed over RTSP to the loopback camera fixture |

### Commands and exit codes

| Step | Command | Exit |
|---|---|---|
| Engine build | `python scripts/engine/build_engine.py …` (above) | **0** |
| Web install / typecheck / build | `npm install --no-audit --no-fund`; `npx vue-tsc --noEmit`; `npx vite build` | **0 / 0 / 0** |
| Icon (generated asset) | `python scripts/poc/make_icon.py poc/tauri-player/src-tauri/icons` | **0** |
| Tauri shell release build | `cargo build --release` (in `poc/tauri-player/src-tauri`) | **0** (1 m 34 s cold; exe 3,794,432 B after bundle-type patching) |
| Headless measurement | `node scripts/poc/c03_measure.mjs --engine … --outdir .agent-local/evidence/C03 --work .agent-local/build/c03/run-final --reps 3 --seconds 10 --grid-seconds 10` | **0** (probe 133.2 s wall, 3 grid scenarios) |
| Tauri-shell check | `node scripts/poc/c03_measure.mjs --tauri-exe … --tauri-timeout 150 --engine …` | **0** (bundled attempt recorded as a finding, loopback attempt PASS) |
| Installer | `npx @tauri-apps/cli@2 build --bundles msi` (exit 0) / `--bundles nsis` (exit 1, download timeout) | 0 / 1 — see §8 |

Cleanup is verified by the harness in `99_cleanup.json`: every started PID
(`camera-engine`, `engine`, 3 ffmpeg publishers, headless Edge) is dead
(`verifiedNoStartedPidAlive: true`). An intermediate debug run exposed two harness-cleanup
weaknesses, both fixed after the measurements (no measurement code changed): Edge can relaunch
its browser process outside the spawned PID, and the command-line scan was over-escaping the
Windows path (so it could report a false "0 orphans"). The committed harness now sweeps by
command line before scanning, and the manual post-run scan recorded in
`95_cleanup_manual.txt` shows **0** remaining C03 processes (`msedge`, `msedgewebview2`,
`go2rtc`, `ffmpeg`, `camdeck-poc-player` with command lines under the C03 build tree). The
Tauri-shell run repeats the kill/verify for the shell and its WebView2 children.

The PoC-only dependencies (Vue 3, Vite, Tauri, `@tauri-apps/api`) are MIT/Apache-2.0; adding
them to `THIRD_PARTY_NOTICES.txt` is release-time work (C11), and no third-party runtime code
is vendored into the repository.

---

## 2. Codec probe matrix (Edge 158 / WebView2 engine family)

Probe APIs: `MediaSource.isTypeSupported`, `HTMLMediaElement.canPlayType`,
`navigator.mediaCapabilities.decodingInfo` (`media-source` config) and
`RTCRtpReceiver.getCapabilities()`. Raw values: `10_headless_probe.json` → `codec-probe`.

| Codec / container | `isTypeSupported` | `canPlayType` | decodingInfo supported / smooth / powerEfficient | Measured MSE playback | WebRTC offer contains codec | Measured WebRTC playback |
|---|---|---|---|---|---|---|
| H.264 `avc1.42E01E` | **true** | probably | true / true / true | **PASS** 27.4 fps, first frame p50 222.8 ms | yes (`video/H264` × 9 profiles) | **PASS** 27.5 fps, first frame p50 799.9 ms |
| H.264 `avc1.64001F` (high) | **true** | probably | true / true / true | not separately run (same path) | yes | — |
| H.265 `hvc1.1.6.L93.B0` | **true** | probably | true / true / true | **PASS with caveat** 54 frames in 6 s (9 fps presented, 50/108 dropped) | **no** — no H265 in receiver capabilities | **rejected by engine**: HTTP 500 `codecs not matched: video:H265 => video:VP8, VP9, H264, AV1, …` |
| H.265 `hev1.1.6.L93.B0` | **true** | probably | true / true / true | not separately run | no | — |
| AAC-LC `mp4a.40.2` | **true** | probably | true / true / true | **PASS** (decoded; see §6 audio) | yes (opus/PCMU/PCMA for WebRTC audio) | — |
| G.711 A-law in MP4 `alaw` | **false** | no | false / false / false | **rejected by browser** (`isTypeSupported === false`) | yes PCMA/PCMU | **PASS** PCMA negotiated, decoded energy > 0 |
| G.711 µ-law in MP4 `ulaw` | **false** | no | false / false / false | rejected by browser | yes | — |
| G.711 requested as fMP4 AAC | — | — | — | **rejected by engine**: HTTP 500 `PCMA => video:H264, video:H265, audio:AAC` | — | — |
| Opus in MP4 | true | probably | true / true / true | not exercised | yes | — |

Interpretation:
- **H.264 is the only codec that works on both transports in this browser engine.**
- **H.265 works over MSE only if the OS provides an HEVC decoder.** This host has
  `Microsoft.HEVCVideoExtension 2.5.48.0`, which is why `hvc1` is reported supported. On a
  Windows machine without that extension (and on many corporate/N editions) `isTypeSupported`
  is false and the same test would be an expected rejection. It is also not usable over
  WebRTC here: Chromium does not offer H.265 in SDP, so go2rtc rejects the negotiation.
- **G.711 cannot be decoded by Chromium from fMP4** (A-law/µ-law codec strings are not
  supported) and the engine's fMP4 consumer only accepts AAC. A G.711-over-MSE product path
  therefore needs the engine-side ffmpeg transcode to AAC (§6.2), which the PoC exercised.

---

## 3. Measured playback latency and frame rate

Headless Edge, 3 repetitions per path, 10 s measurement window after the first rendered frame
(`10_headless_probe.json`). `firstFrameMs` is request start → first `requestVideoFrameCallback`.

| Path | reps | first frame samples (ms) | p50 (ms) | p95 (ms) | frames per 10 s | dropped / total decoded |
|---|---|---|---|---|---|---|
| MSE H.264 | 3 | 691.3, 69.9, 222.8 | **222.8** | **644.4** | 280, 274, 268 | 8 dropped / 94 decoded (rep 1) |
| WebRTC H.264 | 3 | 778.8, 1012.8, 799.9 | **799.9** | **991.5** | 285, 250, 289 | 4 / 97 (rep 1) |
| MSE H.265 | 1 | 215.4 | 215.4 | — | 54 in 6 s (9 fps) | 50 / 108 |

Notes: the MSE H.264 rep 1 `691.3 ms` is a cold-start outlier (producer/decoder warm-up); p50/p95
over 3 samples is coarse and is reported with the raw samples rather than claimed as a
distribution. WebRTC first frame is consistently ~0.6–0.8 s slower than MSE here because of
ICE/DTLS setup (offer→connected≈0.5 s, then first frame). Frame counts are ~27 fps for H.264
on both paths against a 30 fps source; the deficit is concentrated at start-up (`dropped` counts).

The same probe inside the **real Tauri WebView2 shell** (loopback-served page, §11) measured
MSE H.264 first frame **97.7 ms**, 110 frames in 5 s, 7 dropped; WebRTC H.264 141 frames in 5 s
and first frame 810 ms. Small sample, but consistent with the headless path.

---

## 4. 1 / 4 / 9-stream grid, CPU and RSS

Each tile is an independent MSE H.264 player backed by its own go2rtc stream (`h264_1…h264_9`,
each pulling the same synthetic 640x360@30 RTSP camera). 10 s measurement window per scenario;
process CPU/RSS sampled every 500 ms as process trees (root + descendants), CPU in % of one
core. Raw samples: `20_headless_grid_1.json`, `21_headless_grid_4.json`,
`22_headless_grid_9.json`; per-tile values in each file.

| Scenario | tiles OK | frames (all tiles, 10 s) | first frame per tile (ms) | wall |
|---|---|---|---|---|
| 1 tile | 1/1 | 274 | 1021.3 | 11.06 s |
| 4 tiles | 4/4 | 1049 (265/266/266/252) | 579.1 / 578.9 / 578.9 / 578.9 | 10.64 s |
| 9 tiles | 9/9 | 2113 (203–268 per tile) | 6 tiles at ~436, **3 tiles at 11.4 s** | 21.46 s |

| Scenario | Edge tree CPU % mean / peak (one core) | Edge tree RSS mean / peak | Engine CPU % mean / peak | Engine RSS mean / peak | Camera fixture CPU % mean |
|---|---|---|---|---|---|
| idle (1-tile page before start) | 0.71 / 2.13 | 699 MB / 702 MB | 0.00 / 0.00 | 29.1 MB / 29.1 MB | 0.68 |
| 1 tile | 2.15 / 12.79 | 673 MB / 703 MB | 0.11 / 4.13 | 31.9 MB / 32.2 MB | 1.10 |
| 4 tiles | 4.92 / 89.94* | 713 MB / 914 MB | 0.69 / 16.49 | 34.1 MB / 34.7 MB | 2.18 |
| 9 tiles | 9.60 / 41.39 | 736 MB / 798 MB | 1.28 / 14.26 | 40.7 MB / 41.8 MB | 1.45 |

\* single 0.5 s sampling spike (window boundary), the mean is the useful value. Edge RSS is the
whole browser process tree (browser + GPU + renderer + utility processes): the ~700 MB baseline
is the headless browser itself and must not be read as "the app window costs 700 MB". The
engine RSS is the go2rtc process only (no ffmpeg child for H.264; the AAC transcode case is §6.2).

Two grid findings matter for C04:

1. **The 9-tile startup tail is long and step-shaped.** Six tiles start in ~0.44 s, the
   remaining three at ~11.4 s — almost exactly when the first six finish their 10 s window.
   This is consistent with a concurrent-decoder/session cap of six (Chromium or the GPU
   decoder) queueing the last three, not with a stream/engine failure: all nine eventually
   render at 20–27 fps each. C03 did not root-cause the cap; C14 must verify whether a 9-up
   real-device layout hits a similar limit in WebView2 on target hardware.
2. **Engine cost per MSE tile is small** (≈+0.15 % CPU and ≈+1.1 MB RSS per extra tile); the
   browser process is the cost centre (≈+1 % CPU per extra tile, +3–50 MB RSS). Hardware
   decode is plausible for H.264 (renderer is ANGLE/D3D11 on the GTX 1070 and
   MediaCapabilities reports `powerEfficient: true`), but C03 cannot prove hardware vs software
   decode from these counters; see §5 and §11.
---

## 5. Decode-path observations (hints only, not proof)

- WebGL renderer: `ANGLE (NVIDIA, NVIDIA GeForce GTX 1070 (0x00001B81) Direct3D11 vs_5_0 ps_5_0,
  D3D11)`, WebGL2 available — the GPU process is active and hardware decode is plausible, not
  proven.
- `mediaCapabilities.decodingInfo` reports `supported/smooth/powerEfficient = true` for H.264
  and H.265 (the HEVC answer appears because the OS extension is installed). These flags are
  hints from the platform, not a guarantee that the decoder used is hardware.
- H.264: 27–29 fps rendered with 3–8 dropped frames in 10 s at start-up; `video.getVideoPlaybackQuality()`
  decoded 94–108 frames while 82–110 were presented in the 10 s window (headless presentation
  is the limiting factor at the start, not the decoder).
- H.265: 108 frames decoded but **50 dropped and only 54 presented in 6 s (9 fps)** in headless
  Edge, and 43 dropped / 45 presented in 5 s in the real WebView2 shell. Both environments show
  the same poor HEVC presentation rate on this host, so it is not a headless-only artefact; it
  is a property of this machine's HEVC decode path (likely software decode despite the
  extension). H.265 640x360@30 should not be assumed to be real-time on this hardware class.
- No GPU utilisation counters were captured (not exposed without vendor tools); C14 should
  measure real GPU/decoder utilisation on real devices.

---

## 6. Audio

### 6.1 G.711 over WebRTC (audible path)

`webrtc-g711` (2 reps, 8 s): the browser offers PCMA/PCMU + opus; go2rtc answers
`audio sendonly PCMA/8000`; the remote track is received and decoded. Measured
`RTCPeerConnection.getStats()` inbound audio `totalAudioEnergy` = **0.1798 / 0.1819** (> 0 means
decoded non-silent audio; 0 means silence). The same test inside the real WebView2 shell gave
`totalAudioEnergy = 0.1343`.

The WebAudio RMS meter read 0 in headless Edge (and in WebView2) even though an oscillator
self-test through the same graph reported RMS 0.706 — i.e. this session's headless/audio-output
path does not feed media-element audio into the WebAudio graph. The authoritative evidence is
therefore the decoded-energy counter plus the engine-side check: pulling the camera's G.711
RTSP stream with ffmpeg shows `mean_volume −21.1 dB / max −18.2 dB`, so the audio content is
real and non-silent. "Audible" is proven at the decoded-samples level, not by a speaker.

### 6.2 G.711 over MSE (A-law not decodable; engine AAC transcode)

- Browser codec probe: `audio/mp4; codecs="alaw"` and `"ulaw"` are **not supported**
  (`isTypeSupported=false`, `canPlayType=no`, decodingInfo `supported=false`).
- The engine's fMP4 endpoint for the G.711 stream returns **HTTP 500**
  `streams: codecs not matched: audio:PCMA => video:H264, video:H265, audio:AAC`
  (`mse-g711-engine`), i.e. the fMP4 consumer only accepts AAC.
- The engine-transcoded variant (`g711_aac: "ffmpeg:rtsp://…/g711#audio=aac"`) works: MSE
  playback succeeds, the AAC track is decoded (`webkitAudioDecodedByteCount` delta > 0 in every
  run: 1502 / 27679 / 1614 bytes across runs) and an ffmpeg volumedetect of the engine's AAC
  fMP4 output measures `mean_volume −21.2 dB / max −17.7 dB`. WebAudio RMS stayed 0 for the
  same output-device reason as §6.1, and the WebCodecs PCM tap could not be attached to the MSE
  element in time (`frames: 0`); the decode counters and the ffmpeg probe are the evidence.
- Trade-off: the AAC path spawns an ffmpeg transcode process per consumer/stream on the engine
  side (go2rtc `ffmpeg:` source) — extra CPU, a child process to supervise, and a build-time
  dependency on ffmpeg. C04 must decide between WebRTC-only G.711 audio and accepting that
  transcode cost (C10/C08 own the supervision/trimming).

---

## 7. Tauri shell result in this session (`70_tauri_shell.json`)

The real app (`camdeck-poc-player.exe`, 3,796,480 B, Windows x64 MSVC, WebView2 system runtime,
`webviewInstallMode: skip`) was launched twice by the harness with WebView2 DevTools enabled via
`WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`; both runs were attached over CDP and screenshotted from
inside the shell (`72_tauri_shell_bundled.png`, `72_tauri_shell_loopback.png`). The window was
created in session 1 with a real HWND and `Responding=true`, ~75 MB private RSS before loading
media, 14 WebView2 child processes.

| Attempt | Page origin | WebView2 init | Probe result delivered to sink | Result |
|---|---|---|---|---|
| **bundled (shipping posture)** | `http://tauri.localhost/` (bundled assets, CSP from `tauri.conf.json`) | yes, CDP page loaded, `__POC__` ready | yes, 10.2 s | **FAIL — exact causes below** |
| **loopback (same page served by harness)** | `http://127.0.0.1:<port>/` | yes, CDP page loaded, `__POC__` ready | yes, 44.7 s | **PASS** (all 5 media tests PASS) |

Bundled-origin failure, per test (raw JSON in `71_tauri_shell_bundled.json`):

- `mse-h264`, `mse-h265`, `mse-g711-aac`: **`fMP4 request rejected: HTTP 403`** — the
  CamDeck-patched engine middleware (`middlewareLoopbackHost`) only accepts an `Origin` whose
  scheme is http/https and whose host is `127.0.0.1`/`localhost`/`::1`. The Tauri custom-protocol
  origin `http://tauri.localhost` is rejected with `403 forbidden origin`.
- `webrtc-*`: **`signalling fetch failed: TypeError: Failed to fetch`** — the CORS preflight for
  `POST /api/webrtc` with `Content-Type: application/sdp` hits the same 403, so the browser
  reports a generic network error.

This is a **blocking integration finding for C08**, not a decode failure: the WebView2 engine
itself renders the same page correctly when the page origin is loopback (second row), including
H.264 MSE at 97.7 ms first frame, H.264 WebRTC, H.265 MSE (with the HEVC caveat) and G.711
WebRTC audio. The product therefore needs one of: an engine-side allowlist for the app's
origin (the patch already has the loopback-host middleware to extend, C10), a Tauri-side
loopback proxy/IPC for engine API calls (C05/C08), or serving the UI from a loopback origin.
C04 should not freeze a player backend that assumes the webview can call the engine cross-origin
without that work.

The bundled-origin attempt also proves the security posture of the shell: `window.__POC__` loaded
only bundles assets, CSP was applied, navigation was locked (`on_navigation` allows only
`tauri` / `tauri.localhost` / loopback), and no remote resource loaded. The loopback attempt is a
measurement-only mode (`C03_PAGE_URL`), documented in the PoC README; it is not the shipping
posture.

---

## 8. Installer size

Built with `@tauri-apps/cli 2.13.0` (`tauri build --bundles msi`) from the same
`src-tauri/` config: NSIS target configured, `webviewInstallMode: skip` (system WebView2 is
not bundled or counted), x64 target. **Exit 0.**

| Artifact | Size | SHA-256 |
|---|---|---|
| MSI installer `CamDeck Fork PoC Player_0.1.0_x64_en-US.msi` | **1,990,656 B / 1.90 MiB** | `16F56CEA55E2056A726984D1E4DFDE03BA2C0EF7072A9938922195AC26DCD483` |
| Installed app file `camdeck-poc-player.exe` (from `msiexec /a` admin install, exit 0) | **3,794,432 B / 3.62 MiB** | `1E0621718A0098D2618368EF92C0B82D53C5173D2CB94BEC0C80A373B4F828FA` |

Design target: Windows x64 installer **≤ 15 MB** excluding the system WebView2 runtime →
**met with a 7.5x margin** (1.90 MiB). The engine sidecar is not part of this installer (C10
owns engine packaging); its C02 binary is 21,406,720 B and must be added to the product budget
separately — even then the total (~25.4 MB uncompressed, engine compresses further) needs C04's
decision about what ships inside the installer versus as a shared component.

NSIS was attempted as the configured bundle target. The bundler downloaded and hash-validated
`nsis-3.13.zip`, extracted it, then failed fetching `nsis_tauri_utils-v0.6.1`:

```
Downloading https://github.com/tauri-apps/nsis-tauri-utils/releases/download/nsis_tauri_utils-v0.6.1/nsis_tauri_utils.zip
failed to bundle project: `timeout: global`
TAURI_NSIS_EXIT=1
```

So the MSI number above is the installer result; the NSIS failure is an environment/network
timeout on one GitHub release asset, not a size or configuration failure, and CI must reproduce
the NSIS build where that asset is reachable.

---

## 9. Failure modes and causes (what C04 must not misread)

| Symptom | Cause | Evidence |
|---|---|---|
| H.265 MSE rejected on other machines | HEVC decoder comes from the OS extension, not the browser | this host has `Microsoft.HEVCVideoExtension 2.5.48.0`; codec probe returns true only with it |
| H.265 WebRTC `HTTP 500` | Chromium does not offer H.265 in SDP; go2rtc has no matching codec | `webrtc-h265` + engine log line |
| G.711 MSE `HTTP 500` / `alaw` unsupported | no A-law in MP4 support; fMP4 consumer accepts AAC only | `mse-g711-alaw`, `mse-g711-engine`, engine log |
| Tauri bundled page gets `403` / `Failed to fetch` | engine loopback-origin middleware rejects `http://tauri.localhost` | `71_tauri_shell_bundled.json` |
| WebAudio RMS 0 despite audio | no audio output/pull path in headless Edge/RDP; oscillator self-test is non-zero | §6, `10_headless_probe.json` renderer-info |
| 9th tile starts ~11 s late | likely six-concurrent-decoder/session cap; not root-caused | `22_headless_grid_9.json` perTile |
| H.265 ~9 fps / ~50 dropped frames | HEVC decode path on this host is slow (same in real WebView2) | §5 |
| `stream.mp4` returned a 93-byte playlist-like body in early runs | headless UA `HeadlessChrome/… Safari/…` is classified as Safari by go2rtc and redirected to HLS; fixed by pinning the real Edge UA in the harness | harness `edgeArgs`; final runs use the Edge UA |

---

## 10. Reproduction

```powershell
# engine (exit 0, same SHA as C02)
C:\Python314\python.exe scripts/engine/build_engine.py --target windows/amd64 `
  --clone .agent-local/build/c02/src/upstream-clone `
  --work .agent-local/build/c03/work --output .agent-local/build/c03/bin/go2rtc.exe `
  --provenance .agent-local/build/c03/provenance.json

# frontend + shell + icon
cd poc/tauri-player/web; npm ci; npx vue-tsc --noEmit; npx vite build; cd ../../..
C:\Python314\python.exe scripts/poc/make_icon.py poc/tauri-player/src-tauri/icons
cd poc/tauri-player/src-tauri; cargo build --release; cd ../../../..

# measurements (headless) — exit 0
node scripts/poc/c03_measure.mjs --engine .agent-local/build/c03/bin/go2rtc.exe `
  --web-dist poc/tauri-player/web/dist --outdir .agent-local/evidence/C03 `
  --work .agent-local/build/c03/run-final --reps 3 --seconds 10 --grid-seconds 10

# Tauri shell check (bundled + loopback) — exit 0
node scripts/poc/c03_measure.mjs --tauri-exe poc/tauri-player/src-tauri/target/release/camdeck-poc-player.exe `
  --engine .agent-local/build/c03/bin/go2rtc.exe --outdir .agent-local/evidence/C03 `
  --work .agent-local/build/c03/run-tauri --tauri-timeout 150

# installer
cd poc/tauri-player/src-tauri; npx @tauri-apps/cli@2 build --bundles msi
```

---

## 11. Limitations and BLOCKED items

1. **macOS/arm64 runtime verification: BLOCKED.** No macOS hardware. Tauri 2 on macOS uses
   WKWebView/WebKit, not WebView2: MSE availability is limited (no `MediaSource` for H.265 in
   Safari/WebKit; HEVC is supported by the OS decoder but the MSE/WebRTC codec matrix differs),
   so none of the numbers above transfer. Cross-platform plan: re-run the same probe page in a
   macOS Tauri build on real hardware (C14), treat WKWebView as a second backend, and keep the
   `PlayerBackend` abstraction (C04/C08) able to select a native/AVPlayer path if WebKit fails
   the matrix. Do not claim macOS support from this pack.
2. **No real camera, account or 24 h run.** All media is synthetic (testsrc2 + sine). No token,
   no cloud, no real device; loopback only. Real-device codec/profile behaviour (H.265 profiles,
   G.711 variants, jitter, packet loss, reconnects) is unverified.
3. **Headless proxy ≠ real WebView2.** The headless browser is the same Chromium family but
   differs in window/compositor/audio path; the active-RDP session is not the disconnected
   session the brief expected, and desktop pixel capture was possible but deliberately not used
   for measurements. The real-shell run was a single 5 s-per-test pass, not a soak.
4. **Audio measurement limitation.** WebAudio taps are silent in this environment; audibility is
   proven from decoded-energy counters and engine-side ffmpeg measurements, not from listening
   hardware. A real audio-output validation needs a normal desktop session and speakers.
5. **HEVC is conditional.** The H.265 MSE result depends on a Microsoft HEVC extension that is
   not present on every Windows machine and is not licensed for every distribution channel. C04
   cannot treat "H.265 works" as universal.
6. **9-up decoder/session cap not root-caused.** The stepped 6-then-3 start needs a real-device
   experiment (C14) and possibly a WebView2-side investigation.
7. **GPU decode not proven.** No vendor GPU counters; `powerEfficient` is a platform hint only.
8. **CORS/origin integration gap is real** (§7) and is deliberately reported as a failure, not
   worked around inside the product code. The engine config used for measurement adds
   `api.origin: "*"` (CORS headers) around the existing loopback-origin middleware; that is a
   test configuration, not a security decision. C05/C10 own the production rule.

---

## 12. Decision inputs for C04 (numbers, not a verdict)

1. **H.264 MSE** is the only path that is fast, codec-universal and cheap on the engine in this
   evidence: first frame p50 222.8 ms / p95 644.4 ms (headless), 97.7 ms in the real WebView2 run;
   27–29 fps at 640x360; engine +0.15 % CPU and +1.1 MB RSS per extra tile. If C04 freezes one
   backend, MSE H.264 with an H.264 fallback for H.265 devices is the best-supported option here.
2. **H.265**: MSE works only with the OS HEVC extension and presents at ~9 fps on this host
   (both headless and real WebView2); WebRTC H.265 is not negotiable from this browser. C04 must
   decide the product contract for H.265 cameras (transcode? native fallback? per-device
   detection?) rather than assume the webview decodes it.
3. **G.711**: WebRTC PCMA/PCMU is the cheap audible path (decoded energy > 0, no transcode).
   MSE needs an engine ffmpeg AAC transcode per stream (extra process/CPU/licensing/dependency).
   C04 should choose WebRTC audio, or budget the transcoder explicitly.
4. **9-up**: all 9 tiles render, but start-up is stepped (6 tiles ~0.44 s, 3 tiles ~11.4 s) and
   browser CPU/RSS grow roughly linearly (Edge +7.5 % CPU, +63 MB RSS from 1→9 tiles in this
   sample). C14 must confirm on target hardware and during a 24 h run before a 9-up release
   claim.
5. **Packaging**: the app exe is 3.79 MB, the MSI installer is 1.90 MiB and a full admin-install
   is 3.79 MB, well inside the ≤15 MB Windows x64 installer target (system WebView2 excluded).
   The engine binary (21.4 MB) is a separate sidecar cost that C04 must include in the total
   product budget.
6. **Integration**: the bundled Tauri origin cannot call the engine API today (403); C08 must
   land an origin allowlist or an IPC/loopback proxy before any player backend is frozen as
   shippable.

Unresolved-for-C04 list: HEVC licensing/presence policy, audio path (WebRTC vs transcode), 9-up
decoder cap, macOS WebKit matrix, real-device verification.

---

## 13. Evidence index (`.agent-local/evidence/C03/`, gitignored)

| File | Contents |
|---|---|
| `00_environment.json` | OS/CPU/GPU, Edge + WebView2 versions, session `qwinsta`, engine path/size/SHA-256 + build provenance |
| `01_plan.json`, `05_page_config.json`, `06_csp.json` | exact probe plan, served page config, CSP |
| `02_camera_config.yaml`, `02_engine_config.yaml` | loopback-only engine/fixture configs (with the `api.origin` note) |
| `03_media.json`, `04_engine_streams_initial.json` | synthetic media generation/probes, engine stream snapshot |
| `10_headless_probe.json`, `11_headless_probe_sink.json`, `10_headless_probe_running.png` | full codec/playback probe result, sink copy, real headless screenshot |
| `20/21/22_headless_grid_*.json`, `20/21_headless_grid_*.png` | 1/4/9 grid results, CPU/RSS samples, screenshots during and after each scenario |
| `50_console.json` | browser console/log/exception events (the only errors are the expected engine 500s for rejected codec paths) |
| `60_engine.log`, `61_camera.log` | engine and camera fixture logs |
| `70_tauri_shell.json`, `71_tauri_shell_bundled.json`, `71_tauri_shell_loopback.json` | shell attempt summaries, sink payloads, CDP page state, window/session facts, WebView2 process list |
| `72_tauri_shell_bundled.png`, `72_tauri_shell_loopback.png` | screenshots captured from inside the real WebView2 via CDP |
| `90_copyfromscreen_probe.png` | proof that the desktop was capturable at measurement time (session was active) |
| `99_cleanup.json`, `95_cleanup_manual.txt`, `summary.json` | kill/verify records, post-run manual process scan, and the aggregated report behind this document |
