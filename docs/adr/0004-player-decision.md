# ADR-0004 — Player architecture: MSE H.264 primary, WebRTC H.264 fallback, no native/mpv backend

- Status: **PROVISIONAL — architecture approved for implementation, release NOT approved**
- Date: 2026-12-07
- Task: C04 (high gate; consumed by C07, C08, C10, C11, C14)
- Branch: `task/c04-player-decision`; base `31506bd2d7aa45cb7a58b087204e6bf95f1a944d` (current `main`)
- Related: ADR-0001 (workspace layout; `PlayerBackend` belongs to `crates/player`), ADR-0002
  (secret store + sidecar IPC; session key, signed control API, per-stream capability tokens)
- Review: independent high-tier review pending. A review PASS covers this commit only and does
  not authorize a merge, a release or a parity claim.
- Inputs: `docs/upstream/{inventory,licensing,feature-matrix,protocol-endpoints,release-artifacts}.md`,
  `docs/engine/poc-report.md` (C02), `docs/poc/tauri-player-report.md` (C03), task-pack
  `DESIGN.md` / `SECURITY.md`, and the raw evidence packs.
- Evidence roots (gitignored, outside this worktree; `<repo>` = the main repository checkout):
  - C02: `<repo>/.agent-local/evidence/C02/` — reviewed PASS
    (`C02-review/review-verdict.json`, head `09e9da8e10ea542ab2593072b58f86a7df2f6e2a`)
  - C03: `<repo>/.agent-local/evidence/C03/` — reviewed PASS
    (`C03-review/review-verdict.json`, head `45578e17664e8cd9633acbc79c14e99c48662e2f`)
  - C01: `<repo>/.agent-local/evidence/C01/`
  - Paths of the form `<EVID>/C03/...` below are relative to
    `<repo>/.agent-local/evidence/`.
- Measurement host (for every C03 number): Windows 11 Pro `10.0.28000` x64, AMD Ryzen 7 3700X
  (8C/16T), NVIDIA GTX 1070 (ANGLE/D3D11), Edge/WebView2 `158.0.4370.61`,
  `Microsoft.HEVCVideoExtension 2.5.48.0`, Rust `1.95.0`, Tauri `2.13.0`; synthetic loopback
  media only (`<EVID>/C03/headless/00_environment.json`).

**How to read this record.** Every number is labelled either *measured* (with the evidence file and
field) or *unmeasured*. Nothing unmeasured is extrapolated. Thresholds in §6 are C04 proposals for
C14, not product requirements that already passed.

---

## 1. Context and constraints

### 1.1 Product scope that depends on the player

The fork must preserve the upstream capability set, not just implement a new player. From
`docs/upstream/feature-matrix.tsv` (verified by C01), the player-dependent features are:

| ID | Capability | Upstream mechanism | Consequence for this ADR |
|---|---|---|---|
| VID-01 | Live H.264 playback | in-process libmpv | primary target of this decision |
| VID-02 | Live H.265 playback | libmpv + GPU hwdec; Windows w/o HEVC extension falls back (`server.py:2482`) | conditional, see §3.4 |
| VID-04 | Grid 1/4/9 + hero layouts | libmpv child HWNDs | per-tile players; 1/4/9 decided, 16 not upstream |
| VID-08 | Reconnect / backoff | libmpv reopen | `PlayerBackend` lifecycle + supervisor |
| VID-09 | Mute / volume / audio | libmpv `mute=yes`, `aid=no` | mute default; WebRTC audio path |
| VID-11/12/13 | PTZ, joystick, dual-lens switch | control plane + second stream | control plane unchanged; switch = close/open tile |
| VID-14 | Snapshot JPG | libmpv `screenshot-to-file`; web uses engine `/api/frame.jpeg` | engine frame endpoint (no libmpv) |
| VID-15 | Local recording MP4 | `Go2RTCStreamRecorder` on engine `/api/stream.mp4` | engine stream copy via Rust core |
| VID-16/17 | SD-card timeline, seek, 1x/4x/16x | engine `xiaomi://` playback + libmpv | engine-driven; player must consume a re-registered stream |
| VID-18 | Cloud event / doorbell HLS clips | libmpv + cloud HLS proxy | **not decided here** — gap, see §3.4/§3.7 and open questions |
| VID-03 | Browser MSE/WebRTC/HLS (NAS edition) | second player stack | deferred; only one desktop stack is built |

DESIGN also lists a 1/4/9/**16** grid. C01 is explicit that upstream has *no* 16-grid anywhere
(`feature-matrix.tsv` VID-04: "there is NO 16-grid anywhere in the source"), and C03 measured only
1/4/9. 16-up is therefore not a parity feature and is not approved by this ADR (§3.6).

### 1.2 Size targets

From DESIGN §测量目标: Windows x64 installer **≤ 15 MB**, macOS arm64 DMG **≤ 20 MB**, system
WebView2/WebKit not counted. Also: "不得为追求体积牺牲功能" (do not sacrifice function for size).
C03 measured the Tauri app shell, not the whole product:

| Artifact | Measured size | Evidence |
|---|---:|---|
| MSI installer, x64, `webviewInstallMode: skip` | **1,990,656 B (1.90 MiB)** | `<EVID>/C03/installer_verification.txt`; re-hashed by C04 (§2.11) |
| Installed app exe (from MSI admin install) | **3,794,432 B** | same; re-hashed by C04 |
| Engine sidecar windows/amd64 (raw) | **21,406,720 B** | `<EVID>/C02/06_build_matrix.json`; re-hashed by C04 (`C03/00_environment.json`) |
| Engine darwin/arm64 (cross-compiled only) | **20,027,794 B** | `<EVID>/C02/06_build_matrix.json` |
| Upstream `libmpv-2.dll` (uncompressed / compressed in the upstream zip) | **121,789,952 B / 47,250,483 B** | `docs/upstream/release-artifacts.md` §4; `docs/upstream/inventory.md` §7 |

Two hard facts follow and are stated honestly:

1. **The ≤ 15 MB claim currently covers only the app shell.** The app shell + engine raw bytes are
   23,397,376 B before compression. Whether the *fully bundled* installer (app + engine sidecar)
   stays ≤ 15 MB is **unmeasured**; it depends on engine compression and on C10 trimming. Declaring
   the size target "met" today would be false; it is **OPEN, owned by C10/C11**.
2. **A GPL-enabled libmpv cannot fit the budget even compressed**: 47.25 MB compressed is ≈3× the
   15 MB budget (3.00× if 15 MiB, 3.15× if 15 MB decimal), and 121.8 MB is 57 % of the upstream x64
   portable payload
   (`docs/upstream/release-artifacts.md` §4). This is a decisive input for §3.4.

### 1.3 Licence risk from C01

`docs/upstream/licensing.md` records (all read from the released archive, not from memory):

- upstream ships a **GPL-enabled libmpv/FFmpeg** (121.8 MB DLL, from `shinchiro/mpv-winbuild-cmake`)
  and says the distribution "as a whole is provided in compliance with the applicable GPL license
  terms";
- upstream's `THIRD_PARTY_NOTICES.txt` has **no licence texts and no source offer** — a compliance
  gap (GPLv2 §3 / LGPLv3 §4), not a formality;
- Qt/PySide6 (LGPLv3) and embedded CPython (PSF-2.0) disappear with the Tauri rewrite; go2rtc is MIT
  and must ship its MIT text + pin; engine Go-module licences are not yet inventoried (C10/C11);
- HEVC decode via the Microsoft HEVC Video Extension is an **OS component we do not redistribute**
  (`docs/upstream/unconfirmed.md` U2/U13; measured presence in §2).

The player decision therefore must not introduce a GPL binary, must not require a codec that only a
bundled native library can decode, and must leave room in `THIRD_PARTY_NOTICES.txt` for the actual
shipped set (C11).

### 1.4 Security boundaries (SECURITY.md, ADR-0002)

Non-negotiable for the player:

- services bind loopback; **no external STUN/TURN** unless proven business-necessary and approved;
- control interface = random session key + strict Host/Origin/CORS/Sec-Fetch-Site; media signalling
  and streaming endpoints take **short-lived, minimally scoped capability tokens**, never the
  session key; the frontend gets one-stream capabilities only;
- CSP restricts `connect-src`/`media-src`; no remote web content/CDN; minimal Tauri capabilities,
  navigation locked, IPC arguments validated;
- credentials/ tokens never in logs, URLs, argv, environment or crash reports;
- no `exec`/shell/arbitrary-URL/file surface added by the player;
- same-user malicious-process risk is residual and must be stated (ADR-0002 §8).

C03 measured a real integration blocker: the bundled Tauri origin (`http://tauri.localhost`) is
rejected by the engine's loopback middleware on two independent checks (Origin and `Sec-Fetch-Site`;
§2.6). The security middleware must not be weakened to make it work; the integration must be designed
around it.

### 1.5 Platform policy

- Windows x64 first and **release-gating**.
- macOS arm64 **must be verified** before any macOS claim; no macOS hardware exists in this
  environment → §7 BLOCKED. Tauri uses WKWebView/WebKit on macOS, not WebView2; none of the
  Chromium numbers transfer.
- Windows x86 / macOS Intel: document feasibility, not in the initial scope (DESIGN).

### 1.6 Gate structure

C02 and C03 are separate reviewed evidence packs. C03's pack is reviewed PASS with no findings at
`45578e1`; the raw C03 runs were produced from a working tree based on `0df1808` and the committed
repair diff since then is documentation-only (`docs/poc/tauri-player-report.md` §13, verified in
`<EVID>/C03-review/review-verdict.json`). This ADR relies on the reviewed pack; it does not re-run the
PoC.

---

## 2. Evidence summary

All figures in this section are *measured* unless marked otherwise. Field names are quoted so the
reviewer can re-read the exact JSON.

### 2.1 Engine build and sizes (C02)

| Measurement | Value | Evidence |
|---|---|---|
| windows/amd64 binary, 5 independent builds incl. cold GOCACHE | 21,406,720 B, SHA-256 `9baef1a3cd4754f0d09c54c5a0fa0cb552802a22d2c0121b5834f17bb1b0ecc0` (all 5 identical) | `<EVID>/C02/06_build_matrix.json`; `docs/engine/poc-report.md` §3 |
| darwin/arm64 cross-compile | 20,027,794 B, SHA-256 `b99f3dfc…` (cross-compiled only, never run) | same |
| linux/amd64 cross-compile | 20,914,336 B (cross-compiled only) | same |
| engine RSS serving 3 synthetic consumers | peak 33.9 MB / mean 26.7 MB | `<EVID>/C02/60_metrics.json` |
| loopback-only binding | configured listeners loopback; **pion opens wildcard UDP mDNS sockets** (`0.0.0.0:<ephemeral>`, `[::]:<ephemeral>`); 0 external endpoints | `<EVID>/C02/40_network_sockets.json`; `docs/engine/poc-report.md` §6/§10 |
| WebRTC without STUN/TURN | one host candidate `127.0.0.1:<port> typ host` per answer | `<EVID>/C02/21_webrtc_*_answer.sdp` |

The mDNS wildcard bind is a finding for C10 (disable ICE mDNS or accept explicitly), not a player
choice; the player must not add another network surface.

Engine-side delivery matrix (server side only; browser decode is C03, §2.2 — this table proves the
engine can produce each transport, not that the renderer consumes it). From
`<EVID>/C02/summary.json` and `docs/engine/poc-report.md` §5.3:

| Source | WebRTC signalling / delivery (C02) | MSE / fMP4 delivery (C02) |
|---|---|---|
| H.264 | **PASS** — SDP answer `sendonly`, H264/90000, one `127.0.0.1:<port> typ host` candidate, consumer sender codec `h264`, 529 RTP packets pushed | **PASS** — HTTP 200, 1,022,702 B, ffprobe `h264`, 117 frames in a 4 s capture |
| H.265 | **PASS at engine level** — SDP answer `sendonly`, H265/90000, one loopback host candidate, sender codec `hevc`, 146 RTP packets (this is the engine's WebKit/Safari path; Chromium never offers H.265, see §2.2) | **PASS** — HTTP 200, 259,107 B, ffprobe `hevc`, 110 frames |
| G.711 A-law | **PASS** — SDP answer `audio sendonly PCMA/8000` (video `inactive`), one loopback host candidate, 36 RTP packets | **UNSUPPORTED** — HTTP 500 `streams: codecs not matched: audio:PCMA => video:H264, video:H265, audio:AAC` |

No prebuilt binary is trusted: the C02 engine is built from the pinned upstream commit
`e220416…` (= v1.10.0) + the hashed CamDeck patch, five independent builds identical (§2.1 first row).

### 2.2 Codec matrix (Edge 158 / Chromium engine family; `<EVID>/C03/headless/10_headless_probe.json`)

Field `results[codec-probe].checks` and the per-test `reps`:

| Codec / path | Probe | Measured playback | Evidence field |
|---|---|---|---|
| H.264 `avc1.42E01E` MSE | `isTypeSupported=true`, `decodingInfo supported/smooth/powerEfficient=true` | **PASS** (269–272 presented frames per 10 s ≈ 27 fps against a 30 fps source) | `results[mse-h264]` |
| H.264 `avc1.64001F` (high) MSE | `isTypeSupported=true` | **not played** (only probed) | `checks[h264-high-mse]` |
| H.265 `hvc1.1.6.L93.B0` MSE | true **only because** `Microsoft.HEVCVideoExtension 2.5.48.0` is installed on this host | **PASS with caveat**: 53 frames in 6 s = 8.8 fps, 51/108 dropped (47.2 %) | `results[mse-h265]`; `environment.hevcExtension` |
| H.265 `hev1.1.6.L93.B0` MSE | true (same dependency) | not separately played | `checks[h265-hev1-mse]` |
| H.265 WebRTC | receiver capabilities: 21 video codecs, **none H.265** | **rejected by the engine**: HTTP 500 `codecs not matched: video:H265 => video:VP8, VP9, video:H264, video:AV1, …` | `results[webrtc-h265]`; `results[codec-probe].webrtcReceiveCodecs` |
| G.711 A-law MP4 | `isTypeSupported=false`, `canPlayType=no` | browser rejects before the network | `checks[alaw-mse]` |
| G.711 A-law as fMP4 AAC | — | engine rejects: HTTP 500 `codecs not matched: audio:PCMA => video:H264, video:H265, audio:AAC` | `results[mse-g711-engine]` |
| G.711 over WebRTC PCMA | offer includes PCMA | **PASS**, decoded energy 0.1799 / 0.1824 (2 reps) | `results[webrtc-g711]` |
| G.711 via engine ffmpeg → AAC (`g711_aac`) in MSE | AAC MSE supported | **PASS** (transcode path; `webkitAudioDecodedByteCount` 1596 / 1592 B) | `results[mse-g711-aac]` |
| AAC-LC / Opus in MP4 | true | AAC only exercised through the transcode path | `checks[aac-mse]`, `checks[opus-mse]` |

Interpretation (facts, not preference): H.264 is the **only codec that works on both transports in
this renderer**; H.265 over MSE depends on an OS decoder and was **not real-time on this host**; H.265
over WebRTC is not available in WebView2/Chromium because the browser does not offer it in SDP
(the *engine* can answer H.265 WebRTC — C02 SDP evidence — but that only matters for WebKit/Safari,
where it is unverified); G.711 cannot travel in this MSE/fMP4 pipeline without an engine-side AAC
transcode.

### 2.3 Latency and throughput (headless Edge p50/p95; one in-shell pass)

`results[p50FirstFrameMs]` / `p95FirstFrameMs`, 3 reps, 10 s window; first frame = request start →
first `requestVideoFrameCallback`:

| Path | first-frame samples (ms) | p50 | p95 | presented frames / 10 s | decoded / dropped per rep |
|---|---|---:|---:|---|---|
| MSE H.264 | 533.2, 189.0, 252.4 | **252.4** | **505.1** | 269, 272, 270 | 304/4, 301/12, 302/11 |
| WebRTC H.264 | 787.9, 1007.4, 1139.0 | **1007.4** | **1125.8** | 285, 275, 294 | 305/2, 300/0, 301/0 |
| MSE H.265 | 910.0 (1 rep) | 910.0 | — | 53 in 6 s (8.8 fps) | 108/51 |

Source is 640x360@30 synthetic. The first MSE sample (533.2 ms) is a cold-start outlier (producer /
decoder warm-up); 3 samples are not a distribution.

Inside the **real Tauri WebView2 shell**, loopback-served page, one 5 s pass each (not a
distribution): MSE H.264 first frame **1018.9 ms**, 124 frames in 5.001 s, 154 decoded / 2 dropped;
WebRTC H.264 **777.2 ms**, 141 frames in 5.002 s; H.265 MSE **758.3 ms**, 43 frames in 5 s, 93
decoded / 41 dropped (`<EVID>/C03/tauri-shell/71_tauri_shell_loopback.json`). The in-shell MSE number
is a single cold sample and is worse than the headless p50; it is reported as a sample, **not** as a
shell p50. The only in-shell MSE H.264 first-frame sample in the pack is 1018.9 ms; there is no
in-shell distribution.

### 2.4 1 / 4 / 9-tile grid, CPU and RSS

Each tile is an independent MSE H.264 player pulling its own loopback stream; 10 s window, process
trees sampled every 500 ms, CPU in % of **one** core (`<EVID>/C03/headless/20|21|22_headless_grid_*.json`):

| Scenario | tiles OK | frames (all tiles) | first frame per tile (ms) | Edge tree CPU mean/peak | Edge tree RSS mean/peak | Engine CPU mean/peak | Engine RSS mean/peak |
|---|---|---|---|---|---|---|---|
| idle (page loaded) | — | — | — | 0.67 / 2.00 | 684.6 / 686.6 MB | 0.00 / 0.00 | 29.8 / 29.8 MB |
| 1 tile | 1/1 | 270 | 861.7 | 2.00 / 14.53 | 661.6 / 690.7 MB | 0.82 / 6.33 | 31.5 / 31.7 MB |
| 4 tiles | 4/4 | 1047 (266/263/264/254) | 323.9 / 323.8 / 323.7 / 323.6 | 4.45 / 62.58 | 698.2 / 790.6 MB | 1.99 / 17.05 | 34.1 / 34.6 MB |
| 9 tiles | 9/9 | 2135 (204–272/tile) | 6 tiles ≈ 110.8–111.5, **3 tiles at 11,075.0–11,075.2** | 8.81 / 24.93 | 720.7 / 783.7 MB | 3.45 / 28.45 | 38.1 / 39.5 MB |

Derived per-tile costs (arithmetic on the table, not a new measurement): engine ≈ +0.33 % CPU and
≈ +0.83 MB RSS per extra MSE tile; the browser process tree ≈ +0.85 % CPU and ≈ +7.4 MB RSS per extra
tile. The Edge RSS baseline (~660–685 MB) is the whole headless browser process tree (browser + GPU +
renderers + utilities) and **must not** be read as "the app window costs 700 MB". **No GPU counters
were captured**; hardware decode is plausible (ANGLE/D3D11, `powerEfficient: true`) but **unproven**.

The 9-up startup is **step-shaped**: six tiles start at ~111 ms, the last three at ~11.07 s — almost
exactly when the first six finish their 10 s window. This is consistent with a ~6 concurrent-decoder /
session cap, not with a stream failure (all nine eventually render 20–27 fps each). C03 did **not**
root-cause it. It is a release blocker for a 9-up claim until C14 reproduces or refutes it on target
hardware.

### 2.5 Audio

- G.711 over WebRTC PCMA: `audioTotalEnergy` **0.1799 / 0.1824** headless (2 × 8 s) and **0.1345** in
  the real shell. The WebAudio RMS meter read 0 in both (oscillator self-test 0.707), i.e. this
  session has no media-element→WebAudio pull; audibility is proven at decoded-sample level.
  External ffmpeg volumedetect: source clip and camera G.711 RTSP stream both **mean −21.1 dB / max
  −18.2 dB** (`<EVID>/C03/headless/06_audio_volumedetect.{json,txt}`).
- Engine AAC transcode path: HTTP 200, **14,125 B**, SHA-256 `b54332b8…`, ffprobe `aac, 8000 Hz,
  mono`, volumedetect **mean −21.3 dB / max −17.0 dB**; `webkitAudioDecodedByteCount` deltas
  **1596 / 1592 B** headless and **1624 B** in shell.
- **No speaker-based audibility test exists**; it is BLOCKED pending a normal desktop session with
  audio output (C14 D6). "Audible" in this ADR means "decoded non-silent samples", nothing more.

### 2.6 Integration: the bundled Tauri origin is rejected

`<EVID>/C03/tauri-shell/71_tauri_shell_bundled.json` and `headless/07_origin_probe.json`:

| Request | Result |
|---|---|
| no `Origin` | 200 + `Access-Control-Allow-Origin: *` |
| `Origin: http://127.0.0.1:<port>` (loopback web origin) | **200** + `Access-Control-Allow-Origin: *` |
| `Origin: http://tauri.localhost` | **403 `forbidden origin`** |
| `Origin: http://tauri.localhost` + `Sec-Fetch-Site: cross-site` | **403 `forbidden cross-site request`** |
| `Origin: tauri://localhost` | **403 `forbidden origin`** |
| bundled shell, all 5 media tests | MSE/H.265/AAC: **HTTP 403 `forbidden cross-site request`**; WebRTC: signalling fetch `Failed to fetch` (preflight 403) |
| loopback-served page in the same shell (page `http://127.0.0.1:63485`, engine `http://127.0.0.1:<other port>`) | **all 5 media tests PASS** |

The reviewer independently reproduced both middleware branches
(`<EVID>/C03-review/engine_origin_probe.json`: Origin-only → `forbidden origin`; Origin + cross-site →
`forbidden cross-site request`; non-loopback `Host` → `forbidden host`). The CamDeck-patched engine
(`middlewareLoopbackHost`) accepts **any loopback `Origin`** and rejects only non-loopback origins,
non-loopback Host and cross-site `Sec-Fetch-Site`. An engine-side origin allowlist alone therefore
cannot fix `tauri.localhost`; C03 explicitly reports this as a failure, not a workaround
(`docs/poc/tauri-player-report.md` §7, §11.8).

The shell also confirmed its posture: bundled assets only, CSP applied, navigation locked
(`on_navigation`), no remote resource loaded; the loopback attempt is a measurement-only mode
(`C03_PAGE_URL`) and not the shipping posture.

### 2.7 Packaging

- MSI 1,990,656 B / SHA-256 `16F56CEA…`; installed exe 3,794,432 B / SHA-256 `505027A1…`; both
  re-hashed by C04 (§2.11) and quoted in `<EVID>/C03/installer_verification.txt`.
- NSIS target failed with `failed to bundle project: timeout: global` while downloading a GitHub
  release asset — an environment/network failure, not a config or size failure. CI must reproduce it
  (C11).
- The MSI excludes the 21.4 MB engine sidecar (C10 owns engine packaging). See §1.2.

### 2.8 Window / process facts from the real shell

`<EVID>/C03/tauri-shell/70_tauri_shell.json`: the app window existed with a real HWND in session 1,
`Responding=true`; the bundled run reported `WorkingSet64` **74,784,768 B** (working set, *not* private
bytes) and a **9-process** tree (root + 8 WebView2 children); the loopback run reported 73,539,584 B
and the same 9-process tree. Screenshots were captured via CDP from inside the shell. The shell exe
(3,794,432 B) is the same artifact as the MSI-installed exe.

### 2.9 Environment / session caveat ("disconnected desktop")

C03 was scoped for a disconnected desktop. At measurement time the desktop session was **active**
(`qwinsta`: `rdp-tcp#0 … session 1 Active`, `console 9 Conn`) and `CopyFromScreen` worked
(`headless/00_environment_probe.txt`, `00_desktop_capture.png` 117,018 B). C03 still measured headless
via DevTools (`Page.captureScreenshot`, in-page APIs, process sampling) and does not depend on a
visible desktop; the real-shell pass ran in that same active RDP session. Two consequences:
(a) this is **not** evidence about a disconnected/RDP-locked session; (b) the WebAudio tap is silent
(§2.5), so audio needs a normal session in C14.

### 2.10 What is NOT measured (must not be inferred)

1. Any real camera, real account/token, real RTSP dialect, real jitter/loss, real audio output.
2. macOS/WKWebView: codec matrix, player runtime, engine runtime, Keychain, DMG size.
3. A 24 h run or any memory-leak trend.
4. GPU/decoder utilisation (no counters) and hardware-vs-software decode attribution.
5. The 9-up 6-concurrent-decoder cap root cause.
6. H.265 real-time behaviour on target hardware; H.265 profiles actually emitted by real cameras.
7. H.264 high-profile playback (probe only) and 1080p/2.5K/4MP streams (synthetic was 640x360@30).
8. SD playback/timeline/seek, snapshot, recording, cloud-event playback through this player stack.
9. The production integration path: loopback-served UI + exact-origin CORS + capability-token media
   endpoints (C03 used the test-only `api.origin: "*"` and no tokens).
10. The fully bundled installer size (app + engine sidecar) and the macOS DMG size.
11. Dual-transport A/V sync (MSE video + WebRTC audio) — the path chosen here for audio (§3.3) is
    **not yet measured** in that combination.

### 2.11 Author verification performed for this ADR (cheap re-reads, no PoC re-run)

Commands and results (run from this worktree; evidence root outside it):

| Check | Command | Result |
|---|---|---|
| C03 run exits | `node -e` parse of `<EVID>/C03/headless/summary.json` and `<EVID>/C03/tauri-shell/summary.json` | headless `mode=headless-edge exitCode=0`, scenarios probe/grid_1/grid_4/grid_9, cleanup `verifiedNoStartedPidAlive=true`; shell `exitCode=0`, `tauriShell.pass=true`, `failures=[]` |
| Every cited C03 playback number | parse `10_headless_probe.json` / `71_tauri_shell_{loopback,bundled}.json` | p50/p95, per-rep first-frame/frames/decoded/dropped, codec-probe booleans, origin-probe statuses and bodies, HEVC extension and engine size/SHA match §2 exactly |
| Grid numbers | parse `20/21/22_headless_grid_*.json` | 270 / 1047 / 2135 frames; per-tile first frames 861.7; 323.9/323.8/323.7/323.6; six ≈111 + three 11,075 ms |
| Installer artifacts | `Get-FileHash` on the bundle MSI and the admin-installed exe | MSI 1,990,656 B `16F56CEA55E2056A726984D1E4DFDE03BA2C0EF7072A9938922195AC26DCD483`; exe 3,794,432 B `505027A11807ACE633052F1970D39384F59C51E912EFA3D98B0B3B3BBB8C01C2` — identical to the recorded values |
| Engine artifact | `Get-FileHash` on `<EVID>/../../build/c03/bin/go2rtc.exe` | 21,406,720 B `9baef1a3…` — identical to C02/C03 citations |
| C02 matrix | parse `<EVID>/C02/06_build_matrix.json` | 5 windows builds identical 21,406,720 B; darwin 20,027,794 B; linux 20,914,336 B |
| Arithmetic checks | scripted | H.265 drops 51/108 = 47.2 %; app-shell MSI + engine raw = 23,397,376 B; libmpv compressed 47,250,483 B = 3.00× 15 MiB / 3.15× 15 MB |

No PoC was re-run, no code or evidence file was modified by C04.

---

## 3. Decision

### 3.1 One-paragraph decision

**The Windows x64 desktop player is a WebView2 media renderer built on MSE (fMP4 over HTTP fetch +
`MediaSource`/`SourceBuffer`) for H.264 video, with one permitted fallback transport — WebRTC H.264 —
and WebRTC PCMA/PCMU for audio, muted by default. No native/mpv/AVPlayer backend is used in 1.0.
The WebView UI is served from a loopback HTTP origin (not the bundled `tauri://` origin); the renderer
reaches the engine's loopback media endpoints with a short-lived per-stream capability token and an
engine CORS origin pinned to the app origin; the engine's loopback/origin/`Sec-Fetch-Site` middleware
is never weakened. H.265 is conditionally supported only when the OS provides an HEVC decoder and the
measured decode rate meets the C14 floor; otherwise it is an explicit, user-visible unsupported state,
not a silent fallback. An engine-side AAC transcode is not part of the 1.0 audio path. This
architecture is approved for implementation; it is NOT a release approval (see §7).**

### 3.2 Primary path: MSE H.264 (video)

Frozen primary for every H.264 stream and for any camera that offers an H.264 substream:

- Transport: `GET /api/stream.mp4?src=<engine stream id>` (go2rtc fMP4 consumer), read with `fetch`
  and streamed into `MediaSource` (`addSourceBuffer`), codec string derived from a runtime
  `MediaSource.isTypeSupported` probe; baseline `avc1.42E01E` is proven, high `avc1.64001F` is
  probe-supported but **not yet played** (C08/C14 must test).
- Why: fastest measured first frame (p50 252.4 ms vs 1007.4 ms for WebRTC), cheapest engine cost
  (≈+0.33 % CPU and +0.83 MB RSS per extra tile), no ICE/DTLS, works with the loopback-only posture,
  and the only path measured at 1/4/9 tiles.
- The capability token is sent in an HTTP **header** on the fMP4 request; MSE via `fetch` +
  `SourceBuffer` is what makes header-based auth possible (a `<video src>` cannot attach headers).
  Tokens never appear in a URL/query string, a log, or persisted storage.
- Token check semantics (to be implemented by C10, consumed by C08): the token is verified when a
  media request/session is **established**; an established stream may outlive the token TTL because
  the capability is already bound to one stream/op and dies with the connection. TTL default 60 s,
  hard max 300 s (ADR-0002). This must be confirmed for long-lived fMP4 responses.

### 3.3 Permitted fallback: WebRTC H.264 (video), and the audio path

**One** fallback is permitted; nothing else may silently substitute:

- **Transport**: browser offer with `iceServers: []` → `POST /api/webrtc?src=<stream id>` →
  SDP answer → remote track. Engine C02 evidence shows one loopback host candidate and no
  STUN/TURN/srflx/relay candidates; C03 measured it working in headless Edge and in the real shell.
- **Trigger (bounded, per tile, at most once per open)**: the MSE path fails **after** signalling is
  proven reachable, with a recoverable MSE-class error — `sourceopen` timeout, `addSourceBuffer`
  failure, fMP4 HTTP error other than capability/token rejection, append/quota failure, or no first
  frame within the deadline while the engine reports an active consumer. It must **not** be used:
  as a retry loop; for `CodecUnsupported` (WebRTC cannot decode H.265 in WebView2 either); for
  capability/auth rejection (that is a control-plane bug, fix it); or as a workaround for the 9-up
  decoder cap (both transports decode in the same WebView).
- Fallback is validated at 1-up only (777.2 ms first frame in shell; p50 1007.4 ms headless). WebRTC
  at 4/9 tiles is **unmeasured**; if it triggers at 9-up, the session is classified degraded and the
  event is recorded as evidence, not silently accepted.
- **Audio**: the primary audio path is a WebRTC **audio-only** consumer (PCMA/PCMU; C03 measured
  `audio sendonly`, video `inactive`, decoded energy > 0). It is opened only while the tile is
  unmuted. MSE video + WebRTC audio are two consumers for one logical tile; the double-consumer cost
  and A/V sync are unmeasured (§2.10.11) and C14 must measure them. This is the reason the product
  default stays muted.

### 3.4 Per-codec policy

| Codec / concern | Policy | Release status |
|---|---|---|
| **H.264 video** | MSE primary, WebRTC fallback as in §3.2/§3.3 | measurable target; 1/4/9 grid evidence on synthetic; real streams BLOCKED (C14) |
| **H.265 / HEVC video** | Conditional. Runtime gate: (a) `MediaSource.isTypeSupported('video/mp4; codecs="hvc1…"')` (or `hev1…` per stream), which on Windows requires the OS **Microsoft HEVC Video Extension**; (b) first frame within deadline; (c) measured presentation rate meets the C14 floor. If (a) or (c) fails → explicit `CodecUnsupported { codec: Hevc, reason }` state with user guidance, no retry storm, no silent H.264 transcode. | **not release-claimable**: on this host 8.8 fps / 47.2 % drops; extension presence not guaranteed on corporate/N editions; real H.265 cameras unmeasured |
| **G.711 audio** | WebRTC PCMA/PCMU audio-only consumer, per unmuted tile. No MP4/AAC transcode in the 1.0 path. | works at decoded-sample level; audible output BLOCKED (C14) |
| **AAC audio** | Not exercised from a real stream. If a camera emits AAC, MSE audio is a candidate, but it is **unmeasured** and not frozen by this ADR (open question). | unmeasured |
| **Mute** | Default **muted** for every tile, matching upstream behaviour (`mute=yes` + `aid=no` skipped audio decode). Muted ⇒ no audio consumer, no audio decode. Unmute opens the WebRTC audio consumer; mute closes it. Mute state survives transport fallback, reconnect and layout change. | frozen |
| **Cloud event / doorbell HLS** | **Not decided here.** C03 did not measure HLS; upstream `VID-18` required. Must not be silently dropped; a follow-up decision (likely HLS.js or engine remux) is needed before 1.0. | gap / open question |
| **SD-card playback** | The player consumes the engine-registered `sd_<sid>_<gen>` stream like any live stream; seek = Rust core re-registers at `timestamp` + `speed` (engine `/api/xiaomi/playback`), the tile reopens. Timeline/seek UX over MSE is **unmeasured**. | BLOCKED (C14) |
| **Snapshot** | Rust core fetches engine `/api/frame.jpeg` and writes the file (no libmpv `screenshot-to-file`). | plumbing exists upstream; unmeasured end-to-end |
| **Recording** | Rust core consumes engine `/api/stream.mp4` and writes MP4 (upstream `Go2RTCStreamRecorder` equivalent), no ffmpeg needed for H.264 copy. H.265 recordings are HEVC MP4 with no in-app player guarantee. | unmeasured end-to-end |

No native/mpv backend is used (below). Nothing in this ADR silently removes a feature: every
player-dependent feature is classified as measured, unmeasured-but-implementable, or BLOCKED in
§3.7 and §7.

### 3.5 Native / mpv backend: NOT used — rejected for 1.0

The upstream desktop player is in-process libmpv with `d3d11va/dxva2` (Windows) or `videotoolbox`
(macOS) (`docs/upstream/inventory.md` §5; `mpv_player.py`). This ADR **does not** adopt it, for
concrete, independent reasons:

1. **Licence**: the shipped libmpv is GPL-enabled; shipping it makes the distribution effectively
   GPL and requires full corresponding source + licence texts + source offer
   (`docs/upstream/licensing.md` §4/§6). That is a product-wide obligation, not a player detail.
2. **Size**: 121,789,952 B uncompressed / 47,250,483 B compressed — 3.0× the entire 15 MB installer
   budget even before the app. The ≤15 MB target cannot survive it (§1.2).
3. **Security surface**: libmpv/FFmpeg parses untrusted network media in-process in memory-unsafe C;
   the WebView media stack runs in Chromium's sandboxed GPU/renderer processes. Introducing a native
   decoder/demuxer surface would need its own threat model and hardening budget on top of the engine
   sidecar.
4. **Architecture**: it would recreate the upstream dual-stack problem (a native player for the
   desktop plus a web player for the NAS edition), doubling the player test matrix; upstream itself
   had two independent stacks (`inventory.md` §5).
5. **No evidence it is needed.** C03's single blocking finding was an *integration* origin failure
   with a measured route around it (loopback-served page), not a decode gap for H.264. The only
   decode gap is H.265, where a native backend is one option among several and is not justified by
   evidence that WebView2 cannot do it on target hardware — C14 must produce that evidence first.

The `PlayerBackend` interface stays native-capable by design (ADR-0001: `crates/player`), so a native
backend can be added later as a **separate ADR** with its own licence/size/notarisation budget. The
trigger to reopen is explicit: C14 proves the WebView2 path cannot meet the acceptance matrix on
target hardware **after** the H.265 conditional policy and reconnect/SD experiments have run — not
before.

### 3.6 Grid and layout scope

- **1 / 4 / 9 tiles**: in scope; 9 is the largest evidence-backed size (all nine rendered on the test
  host, with the 11 s startup tail and the 6-decoder cap caveat of §2.4). Release claim for 9-up is
  BLOCKED until C14 (§7).
- **16 tiles**: DESIGN lists it but the upstream app never had it (C01 VID-04) and C03 shows a ~6
  concurrent-decoder cap; 16-up is **deferred, not silently dropped**, and must not be claimed until
  C14 proves 16 concurrent decodes on target hardware (open question to the owner about 1.0 scope).
- **Hero layouts** (hero-lr/hero-tb) are layout arrangements of the same per-tile players; they are
  C07 UI scope and need no player change.
- Fullscreen, aspect fit/fill/stretch, cursor-anchored zoom/pan, and layout persistence are UI/CSS
  and layout-model behaviour (C07) — the WebView player does not need libmpv `video-zoom`/`pan`
  properties. This preserves VID-04/06/07/UI-05/06 without a native backend.

### 3.7 Player-dependent feature coverage (no silent loss)

| Feature (C01 ID) | 1.0 disposition under this ADR | Evidence / owner |
|---|---|---|
| Live H.264 1/4/9 (VID-01/04) | implemented; synthetic measured; real device BLOCKED | §2.3/§2.4; C14 |
| Live H.265 (VID-02) | conditional; explicit unsupported state; release claim BLOCKED | §3.4; C14 |
| Reconnect/backoff (VID-08) | player lifecycle + supervisor; unmeasured on real network | C08/C14 |
| Mute/audio (VID-09) | WebRTC audio-only, mute default; audible output BLOCKED | §2.5; C14 |
| PTZ / joystick (VID-11/12) | unchanged control plane; no player dependency; C14 real-device check | C06/C08/C14 |
| Dual-lens switch (VID-13) | close/open tile player on the second stream; unmeasured | C08/C14 |
| Snapshot (VID-14) | engine `/api/frame.jpeg` via Rust core; no libmpv screenshot | C08/C14 |
| Recording (VID-15) | engine `/api/stream.mp4` copy via Rust core | C08/C14 |
| SD timeline/seek/speeds (VID-16/17) | engine-driven re-registration; player consumes stream; unmeasured | C08/C14 |
| Cloud events / doorbell (VID-18) | **not decided by this ADR**; HLS path absent from PoC | open question; new decision |
| Grid 16 (DESIGN, not upstream) | deferred | owner question; C14 |
| Fullscreen/aspect/zoom (UI-05/06) | UI/CSS; no native video transforms | C07 |

### 3.8 Integration topology (blocking finding resolved into a design)

The measured constraint (§2.6) forces this shape:

1. **The desktop app serves its web UI from a loopback HTTP origin**, e.g.
   `http://127.0.0.1:<app_port>/`, instead of `tauri://localhost` / `http://tauri.localhost`.
   Tauri still bundles the assets and manages the window; the renderer URL is the loopback origin.
   The local server binds loopback only, validates `Host` (no DNS rebinding), uses a random port, and
   serves only the app's own assets.
2. **The renderer talks to the engine's own loopback origin** for media/signalling
   (`http://127.0.0.1:<engine_port>`), with a per-stream capability token in a header. Cross-origin is
   same-site for the browser (loopback IP, different port) and the engine accepts loopback origins;
   the engine's CORS origin is pinned to the app origin at supervisor start (the test-only
   `api.origin: "*"` is not a shipping posture), and no request from a non-loopback origin or a
   cross-site fetch is accepted.
3. **The renderer never calls the control API.** Control (stream registration, SD play/stop, PTZ,
   snapshot capture, recording, token minting) belongs to the Rust core over the signed control API
   from ADR-0002; the renderer receives only a one-stream capability token for playback and audio.
4. **The engine's `Host` / `Origin` / `Sec-Fetch-Site` middleware stays enabled.** No allowlisting of
   `tauri.localhost`, no disabling of the cross-site check. If an endpoint cannot be served under
   this rule, it goes through the Rust core, not around the middleware.
5. **Implementation latitude (not a second player path)**: C08 may terminate a media request at a
   same-app loopback reverse proxy instead of the engine directly, provided the renderer contract is
   unchanged (capability header, same-origin/no-CORS, token verified) and the middleware is not
   weakened. The measured evidence covers the direct-engine variant (loopback page → engine
   cross-port, all five tests PASS with the test-only CORS setting); the production variant
   (exact-origin CORS + capability tokens) is C08's first integration test and is **unmeasured**
   today.

Tauri/CSP consequences: `connect-src`/`media-src` allow only `'self'`, `blob:` and the engine's
loopback origin (or `'self'` only if the proxy variant is used); no CDN/remote web content; Tauri
capabilities stay minimal (no fs/shell/http/process); navigation is locked to the app origin. The
existing PoC's `tauri.conf.json`/CSP is a starting point, not the shipping config.

### 3.9 macOS assumption (BLOCKED, not claimed)

- The same `PlayerBackend` contract and the same TS renderer modules are the macOS plan; Tauri 2 uses
  **WKWebView/WebKit**, not WebView2, so the codec matrix, MSE availability, H.265 behaviour and
  WebRTC codec support must be re-probed on real Apple Silicon hardware. C03's numbers do not
  transfer.
- The engine darwin/arm64 binary exists only as a **cross-compiled** artifact (20,027,794 B,
  `b99f3dfc…`); it has never run on macOS.
- No native/mpv/AVPlayer fallback is approved for macOS. If WebKit fails the matrix, that is a new
  decision with real evidence, not an assumption carried from this ADR.
- The macOS DMG ≤ 20 MB target is **unmeasured** and tight: the raw arm64 engine alone is 20.0 MB
  before app code and compression.

---

## 4. Rejected alternatives

| # | Alternative | Concrete reason for rejection |
|---|---|---|
| 1 | **Bundle a GPL-enabled libmpv** (upstream's player) and keep the Qt-era native path | GPL contamination + source-offer obligation; 121.8 MB uncompressed / 47.25 MB compressed = 3.0× the 15 MB budget; new memory-unsafe parsing surface; recreates the dual player stack; no evidence WebView2 cannot do H.264. Retained as a future separate-ADR option only (§3.5). |
| 2 | **MSE-only player** (no fallback) | No recoverable path for MSE-class failures; H.265 MSE is conditional; G.711 audio is impossible in MSE without an AAC transcode. A single transport is also unproven for real network glitches. |
| 3 | **WebRTC-only player** (video + audio) | Measured slower first frame (p50 1007.4 ms vs 252.4 ms MSE), ICE/DTLS per tile, H.265 not available in WebView2, and 1/4/9-up WebRTC was never measured (only 1-up). |
| 4 | **Add an external STUN/TURN server** (or enable it "just in case") | Violates SECURITY ("禁止默认公网 STUN"); no business need on loopback; C02/C03 prove loopback host candidates suffice (0 non-loopback endpoints). |
| 5 | **Serve G.711 audio in MSE via engine ffmpeg → AAC transcode** as the normal audio path | Works in the PoC but costs an ffmpeg child process per consumer per stream, extra CPU, a build/runtime dependency C10 is trying to remove, and SBOM/licence work. Kept only as a PoC data point; not the 1.0 path. |
| 6 | **Ship the bundled `tauri://localhost` origin and relax the engine's origin / `Sec-Fetch-Site` middleware** | Two independent checks reject it (§2.6); weakening them would break the SECURITY contract. The measured fix is loopback-origin serving, not middleware relaxation. |
| 7 | **HLS (`/api/stream.m3u8`) as the fallback** | Not measured by C03; extra code path and player implementation; H.265/H.264 MSE already covered; only one fallback is permitted and WebRTC H.264 is the evidence-backed one. |
| 8 | **Play through `<video src=...>` directly** | Cannot attach a capability-token header, and the engine's MSE endpoint is a continuous fMP4 stream; MSE via `fetch` + `SourceBuffer` is the measured path. |
| 9 | **Engine-side H.265 → H.264 transcode for 1.0** | Untested at 1/4/9; adds ffmpeg to the product path; contradicts C10 minimisation; licence/SBOM cost. If C14 proves HEVC unusable on target hardware, a transcode decision must come back as a new ADR with measurements. |
| 10 | **Bundle a separate Chromium/WebView2 fixed-version runtime** | `webviewInstallMode: skip` is the size/system-runtime policy (DESIGN: system WebView2 not counted); a bundled runtime adds ~hundreds of MB and a patching obligation. |
| 11 | **Adopt AVPlayer/native backend pre-emptively for macOS** | No macOS hardware, no WebKit evidence; DESIGN requires native only when real evidence proves the need. That evidence does not exist. |
| 12 | **Keep upstream's two player stacks (native desktop + browser)** | Doubles the test matrix and defeats the single `PlayerBackend` abstraction; the fork has no reason to keep both. |

---

## 5. Interface consequences for C08 (and prerequisites for C10)

### 5.1 `camdeck-player` — `PlayerBackend` contract

`crates/player` currently is a documented stub. C08 replaces it with a thin, testable façade over the
renderer. Because decoding happens in the WebView, the default implementation is a
`WebViewRendererBackend` that sends typed commands/events over Tauri IPC; a future native backend
would implement the same trait in Rust. Public items must be documented (`#![deny(missing_docs)]`).
The crate will need dependencies on `camdeck-core` (ids/layout) and `camdeck-security`
(`CapabilityToken`); ADR-0001 already assigns `PlayerBackend` ownership to `crates/player`, so this is
an internal crate dependency, not a new shared file.

Minimum surface (names are C08's choice; semantics are frozen):

- `open(session: MediaSession) -> Result<SessionHandle, PlayerError>`
  - `MediaSession { stream_id, codec_hint, capability: CapabilityToken, muted: bool, tile: TileIndex,
    transport_policy: TransportPolicy, deadline }`.
  - `TransportPolicy::MsePrimary` (normal) or `WebRtc` (only the fallback decision of §3.3, never
    user-selectable).
  - Capability is passed as the already-minted `camdeck_security::token::CapabilityToken`; the
    renderer must call `expose_token()` only when writing the request header; the token must not be
    logged, stored, put in a URL or included in error strings.
- `close(handle)` — idempotent; stops the fMP4 reader/`MediaSource` or the peer connection, closes the
  audio consumer, releases decoder buffers; a closed tile must not keep an engine consumer alive.
- `stats(handle) -> PlaybackStats` — at least: `transport` (`Mse`/`WebRtc`), `first_frame_ms`,
  `presented_frames`, `decoded_frames`, `dropped_frames`, `width`, `height`, `audio_state`
  (`Muted`/`Playing`/`Unavailable`), `audio_energy`, `last_error`, `capability_expires_at`,
  `fallback_count`. Source: `requestVideoFrameCallback`, `getVideoPlaybackQuality`,
  `RTCPeerConnection.getStats` (same primitives as C03's harness).
- `set_muted(handle, bool)` — opens/closes the WebRTC audio consumer; default muted at app start and
  per tile.
- `refresh_capability(handle, token)` — before TTL expiry, minted by the Rust core; a tile that
  cannot refresh must surface `CapabilityExpired`, not silently continue.
- `probe() -> RenderCapabilities` — runtime codec probe (`MediaSource.isTypeSupported` for H.264
  baseline/high and H.265 hvc1/hev1, `RTCRtpReceiver.getCapabilities` for audio), HEVC OS-extension
  presence where detectable, and the resulting policy decision used for UI labelling.
- `set_tile_slot(handle, slot)` / `resize` — viewport changes must not recreate the decoder.
- Event stream to the Rust core: `Opened`, `FirstFrame`, `Stalled`, `FellBack { from, to, reason }`,
  `CodecUnsupported { codec, reason }`, `CapabilityRejected/Expired`, `EngineRestarted`, `Closed`,
  `Error(PlayerError)`.

`PlayerError` classes (stable for C07 UI + C14 evidence; no secrets in `Display`/`Debug`):
`EngineUnreachable`, `SignallingRejected { status }`, `MseRejected { status }`,
`CodecUnsupported { codec, reason: OsDecoderMissing | ProbeRejected }`, `DecodeStalled`,
`MediaSourceFailed { stage }`, `CapabilityRejected`, `CapabilityExpired`, `TransportFallback`,
`AudioUnavailable`, `Timeout`, `ClosedByUser`, `Internal`.

Per-tile lifecycle rules: open on tile mount/stream start; close on unmount/layout change/stop;
**maximum 9 concurrent video consumers** (16 not approved); one fallback attempt per open; reconnect
uses bounded backoff and a supervisor signal, never a hot loop; tile teardown must be idempotent and
must be proven not to leave engine consumers or WebRTC peers behind (C08 acceptance tests).

### 5.2 Renderer (TypeScript) contract

- Two modules only for playback: MSE (default) and WebRTC (fallback + audio). No HLS module until a
  separate decision.
- MSE: `fetch` with the capability header, `MediaSource` + `SourceBuffer`, explicit `isTypeSupported`
  gate before requesting media; report every stage failure with its stage name; append errors are
  recoverable-fallback class; `CodecUnsupported` is terminal for that tile.
- WebRTC: `iceServers: []` always (no STUN/TURN); apply only the answer's track; attach `getStats()`
  for audio energy; close the peer connection on mute-off/tile-close.
- No token in URLs, no token in `postMessage` payloads beyond the typed IPC call, no token in
  `console.log`/error text; CSP-compatible (no eval/inline remote); no third-party player library is
  added without a new decision (HLS.js would be a new dependency, see open questions).

### 5.3 Engine supervisor guarantees (C05/C08)

- Engine started only after Job-Object containment (ADR-0002); loopback listeners only; no STUN/TURN;
  ICE mDNS wildcard sockets closed or explicitly accepted (C02 finding, C10 fix).
- Supervisor renders the engine config in memory (ADR-0002 pipe handshake) with: API listen on
  `127.0.0.1:<chosen port>`, `api.origin` = exact app loopback origin (**not** `*`), WebRTC listen
  loopback, `ice_servers: []`, RTSP listener disabled unless a feature needs it, stream sources
  constructed by the Rust core only (never accepted from the renderer).
- Engine readiness is proven via the signed health check before any `PlayerBackend::open`; an engine
  restart invalidates capabilities/streams and the supervisor tells C08 to reopen affected tiles
  (`EngineRestarted`), with bounded restart policy.
- Shutdown/stop terminates the job and leaves no engine/ffmpeg child and no listening socket
  (C02 measurable precedent: `no_orphans=true`, exit 0 for graceful and signal paths).
- Media/session registration for SD playback, dual-lens and per-tile streams goes through the Rust
  core's control client (signed requests), not through the WebView.

### 5.4 C10 prerequisites introduced by this ADR

1. Per-stream capability-token verification on the media/signalling endpoints the renderer uses
   (fMP4 `/api/stream.mp4`, WebRTC signalling `/api/webrtc`), with the TTL/scope semantics of
   ADR-0002 and a stable header name (C10 ↔ C08 contract), plus rejection without leaking details.
2. Exact-origin CORS support (`api.origin` = the app's loopback origin; no wildcard in production).
3. ICE mDNS wildcard sockets disabled (or explicitly accepted) so loopback-only remains true.
4. Keep the ffmpeg module **out** of the 1.0 media path (no G.711→AAC, no H.265→H.264) unless a new
   ADR re-introduces it with measurements.
5. Stream ids opaque, engine-side validation of registered stream ids only (no renderer-supplied
   URLs/sources), per C01 D2/D3.

### 5.5 Logging / telemetry constraints

- Player errors and stats may be logged locally, redacted: stream ids are app-internal; tokens, URLs
  with credentials, camera DIDs/UIDs and real media must not appear. C14 evidence is de-identified.
- No telemetry/analytics; stats are local (and later, a C14 dev-only export). C08 must provide a
  dev-only way (e.g. a local command that dumps `PlaybackStats` JSON to a chosen file) so C14 can
  collect metrics without reading internal WebView memory.

---

## 6. Device test requirements (input for C14)

C04 cannot approve a release because none of the following exists in this environment. The runnable
procedure, commands, raw-metric format and per-item evidence template are in
`docs/decisions/player-device-test-plan.md`; this section freezes *what must be measured and accepted*.
Thresholds are C04 proposals for the owner/C14 to confirm; a failed threshold blocks the release
claim, not this architecture.

Reference target (to be confirmed): Windows 11 x64 (plus Windows 10 22H2 for WebView2 support),
8-core/16-thread or 4-core/8-thread CPU, 16 GB RAM, GPU with H.264 hardware decode, wired 1 Gbps LAN;
cameras: at least one H.264 model and one H.265 model (ideally 2.5K/4MP with main + substream).

| # | Required evidence | Metric | Proposed acceptance | Blocks | Procedure |
|---|---|---|---|---|---|
| T1 | Cold start to interactive window | wall ms, 5 runs | p50 ≤ 3 s, p95 ≤ 5 s | 1.0 | plan D1 |
| T2 | 1-up H.264 MSE first frame (fMP4 fetch start → first presented frame) | p50/p95, ≥ 20 runs | p50 ≤ 750 ms, p95 ≤ 1500 ms | 1.0 | plan D2 |
| T3 | 1-up open-to-first-frame incl. engine/session/keyframe | p50/p95, ≥ 20 runs | p50 ≤ 2500 ms, p95 ≤ 5000 ms | 1.0 | plan D2 |
| T4 | 1-up steady state (1080p) | presented fps, drops, stalls over 60 s | ≥ 0.9× source fps, drops ≤ 5 % after 10 s warm-up, no stall > 2 s | 1.0 | plan D2 |
| T5 | 4-up and 9-up | per-tile fps, first frame, drops; all tiles first frame ≤ 8 s | each tile ≥ 20 fps (1080p), drops ≤ 5 %; 9-up start ≤ 8 s | 9-up claim | plan D3 |
| T6 | Resource use 1/4/9-up | app process-tree + engine CPU mean/peak, RSS, GPU decode util, hw-vs-sw decode attribution | 1-up CPU ≤ 25 % of one core, 9-up ≤ 80 %; 9-up RSS ≤ 1.5 GB; engine ≤ 10 % / ≤ 250 MB; hardware decode proven for 9-up | 1.0 | plan D2/D3 |
| T7 | Reconnect / resilience | 10 s network drop, camera reboot, engine restart; recovery first frame | ≤ 10 s p50, ≤ 30 s p95, 5/5 trials, no orphan, no crash | 1.0 | plan D5 |
| T8 | Audio / mute | default muted (no audio consumer), unmute latency, energy, A/V drift | mute default true; audible within 1 s; drift ≤ 500 ms at 1-up; mute survives switch | 1.0 | plan D6 |
| T9 | H.265 / HEVC | OS extension presence, `isTypeSupported`, first frame, fps, drops | if supported: ≥ 25 fps, drops ≤ 5 %; if absent: explicit unsupported UI, no black tile/crash | H.265 claim | plan D7 |
| T10 | PTZ / dual-lens | command ack, visible motion, lens switch to first frame | ≤ 1 s ack, ≤ 2 s motion, lens switch ≤ 2 s | 1.0 | plan D8/D9 |
| T11 | Snapshot | file latency, resolution, validity | ≤ 1 s, native resolution, valid JPEG; 1-up and 9-up | 1.0 | plan D10 |
| T12 | Recording | 10 min MP4 validity, playback, duration | ffprobe-valid, duration ±1 s, playable, non-zero; H.265 recording explicitly documented | 1.0 | plan D11 |
| T13 | SD timeline / seek / speeds | timeline load, seek→frame, 1x/4x/16x, position drift | timeline ≤ 2 s; seek ≤ 3 s p95; speeds work; drift ≤ 2 s/60 s at 1x | 1.0 | plan D12 |
| T14 | 24 h soak | RSS/CPU trend, crashes, orphans, fd/handle trend | RSS24h ≤ 1.25× RSS1h; no sustained > 5 MB/h growth; 0 crashes, 0 orphans | 1.0 | plan D14 |
| T15 | macOS arm64 runtime | WKWebView codec probe, 1/4/9 H.264, audio, engine run, DMG size | full matrix recorded; no claim until H.264 live passes same T2–T5 on macOS; DMG ≤ 20 MB | macOS claim | plan D15 |
| T16 | Security-relevant egress during playback | external endpoints during a 30 min session (IPv4+IPv6), STUN/TURN absence, no telemetry | only required Xiaomi endpoints + loopback; no external STUN/TURN; no analytics | 1.0 | plan D16 |
| T17 | Bundled installer size | full installer (app + engine), DMG | Windows ≤ 15 MB, macOS ≤ 20 MB (system WebView/WebKit excluded) | size claim | plan D17 |

Additional mandatory recording (not a threshold): HEVC extension presence/version per machine;
codec profile/level actually emitted by each camera model; audio codec/sample rate per model;
window/session/OS build; GPU model and driver; WebView2 runtime version.

---

## 7. Gate outcome

### 7.1 Status

**PROVISIONAL — architecture approved for implementation, release NOT approved.**

This ADR freezes the player path so C07/C08 can build against it and C10 has a target contract. It
does **not** approve a release, does not claim feature parity, and does not claim any real-device or
macOS capability. The evidence gap is environmental (no camera, no account, no macOS hardware, no
24 h run), not a reason to stall implementation; it is a reason to keep every claim conditional.

### 7.2 BLOCKED evidence items and why

| # | Blocked item | Why it is blocked here | Smallest experiment that would produce it |
|---|---|---|---|
| B1 | Real-device H.264 (1/4/9, profiles, reconnect) | no camera/account, synthetic 640x360 only | C14 D2/D3/D5 on one H.264 camera (1-up first, then 4/9) |
| B2 | H.265 real-device + HEVC-extension presence/perf | conditional OS decoder; 8.8 fps on test host | C14 D7: codec probe + 1-up H.265 on target hardware, record extension presence |
| B3 | Audible audio output / A/V sync (dual transport) | headless/RDP WebAudio tap silent; no speaker test | C14 D6: normal desktop session, speakers, unmute one tile, record energy + drift |
| B4 | 9-up decoder cap root cause | observed 6-then-3 start, not root-caused | C14 D3: 9-up on target hardware, log per-tile first frames, repeat 3×; if cap persists, WebView2 investigation |
| B5 | 24 h stability / memory trend | no soak run | C14 D14: 24 h 4-up/9-up session with 5 s RSS/CPU samples |
| B6 | macOS runtime (WKWebView matrix, engine run, Keychain, DMG size) | no macOS hardware; engine cross-compiled only | C14 D15 on Apple Silicon: build, run probe page, 1/4/9, DMG size |
| B7 | SD timeline/seek/speeds through MSE | never exercised in C03 | C14 D12 on a real SD-card camera: timeline + seek + 1x/4x/16x |
| B8 | Snapshot/recording through the new pipeline | not exercised in C03 | C14 D10/D11: one snapshot + 10 min recording, validate files |
| B9 | Product integration route (loopback UI + exact-origin CORS + capability tokens) | C03 used test-only `api.origin: "*"`; no token layer yet | C08 integration test with synthetic media, production config; then C14 confirm on device |
| B10 | Fully bundled installer/DMG size vs targets | app-only MSI measured; engine sidecar excluded | C10/C11: bundle app + engine, measure Windows MSI/NSIS and macOS DMG, compare to 15/20 MB |
| B11 | Cloud event / doorbell HLS playback (VID-18) | not part of C03; no decision yet | follow-up decision + synthetic HLS fixture; then C14 real doorbell event |
| B12 | 16-up grid feasibility (DESIGN) | not upstream, not measured; 6-decoder cap suggests risk | C14 exploratory 16-tile run; owner decides scope |

### 7.3 Non-claims

- No "verified"/"release-ready"/"parity" statement for any player feature on real hardware.
- The MSI size target is **not** declared met for the full product (§1.2).
- H.265 is **not** claimed supported; it is conditional and currently fails the real-time floor on the
  only host measured.
- macOS is **not** claimed supported in any form.
- The C03 numbers describe one Windows host with synthetic 640x360 media in an active RDP session;
  they are not a product performance guarantee.

---

## 8. Consequences and review triggers

- C07 builds UI against the frozen transport/per-codec policy: per-tile mute default, explicit
  unsupported/degraded states (no infinite spinner), 1/4/9 layouts, no 16-up claim.
- C08 implements `PlayerBackend` (§5.1), the renderer modules (§5.2), the loopback UI origin and the
  capability-token hand-off; its first acceptance test is the production integration route (B9).
- C10 implements token verification + exact-origin CORS + mDNS fix; keeps ffmpeg out of the media
  path; engine trimming must not remove the fMP4 consumer or the WebRTC signalling endpoint used here.
- C11 measures the fully bundled installer and reproduces the NSIS build; adds Tauri/Vue licences to
  `THIRD_PARTY_NOTICES.txt`; no GPL binary in the product.
- C14 executes `docs/decisions/player-device-test-plan.md`; its report is the input to C15/1.0.
- Reopen this ADR (new decision, not silent drift) if any of these occur: C14 shows H.265 unusable on
  target hardware; SD seek/cloud-event playback cannot be delivered over MSE/WebRTC; the 9-up cap
  persists on target hardware; the fully bundled installer cannot meet the size target **without**
  cutting required functionality; macOS WebKit fails the codec matrix; or a real-device security
  review requires a native decoder for a security reason.

---

## Appendix A — Evidence index used by this ADR

| Claim group | Evidence |
|---|---|
| C03 playback/reps/origin/HEVC/audio/grid | `<EVID>/C03/headless/{summary.json,10_headless_probe.json,11_headless_probe_sink.json,20/21/22_headless_grid_*.json,06_audio_volumedetect.*,07_origin_probe.*,00_environment.json}` |
| C03 real-shell numbers | `<EVID>/C03/tauri-shell/{summary.json,70_tauri_shell.json,71_tauri_shell_bundled.json,71_tauri_shell_loopback.json,72_*.png,99_cleanup.json}` |
| C03 installer | `<EVID>/C03/installer_verification.txt` |
| C03 review | `<EVID>/C03-review/review-verdict.json` (+ `review-verdict-r1/r2/r3`, `engine_origin_probe.json`) |
| C02 engine build/size/loopback/findings | `<EVID>/C02/{06_build_matrix.json,05_provenance_*.json,40_network_sockets.json,60_metrics.json,21_webrtc_*_answer.sdp,summary.json}`; `docs/engine/poc-report.md` |
| C02 review | `<EVID>/C02-review/review-verdict.json` |
| Upstream size/licence/feature facts | `docs/upstream/{inventory.md,licensing.md,feature-matrix.tsv,protocol-endpoints.md,release-artifacts.md,unconfirmed.md}` |
| Security contract | `docs/security/credentials.md`, `docs/adr/0002-secret-store-and-sidecar-ipc.md` |
| C03 report (in repo) | `docs/poc/tauri-player-report.md` |

## Appendix B — Reuse/reproduction note

The C03 harness (`scripts/poc/c03_measure.mjs`, `poc/tauri-player/`) is the reference for a C14
real-device runner: reuse its in-page measurement primitives (`requestVideoFrameCallback` frame
counter, `getVideoPlaybackQuality`, `RTCPeerConnection.getStats` audio energy), its process-tree
sampler and its sink/JSON schema. Do **not** reuse its synthetic RTSP camera fixtures for the
real-device run; C14 must drive the production engine config with a real camera/account. The PoC app
under `poc/` is not the product app and must not be shipped (ADR-0001 §7).
