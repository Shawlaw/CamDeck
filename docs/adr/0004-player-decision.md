# ADR-0004 — Player architecture: MSE H.264 primary, WebRTC H.264 fallback, no native/mpv backend

- Status: **PROVISIONAL — architecture approved for implementation, release NOT approved**
- Date: 2026-12-07
- Task: C04 (high gate; consumed by C07, C08, C10, C11, C14)
- Branch: `task/c04-player-decision`; base `31506bd2d7aa45cb7a58b087204e6bf95f1a944d` (the C04
  branch base; `main` has since advanced through docs-hygiene commits with no C04 code impact)
- Related: ADR-0001 (workspace layout; `PlayerBackend` belongs to `crates/player`), ADR-0002
  (secret store + sidecar IPC; session key, signed control API, per-stream capability tokens)
- Review history: high-tier review r1 (`c04-high-review-r1`, head `a678e712…`) returned **FAIL**
  with findings C04-R01…R10; repair round 1 addressed all ten. Review r2 (`c04-high-review-r2`, head
  `fc758bb…`) returned **FAIL** with four new findings C04-R2-01…R2-04 introduced by the R01
  buildability fix; repair round 2 addressed them and the C07 16-up alignment note. Between rounds 2
  and 3 the C07 implementation landed (`task/c07-ui`, head `d80d3c5`) and chose the same-origin
  loopback control API variant (C04-R01 option b), with an empty Tauri capability set. Review r3
  (`c04-high-review-r3`) returned **PASS** at head `80d7e3d…`; repair round 3 then aligned the ADR
  with the implemented channel at `9cc6ac9…`. Review r4 (`c04-high-review-r4-final`, head `9cc6ac9…`)
  returned **FAIL** with four findings: C04-R4-01 (CSP deviations/B9 assertion), C04-R4-02
  (payload/fixture parity) and C04-R4-04 (`events_poll` overflow semantics) here, plus C04-R4-03
  against the C08 brief (fixed by the lead outside this ADR). **Lead-approved repair round 4 (this
  revision)** applies exactly those three ADR edits; the transport decision, all measurement numbers
  and the PROVISIONAL outcome are unchanged. The finding-to-fix/alignment maps are in Appendix C. A
  new independent review is required for the repaired head; a review PASS covers that commit only and
  does not authorize a merge, a release or a parity claim.
- Inputs: `docs/upstream/{inventory,licensing,feature-matrix,protocol-endpoints,release-artifacts}.md`,
  `docs/engine/poc-report.md` (C02), `docs/poc/tauri-player-report.md` (C03), task-pack
  `DESIGN.md` / `SECURITY.md`, and the raw evidence packs.
- Evidence roots (gitignored, outside this worktree; `<repo>` = the main repository checkout):
  - C02: `<repo>/.agent-local/evidence/C02/` — reviewed PASS
    (`C02-review/review-verdict.json`, head `09e9da8e10ea542ab2593072b58f86a7df2f6e2a`)
  - C03: `<repo>/.agent-local/evidence/C03/` — reviewed PASS
    (`C03-review/review-verdict.json`, head `45578e17664e8cd9633acbc79c14e99c48662e2f`)
  - C01: `<repo>/.agent-local/evidence/C01/` — reviewed PASS (`c01-review-r3`)
  - C04: `<repo>/.agent-local/evidence/C04-review/` — `review-verdict.json` (r1 FAIL),
    `review-verdict-r2.json` (r2 FAIL), `review-verdict-r3.json` (r3 PASS at `80d7e3d…`),
    `review-verdict-r4.json` (r4 final FAIL at `9cc6ac9…`)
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
| VID-18 | Cloud event / doorbell HLS clips | libmpv + cloud HLS proxy | **not decided here** — gap, see §3.4/§3.7 and Q7 |
| VID-19 | Cloud HLS proxy for libmpv (`desktop_app.py:4714`) | rewrites Xiaomi HLS into `key.key` + `seg_N.mp4` for libmpv | **not carried over**; part of the VID-18/Q7 follow-up decision (§3.7) |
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

### 1.6 Gate structure and C03 provenance

C02 and C03 are separate reviewed evidence packs: C02 review PASS `c02-review-r3` (head `09e9da8…`,
base `9d73ac0`), C03 review PASS `c03-review-r3` (head `45578e1…`, base `48d101a`). C01 is reviewed
PASS (`c01-review-r3`). This ADR relies on the reviewed packs; it does not re-run the PoC.

C03 provenance, stated precisely because the ADR depends on it:

- The measured C03 runs were made from a **working tree based on `0df1808`**, and the repair that
  produced the final numbers was **uncommitted at run time**; it became commit `25100ef`.
  `git diff --stat 0df1808..25100ef` = 4 files, +710/−213:
  `docs/poc/tauri-player-report.md`, `poc/tauri-player/README.md` (+1),
  `scripts/poc/c03_measure.mjs` (+284) and the new evidence-index script (+151). The measured harness
  is therefore the **repaired harness**, not the pre-repair one; the evidence records
  `repo.head=0df1808` only because the repair diff was uncommitted at that moment
  (`docs/poc/tauri-player-report.md` §13, `<EVID>/C03/headless/00_environment.json` → `repo.head`).
- The review-verified **docs-only** diff is `25100ef..45578e1` (1 file, 2 lines). The round-3 review
  re-ran the committed evidence-index script at that head against the final pack (exit 0, 56 files/2
  run summaries), recomputed all 56 evidence hashes (0 mismatches) and confirmed that this range
  changed only `docs/poc/tauri-player-report.md` (`<EVID>/C03-review/review-verdict.json`, evidence
  strings 1–4).
- Consequence: the measured pack was produced by the repaired harness, whose committed content is
  commit `25100ef` (and unchanged by the docs-only `45578e1`). The C03 review independently verified
  that the on-disk evidence matches its manifest, that the committed index script reproduces the
  manifest, and that `25100ef..45578e1` changed only two report lines; it did **not** re-execute the
  measurement harness (re-running the PoC is outside the C04/review scope here). No number in this
  ADR relies on pre-repair harness code.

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

**Resolved by measurement (C08b) and approved by the owner — see Amendment 1.** The cap is the
**WebView2 per-origin connection limit**: 12 concurrent `GET /api/stream.mp4` requests from the real
page against the real engine produced exactly 6 answered and 6 queued indefinitely. Six long-lived MSE
readers therefore also starve WebRTC signalling, which is why an all-MSE 9-up grid is not reachable in
WebView2 under the frozen unbounded-GET stream contract (no WebSocket MSE in the minimal engine; a
media proxy is rejected by §4 #13/#14). The renderer therefore reserves at most 5 MSE sessions per
engine origin and opens the overflow on the permitted WebRTC transport.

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
(`C03_PAGE_URL`) and not the shipping posture. The loopback attempt proved the **decode path** and
loopback-origin acceptance, **not** the production auth/CORS path: it used the test-only
`api.origin: "*"`, sent no capability header (therefore no CORS preflight), and did not run under the
production asset-server CSP. Those are C08/C10 acceptance items (§3.8, B9).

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
and the same 9-process tree. Screenshots were captured via CDP from inside the shell.

The shell-run exe and the MSI-installed exe are the **same size (3,794,432 B) but not the same
bytes**: the shell run used the build-tree `target/release/camdeck-poc-player.exe`, SHA-256
`1e0621718a0098d2618368ef92c0b82d53c5173d2cb94bec0c80a373b4f828fa` (recorded as `exe.sha256` in both
`tauri-shell/71_*` files), while the **distributed** MSI installs a repacked exe with SHA-256
`505027A11807ACE633052F1970D39384F59C51E912EFA3D98B0B3B3BBB8C01C2`
(`<EVID>/C03/installer_verification.txt`; re-hashed by C04). The bundler patches the build-tree exe
when producing the bundle (C03 report §8), so the installed hash is the artifact to cite for
distribution and the build-tree hash is the one the shell actually ran.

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
12. The **fallback trigger, error classification, one-fallback bound and the MSE→WebRTC switch
    itself**. Only the WebRTC transport was measured, independently; the C03 pack contains no
    fallback event and no fault-injection run (§3.3; C08 T18 / C14 D2b).
13. **Multi-unmute** (more than one unmuted tile) consumer count, CPU cost and per-tile A/V sync —
    D6 currently unmutes one tile only (§3.3; T19).
14. **Capability-token expiry across reconnect**: no test covers a new request after TTL expiry, the
    one-refresh rule, or the engine's rejection status for an expired token (§3.2/§5.4; T20).
15. The **production integration/auth path**: loopback UI + same-origin control API (`POST /api/ipc`,
    empty Tauri capability set) + C08's supervisor/player inventory extension + polled directive
    channel + programmatic window creation order + exact-origin engine CORS + `OPTIONS` preflight
    carrying the capability header + establish-only token checks. C03 used the test-only wildcard
    CORS and no capability header; C07 proved the C07 control-API shell only (§2.6, §3.8; B9, C08).
16. The **production CSP and navigation pinning**: the asset-server-owned CSP for the served UI with
    the exact final source list of §3.8.1 (exact runtime app+engine origins; `blob:` limited to media;
    **no `http://127.0.0.1:*` wildcard and no Tauri IPC origin**) and the runtime-port-pinned
    navigation lock; the C07 shell still carries the interim wildcard + `ipc.localhost` CSP, so C08's
    narrowing, the cross-port fetch CSP-block assertion, and the denial of
    `__TAURI_INTERNALS__.invoke` are all unproven (§3.8; B9, C08).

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

No PoC was re-run, no code or evidence file was modified by C04. Repairs did not add or change any
measurement. Repair round 2's buildability facts were read from the installed Tauri 2.13.0 /
tauri-utils 2.11.0 crate sources; repair round 3 aligned the record with the implemented C07 shell
(`task/c07-ui` head `d80d3c5`: `apps/desktop/src-tauri/src/server/mod.rs`, `src/ipc/mod.rs`,
`src/ipc/types.rs`, `apps/web/src/ipc/{types,validate}.ts`, `tauri.conf.json`, `docs/ui/design.md`)
and its real-shell check evidence (`.agent-local/evidence/C07/shell/shell-check.json`, 22/22);
repair round 4 re-read those C07 contract files plus `.agent-local/evidence/C07/verification.md` to
correct the CSP-deviation record, wire-field casing and `events_poll` schema — again without re-running
the PoC or changing a measurement.

---

## 3. Decision

### 3.1 One-paragraph decision

**The Windows x64 desktop player is a WebView2 media renderer built on MSE (fMP4 over HTTP fetch +
`MediaSource`/`SourceBuffer`) for H.264 video, with one permitted fallback transport — WebRTC H.264 —
and WebRTC PCMA/PCMU audio-only consumers for unmuted tiles, muted by default. No native/mpv/AVPlayer
backend is used in 1.0. The WebView UI is served from a loopback HTTP origin (not the bundled
`tauri://` origin), and that same origin serves the typed control API the renderer uses to reach the
Rust core (`POST /api/ipc`, JSON envelope, no Tauri IPC and an empty Tauri capability set) — never the
engine's management API. The renderer reaches the engine's loopback media endpoints with a short-lived
per-stream capability token in the `X-CamDeck-Capability` header over an **exact-origin CORS +
`OPTIONS` preflight** contract. The engine's loopback/origin/`Sec-Fetch-Site` middleware is never
weakened; tokens are verified at request/session establishment only, and a new request after TTL
expiry needs a freshly minted token. H.265 is conditionally supported only when the OS provides an
HEVC decoder **and** first frame **and** presentation rate meet the C14 floor; if any of those gates
fails it is an explicit, user-visible unsupported/degraded state, not a silent fallback and not a
retry storm. An engine-side AAC transcode is not part of the 1.0 audio path. This architecture is
approved for implementation; it is NOT a release approval (see §7).**

### 3.2 Primary path: MSE H.264 (video)

Frozen primary for every H.264 stream and for any camera that offers an H.264 substream:

- Transport: `GET /api/stream.mp4?src=<engine stream id>` (go2rtc fMP4 consumer), read with `fetch`
  and streamed into `MediaSource` (`addSourceBuffer`), codec string derived from a runtime
  `MediaSource.isTypeSupported` probe; baseline `avc1.42E01E` is proven, high `avc1.64001F` is
  probe-supported but **not yet played** (C08/C14 must test).
- Why: fastest measured first frame (p50 252.4 ms vs 1007.4 ms for WebRTC), cheapest engine cost
  (≈+0.33 % CPU and +0.83 MB RSS per extra tile), no ICE/DTLS, works with the loopback-only posture,
  and the only path measured at 1/4/9 tiles.
- The capability token is sent in the HTTP header **`X-CamDeck-Capability`** on the fMP4 request and
  the WebRTC signalling `POST`. MSE via `fetch` + `SourceBuffer` is what makes header-based auth
  possible (a `<video src>` cannot attach headers). The header name is frozen here so C10 and C08 do
  not diverge; tokens never appear in a URL/query string, a log, or persisted storage.
- **Token lifecycle (frozen; C10 implements, C08/C14 test):** tokens are verified **at request /
  session establishment only** — when a new fMP4 HTTP request starts or a new WebRTC signalling POST
  is made. An already-established fMP4 response or peer connection continues until closed; the TTL
  bounds *new* authorization requests, not the lifetime of an open connection. This is an explicit
  accepted behaviour, not an accident to be re-decided by C10.
  - `refresh_capability` supplies the token for the **next** request; it cannot change an open
    request's header and does **not** extend an open stream.
  - A reconnect, transport switch or audio-consumer (re)open is a new request and must carry a fresh
    token minted by the Rust core through the same-origin control API command `issue_capability`
    (§5.1) or its C08 extension.
  - An invalid or expired token on a **new** request is rejected with HTTP **401** (generic body, no
    token echo); a valid token used for the wrong stream/op is rejected with HTTP **403**. The
    renderer surfaces `CapabilityExpired`, requests exactly one fresh token, and fails the tile if
    that fails — no retry loop.
  - On logout/session-key rotation the Rust core closes the player sessions and their engine
    consumers; revocation does not depend on TTL expiry of open connections.
  - TTL default 60 s, hard max 300 s (ADR-0002); the engine must not re-verify per chunk.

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
- **Measured vs unmeasured (fallback):** the **WebRTC H.264 transport** is measured at 1-up
  (777.2 ms first frame in the shell; p50 1007.4 ms headless). The **MSE-failure trigger, the
  recoverable-error classification, the once-per-open bound and the switch itself are unmeasured** —
  the C03 pack contains only independent transport tests (no fallback event, no `FellBack` hit
  anywhere in the pack). C08 must add fault-injection tests for **each** trigger above and record a
  `FellBack { from, to, reason }` evidence item; C14 D2b must exercise the switch on device (T18).
  Until those exist, "fallback validated" is not a supportable sentence. WebRTC at 4/9 tiles is also
  **unmeasured**; if fallback triggers at 9-up the session is classified degraded and the event is
  recorded, not silently accepted.
- **Audio**: the primary audio path is a WebRTC **audio-only** consumer (PCMA/PCMU; C03 measured
  `audio sendonly`, video `inactive`, decoded energy > 0). It is opened only while a tile is unmuted.
  MSE video + WebRTC audio are two consumers for one logical tile; the double-consumer cost and A/V
  sync are unmeasured (§2.10.11) and C14 must measure them. This is why the product default stays
  muted.
- **Multi-unmute**: multiple tiles may be unmuted at the same time (parity with upstream's per-tile
  mute). Each unmuted tile opens exactly one WebRTC audio-only consumer, and unmuting one tile must
  not mute another. The multi-unmute consumer count, CPU cost and per-tile A/V sync are **unmeasured**
  (§2.10.13); C14 D6 must measure 1/4/9 unmuted tiles (T19). If that fails, C07 must restrict
  concurrent unmute (e.g. at most one unmuted tile) and the reduction must be recorded; the 1.0 audio
  claim covers only whatever C14 proves, never the unmeasured default.

### 3.4 Per-codec policy

| Codec / concern | Policy | Release status |
|---|---|---|
| **H.264 video** | MSE primary, WebRTC fallback as in §3.2/§3.3 | measurable target; 1/4/9 grid evidence on synthetic; real streams BLOCKED (C14) |
| **H.265 / HEVC video** | Conditional. Runtime gate: (a) `MediaSource.isTypeSupported('video/mp4; codecs="hvc1…"')` (or `hev1…` per stream), which on Windows requires the OS **Microsoft HEVC Video Extension**; (b) first frame within the deadline; (c) measured presentation rate meets the C14 floor. **If (a), (b) or (c) fails**, the tile enters a terminal, user-visible `CodecUnsupported { codec: Hevc, reason: OsDecoderMissing \| ProbeRejected \| FirstFrameTimeout \| ThroughputBelowFloor }` state: no retry storm, no silent H.264 transcode, no WebRTC retry for HEVC (WebView2 cannot decode it there). A (b) timeout is therefore `FirstFrameTimeout` on the unsupported/degraded path, not `DecodeStalled` retried forever. C08 must test each reason (fault injection for (b)); C14 D7/T9 exercises the real gates. | **not release-claimable**: on this host 8.8 fps / 47.2 % drops; extension presence not guaranteed on corporate/N editions; real H.265 cameras unmeasured |
| **G.711 audio** | WebRTC PCMA/PCMU audio-only consumer, one per unmuted tile; multiple unmuted tiles are permitted as in §3.3 subject to the multi-unmute gate (T19). No MP4/AAC transcode in the 1.0 path. | works at decoded-sample level; audible output and multi-unmute BLOCKED (C14) |
| **AAC audio** | Not exercised from a real stream. If a camera emits AAC, MSE audio is a candidate, but it is **unmeasured** and not frozen by this ADR (open question). | unmeasured |
| **Mute** | Default **muted** for every tile, matching upstream behaviour (`mute=yes` + `aid=no` skipped audio decode). Muted ⇒ no audio consumer, no audio decode. Unmute opens the WebRTC audio consumer; mute closes it. Mute state is per tile, survives transport fallback, reconnect and layout change, and unmuting one tile does not change another. | frozen |
| **Cloud event / doorbell HLS** | **Not decided here.** C03 did not measure HLS; upstream VID-18 and its libmpv-era VID-19 cloud-HLS proxy are `required` in C01. Must not be silently dropped; a follow-up decision (HLS.js dependency vs engine-side remux) is needed before 1.0. | gap / Q7 |
| **SD-card playback** | The player consumes the engine-registered `sd_<sid>_<gen>` stream like any live stream; seek = Rust core re-registers at `timestamp` + `speed` (engine `/api/xiaomi/playback`), the tile reopens. Timeline/seek UX over MSE is **unmeasured**. | BLOCKED (C14) |
| **Snapshot** | Rust core fetches engine `/api/frame.jpeg` and writes the file (no libmpv `screenshot-to-file`). | plumbing exists upstream; unmeasured end-to-end |
| **Recording** | Rust core consumes engine `/api/stream.mp4` and writes MP4 (upstream `Go2RTCStreamRecorder` equivalent), no ffmpeg needed for H.264 copy. H.265 recordings are HEVC MP4 with no in-app player guarantee. | unmeasured end-to-end |

No native/mpv backend is used (below). Nothing in this ADR silently removes a feature: every
player-dependent feature from C01's matrix (VID-01…VID-19, including the libmpv cloud-HLS proxy
VID-19) is classified as measured, unmeasured-but-implementable, or BLOCKED in §3.4, §3.7 and §7.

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
- **16 tiles**: DESIGN lists it but the upstream app never had it (C01 VID-04), the C03 host shows a
  ~6 concurrent-decoder cap, and the C07 brief nonetheless requires 1/4/9/**16** layouts. Frozen
  alignment with the implemented C07 UI: the 16 layout may be **shown only as an explicitly labelled
  experimental/deferred layout with placeholders** (as C07 ships it), with no live-player capacity
  claim and no 16-up guarantee; it must not place live video tiles in 16-up in a 1.0 artifact. Enabling
  live 16-up in a product build requires the Q1 owner decision, C14 evidence that 16 concurrent
  decodes meet the acceptance matrix, and an ADR update — 16-up is deferred, not silently dropped.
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
| Cloud events / doorbell (VID-18) | **not decided by this ADR**; HLS path absent from PoC | Q7; new decision |
| Cloud HLS proxy for libmpv (VID-19) | **not carried over**; the libmpv-era HLS rewriter is replaced by whatever the VID-18/Q7 decision chooses (engine remux vs HLS.js) | Q7; new decision |
| Grid 16 (DESIGN, not upstream) | deferred | owner question; C14 |
| Fullscreen/aspect/zoom (UI-05/06) | UI/CSS; no native video transforms | C07 |

### 3.8 Integration topology (blocking finding resolved into a design)

The measured constraint (§2.6) forces this shape. Points 1–6 are frozen; the implementation details
named in points 2 and 3 are buildability requirements found by C04 review rounds 1, 2 and 4
(C04-R01/R02/R2-01..R2-04/R4-01/R4-02/R4-04; review r3 PASSed the round-2 head and round 3 aligned
the implemented channel).

1. **The desktop app serves its web UI from a loopback HTTP origin**, e.g.
   `http://127.0.0.1:<app_port>/`, instead of `tauri://localhost` / `http://tauri.localhost`.
   Tauri still bundles the assets and manages the window; the renderer URL is the loopback origin.
   The local server binds loopback only, validates `Host` (no DNS rebinding), uses a random port,
   serves only the app's own assets, sends the security headers, and hosts the same-origin control
   API (point 3). **This server owns the CSP for the served UI** (`tauri.conf.json` CSP cannot apply
   to an external-origin page; it remains a defence only for any Tauri-local page). The **frozen
   production CSP source list** is:

   - `default-src 'self'`; `script-src 'self'`; `style-src 'self' 'unsafe-inline'`;
     `img-src 'self'`; `font-src 'self'`; `worker-src 'self'`; `object-src 'none'`;
     `base-uri 'none'`; `frame-src 'none'`; `form-action 'none'`;
   - `media-src 'self' blob: http://127.0.0.1:<app_port> http://127.0.0.1:<engine_port>`;
   - `connect-src 'self' http://127.0.0.1:<app_port> http://127.0.0.1:<engine_port>`.

   Only these **network sources** may appear: `'self'`, `blob:` (media only) and the two **exact
   runtime origins** (`<app_port>`, `<engine_port>`). There is **no `http://127.0.0.1:*` port wildcard
   and no `http://ipc.localhost`** (the renderer never calls Tauri IPC). C07's `index.html` currently
   embeds the favicon as a `data:` URI; C08 must point it at the served `/favicon.svg` (already in the
   asset allowlist) so no `data:` source is needed — a lingering `data:` URI is a CSP violation under
   B9.
   The CSP is delivered as a response header (plus a `<meta>` copy), with `Cache-Control: no-store`,
   `X-Content-Type-Options: nosniff` and `Referrer-Policy: no-referrer`.

   **Measured C07 deviation (C04-R4-01).** The C07 shell currently ships
   `media-src 'self' blob: http://127.0.0.1:*` and
   `connect-src 'self' http://127.0.0.1:* http://ipc.localhost`, and
   `.agent-local/evidence/C07/verification.md` ("Deferred to C08": *CSP narrowing of media/connect
   origins*) explicitly hands the narrowing to C08. The C07 22/22 shell check therefore proves the
   loopback channel/hardening and zero CSP violations **for the interim CSP**, not the production CSP.
   C08 must emit only the frozen source list above; **B9 must assert the actual CSP source list** and
   prove that a `fetch` to a different loopback port is blocked by CSP (a violation for that attempt),
   not merely that the UI run had zero violations.
2. **The renderer talks to the engine's own loopback origin** for media/signalling
   (`http://127.0.0.1:<engine_port>`), with a per-stream capability token in the frozen
   `X-CamDeck-Capability` header. The app page and the engine are **cross-origin** (different port),
   so "same-site" does **not** remove the CORS requirement: a custom header makes the fMP4 `GET` and
   the WebRTC `POST` non-simple, so every request needs a successful `OPTIONS` preflight. The
   upstream engine only installs CORS when `api.origin == "*"` (the test-only C03 setting); with any
   exact origin it installs no CORS middleware, and its `/api/stream.mp4` handler is method-agnostic
   (upstream `internal/api/api.go` middlewareCORS + `internal/mp4/mp4.go`; `/api/webrtc` has its own
   `OPTIONS → 204`). **C10 must therefore add: ACAO exactly the app origin, `Vary: Origin`,
   `OPTIONS → 204` before the media/signalling handlers, and ACAH including `Content-Type` and
   `X-CamDeck-Capability`**, on both `/api/stream.mp4` and `/api/webrtc`, while keeping the loopback
   `Host`/`Origin`/`Sec-Fetch-Site` middleware checks intact and never using `*` in production.
   The engine CORS origin is pinned to the app origin at supervisor start.
3. **The renderer reaches the Rust core over a same-origin loopback control API, not Tauri IPC.**
   C07 implemented this channel and measured it in the real WebView2 shell (branch `task/c07-ui`,
   head `d80d3c5`; `.agent-local/evidence/C07/shell/shell-check.json`, 22/22 assertions). A page
   served from `http://127.0.0.1:<port>` is `Origin::Remote` to Tauri 2, so `invoke` is ACL-denied
   when the capability set is empty; the shell therefore serves `POST /api/ipc` on the same loopback
   origin that serves the UI. This is the frozen renderer→core channel (C04 review round 1's option b,
   adopted because C07 built and tested it; it is more restrictive than a standing remote-capability
   grant). Frozen properties:
   - **Transport and hardening.** Loopback-only HTTP server; exact `Host: 127.0.0.1:<port>`
     (no DNS rebinding); foreign `Origin` or `Sec-Fetch-Site: cross-site` → **403**, with no CORS
     headers on any response; control path **POST only**; `Content-Type: application/json`
     (415 otherwise); bounded body **64 KiB** (413); strict JSON envelope
     `{ "command": "<allowlisted>", "payload": { ... } }`; one command allowlist; response is
     `200 { "ok": true, "data": ... }` or `200 { "ok": false, "error": { "code": "...", "detail": {...} } }`
     with the typed `IpcError` codes (validation errors carry fixed field/reason codes, never raw
     strings or secrets); JSON + `no-store` response headers. Assets are GET/HEAD only with a strict
     path allowlist (`/`, `/index.html`, `/favicon.svg`, `/assets/*`), no traversal and no SPA
     catch-all (unknown asset → 404, not HTML).
   - **Tauri surface.** `tauri.conf.json` `app.security.capabilities: []` — no capability file, no
     app commands, no ACL manifest, no plugin/core permissions granted to any page. The C07 shell
     check proves `__TAURI_INTERNALS__.invoke(...)` from the loopback page is rejected while
     `/api/ipc` succeeds. No remote-capability recipe, no `AppManifest` generation and no permission
     identifiers are part of this architecture.
   - **Frozen command inventory (16 commands, exactly what the C07 shell implements):**
     `app_origin`, `about_info`, `device_list`, `device_reconnect`, `account_switch`,
     `account_logout`, `engine_status`, `layout_get`, `layout_set`, `settings_get`, `settings_set`,
     `snapshot_dir_pick`, `window_set_fullscreen`, `shutdown`, `issue_capability`,
     `report_player_stats`. Payload/return/validation contract in §5.1. C08's supervisor/player
     lifecycle commands (`engine_start/stop`, stream open/close/reconnect, snapshot, PTZ, dual-lens)
     are a **recorded inventory extension** on the same control API (§5.1), not a second channel;
     `shutdown`, `issue_capability` and `report_player_stats` already cover the close/token/stats
     bridge.
   - **C16 amendment (real-account login, owner-authorized 2026-12-08).** Three commands are
     added as a second **recorded inventory extension** on the same control API (28 commands
     total, no second channel, no new token path): `account_qr_start {} →
     {sessionId, qrPngUrl, expiresAtMs}`, `account_qr_poll {sessionId} → {state, failure?,
     account?}` and `account_session_status {} → {signedIn, account?, region?}`. `qrPngUrl`
     is a **same-origin relative** path (`/api/qr/<sessionId>.png`) served by the loopback
     asset server with `Cache-Control: no-store` and `404` once the session is no longer
     pending; the frozen CSP (`img-src 'self'`, no `data:`) therefore needs no widening and
     the QR image is never loaded from a remote host. The account session persists only in
     the OS secret store. The real media path reuses the engine's native `xiaomi:` source
     (account pass token rendered only into the in-memory engine YAML on the inherited
     stdin pipe) and the existing `issue_capability` per-stream token; there is still no
     media proxy and no second capability source.
   - **C16c amendment (login-payload repair, 2026-12-08).** `account_qr_poll` gains one
     optional field: `{state, failure?, detail?, account?}`. `detail` is a short,
     **redacted, names-only** summary of the confirm-response shape (`missing=<required
     field names> body_keys=[…] location_query=[…] cookies=[…]`) and is `null` on every
     non-failure state. It carries allowlisted field/parameter/cookie *names* only — no
     token, cookie value or account id — so it can be shown in the panel and pasted into a
     report. The same line is appended to
     `%APPDATA%\io.camdeckfork.desktop\login-diagnostics.log` (bounded, rotated once at
     256 KiB). Reason mapping: an incomplete confirm payload is `protocol` (not
     `not_configured`, which is henceforth reserved for a genuinely unconfigured local
     component such as a missing transport/store), and a finished QR session maps to
     `expired` + `timeout`. No command, argument, capability or CSP source changes; the
     command count stays 28.
   - **Window-creation order is constrained.** Tauri 2.13's `app::setup` creates every
     `tauri.conf.json` window with `create: true` *before* the user setup closure runs. The production
     config therefore keeps `app.windows` empty (or `create: false`), binds the app port/control
     server, and only then creates the `main` window programmatically. B9 must assert this order
     (config has no auto-created window; the first page load can call `/api/ipc`).
   - **Navigation lock must pin the runtime port**: `on_navigation` parses the URL and allows only
     `http` + host `127.0.0.1` + port equal to the chosen app port; all other schemes, hosts, ports,
     redirects, subframes and `window.open` are blocked. A port-race where the bind fails is handled
     by failing closed and retrying on a new port.
   - **Reverse path (core→renderer directives, frozen mechanism = polling).** No Tauri events and no
     SSE/WebSocket long-lived stream in 1.0. C07 already polls `engine_status`; C08 adds exactly one
     control-API command in its inventory extension — `events_poll { afterSeq } →
     { events, nextSeq, resyncRequired, oldestSeq }` — whose full sequence/queue/coalescing/overflow/
     gap contract is frozen in §5.1. The renderer polls it (e.g. every 500 ms–1 s), applies the events
     and advances the cursor. Event payloads: `engine-status`
     (`{state: Starting|Ready|Restarting|Failed, reason?, engine_version?}`), `player-directive`
     (`{tile, op: Close | SetMuted{muted} | RefreshCapability, reason?}`) and `session-revoked`
     (`{reason: Logout | AccountSwitched}`). `Close`/`SetMuted` cover the core-driven reverse
     operations; `RefreshCapability` asks the renderer to obtain a new token through
     `issue_capability` before its next request; `EngineRestarted` is `engine-status` plus per-tile
     `Close`; `CapabilityExpired` is normally detected by the renderer from HTTP 401 and surfaced to
     the UI (the directive channel is for core-originated actions, not a second detection channel).
   - **CSP.** Because the control API is same-origin, `'self'` covers it; the frozen CSP source list
     (exact values in §3.8.1) is `connect-src 'self'` + the exact app origin + the exact engine origin,
     and `media-src 'self' blob:` + those two exact origins — no `http://127.0.0.1:*` wildcard and no
     Tauri IPC origin. The C07 shell still carries the interim wildcard + `http://ipc.localhost` CSP
     and defers narrowing to C08 (measured deviation recorded in §3.8.1); C08 must replace it, and B9
     asserts the final source list plus a CSP-blocked fetch to a different loopback port — "zero
     violations" alone is not the acceptance test.
   - **Residual risk (control API).** The control API is unauthenticated at the loopback boundary: any
     **same-user non-browser process** can open a socket, forge `Host`/`Origin`, and call allowlisted
     commands — read device/layout/settings, request shutdown, or mint a per-stream capability token
     for a currently registered stream. Browser-origin attacks are blocked (foreign Origin/cross-site
     403, no CORS headers, POST+`application/json` forces a failing preflight, exact Host stops DNS
     rebinding). This does not add a new adversary class beyond ADR-0002 R1 (a same-user process can
     already read the app's memory and drive the OS vault); it is an accepted, documented residual.
     An app-instance secret is **not warranted for 1.0**: a secret delivered to the renderer is
     readable by the same same-user process (served HTML/HTTP or process memory), so it would add
     complexity without changing the boundary. C14's security review may demand OS-level hardening or
     an app-instance secret if the residual is judged too wide; that would be a new decision.
4. **The renderer never calls the engine control API.** Control (stream registration, SD play/stop,
   PTZ, snapshot capture, recording, token minting) belongs to the Rust core over the signed control
   API from ADR-0002; the renderer receives only a one-stream capability token for playback/audio,
   returns player stats to the core, and uses the same-origin control API commands of §5.1.
5. **The engine's `Host` / `Origin` / `Sec-Fetch-Site` middleware stays enabled.** No allowlisting of
   `tauri.localhost`, no disabling of the cross-site check. If an endpoint cannot be served under
   this rule, it goes through the Rust core, not around the middleware.
6. **No reverse-proxy variant exists in 1.0.** The player talks directly to the engine endpoints
   (variant measured in C03 with the test-only CORS; production config is B9). A same-app media
   reverse proxy is rejected for 1.0 (§4 #13): it would become a second token verifier/enforcement
   point and needs its own measured design; if it ever becomes necessary, it must reuse the same C10
   token format/verifier (no second implementation), keep engine-side token enforcement as defence in
   depth, bind loopback, validate `Host` and registered stream ids only, forward only registered
   streams and never accept renderer-supplied URLs — and it requires an ADR update.

CSP/navigation consequences (roll-up): the CSP source list is exactly the frozen set in point 1 —
`connect-src` = `'self'`, the exact app origin and the **exact** engine loopback origin;
`media-src` = `'self'`, `blob:` and those same two exact origins; **no `http://127.0.0.1:*` wildcard
and no Tauri IPC origin**; `frame-src 'none'`, `object-src 'none'`, `base-uri 'none'`,
`form-action 'none'`, `script-src 'self'` (no CDN/remote web content, no inline remote scripts); the
asset server delivers this CSP (point 1); the Tauri capability set is empty (point 3), not a remote
capability; the navigation lock pins scheme+host+port. C08's first integration test (B9) must prove, with synthetic
media, that (a) `/api/ipc` works from the loopback page while `__TAURI_INTERNALS__.invoke` is denied;
(b) the control-API rejections hold (foreign Origin/cross-site 403, exact Host, POST/JSON/64 KiB/
allowlist, typed errors, unknown command denied); (c) the window is created only after the
port/control server exists (config has no auto-created window); (d) the emitted CSP **source list
equals the frozen list** (exact app+engine origins, no wildcard, no `ipc.localhost`) and the UI run has
zero CSP violations with no Tauri IPC use; (e) preflighted engine media requests with
`X-CamDeck-Capability` succeed; and (f) a `fetch` to a **different loopback port** (and navigation
away) is blocked — a CSP violation is observed for the cross-port attempt, proving the wildcard is
gone.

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
| 13 | **Same-app loopback reverse proxy for media in 1.0** | Would become a second token verifier/enforcement point beside the engine (ADR-0002 requires engine-side verification), needs its own measured design, and the direct-engine route is the one already measured (C03 loopback run). Removed from 1.0; a future proxy must reuse the C10 verifier, keep engine token enforcement as defence in depth, bind loopback, accept only registered stream ids and never renderer-supplied URLs, and needs an ADR update (§3.8.6). |
| 14 | **Tauri IPC via a runtime remote capability** (exact-origin dynamic or broad/static) | A loopback page is `Origin::Remote` to Tauri 2 and `invoke` needs a `remote.urls` capability. A build-time capability cannot pin a random runtime port; a wildcard/any-loopback grant is a standing authority; a runtime-generated capability adds ACL-manifest/permission-id machinery and can only be validated in a WebView. The same-origin control API avoids all of that and has no standing grant (`capabilities: []`). Chosen route is §3.8.3; this alternative is rejected. |
| 15 | **Rely on Tauri's `window.ipc.postMessage` fallback or keep a Tauri IPC origin in CSP** | Not needed: the renderer never invokes, so there is no IPC path to fall back to and no IPC origin to allow. Keeping an IPC origin in CSP would document a channel the architecture forbids. The frozen CSP is the exact §3.8.1 source list (`'self'`, `blob:`, exact app+engine origins; no wildcard, no IPC origin); B9 asserts the emitted source list and a CSP-blocked fetch to a different loopback port, not just "zero violations". |
| 16 | **`tauri-plugin-dialog` for the snapshot/recording directory chooser in 1.0** | Would add a plugin permission/runtime component for one picker (and a plugin command surface the renderer must not have). The frozen route is the `snapshot_dir_pick` control-API command with the native OS picker; the plugin may be considered only with an explicit capability/permission addition and ADR update. |
| 17 | **Declare the main window in `tauri.conf.json` with `create: true`** | Tauri's setup creates config-declared windows before the user setup closure, i.e. before the app port/asset/control server exists; the first page load would hit a missing control API and the CORS/CSP origin would be too late. The frozen route keeps `app.windows` empty and creates `main` programmatically after the server binds. |
| 18 | **SSE/WebSocket push channel for core→renderer directives in 1.0** | Adds a long-lived streaming surface and its own auth/framing/lifecycle logic on top of the control API for three low-frequency event types. The frozen 1.0 mechanism is polling (`engine_status` + one `events_poll` inventory-extension command, 500 ms–1 s); SSE can be reconsidered with measurements later. |

---

## 5. Interface consequences for C08 (and prerequisites for C10)

### 5.1 `camdeck-player` — `PlayerBackend` contract

`crates/player` currently is a documented stub. C08 replaces it with a thin, testable façade over the
renderer. Because decoding happens in the WebView, the default implementation is a
`WebViewRendererBackend` that speaks the **same-origin control API** of §3.8.3 (not Tauri IPC); a
future native backend would implement the same trait in Rust. Public items must be documented
(`#![deny(missing_docs)]`). The crate will need dependencies on `camdeck-core` (ids/layout) and
`camdeck-security` (`CapabilityToken`); ADR-0001 already assigns `PlayerBackend` ownership to
`crates/player`, so this is an internal crate dependency, not a new shared file.

**Renderer↔core channel (frozen): same-origin loopback control API, not Tauri IPC (round-3 alignment
with the implemented C07 shell).** C07 implemented and measured this channel (`task/c07-ui` head
`d80d3c5`; `.agent-local/evidence/C07/shell/shell-check.json`, 22/22): the page is `Origin::Remote` to
Tauri 2 and `__TAURI_INTERNALS__.invoke` is ACL-denied with the empty capability set; the shell serves
the typed control API on the same loopback origin as the UI:

```
POST http://127.0.0.1:<app_port>/api/ipc
Content-Type: application/json
{ "command": "<one command from the allowlist>", "payload": { ... } }

200 { "ok": true,  "data": <typed result> }
200 { "ok": false, "error": { "code": "...", "detail": { ... } } }
```

Transport rejections are HTTP 4xx: 403 foreign `Origin` / `Sec-Fetch-Site: cross-site`, 403 exact
`Host` mismatch, 405 non-POST, 415 non-`application/json`, 413 body > 64 KiB; there are no CORS
headers. Command validation failures stay inside the typed envelope (`IpcError` = `InvalidArgument
{field, reason}`, `NotPicked {kind}`, `Cancelled {kind}`, `Unavailable {component, reason}`,
`Persistence {operation}`, `Internal {reason}`); messages are fixed codes, details never contain file
contents, tokens, raw serde errors or attacker-supplied strings. The returned capability token is
redacted in Rust `Debug` by construction and must never be logged, put in a URL or persisted. No Tauri
command is exposed to the page; there is no capability file, no app ACL manifest and no permission id
in this architecture.

**Frozen command inventory (16 commands; exactly what the C07 shell implements).**

**Wire names are owned by the C07 contract files, not by this table.** The single source of truth is
`apps/desktop/src-tauri/src/ipc/types.rs` (Rust serde) together with
`apps/web/src/ipc/types.ts` + `apps/web/src/ipc/validate.ts` (TypeScript mirror) and the fixture
`apps/web/tests/fixtures/ipc_contract.json`; the C07↔C08 drift tests are
`apps/desktop/src-tauri/tests/ipc_contract.rs` and `apps/web/tests/ipc-contract.spec.ts`
(`UPDATE_IPC_FIXTURES=1` regenerates the fixture). The wire convention is: **object fields camelCase,
enum values snake_case, exactly one `payload` object per command**. `Layout`, `Settings` and
`PlayerStats` are `deny_unknown_fields`, so a field/casing mismatch is a hard failure — a C08 written
from this table's field sketches instead of those files would break C07. C08 must extend the fixture
and both drift tests when it adds its inventory extension; B9/plan must run the drift test.

| Command | Arguments → returns (wire names; see the contract files) | Validation / notes |
|---|---|---|
| `app_origin` | `()` → `AppOrigin {origin, scheme, host, port, allocation}` | no args; C08 configures the engine's exact `api.origin` from this value |
| `about_info` | `()` → `AboutInfo {appName, appVersion, appChannel, upstream, engine, features, player, dataSource}` | build pins from lock/build metadata, never hardcoded |
| `device_list` | `{refresh?: boolean}` → `DeviceList {devices, account, fetchedAtMs, source}` | account-scoped; mock backend feature-gated; no tokens/URLs |
| `device_reconnect` | `{deviceId: string}` → `Device {id, name, model, state, capabilities, lensCount, shared}` | device id validated against the current list |
| `account_switch` | `{accountId: string}` → `Account {accountId, displayName, region, sharedDeviceCount, authState}` | account id validated |
| `account_logout` | `()` → `Account` | clears the active session; no token returned |
| `engine_status` | `()` → `EngineStatus {state, reason?, port?}` | polled by the UI for the engine banner; C08 owns the supervisor |
| `layout_get` | `()` → `Layout {grid, slots, fullscreenSlot}` | validated grid/slots |
| `layout_set` | `{layout: Layout}` → `Layout` | slots must match grid capacity and known device ids; `fullscreenSlot` bounded by grid capacity |
| `settings_get` | `()` → `Settings {locale, theme, defaultMuted, rememberLayout, autoLayout, zoomPercent, snapshotDir, recordingDir}` | zoom 80–140; default-muted; dirs only from the picker |
| `settings_set` | `{settings: Settings}` → `Settings` | dirs only from the native picker/session allowlist; no arbitrary paths |
| `snapshot_dir_pick` | `{kind: "snapshot"\|"recording"}` → `PickedDir {path, kind}` | native OS picker; returned path added to the session allowlist |
| `window_set_fullscreen` | `{enabled: boolean}` → `WindowState {fullscreen}` | boolean only; maps to the native window |
| `shutdown` | `()` → `ShutdownState {accepted}` | idempotent; renderer calls it on window close, Rust `CloseRequested` also calls it |
| `issue_capability` | `{streamId: string, scope: "playback"\|"audio"}` → `CapabilityGrant {streamId, scope, token, expiresAtMs}` | C07 defines the contract, **C08 mints real tokens**; stream id must be registered for this session; token TTL ≤ 300 s, one stream + one scope |
| `report_player_stats` | `{stats: PlayerStats}` → `StatsAccepted {accepted}` | bounded sample; no tokens/URLs/DIDs; carries `FellBack`/error evidence for UI and C14; Rust DTO is `PlayerStatsDto`, TS type `PlayerStats` |

**C08 inventory extension (recorded, not a second channel).** C08's supervisor/player lifecycle
commands — `engine_start`, `engine_stop`, stream open/close/reconnect, `snapshot_take`, `ptz_move`,
`dual_lens_switch`, and `events_poll` (below) — join this same control API with the same envelope,
validation, 64 KiB bound and typed errors. They must be added to the C07↔C08 contract fixture and to
this inventory in the ADR (amendment) when implemented; `issue_capability`/`report_player_stats`/
`shutdown` already cover the token/stats/close bridge. No command may be added silently or through a
second transport.

**Reverse path (core→renderer directives): polling, frozen for 1.0 (C04-R4-04).** No Tauri events
and no SSE/WebSocket stream: C07 already polls `engine_status`; C08 adds exactly one
inventory-extension command, `events_poll`. The wire schema below is frozen (add it to the C07↔C08
contract fixture when implemented); it is the **only** core→renderer directive path:

```
request:  { "command": "events_poll", "payload": { "afterSeq": <u64, 0 = from oldest retained> } }
response: { "ok": true, "data": {
  "events": [ { "seq": <u64>, "kind": "engine-status" | "player-directive" | "session-revoked",
                "payload": { ... } } ],
  "nextSeq": <u64>,            // cursor to send as afterSeq on the next poll
  "resyncRequired": <bool>,    // events were lost/coalesced or the client cursor was invalid
  "oldestSeq": <u64|null>      // first retained seq; null when the queue is empty
}}
```

Sequence/backpressure semantics:

- **Sequence:** every event gets a per-app-process monotonically increasing `u64` `seq` starting at 1;
  it is never reused or reset by engine restart, account switch or tile churn. Retained `events` are
  strictly ascending and all have `seq > afterSeq`; sequence gaps from coalescing/eviction are legal
  and are signalled by `resyncRequired`/`oldestSeq`.
- **Response bounds:** at most **64 events** and at most **64 KiB serialized response**, whichever
  hits first; truncation happens **only at event boundaries** (never a partial event), `nextSeq` is
  the last included event's `seq` (or `afterSeq` if none), and the renderer immediately polls again
  while data remains. An individual event payload that cannot fit within the 64 KiB cap is a C08
  `Internal` failure + `resyncRequired`, never truncated.
- **Acknowledgement = cursor advance:** the renderer applies events and stores `nextSeq`; there is no
  separate ack command. Events at or below the stored cursor are not re-delivered (terminal stickiness
  below is the only exception).
- **Bounded queue and coalescing:** the per-app queue holds at most **256 events**. Repeated
  **non-terminal** `player-directive` events with the same `{tile, op}` coalesce into one retained
  entry (original `seq`, latest payload); repeated unchanged `engine-status` coalesces consecutively.
  **Terminal directives — `session-revoked`, and `player-directive` with `op = Close` — are sticky:
  they are never dropped or coalesced away until acknowledged by a cursor past their `seq`.** On
  overflow, the oldest **non-terminal** events are evicted first; if only terminal events remain and
  the queue still overflows, the response sets `resyncRequired = true`/`oldestSeq` and terminal events
  are still retained.
- **Gap / too-old cursor:** if `afterSeq < oldestSeq - 1` (events were evicted/coalesced away) the
  response returns the retained events with `resyncRequired = true` and `oldestSeq`; the renderer must
  resync full state (`engine_status` + device/layout state, close/reopen tiles as needed), then
  continue from `nextSeq`. If `afterSeq >` the latest assigned seq (client ahead/corrupt), return
  `events: []`, `nextSeq = latestSeq`, `resyncRequired = true`. `afterSeq = 0` on first poll returns
  the retained set (and `resyncRequired` if loss is detected). **No silent loss:** terminal directives
  are delivered at least once before the session ends; any lost/coalesced non-terminal event must
  surface `resyncRequired`, never a silent UI/state divergence.
- Poll cadence 500 ms–1 s; the renderer stops polling on teardown. B9 must add a backlog/overflow
  test (fill past 64-event/64 KiB and past the 256-entry queue) plus **sequence-continuity assertions
  for all three event kinds** (strictly increasing, no duplicates, truncation cursor continuity,
  terminal stickiness, resync-on-gap).

Event payloads:

| Event | Payload | Consumer action |
|---|---|---|
| `engine-status` | `{state: Starting\|Ready\|Restarting\|Failed, reason?, engine_version?}` | update the engine banner; on `Restarting`/`Failed` show state, on `Ready` allow reopen |
| `player-directive` | `{tile, op: Close \| SetMuted{muted} \| RefreshCapability, reason?}` | core-driven close/mute; `RefreshCapability` makes the renderer obtain a new token via `issue_capability` before its next request |
| `session-revoked` | `{reason: Logout \| AccountSwitched}` | close all tiles, clear in-memory capability strings, return to auth UI |

`EngineRestarted` is `engine-status` plus per-tile `Close`; `CapabilityExpired` is normally detected by
the renderer from HTTP 401 and surfaced to the UI — the directive channel is for core-originated
actions, not a second detection channel. `report_player_stats` carries renderer→core player events
(`FellBack`, errors) for UI/C14 evidence.

**Directory chooser decision.** `snapshot_dir_pick` is a control-API command implemented by the shell
with the OS-native directory picker; **no `tauri-plugin-dialog` is installed and no `dialog:*`
permission exists** in 1.0. Reason: keeps the plugin/runtime surface minimal, keeps path validation in
one place, and keeps the control-API contract single. The C07 brief permits the dialog plugin but does
not require it; a later switch would need an explicit inventory/capability change and an ADR update.

**Closed-set rule.** Exactly the 16 commands above (plus the recorded C08 extension as it lands) may
be dispatched through `/api/ipc`; the allowlist, the TS↔Rust contract fixture and this inventory are
updated together. No plugin commands (fs/shell/http/process/updater/dialog) and no generic
Tauri/plugin JS API are available to the renderer. The renderer must not call `__TAURI_INTERNALS__`;
B9 asserts the denial. Capability tokens travel over the loopback HTTP response body (not URLs) and
are never persisted or logged.

Minimum surface (names are C08's choice; semantics are frozen):

- `open(session: MediaSession) -> Result<SessionHandle, PlayerError>`
  - `MediaSession { stream_id, codec_hint, capability: CapabilityToken, muted: bool, tile: TileIndex,
    transport_policy: TransportPolicy, deadline }`.
  - `TransportPolicy::MsePrimary` (normal) or `WebRtc` (only the fallback decision of §3.3, never
    user-selectable).
  - The renderer obtains the one-stream token through the `issue_capability` control-API command
    (C08 mints the real token; C07 defines the contract); the renderer must call `expose_token()` only
    when writing the request header; the token must not be logged, stored, put in a URL or included in
    error strings.
- `close(handle)` — idempotent; stops the fMP4 reader/`MediaSource` or the peer connection, closes the
  audio consumer, releases decoder buffers; a closed tile must not keep an engine consumer alive. The
  renderer aborts its own fetch/peer connection; C08's lifecycle inventory extension closes the
  engine-side consumer.
- `stats(handle) -> PlaybackStats` — at least: `transport` (`Mse`/`WebRtc`), `first_frame_ms`,
  `presented_frames`, `decoded_frames`, `dropped_frames`, `width`, `height`, `audio_state`
  (`Muted`/`Playing`/`Unavailable`), `audio_energy`, `last_error`, `capability_expires_at`,
  `fallback_count`. Source: `requestVideoFrameCallback`, `getVideoPlaybackQuality`,
  `RTCPeerConnection.getStats` (same primitives as C03's harness). Sent to the core with
  `report_player_stats`.
- `set_muted(handle, bool)` — opens/closes the WebRTC audio consumer for that tile; default muted at
  app start and per tile (from `Settings.default_muted`). Multiple tiles may be unmuted simultaneously
  (§3.3); muting one tile must not affect another. C08 lifecycle extension or a core-driven
  `player-directive`.
- `refresh_capability(handle, token)` — supplies the token for the **next** request (reconnect,
  transport switch, audio (re)open). It cannot modify an already-open request/connection (§3.2). The
  core mints the token through `issue_capability`; a tile that cannot obtain a fresh token surfaces
  `CapabilityExpired` and fails, it does not retry in a loop.
- `probe() -> RenderCapabilities` — runtime codec probe (`MediaSource.isTypeSupported` for H.264
  baseline/high and H.265 hvc1/hev1, `RTCRtpReceiver.getCapabilities` for audio), HEVC OS-extension
  presence where detectable, and the resulting policy decision used for UI labelling.
- `set_tile_slot(handle, slot)` / `resize` — viewport changes must not recreate the decoder.
- Event stream to the Rust core: `Opened`, `FirstFrame`, `Stalled`, `FellBack { from, to, reason }`,
  `CodecUnsupported { codec, reason }`, `CapabilityRejected/Expired`, `EngineRestarted`, `Closed`,
  `Error(PlayerError)`. The `FellBack` event is the required evidence for §3.3/T18.

`PlayerError` classes (stable for C07 UI + C14 evidence; no secrets in `Display`/`Debug`):
`EngineUnreachable`, `SignallingRejected { status }`, `MseRejected { status }`,
`CapabilityRejected` (HTTP 401 at establishment), `CapabilityScope` (HTTP 403 wrong stream/op),
`CapabilityExpired` (one refresh attempted, then terminal), `ControlApiDenied` (control API 403 /
rejected Origin/Host — build/config failure, never silently retried),
`ControlApiUnavailable` (loopback control server not reachable),
`CodecUnsupported { codec, reason: OsDecoderMissing | ProbeRejected | FirstFrameTimeout |
ThroughputBelowFloor }`, `DecodeStalled`, `MediaSourceFailed { stage }`, `TransportFallback`,
`FallbackExhausted` (the single permitted fallback also failed), `AudioUnavailable`, `Timeout`,
`ClosedByUser`, `Internal`.

Per-tile lifecycle rules: open on tile mount/stream start; close on unmount/layout change/stop;
**maximum 9 concurrent video consumers** (16 not approved); at most one fallback attempt per open;
every new media request obtains its token through `issue_capability`; reconnect uses bounded backoff
and a supervisor signal, never a hot loop; tile teardown must be idempotent and must be proven not to
leave engine consumers or WebRTC peers behind (C08 acceptance tests).

### 5.2 Renderer (TypeScript) contract

- Two modules only for playback: MSE (default) and WebRTC (fallback + audio). No HLS module until a
  separate decision.
- Renderer→core: only the same-origin control API of §5.1 (`POST /api/ipc`, the 16-command allowlist
  plus the recorded C08 extension, strict envelope, typed `IpcError`). The renderer must not call
  `__TAURI_INTERNALS__` or any Tauri JS/plugin API (B9 asserts the invoke denial). Reverse direction is
  polled: `engine_status` (C07) plus C08's `events_poll` extension for `engine-status`/
  `player-directive`/`session-revoked`; no Tauri events and no SSE/WebSocket in 1.0. A control-API
  transport rejection or missing server surfaces `ControlApiDenied`/`ControlApiUnavailable` in the
  UI/diagnostic channel and is treated as a build/config failure (C08 test asserts success under the
  production shell).
- MSE: `fetch` with the `X-CamDeck-Capability` header (the request is cross-origin to the engine and
  non-simple, so the browser will send an `OPTIONS` preflight first — it must succeed with the exact
  app origin and that header allowed), `MediaSource` + `SourceBuffer`, explicit `isTypeSupported`
  gate before requesting media; report every stage failure with its stage name; append errors are
  recoverable-fallback class; `CodecUnsupported` is terminal for that tile. A 401/403 is a token
  problem (`CapabilityRejected`/`CapabilityScope`), not a fallback trigger.
- WebRTC: `iceServers: []` always (no STUN/TURN); the signalling `POST /api/webrtc` carries the same
  capability header and preflight; apply only the answer's track; attach `getStats()` for audio
  energy; close the peer connection on mute-off/tile-close.
- Human-readable errors for each `PlayerError` class; unsupported H.265 shows the reason
  (`OsDecoderMissing`/`FirstFrameTimeout`/`ThroughputBelowFloor`) rather than an endless spinner.
- The capability token appears only where it must: in the `issue_capability` control-API response
  body and in the media request header. It is never placed in a URL, a control-API log, a
  `postMessage`/Tauri payload, localStorage, `console.log`/error text or a persisted settings file;
  CSP-compatible (no eval/inline remote); no third-party player library is added without a new
  decision (HLS.js would be a new dependency, see Q7).
- A dev-only feature build (`--features dev`, never shipped) must expose the §3.3 fault-injection
  seams and a short-TTL override so C08/C14 can exercise the fallback switch (T18), token
  expiry/reconnect (T20) and multi-unmute (T19) without inventing numbers.

### 5.3 Engine supervisor guarantees (C05/C08)

- Engine started only after Job-Object containment (ADR-0002); loopback listeners only; no STUN/TURN;
  ICE mDNS wildcard sockets closed or explicitly accepted (C02 finding, C10 fix).
- Supervisor renders the engine config in memory (ADR-0002 pipe handshake) with: API listen on
  `127.0.0.1:<chosen port>`, `api.origin` = exact app loopback origin (**not** `*`), WebRTC listen
  loopback, `ice_servers: []`, RTSP listener disabled unless a feature needs it, stream sources
  constructed by the Rust core only (never accepted from the renderer).
- Engine readiness is proven via the signed health check before any `PlayerBackend::open`; an engine
  restart invalidates capabilities/streams and the supervisor tells C08 to reopen affected tiles
  (`engine-status` + `Close` directives via the polled channel), with bounded restart policy. Each
  reopen obtains a fresh capability token (§3.2); the supervisor must expose the new engine origin to
  the app shell so the asset-server CSP is regenerated, and must not reuse a token minted for the
  previous engine instance.
- Shutdown/stop terminates the job and leaves no engine/ffmpeg child and no listening socket
  (C02 measurable precedent: `no_orphans=true`, exit 0 for graceful and signal paths).
- Media/session registration for SD playback, dual-lens and per-tile streams goes through the Rust
  core's control client (signed requests), not through the WebView.
- **App shell guarantees (C08, not the engine supervisor):** the desktop shell owns the loopback
  asset server, its CSP/security headers, the same-origin control API (`POST /api/ipc`, exact
  `Host`/`Origin`/cross-site checks, POST+JSON, 64 KiB bound, command allowlist, no CORS headers), the
  runtime-port navigation lock and the empty Tauri capability set. It must keep `tauri.conf.json`
  `app.security.capabilities: []` and `app.windows` empty (or `create:false`), bind the app port and
  start the asset/control server, and only then create the `main` window programmatically (Tauri's
  setup creates config-declared windows before the user setup closure, so a config window would be
  navigated before the control server exists). It must emit exactly the frozen CSP source list of
  §3.8.1 (exact app and engine origins; no `http://127.0.0.1:*` wildcard; no `http://ipc.localhost`),
  fail closed on a bind failure (retry on a new port), and never load any other origin in the main
  window. These are C08 acceptance items in B9.

### 5.4 C10 prerequisites introduced by this ADR

1. **Capability-token verification** on the two renderer-used endpoints — fMP4 `GET
   /api/stream.mp4` and WebRTC signalling `POST /api/webrtc` — reading the frozen header
   **`X-CamDeck-Capability`**, with the ADR-0002 claims/scope/TTL rules (TTL ≤ 300 s), constant-time
   MAC and stream comparison. Semantics are **establishment-only** (§3.2): verify when a request
   starts; do not re-verify per chunk of an established response.
   Status contract: **401** for missing/invalid/expired token (generic body, no token echo, no
   stream-id echo), **403** for a valid token used for the wrong stream/op. The verifier must be a
   single shared implementation/spec used by C10's engine code and by any test double — no second
   token implementation in C08.
2. **Exact-origin CORS for the app origin.** The pinned upstream engine installs CORS only when
   `api.origin == "*"`; with the production exact origin it installs none, and `/api/stream.mp4` is
   method-agnostic (reviewed pinned source `internal/api/api.go` middleware and
   `internal/mp4/mp4.go`). C10 must add, on both `/api/stream.mp4` and `/api/webrtc`:
   `Access-Control-Allow-Origin` = the exact app origin (never `*` in production),
   `Vary: Origin`, `Access-Control-Allow-Methods` including `GET, POST, OPTIONS`,
   `Access-Control-Allow-Headers` including `Content-Type` and `X-CamDeck-Capability`, and an
   **`OPTIONS` handler that returns 204 before any media/signalling handler runs** (so a preflight
   never creates an engine consumer). The loopback `Host`/`Origin`/`Sec-Fetch-Site` middleware checks
   stay unchanged and must still run for the preflight.
3. ICE mDNS wildcard sockets disabled (or explicitly accepted) so loopback-only remains true.
4. Keep the ffmpeg module **out** of the 1.0 media path (no G.711→AAC, no H.265→H.264) unless a new
   ADR re-introduces it with measurements.
5. Stream ids opaque; engine-side validation of registered stream ids only (no renderer-supplied
   URLs/sources), per C01 D2/D3.
6. Media endpoints keep token enforcement even if a future proxy is introduced (defence in depth);
   there is **no proxy verifier in 1.0** (§3.8.6, §4 #13).
7. The `X-CamDeck-Capability` request header and the 401/403 contract must be covered by C10 tests
   (valid/expired/tampered/wrong-stream/preflight) and mirrored by the C08 integration test (B9).

### 5.5 Logging / telemetry constraints

- Player errors and stats may be logged locally, redacted: stream ids are app-internal; capability
  tokens, URLs with credentials, camera DIDs/UIDs and real media must not appear. Token strings must
  never reach `Display`/`Debug`/logs/telemetry; `expose_token()` is used only at header construction.
  C14 evidence is de-identified.
- No telemetry/analytics. Stats travel over the §5.1 `report_player_stats` control command into the
  Rust core; C08 must provide a **dev-only** local export (feature-gated, never shipped) that writes
  `PlaybackStats` JSON/JSONL to a chosen local file for C14 — not a new endpoint and not a new
  command outside the closed §5.1 inventory.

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
| T7 | Reconnect / resilience | 10 s network drop, camera reboot, engine restart; recovery first frame; fresh token per reopen | ≤ 10 s p50, ≤ 30 s p95, 5/5 trials, no orphan, no crash, every reopen carries a freshly minted token | 1.0 | plan D5 |
| T8 | Audio / mute | default muted (no audio consumer), unmute latency, energy, A/V drift | mute default true; audible within 1 s; drift ≤ 500 ms at 1-up; mute survives switch | 1.0 | plan D6 |
| T9 | H.265 / HEVC | OS extension presence, `isTypeSupported`, first frame, fps, drops | if supported: ≥ 25 fps, drops ≤ 5 %; if (a)/(b)/(c) fails: explicit unsupported/degraded UI with reason, no black tile/crash, no retry storm | H.265 claim | plan D7 |
| T10 | PTZ / dual-lens | command ack, visible motion, lens switch to first frame | ≤ 1 s ack, ≤ 2 s motion, lens switch ≤ 2 s | 1.0 | plan D8/D9 |
| T11 | Snapshot | file latency, resolution, validity | ≤ 1 s, native resolution, valid JPEG; 1-up and 9-up | 1.0 | plan D10 |
| T12 | Recording | 10 min MP4 validity, playback, duration | ffprobe-valid, duration ±1 s, playable, non-zero; H.265 recording explicitly documented | 1.0 | plan D11 |
| T13 | SD timeline / seek / speeds | timeline load, seek→frame, 1x/4x/16x, position drift | timeline ≤ 2 s; seek ≤ 3 s p95; speeds work; drift ≤ 2 s/60 s at 1x | 1.0 | plan D12 |
| T14 | 24 h soak | RSS/CPU trend, crashes, orphans, fd/handle trend | RSS24h ≤ 1.25× RSS1h; no sustained > 5 MB/h growth; 0 crashes, 0 orphans | 1.0 | plan D14 |
| T15 | macOS arm64 runtime | WKWebView codec probe, 1/4/9 H.264, audio, engine run, DMG size | full matrix recorded; no claim until H.264 live passes same T2–T5 on macOS; DMG ≤ 20 MB | macOS claim | plan D15 |
| T16 | Security-relevant egress during playback | external endpoints during a 30 min session (IPv4+IPv6), STUN/TURN absence, no telemetry | only required Xiaomi endpoints + loopback; no external STUN/TURN; no analytics | 1.0 | plan D16 |
| T17 | Bundled installer size | full installer (app + engine), DMG | Windows ≤ 15 MB, macOS ≤ 20 MB (system WebView/WebKit excluded) | size claim | plan D17 |
| T18 | Fallback trigger and switch (C04-R03) | fault injection for each §3.3 trigger: `sourceopen` timeout, `addSourceBuffer` failure, append/quota failure, fMP4 HTTP 5xx, no first frame with an active engine consumer | exactly one `FellBack {from:mse,to:webrtc,reason:<injected>}` per open, fallback first frame within T3 envelope, no second fallback, no orphan consumer, 5/5 per trigger; a 401/403 must NOT fall back | fallback claim | plan D2b (C08 fault-injection run, repeated on device) |
| T19 | Multi-unmute 1/4/9 (C04-R09) | per-tile WebRTC audio consumer count, app/engine CPU delta, energy/dropouts, per-tile A/V drift | consumer count = unmuted tiles (no leaks/duplicates), every tile energy > 0, no dropout > 0.5 s in 60 s, per-tile drift ≤ 500 ms at 1-up, mute independence | multi-unmute claim | plan D6 |
| T20 | Reconnect after capability TTL (C04-R10) | dev short-TTL build: wait past TTL, drop network/engine, reopen; also expired token on a new request (negative) | reopen obtains a fresh token and plays; expired-token request rejected 401 and triggers exactly one refresh, no retry loop; no CapabilityExpired loop; 5/5 | reconnect/token claim | plan D5 |

Additional mandatory recording (not a threshold): HEVC extension presence/version per machine;
codec profile/level actually emitted by each camera model; audio codec/sample rate per model;
window/session/OS build; GPU model and driver; WebView2 runtime version; the runtime app port,
engine port, control-API inventory, CSP **source list** and window-creation-order/navigation assertions
used during the run. B9 (production integration, incl. `/api/ipc` vs Tauri-invoke denial, control-API
hardening, polled directives with backlog/sequence checks, preflighted capability request, **exact
final CSP source list + cross-port CSP-block**, window-after-server order, fixture drift, navigation
pinning) is a **C08 acceptance test**, not a C14 device test; its synthetic evidence must be attached
to the C14 pack as a precondition.

---

## 7. Gate outcome

### 7.1 Status

**PROVISIONAL — architecture approved for implementation, release NOT approved.**

This ADR freezes the player path so C07/C08 can build against it and C10 has a target contract. It
does **not** approve a release, does not claim feature parity, and does not claim any real-device or
macOS capability. The evidence gap is environmental (no camera, no account, no macOS hardware, no
24 h run), not a reason to stall implementation; it is a reason to keep every claim conditional.

Repair rounds 1–2 (C04-R01…R10, C04-R2-01…R2-04) made the record buildable; repair round 3 aligned
it with the implemented C07 shell (same-origin control API `POST /api/ipc`, empty Tauri capabilities,
16-command inventory, polled directives, window order, hardening, residual risk); **lead-approved
repair round 4** fixes the three precision gaps from review r4: both measured C07 CSP deviations and
the exact final CSP source list/B9 cross-port assertion, the exact C07 wire fields with the contract
files as source of truth plus the fixture drift test, and the full `events_poll`
sequence/queue/overflow/no-silent-loss contract. The unchanged parts are the engine-media
CORS/preflight contract, token lifecycle, fallback/multi-unmute evidence items and provenance fixes.
None of this converts an unmeasured item into a measured one: B9 and B13–B15 remain BLOCKED until
C08/C14 produce their evidence. The outcome line is unchanged.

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
| B9 | Product integration route: loopback UI + same-origin control API (`POST /api/ipc`, empty Tauri capabilities) + programmatic window-after-server order + exact-origin engine CORS/preflight with `X-CamDeck-Capability` + establish-only tokens + **exact final CSP source list** (no wildcard, no IPC origin) + navigation pinning + polled directives | C03 used test-only `api.origin: "*"`, sent no capability header and had no control API; C07's shell CSP is interim (loopback wildcards + `ipc.localhost`) and C07 defers narrowing to C08; C10 token/CORS layer and C08's supervisor/player extension do not exist yet | C08 integration test with synthetic media and the production shell: `/api/ipc` works from the loopback page while `__TAURI_INTERNALS__.invoke` is denied; foreign Origin/cross-site 403, exact Host, POST/JSON/64 KiB/allowlist/typed errors; Tauri capability set empty; config has no auto-created window; **emitted CSP source list equals the frozen §3.8.1 list and a `fetch` to a different loopback port is CSP-blocked** (not merely zero violations); C07↔C08 contract fixture drift test (`apps/web/tests/fixtures/ipc_contract.json` + `ipc_contract.rs` + `ipc-contract.spec.ts`) passes for the extended inventory; preflight with `X-CamDeck-Capability` succeeds; navigation to another loopback port blocked; `engine_status`/`events_poll` directives work with **backlog/overflow + sequence-continuity assertions for all three event kinds** (terminal stickiness, truncation cursor, resync-on-gap); then C14 confirm on device |
| B10 | Fully bundled installer/DMG size vs targets | app-only MSI measured; engine sidecar excluded | C10/C11: bundle app + engine, measure Windows MSI/NSIS and macOS DMG, compare to 15/20 MB |
| B11 | Cloud event / doorbell HLS playback (VID-18/VID-19) | not part of C03; no decision yet | follow-up decision + synthetic HLS fixture; then C14 real doorbell event |
| B12 | 16-up grid feasibility (DESIGN) | not upstream, not measured; 6-decoder cap suggests risk | C14 exploratory 16-tile run; owner decides scope |
| B13 | Fallback trigger/switch and `FellBack` evidence (C04-R03) | only the WebRTC transport was measured; no transition/fault-injection evidence exists | C08 fault-injection run for each §3.3 trigger (T18); C14 repeats the switch on device |
| B14 | Multi-unmute 4/9 consumer count, CPU and per-tile A/V sync (C04-R09) | D6 unmutes one tile; cost/sync unmeasured and currently unconstrained | C14 D6 multi-unmute measurements (T19); if they fail, C07 restricts concurrent unmute |
| B15 | Reconnect after capability-token TTL, expiry rejection and one-refresh behaviour (C04-R10) | no C08/C14 test covers token expiry across reconnect | C08 token-lifecycle tests + C14 D5 short-TTL reconnect scenario (T20) |

### 7.3 Non-claims

- No "verified"/"release-ready"/"parity" statement for any player feature on real hardware.
- The MSI size target is **not** declared met for the full product (§1.2).
- H.265 is **not** claimed supported; it is conditional and currently fails the real-time floor on the
  only host measured.
- The WebRTC fallback is **not** claimed "validated": only its transport was measured; the trigger,
  one-fallback bound and switch are unmeasured (B13/T18).
- Multi-unmute is **not** claimed; only single-tile audio was measured (B14/T19).
- Token expiry across reconnect is **not** claimed tested (B15/T20).
- The production control API (C08 supervisor/player extension), the **exact final CSP source list**
  (C07's interim wildcard CSP is not production), the C07↔C08 contract-fixture drift, the
  `events_poll` backlog/sequence contract, the polled directive channel and window-creation order are
  **not** claimed verified until C08's B9 evidence exists; the C07 control-API shell check proves the
  C07 command set only, not the player integration or production CSP.
- macOS is **not** claimed supported in any form.
- The C03 numbers describe one Windows host with synthetic 640x360 media in an active RDP session;
  they are not a product performance guarantee.

---

## 8. Consequences and review triggers

- **C07** builds UI against the frozen transport/per-codec policy: per-tile mute default, explicit
  unsupported/degraded states (no infinite spinner), 1/4/9 layouts, no 16-up claim. It already
  implements the 16-command same-origin control API exactly as §5.1 and the polling path
  (`engine_status`); C08 extends that API but must not add a second channel or change the frozen
  commands' semantics. Fullscreen uses the `window_set_fullscreen` command; `snapshot_dir_pick` is the
  native picker command and `settings_set` validates its path. Multi-unmute UI is gated on T19 (if C14
  fails, C07 restricts concurrent unmute and that change is recorded). The 16-layout is implemented
  and shown only as an explicitly labelled experimental/deferred layout (placeholders, no live claim);
  it must not claim capacity, and enabling live 16-up requires Q1 + C14 + an ADR update (§3.6).
- **C08** extends the same-origin control API with its recorded supervisor/player inventory
  (`engine_start/stop`, stream open/close/reconnect, snapshot, PTZ, dual-lens, `events_poll`) and
  implements `PlayerBackend` (§5.1), the renderer modules (§5.2), the loopback asset/control server and
  its **exact final CSP source list** (no wildcard, no Tauri IPC origin), the programmatic
  window-after-server order, the empty Tauri capability set, the polled directive channel and the
  capability-token hand-off
  (`issue_capability`). It must land the C08 tests behind B9: `/api/ipc` works from the loopback page
  while `__TAURI_INTERNALS__.invoke` is denied; control-API hardening (foreign Origin/cross-site 403,
  exact Host, POST/JSON/64 KiB/allowlist, typed errors, unknown command denied); the emitted CSP
  source list equals §3.8.1 and a fetch to a different loopback port is CSP-blocked; config has no
  auto-created window; `OPTIONS` preflight with `X-CamDeck-Capability` succeeds on the engine media
  endpoints; the C07↔C08 fixture drift test passes; `events_poll` backlog/overflow + sequence
  continuity pass; navigation pinned to the runtime port; plus the token-lifecycle (T20) and fallback
  fault-injection (T18) suites. Its first acceptance test remains the production integration route (B9).
- **C10** implements the token verifier (establishment-only, `X-CamDeck-Capability`, 401/403) and the
  exact-origin CORS/preflight contract on `/api/stream.mp4` and `/api/webrtc`, plus the mDNS fix;
  keeps ffmpeg out of the media path; engine trimming must not remove the fMP4 consumer or the WebRTC
  signalling endpoint used here.
- **C11** measures the fully bundled installer and reproduces the NSIS build; adds Tauri/Vue licences
  to `THIRD_PARTY_NOTICES.txt`; no GPL binary in the product.
- **C14** executes `docs/decisions/player-device-test-plan.md` (including D2b fallback switch, D5
  short-TTL reconnect, D6 multi-unmute) and attaches B9's synthetic integration evidence as a
  precondition; its report is the input to C15/1.0.
- Reopen this ADR (new decision, not silent drift) if any of these occur: C14 shows H.265 unusable on
  target hardware; SD seek/cloud-event playback cannot be delivered over MSE/WebRTC; the 9-up cap
  persists on target hardware; the fully bundled installer cannot meet the size target **without**
  cutting required functionality; macOS WebKit fails the codec matrix; the same-origin control API
  proves insufficient (e.g. a second authenticated channel or an app-instance secret is demanded by a
  security review — new ADR update); a media reverse proxy becomes necessary (same condition); or a
  real-device security review requires a native decoder for a security reason.

---

## Appendix A — Evidence index used by this ADR

| Claim group | Evidence |
|---|---|
| C03 playback/reps/origin/HEVC/audio/grid | `<EVID>/C03/headless/{summary.json,10_headless_probe.json,11_headless_probe_sink.json,20/21/22_headless_grid_*.json,06_audio_volumedetect.*,07_origin_probe.*,00_environment.json}` |
| C03 real-shell numbers | `<EVID>/C03/tauri-shell/{summary.json,70_tauri_shell.json,71_tauri_shell_bundled.json,71_tauri_shell_loopback.json,72_*.png,99_cleanup.json}` |
| C03 provenance/review | `docs/poc/tauri-player-report.md` §13; `<EVID>/C03-review/review-verdict.json` (head `45578e1`, base `48d101a`; diff ranges in §1.6); `git diff --stat 0df1808..25100ef` (4 files) and `25100ef..45578e1` (1 file, 2 lines) recorded by C04 |
| C03 installer | `<EVID>/C03/installer_verification.txt` |
| C03 review (technical) | `<EVID>/C03-review/review-verdict.json` (+ `review-verdict-r1/r2/r3`, `engine_origin_probe.json`) |
| C02 engine build/size/loopback/findings | `<EVID>/C02/{06_build_matrix.json,05_provenance_*.json,40_network_sockets.json,60_metrics.json,21_webrtc_*_answer.sdp,summary.json}`; `docs/engine/poc-report.md` |
| C02 review | `<EVID>/C02-review/review-verdict.json` |
| Upstream size/licence/feature facts | `docs/upstream/{inventory.md,licensing.md,feature-matrix.tsv,protocol-endpoints.md,release-artifacts.md,unconfirmed.md}` |
| Security contract | `docs/security/credentials.md`, `docs/adr/0002-secret-store-and-sidecar-ipc.md` |
| C03 report (in repo) | `docs/poc/tauri-player-report.md` |
| Tauri origin/ACL fact (C04-R01) | `poc/tauri-player/web/src/config.ts:11-20`, `poc/tauri-player/src-tauri/capabilities/default.json`, `poc/tauri-player/src-tauri/tauri.conf.json`; installed crate source `tauri 2.13.0 src/webview/mod.rs` (`is_local_url`/`Origin::Remote`; `!is_local` forces the ACL check) and `tauri-utils 2.11.0 acl/resolved.rs` (`ExecutionContext::Remote`); window order `tauri 2.13.0 src/app.rs` (`fn setup`: `create:true` config windows built before the user setup closure) |
| **C07 implemented control channel (round-3 alignment; CSP caveat round 4)** | C07 branch `task/c07-ui`, head `d80d3c5`: `apps/desktop/src-tauri/src/server/mod.rs` (loopback asset+control server, `CONTROL_PATH = /api/ipc`, exact Host/Origin/cross-site checks, POST+JSON, `MAX_CONTROL_BODY = 64 KiB`, asset allowlist, no CORS), `src/ipc/mod.rs` + `src/ipc/types.rs` (Rust payload source of truth: `COMMANDS` = the 16 frozen names, camelCase fields, `IpcError` typed codes, `deny_unknown_fields` on `Layout`/`Settings`/`PlayerStats`), `apps/web/src/ipc/types.ts` + `validate.ts` + `apps/web/tests/fixtures/ipc_contract.json` (TS mirror/fixture), `tests/ipc_contract.rs` + `apps/web/tests/ipc-contract.spec.ts` (drift tests), `tauri.conf.json` (`app.security.capabilities: []`, `app.windows: []`), `docs/ui/design.md` §2 (channel decision); real-shell evidence `<EVID>/C07/shell/shell-check.json` (22/22: `/api/ipc` works, `__TAURI_INTERNALS__.invoke` denied, foreign Origin 403, navigation blocked, shutdown/teardown clean). **CSP caveat:** the same shell check ran with C07's **interim** CSP `media-src 'self' blob: http://127.0.0.1:*` / `connect-src 'self' http://127.0.0.1:* http://ipc.localhost`; `<EVID>/C07/verification.md` ("Deferred to C08": *CSP narrowing of media/connect origins*) hands the narrowing to C08, so 22/22 does **not** prove the production CSP of §3.8.1 |
| Engine CORS/preflight facts (C04-R02) | pinned engine source `<EVID>/C02-review/r3/build-pinned/source/internal/api/api.go` (`Origin == "*"` → `middlewareCORS`, ACAH `Authorization, Content-Type`), `internal/mp4/mp4.go` (`api/stream.mp4` handler is method-agnostic), `internal/webrtc/server.go` (`OPTIONS → 204`) |
| C04 reviews (repair provenance) | `<EVID>/C04-review/{review-verdict.json,review-verdict-r2.json,review-verdict-r3.json,review-verdict-r4.json}`; Appendix C below |

## Appendix B — Reuse/reproduction note

The C03 harness (`scripts/poc/c03_measure.mjs`, `poc/tauri-player/`) is the reference for a C14
real-device runner: reuse its in-page measurement primitives (`requestVideoFrameCallback` frame
counter, `getVideoPlaybackQuality`, `RTCPeerConnection.getStats` audio energy), its process-tree
sampler and its sink/JSON schema. Do **not** reuse its synthetic RTSP camera fixtures for the
real-device run; C14 must drive the production engine config with a real camera/account. The PoC app
under `poc/` is not the product app and must not be shipped (ADR-0001 §7).

## Appendix C — Repair rounds 1–4: finding disposition

Round-3 note: the implemented C07 shell chose C04-R01 **option b** — the same-origin loopback
control API — and this ADR now freezes it (§3.8.3/§5.1). The round-1/round-2 capability,
AppManifest and permission-id text below is retained as **historical rationale only**; it is
superseded by the same-origin control-API contract (no Tauri capability, no AppManifest, no
permission ids, no Tauri IPC origin in CSP, no SSE/WebSocket).

Round-4 note: the C07 22/22 shell check ran with an **interim** CSP
(`http://127.0.0.1:*` in `connect-src`/`media-src` plus `http://ipc.localhost`), not the production
CSP; §3.8.1 and Appendix A record both deviations and require C08/B9 to assert the exact final source
list and cross-port blocking. The round-4 table below is authoritative on CSP, wire payloads and the
`events_poll` contract.

Review r1 head `a678e712…` (verdict FAIL, `c04-high-review-r1`); this revision does not change the
frozen transport decision, any measurement number, or the PROVISIONAL gate outcome.

| Finding | Fix in this revision |
|---|---|
| C04-R01 (high) renderer→core channel not buildable / CSP ownership / nav pinning | §3.8.3 freezes a runtime-generated, exact-origin remote Tauri capability (`CapabilityBuilder`, `local(false)`, `window("main")`, closed allowlist; `build.rs` app manifest) with the remote-origin ACL rationale and residual risks; §3.8.1 makes the loopback asset server the CSP owner; §3.8 point 3 pins navigation to scheme+host+port; §5.1 freezes the bridge command set; §5.2/§5.3/§8 give C07/C08 consequences; B9 updated. |
| C04-R02 (medium) same-site≠CORS; header/preflight undefined | §3.8.2 and §5.4.1/2 freeze `X-CamDeck-Capability`, exact-origin ACAO, `OPTIONS→204` before media/signalling handlers, ACAH membership on `/api/stream.mp4` and `/api/webrtc`, unchanged loopback middleware; §5.2 renderer preflight; B9/C08 preflight test added; §2.6 notes C03 never exercised it. |
| C04-R03 (medium) fallback "validated" overstated | §3.3 now separates measured WebRTC transport from unmeasured trigger/switch /`FellBack`; §2.10 item 12; §5.1 `FellBack` event + T18 fault-injection; device plan D2b added; B13. |
| C04-R04 (medium) proxy latitude not security-contract-preserving | §3.8.6 removes the proxy from 1.0 and states the constraints a future proxy must meet; §4 #13 records the rejection; §5.4.6 keeps engine-side token enforcement as defence in depth; B9 covers the direct-engine variant only. |
| C04-R05 (low) exe "same artifact" | §2.8 gives both hashes (build-tree `1e062171…` in the shell run, MSI-installed distributed `505027A1…`), same 3,794,432 B, bundler repack reason. |
| C04-R06 (low) H.265 gate (b) undefined | §3.4 failure clause covers (a),(b),(c); (b) produces terminal `FirstFrameTimeout` on the unsupported/degraded path (no retry, no transcode); §5.1 reason enum and §5.1/5.2 error classes; T9 aligned. |
| C04-R07 (low) provenance conflated | §1.6 states the measured working tree = repaired harness, `0df1808..25100ef` = 4 files (+710/−213) and `25100ef..45578e1` = docs-only (1 file, 2 lines); cites report §13 and review evidence. |
| C04-R08 (low) VID-19 omitted | §1.1 and §3.7 add VID-19 (Cloud HLS proxy for libmpv), tied to VID-18/Q7; the "every player-dependent feature" sentence now names VID-01…VID-19. |
| C04-R09 (low) multi-unmute unmeasured/unconstrained | §3.3/§3.4/§5.1 freeze multi-unmute permitted with one consumer per unmuted tile, §2.10 item 13, T19/D6 multi-unmute measurement, and a C07 restriction fallback if C14 fails; B14; Q6 updated. |
| C04-R10 (low) token lifecycle undefined | §3.2 freezes establishment-only verification, `refresh_capability` = next request only, fresh token per reconnect, 401/403 contract, one-refresh rule and logout close-semantics; §5.4.1 C10 semantics; T20/D5 short-TTL scenario and C08 tests; B15; §2.10 item 14. |

### Repair round 2: C04-R2-01…R2-04 disposition

Review r2 head `fc758bb…` (verdict FAIL, `c04-high-review-r2`) found four issues introduced by the
round-1 R01 repair plus one alignment note. This revision does not change any measurement or the gate
outcome.

| Finding | Fix in this revision |
|---|---|
| C04-R2-01 (high) closed renderer command set contradicts C07; reverse path unspecified; dialog decision missing | §5.1 now freezes the **complete** renderer command inventory: C07 `device_list`, `layout_get/set`, `settings_get/set`, `about_info`, `snapshot_dir_pick`, `engine_status`, `shutdown` + C08 `player_open/close/set_muted/refresh_capability/report_stats`; the single runtime capability includes every generated permission plus `core:event:allow-listen/allow-unlisten`; a second capability is explicitly unnecessary (same window/page/trust domain). §3.8.3 freezes the core→renderer event contract (`engine-status`, `player-directive` with Close/SetMuted/RefreshCapability, `session-revoked`). `snapshot_dir_pick` is decided as an app-owned native picker (**no dialog plugin**, no `dialog:*` permission in 1.0); a plugin would need an explicit capability/ADR update. §8 C07/C08 consequences, the AppManifest list and B9 updated to one contract. **Superseded by round 3:** C07 now implements `account_switch`/`account_logout` and the same-origin control API (no capability/AppManifest); the round-3 table below is authoritative. |
| C04-R2-02 (medium) underscore permission ids invalid/panic | §3.8.3 and §5.1 use the generated hyphenated identifiers (`allow-device-list`, `allow-layout-get`, …, `allow-player-open`, `allow-player-report-stats`) and cite the tauri-utils `allow-{command.replace('_','-')}` rule and the ACL identifier charset; the AppManifest list is the single source. B9 adds a C08 smoke test: construct the capability (no panic), `add_capability`, invoke inventory commands from the loopback page (allowed), assert an unlisted command denied. |
| C04-R2-03 (low) config-window creation precedes capability | §3.8.3/§5.3 freeze the implementation constraint: `tauri.conf.json` `app.windows` empty (or `create:false`); main window created programmatically only after port bind + asset server + `add_capability`; cites Tauri setup order (`create:true` config windows built before the user setup closure). B9 asserts the config constraint and that the first page load can invoke. |
| C04-R2-04 (low) CSP blocks Tauri IPC first fetch | §3.8.1/§3.8.3/roll-up and §5.3 now include the Tauri IPC origin in `connect-src` (`http://ipc.localhost` Windows default; `https://ipc.localhost` only if the https scheme is enabled; `ipc:` on macOS/WKWebView) while keeping exact app/engine origins and no port wildcard; the `window.ipc.postMessage` fallback is explicitly **not** the contract, and B9 asserts zero CSP violation/no fallback on a real invoke. |
| C07 16-up alignment (note) | §3.6 froze that C07 may implement the 16-layout code behind a disabled-by-default `deferred_16_grid` flag; **superseded by round 3**: the implemented C07 UI has no flag and instead shows the 16 layout with a fork-only badge and an explicit deferred/experimental notice + placeholders (no live 16-up claim). Round-3 alignment below is authoritative. |

### Repair round 3: C07 implemented-channel alignment (pre-final-review)

The C07 implementation landed (`task/c07-ui`, head `d80d3c5`) and chose C04-R01 option b: the
same-origin loopback control API with an empty Tauri capability set. The ADR was reconciled to the
implemented, measured channel; no measurement or gate outcome changed.

| Change | Where |
|---|---|
| Freeze `POST /api/ipc` on the UI origin as the renderer→core channel: JSON envelope, typed `IpcError` codes, exact `Host`/Origin/cross-site checks, POST+`application/json`, 64 KiB body, command allowlist, no CORS headers; assets GET/HEAD allowlist; `capabilities: []`; `__TAURI_INTERNALS__.invoke` denied (C07 shell check 22/22) | §3.8.3, §5.1, §5.2, §5.3 |
| Freeze the 16-command C07 inventory (`app_origin`, `about_info`, `device_list`, `device_reconnect`, `account_switch`, `account_logout`, `engine_status`, `layout_get/set`, `settings_get/set`, `snapshot_dir_pick`, `window_set_fullscreen`, `shutdown`, `issue_capability`, `report_player_stats`) with payloads/validation; C08's supervisor/player lifecycle commands are a recorded inventory extension on the same API | §5.1 |
| Delete the Tauri remote-capability/AppManifest/permission-id recipe and the R2-02 hyphenated-id contract (historical rationale only); remove the Tauri IPC origin from the CSP contract (no Tauri IPC is used; `connect-src 'self'` + exact engine origin) | §3.8.1, §3.8.3, §4 #14–#18, §5.1, Appendix A |
| Define the reverse path as **polling** (C07 already polls `engine_status`; C08 adds `events_poll` in its inventory extension) with `engine-status`/`player-directive`/`session-revoked` payloads; SSE/WebSocket rejected for 1.0 | §3.8.3, §5.1, §4 #18 |
| Record the residual risk of the unauthenticated loopback control API (same-user non-browser process can call allowlisted commands / mint per-stream tokens; browser-origin attacks blocked by Origin/Host/JSON/no-CORS) and decide that an app-instance secret is **not warranted for 1.0** (a renderer-delivered secret is readable by the same same-user adversary); C14 review may reopen | §3.8.3 |
| Keep window-creation order and navigation pinning; B9 and the device plan now assert `/api/ipc` same-origin works, Tauri `invoke` denied, foreign Origin/cross-site 403, exact Host, typed envelope/limits, engine media preflight, and navigation pinning. (Round-3's "no CSP violation" was under the interim C07 CSP; **round 4 replaces it with the exact-source-list + cross-port-block assertion**.) | §3.8.3, §5.3, §7.2 B9, plan D0.6/§2.2/§3.1 |
| Align 16-up with the implemented C07 presentation: shown only as explicitly labelled experimental/deferred placeholders; no capacity claim; live 16-up still requires Q1 + C14 + ADR update | §3.6, §8, plan D4, Q1 |

### Repair round 4 (lead-approved, after review r4): C04-R4-01/R4-02/R4-04

Review r4 (`c04-high-review-r4-final`, head `9cc6ac9…`) FAILed with three ADR precision findings and
one C08-brief finding; the lead fixed the C08 brief outside this ADR and authorized this one
additional repair round. No measurement, channel decision, 16-up deferral or gate outcome changed.

| Finding | Fix in this revision |
|---|---|
| C04-R4-01 (medium) C07-shell CSP deviations understated; B9 could pass a wildcard CSP | §3.8.1 now records **both** measured C07 deviations — `media-src 'self' blob: http://127.0.0.1:*` and `connect-src 'self' http://127.0.0.1:* http://ipc.localhost` — and cites `<EVID>/C07/verification.md` ("Deferred to C08": CSP narrowing). It freezes the exact production source list (`'self'`, `blob:`, exact app origin, exact engine origin; no wildcard, no IPC origin) and requires C08 to emit it; C07's data-URI favicon must move to the served `/favicon.svg`. The roll-up and §5.3 repeat it; B9 now asserts the emitted CSP **source list** and that a `fetch` to a different loopback port is CSP-blocked (not merely zero console violations). Appendix A marks the C07 22/22 shell check as proving the interim CSP only; plan D0.6/§2.2/§3.1 carry the same assertions. |
| C04-R4-02 (medium) inventory payload table not the C07 wire contract | §5.1 now names `apps/desktop/src-tauri/src/ipc/types.rs` + `apps/web/src/ipc/types.ts`/`validate.ts` + `apps/web/tests/fixtures/ipc_contract.json` as the single source of truth (camelCase fields, snake_case enums, `deny_unknown_fields`), cites the drift tests `tests/ipc_contract.rs` + `apps/web/tests/ipc-contract.spec.ts`, and corrects the rows: `CapabilityGrant {streamId, scope, token, expiresAtMs}`, `Layout {grid, slots, fullscreenSlot}`, `DeviceList`/`Settings`/`Account`/`Device`/`AboutInfo` exact field summaries, `report_player_stats {stats: PlayerStats}`. B9/plan add the C07↔C08 fixture drift test for the extended inventory. |
| C04-R4-04 (medium) `events_poll` 64 KiB bound lacks sequence/overflow semantics | §5.1 freezes the full wire schema (`events[{seq, kind, payload}]`, `nextSeq`, `resyncRequired`, `oldestSeq`), per-app monotonic `seq`, max 64 events and 64 KiB per response, event-boundary truncation, cursor-as-ack, 256-entry queue with non-terminal coalescing, sticky terminal directives (`session-revoked`, `Close`), gap/too-old/ahead cursor handling with mandatory resync, and the no-silent-loss rule; §3.8.3 points at §5.1. B9/plan add the backlog/overflow test and sequence-continuity assertions for all three event kinds. |
| C04-R4-03 (high) C08 brief conflicts (live 16-up, `session_capability`, missing `events_poll`) | **Out of scope for C04**: the lead fixed `.agent-local/briefs/C08.md` (1/4/9 live, 16 placeholder-only, single `issue_capability` token path, `events_poll` included). The ADR already freezes those semantics; no ADR edit was made for this finding. |

---

## Amendment 1 — owner-authorized 2026-12-08: 9-up transport mix

**Status: approved by the project owner.** This amendment changes no measurement and no other frozen
decision; it closes the open product question recorded in §2.4 and §3.6.

| Item | Decision |
|---|---|
| 1-up / 4-up grid | **All MSE.** Unchanged. |
| 9-up grid | **5 × MSE + 4 × WebRTC** (the overflow tiles use the permitted single WebRTC transport; audio-only PCMA rules in §3.4 are unchanged, mute default holds). |
| Why | The WebView2 **per-origin connection cap is 6** (measured: 12 concurrent `/api/stream.mp4` → 6 answered, 6 queued indefinitely). The renderer reserves ≤5 live MSE connections per engine origin so that WebRTC signalling (`POST /api/webrtc`) is never starved. An all-MSE 9-up grid is therefore **not reachable** in WebView2 under the frozen unbounded-GET stream contract; the alternatives (WebSocket MSE in the engine, or a media proxy) are rejected by §4 #13/#14. |
| What it is not | Not a capacity claim, not a parity claim, and not a relaxation of any security property: the same exact-origin CORS, CSP source list, `issue_capability`-only token path, and `events_poll` contract apply to both transports. |
| Still open | The C03 "~6 concurrent decoder" observation is now explained by the connection cap for the **transport** question, but the **decode** cost of 9 simultaneous streams (GPU/CPU on target hardware) is still unmeasured; **C14** must verify it on real hardware, and the 16-up grid stays deferred/placeholder-only (§3.6, §8, Q1). |
