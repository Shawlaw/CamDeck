# ADR-0004 — Player architecture: MSE H.264 primary, WebRTC H.264 fallback, no native/mpv backend

- Status: **PROVISIONAL — architecture approved for implementation, release NOT approved**
- Date: 2026-12-07
- Task: C04 (high gate; consumed by C07, C08, C10, C11, C14)
- Branch: `task/c04-player-decision`; base `31506bd2d7aa45cb7a58b087204e6bf95f1a944d` (the C04
  branch base; `main` has since advanced through docs-hygiene commits with no C04 code impact)
- Related: ADR-0001 (workspace layout; `PlayerBackend` belongs to `crates/player`), ADR-0002
  (secret store + sidecar IPC; session key, signed control API, per-stream capability tokens)
- Review history: high-tier review r1 (`c04-high-review-r1`, head `a678e712…`) returned **FAIL**
  with findings C04-R01…R10; repair round 1 (`fc758bb…`) addressed all ten. Review r2
  (`c04-high-review-r2`, head `fc758bb…`) returned **FAIL** with four new findings C04-R2-01…R2-04
  introduced by the R01 buildability fix; repair round 2 (this revision) addresses them and the
  C07 16-up alignment note, without changing the frozen transport decision, any measurement number
  or the PROVISIONAL outcome. The finding-to-fix maps are in Appendix C. A new independent review is
  required for the repaired head; a review PASS covers that commit only and does not authorize a
  merge, a release or a parity claim.
- Inputs: `docs/upstream/{inventory,licensing,feature-matrix,protocol-endpoints,release-artifacts}.md`,
  `docs/engine/poc-report.md` (C02), `docs/poc/tauri-player-report.md` (C03), task-pack
  `DESIGN.md` / `SECURITY.md`, and the raw evidence packs.
- Evidence roots (gitignored, outside this worktree; `<repo>` = the main repository checkout):
  - C02: `<repo>/.agent-local/evidence/C02/` — reviewed PASS
    (`C02-review/review-verdict.json`, head `09e9da8e10ea542ab2593072b58f86a7df2f6e2a`)
  - C03: `<repo>/.agent-local/evidence/C03/` — reviewed PASS
    (`C03-review/review-verdict.json`, head `45578e17664e8cd9633acbc79c14e99c48662e2f`)
  - C01: `<repo>/.agent-local/evidence/C01/` — reviewed PASS (`c01-review-r3`)
  - C04: `<repo>/.agent-local/evidence/C04-review/review-verdict.json` (review r1, FAIL)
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
15. The **production integration/auth path**: loopback UI + runtime remote Tauri capability with the
    complete §5.1 command inventory + core→renderer event channel + programmatic window creation
    order + exact-origin CORS + `OPTIONS` preflight carrying the capability header + establish-only
    token checks + Tauri IPC transport under the asset-server CSP. C03 used the test-only wildcard
    CORS, no capability header, no remote capability and no IPC path (§2.6, §3.8; B9, C08).
16. The **production CSP and navigation pinning**: the asset-server-owned CSP for the served UI (with
    the exact runtime app/engine origins **and the Tauri IPC origin**, no port wildcard), the
    runtime-port-pinned navigation lock, and the absence of a CSP-blocked IPC fetch/`postMessage`
    fallback (§3.8; B9, C08).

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

No PoC was re-run, no code or evidence file was modified by C04. Repair round 2 did not add or change
any measurement; its buildability facts (permission-id generation, window-creation order, IPC
origin/fallback, core-event permissions) were read from the installed Tauri 2.13.0 / tauri-utils 2.11.0
crate sources listed in Appendix A.

---

## 3. Decision

### 3.1 One-paragraph decision

**The Windows x64 desktop player is a WebView2 media renderer built on MSE (fMP4 over HTTP fetch +
`MediaSource`/`SourceBuffer`) for H.264 video, with one permitted fallback transport — WebRTC H.264 —
and WebRTC PCMA/PCMU audio-only consumers for unmuted tiles, muted by default. No native/mpv/AVPlayer
backend is used in 1.0. The WebView UI is served from a loopback HTTP origin (not the bundled
`tauri://` origin); the renderer reaches the engine's loopback media endpoints with a short-lived
per-stream capability token in the `X-CamDeck-Capability` header over an **exact-origin CORS +
`OPTIONS` preflight** contract, and it reaches the Rust core over a **runtime-generated, exact-origin
Tauri remote capability** limited to allowlisted app commands (no plugin permissions; no generic
IPC). The engine's loopback/origin/`Sec-Fetch-Site` middleware is never weakened; tokens are verified
at request/session establishment only, and a new request after TTL expiry needs a freshly minted
token. H.265 is conditionally supported only when the OS provides an HEVC decoder **and** first frame
**and** presentation rate meet the C14 floor; if any of those gates fails it is an explicit,
user-visible unsupported/degraded state, not a silent fallback and not a retry storm. An engine-side
AAC transcode is not part of the 1.0 audio path. This architecture is approved for implementation; it
is NOT a release approval (see §7).**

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
    token minted by the Rust core through the UI bridge (§5.1).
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
  alignment: C07 **may implement the 16-layout code**, but it must be behind a disabled-by-default
  `deferred_16_grid` flag (compile/runtime gate); 1.0 builds and the shipped UI must not expose or
  activate 16-up and must not claim it. Dev/C14 builds may enable the flag only for the exploratory
  D4 run. Enabling 16-up in a product build requires the Q1 owner decision, C14 evidence that 16
  concurrent decodes meet the acceptance matrix, and an ADR update — 16-up is deferred, not silently
  dropped.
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
named in points 2 and 3 are buildability requirements found by C04 review rounds 1 and 2
(C04-R01/R02/R2-01..R2-04).

1. **The desktop app serves its web UI from a loopback HTTP origin**, e.g.
   `http://127.0.0.1:<app_port>/`, instead of `tauri://localhost` / `http://tauri.localhost`.
   Tauri still bundles the assets and manages the window; the renderer URL is the loopback origin.
   The local server binds loopback only, validates `Host` (no DNS rebinding), uses a random port,
   serves only the app's own assets, and sends the security headers. **This server owns the CSP for
   the served UI** (`tauri.conf.json` CSP cannot apply to an external-origin page; it remains a
   defence only for any Tauri-local page). The CSP is generated per launch with the exact runtime app
   and engine origins **and the platform Tauri IPC origin** (`http://ipc.localhost` on Windows;
   `https://ipc.localhost` only if the https scheme is enabled; `ipc:` on macOS/WKWebView), with **no**
   `http://127.0.0.1:*` port wildcard, and delivered as a response header (plus a `<meta>` copy),
   together with `Cache-Control: no-store`, `X-Content-Type-Options: nosniff` and
   `Referrer-Policy: no-referrer`.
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
3. **The renderer reaches the Rust core over Tauri IPC, not over HTTP**, through a
   **runtime-generated, exact-origin remote capability**. This is required because Tauri 2 treats a
   `http://127.0.0.1:<port>` page as a remote origin (`is_local_url` recognizes only the Tauri custom
   protocol, `frontendDist`/`devUrl` URLs and registered custom protocols) and ACL-checks every app
   command from a remote origin; without a matching `remote` capability the invoke is rejected (the
   C03 PoC documented exactly this at `poc/tauri-player/web/src/config.ts:11-20`).
   **C04-R2-01/R2-02/R2-03/R2-04 freeze the buildable version of this route:**
   - **One capability, complete inventory.** The shell generates exactly one capability,
     `camdeck-main-loopback`, with `remote("http://127.0.0.1:<app_port>/*")`, `local(false)`,
     `window("main")`, the **generated permission for every command in the closed inventory of
     §5.1** (C07 shell commands + C08 player commands) and the core-event permissions
     `core:event:allow-listen` / `core:event:allow-unlisten`. A second capability is not needed
     because there is one page/window/trust domain; if a future second webview is added it gets its
     own capability and a new ADR entry.
   - **Permission identifiers are hyphenated.** tauri-utils 2.11 autogenerates app-command
     permissions as `allow-{command.replace('_','-')}` (`tauri-utils src/acl/build.rs`) and the ACL
     `Identifier` accepts only lowercase alphanumerics and hyphens, so the valid names are
     `allow-device-list`, `allow-layout-get`, `allow-layout-set`, `allow-settings-get`,
     `allow-settings-set`, `allow-about-info`, `allow-snapshot-dir-pick`, `allow-engine-status`,
     `allow-shutdown`, `allow-player-open`, `allow-player-close`, `allow-player-set-muted`,
     `allow-player-refresh-capability`, `allow-player-report-stats` — **not** underscore-separated
     command-permission names (the underscore is not a valid ACL identifier character and that form
     would panic in `CapabilityBuilder::permission`). The command
     functions are registered in `tauri_build::Attributes::new().app_manifest(
     AppManifest::new().commands(&["device_list", "layout_get", "layout_set", "settings_get",
     "settings_set", "about_info", "snapshot_dir_pick", "engine_status", "shutdown", "player_open",
     "player_close", "player_set_muted", "player_refresh_capability", "player_report_stats"]))`;
     C08 should derive the permission names from the same manifest list rather than duplicate string
     literals.
   - **Window-creation order is constrained.** Tauri 2.13's `app::setup` creates every
     `tauri.conf.json` window with `create: true` *before* the user setup closure runs, and
     `add_capability` is only available in that closure. The production config must therefore keep
     `app.windows` empty (or `create: false`), bind the app port and start the asset server, add the
     runtime capability, and only then create the `main` window programmatically. B9 must assert this
     order (config has no auto-created window; the first page load can invoke a command).
   - **IPC transport/CSP is explicit.** Tauri 2.13 delivers IPC by fetching
     `http://ipc.localhost/<cmd>` on Windows (or `ipc://localhost/<cmd>` on other platforms) and only
     falls back to `window.ipc.postMessage` when that fetch is blocked. The asset-server CSP must
     therefore allow the platform IPC origin in `connect-src` — `http://ipc.localhost` on Windows
     (the default HTTP scheme; `https://ipc.localhost` if the app enables the https scheme), the
     `ipc:` scheme on macOS/WKWebView — while keeping the exact app/engine origins and **no**
     loopback-port wildcard. The `postMessage` fallback is not the contract; B9 asserts zero CSP
     violations on a real invoke and fails if the fallback is taken.
   - **Permission/lifecycle smoke test (R2-02).** B9 must construct the capability (must not panic),
     call `add_capability`, create the window, invoke at least one C07 command and one player command
     from the loopback page (ACL-allowed), assert an unlisted command is denied, and subscribe/
     unsubscribe the event channel.
   - The static `capabilities/default.json` (`core:default`, `local: true`) stays local-only and
     grants no app command; the main window never loads a local origin. All renderer→core
     functionality is the runtime remote capability above.
   - The renderer must not rely on any other Tauri JS API; window/fullscreen handling is the DOM
     Fullscreen API plus native shell behaviour and the `shutdown` command (§5.1). There is no
     generic window-command passthrough.
   - Tokens cross IPC in memory only. The Tauri invoke key is injected into the webview by Tauri and
     is not present in HTML/HTTP, which is why this is preferred over a same-origin HTTP control
     surface (that alternative is rejected in §4).
   - **Navigation lock must pin the runtime port**: `on_navigation` parses the URL and allows only
     `http` + host `127.0.0.1` + port equal to the chosen app port; all other schemes, hosts, ports,
     redirects, subframes and `window.open` are blocked. A port-race where the bind fails is handled
     by failing closed and retrying on a new port (the capability is generated for the port actually
     bound).
   - **Reverse path (core→renderer events, C04-R2-01).** Rust core emits three typed Tauri events the
     renderer listens to (the only event subscriptions granted): `engine-status`
     (`{state: Starting|Ready|Restarting|Failed, reason?, engine_version?}`),
     `player-directive` (`{tile, op: Close | SetMuted{muted} | RefreshCapability, reason?}`) and
     `session-revoked` (`{reason: Logout | AccountSwitched}`). `Close`/`SetMuted` cover the core-driven
     reverse operations; `RefreshCapability` asks the renderer to call
     `player_refresh_capability` before its next request; `EngineRestarted` is delivered as
     `engine-status` + per-tile `player-directive`/`Close`, and `CapabilityExpired` is normally
     detected by the renderer via 401 then surfaced to the UI (the event path is for core-originated
     directives, not a second detection channel).
   - Residual risks to document in C08: XSS in our own UI can invoke the allowlisted commands
     (list devices, read/set layout/settings, ask the user for a directory, query status, mint an
     audited per-stream token, report stats, request shutdown) — no fs/shell/network/arbitrary-path
     access; a same-user native process can attack the loopback asset server or read process memory
     (ADR-0002 R1 residual, unchanged); a page served from the exact app origin is the only remote
     content the ACL trusts.
4. **The renderer never calls the engine control API.** Control (stream registration, SD play/stop,
   PTZ, snapshot capture, recording, token minting) belongs to the Rust core over the signed control
   API from ADR-0002; the renderer receives only a one-stream capability token for playback/audio,
   returns player stats to the core, and uses the C07 shell commands of §5.1.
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

CSP/navigation consequences (roll-up): `connect-src`/`media-src` allow only `'self'`, `blob:`, the
**exact** engine loopback origin and the **Tauri IPC origin** (Windows `http://ipc.localhost`,
`https://ipc.localhost` only if the https scheme is enabled; macOS/WKWebView `ipc:`), with **no
loopback-port wildcard**; `frame-src 'none'`, `object-src 'none'`, `base-uri 'none'`,
`form-action 'none'`, `script-src 'self'` (no CDN/remote web content, no inline remote scripts); the
asset server delivers this CSP (point 1); Tauri capabilities are only the runtime remote capability
with the complete allowlisted command inventory and core-event listen/unlisten permissions (point 3),
not the PoC's static `core:default`-only posture; the navigation lock pins scheme+host+port. C08's
first integration test (B9) must prove, with synthetic media, that (a) the capability is built and
added without panic and every inventory command's permission resolves, (b) IPC invokes plus event
listen/unlisten work from the loopback page under that CSP with **no CSP violation** (no `postMessage`
fallback), (c) the window is created only after the capability exists (config has no auto-created
window), (d) preflighted media requests with the capability header succeed, and (e) navigation to a
different loopback port/origin is blocked.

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
| 14 | **Grant a broad/static Tauri remote capability (or keep the bundled origin and relax checks)** | A static `remote.urls` cannot match a runtime random port without a wildcard that widens the trusted origin; the bundled origin route requires weakening the engine middleware (§4 #6). The frozen route is one **runtime-generated, exact-origin** capability limited to the allowlisted app commands (§3.8.3). |
| 15 | **Same-origin Rust HTTP control endpoint instead of Tauri IPC** | Avoids remote IPC but creates a second authenticated HTTP surface; the per-launch UI secret would have to be delivered in served HTML (readable by same-user processes), plus CSRF/Host/preflight handling, duplicating capability-minting security. Tauri IPC keeps tokens in memory over an origin-ACL-gated, invoke-key-protected channel. Kept as a fallback option only if the runtime capability proves unusable, which would itself need an ADR update. |
| 16 | **`tauri-plugin-dialog` for the snapshot/recording directory chooser in 1.0** | Would add a plugin permission surface (`dialog:*`) to the remote capability and a new third-party runtime component for one picker. The frozen route is the `snapshot_dir_pick` app command with the native OS picker; the plugin may be considered only with an explicit capability/permission addition and ADR update. |
| 17 | **Declare the main window in `tauri.conf.json` with `create: true`** | Tauri's setup creates config-declared windows before the user setup closure, i.e. before the runtime capability and app-port/CSP setup exist; the first page load would be ACL-denied and the CORS/CSP origins would be too late. The frozen route keeps `app.windows` empty and creates `main` programmatically after bind + capability. |
| 18 | **Rely on Tauri's `window.ipc.postMessage` IPC fallback instead of allowing `http://ipc.localhost` in CSP** | The fetch is Tauri's normal IPC path; the fallback is a recovery path for blocked custom-protocol requests. Depending on it leaves an undocumented CSP-blocked path and an extra console/error surface in every invoke. The frozen route allows the platform IPC origin explicitly and B9 asserts no CSP violation/no fallback. |

---

## 5. Interface consequences for C08 (and prerequisites for C10)

### 5.1 `camdeck-player` — `PlayerBackend` contract

`crates/player` currently is a documented stub. C08 replaces it with a thin, testable façade over the
renderer. Because decoding happens in the WebView, the default implementation is a
`WebViewRendererBackend` that sends typed commands/events over the **runtime remote Tauri capability**
of §3.8.3; a future native backend would implement the same trait in Rust. Public items must be
documented (`#![deny(missing_docs)]`). The crate will need dependencies on `camdeck-core` (ids/layout)
and `camdeck-security` (`CapabilityToken`); ADR-0001 already assigns `PlayerBackend` ownership to
`crates/player`, so this is an internal crate dependency, not a new shared file.

**Renderer↔core bridge and the complete renderer command inventory (C04-R2-01/R2-02).** The renderer
is loaded from the app's loopback origin, so Tauri 2 treats it as a remote origin and ACL-checks all
app commands. The shell must build and add, after binding the app port and before creating the main
window, exactly one capability — `camdeck-main-loopback` — with
`remote("http://127.0.0.1:<app_port>/*")`, `local(false)`, `window("main")`, the **generated
permission for every command in the table below**, and the two core-event permissions
`core:event:allow-listen` / `core:event:allow-unlisten`, i.e.
`CapabilityBuilder::new("camdeck-main-loopback")`
`.remote("http://127.0.0.1:<app_port>/*").local(false).window("main")`
`.permission("allow-device-list") … .permission("allow-player-report-stats")`
`.permission("core:event:allow-listen").permission("core:event:allow-unlisten")`,
then `Manager::add_capability(...)`. One capability is sufficient and frozen: the same
window/page/trust domain serves both the C07 shell commands and the C08 player commands; a second
capability is only needed if a future second webview is added (new ADR entry).

**Frozen command inventory (closed set; C07 and C08 implement the same list):**

| Command | Owner | Arguments → returns | Notes |
|---|---|---|---|
| `device_list` | C07 shell | `{account_id?}` → `DeviceList` | states loading/online/offline/error, shared-account flag, capabilities; mock backend feature-gated; no URLs/tokens |
| `layout_get` | C07 shell | `()` → `LayoutState` | persisted layout, validated enums |
| `layout_set` | C07 shell | `LayoutState` → `LayoutState` | validated slots/grid/camera ids only |
| `settings_get` | C07 shell | `()` → `Settings` | media dirs, default mute, theme, layout persistence; no secrets |
| `settings_set` | C07 shell | `SettingsPatch` → `Settings` | dirs only from the picker/validated existing roots; no arbitrary path |
| `about_info` | C07 shell | `()` → `AboutInfo` | app version, upstream evaluated SHA, engine SHA + patch hash, feature-matrix summary, fork disclaimer; read from build/lock metadata, never hardcoded |
| `snapshot_dir_pick` | C07 shell | `()` → `Option<DirectoryPath>` | **app command using the native OS directory picker** (see decision below) |
| `engine_status` | C07 shell | `()` → `EngineStatus` | state/version/SHA/reason; same payload shape as the `engine-status` event |
| `shutdown` | C07 shell | `()` → `ShutdownAck` | idempotent orderly shutdown; called by the renderer on window close; the Rust `CloseRequested` handler also calls the same path |
| `player_open` | C08 player | `{tile, stream_id, muted}` → `{session_id, capability, expires_at}` | validates the stream is registered for this session, mints a one-stream token (TTL ≤ 300 s), audits the call; **the only renderer source of capability tokens** |
| `player_close` | C08 player | `{tile}` → `()` | idempotent; aborts fetch/peer connection and closes the engine consumer |
| `player_set_muted` | C08 player | `{tile, muted}` → `()` | opens/closes the tile's WebRTC audio consumer |
| `player_refresh_capability` | C08 player | `{tile}` → `{capability, expires_at}` | token for the **next** request only (§3.2) |
| `player_report_stats` | C08 player | `{tile, snapshot}` → `()` | stats/`FellBack`/error events for UI and C14 export; no tokens/URLs/DIDs |

The corresponding generated permission identifiers are the hyphenated forms
`allow-device-list`, `allow-layout-get`, `allow-layout-set`, `allow-settings-get`,
`allow-settings-set`, `allow-about-info`, `allow-snapshot-dir-pick`, `allow-engine-status`,
`allow-shutdown`, `allow-player-open`, `allow-player-close`, `allow-player-set-muted`,
`allow-player-refresh-capability`, `allow-player-report-stats`. Command functions are declared in
`tauri_build::Attributes::new().app_manifest(AppManifest::new().commands(&["device_list",
"layout_get", "layout_set", "settings_get", "settings_set", "about_info", "snapshot_dir_pick",
"engine_status", "shutdown", "player_open", "player_close", "player_set_muted",
"player_refresh_capability", "player_report_stats"]))`; the permission names must be derived from
that same list, not hand-copied. Underscore-separated command-permission names are invalid and would
panic in `CapabilityBuilder::permission` (tauri-utils 2.11 generates
`allow-{command.replace('_','-')}` and the ACL identifier only allows lowercase alphanumerics and
hyphens).

**Core→renderer event path (reverse direction, frozen).** The renderer subscribes to exactly three
typed Tauri events (only `listen`/`unlisten` are granted; `emit` from the renderer is not):

| Event | Payload | Consumer action |
|---|---|---|
| `engine-status` | `{state: Starting\|Ready\|Restarting\|Failed, reason?, engine_version?}` | update the engine banner; on `Restarting`/`Failed` show state, on `Ready` allow reopen |
| `player-directive` | `{tile, op: Close \| SetMuted{muted} \| RefreshCapability, reason?}` | core-driven `close`/`set_muted`; `RefreshCapability` triggers `player_refresh_capability` before the next request |
| `session-revoked` | `{reason: Logout \| AccountSwitched}` | close all tiles, clear in-memory capability strings, return to auth UI |

`EngineRestarted` is delivered as `engine-status` plus per-tile `player-directive`/`Close`;
`CapabilityExpired` is normally detected by the renderer from HTTP 401 and surfaced to the UI — the
event channel is for core-originated directives, not a second detection channel. `player_report_stats`
carries renderer→core player events (`FellBack`, errors) for UI/C14 evidence.

**Directory chooser decision (C04-R2-01).** `snapshot_dir_pick` is an **app command** implemented by
the shell with the OS-native directory picker; **no `tauri-plugin-dialog` is installed and no
`dialog:*` permission is granted** in 1.0. Reason: keeps the plugin/permission surface minimal, keeps
path validation in one app-owned command, and keeps the capability contract single. The C07 brief
permits the dialog plugin but does not require it; if C07 later needs it, it requires an explicit
capability/permission addition and an ADR update (recorded), not a silent plugin install.

**Closed-set rule.** Exactly these 14 commands may be registered for the main WebView; any addition
changes the AppManifest list, the runtime capability permissions and this inventory in the same ADR
update. C07's mock `MockDeviceService` may simulate account switching/logout in UI state without IPC;
real account switch/logout commands belong to C06/C08 and are a future inventory extension, not a
silent command. No plugin commands (fs/shell/http/process/updater/dialog) are installed or permitted.
The renderer must not use any other Tauri JS API (window/event/path/plugin) — from a remote origin
they stay ACL-blocked. The Tauri invoke key is injected into the page; tokens cross IPC in memory only
and are not persisted, logged or placed in URLs.

Minimum surface (names are C08's choice; semantics are frozen):

- `open(session: MediaSession) -> Result<SessionHandle, PlayerError>`
  - `MediaSession { stream_id, codec_hint, capability: CapabilityToken, muted: bool, tile: TileIndex,
    transport_policy: TransportPolicy, deadline }`.
  - `TransportPolicy::MsePrimary` (normal) or `WebRtc` (only the fallback decision of §3.3, never
    user-selectable).
  - The renderer gets this session through `player_open`, which returns the minted
    `camdeck_security::token::CapabilityToken`; the renderer must call `expose_token()` only when
    writing the request header; the token must not be logged, stored, put in a URL or included in
    error strings.
- `close(handle)` — idempotent; stops the fMP4 reader/`MediaSource` or the peer connection, closes the
  audio consumer, releases decoder buffers; a closed tile must not keep an engine consumer alive.
  Renderer command: `player_close`.
- `stats(handle) -> PlaybackStats` — at least: `transport` (`Mse`/`WebRtc`), `first_frame_ms`,
  `presented_frames`, `decoded_frames`, `dropped_frames`, `width`, `height`, `audio_state`
  (`Muted`/`Playing`/`Unavailable`), `audio_energy`, `last_error`, `capability_expires_at`,
  `fallback_count`. Source: `requestVideoFrameCallback`, `getVideoPlaybackQuality`,
  `RTCPeerConnection.getStats` (same primitives as C03's harness). Renderer command:
  `player_report_stats`.
- `set_muted(handle, bool)` — opens/closes the WebRTC audio consumer for that tile; default muted at
  app start and per tile. Multiple tiles may be unmuted simultaneously (§3.3); muting one tile must
  not affect another. Renderer command: `player_set_muted`; core-driven change via
  `player-directive`.
- `refresh_capability(handle, token)` — supplies the token for the **next** request (reconnect,
  transport switch, audio (re)open). It cannot modify an already-open request/connection (§3.2). The
  core mints the token through `player_refresh_capability`; a tile that cannot obtain a fresh token
  surfaces `CapabilityExpired` and fails, it does not retry in a loop.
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
`CapabilityExpired` (one refresh attempted, then terminal), `UiIpcDenied` (remote-capability/ACL
mismatch — treated as a build/config failure, never silently retried),
`CodecUnsupported { codec, reason: OsDecoderMissing | ProbeRejected | FirstFrameTimeout |
ThroughputBelowFloor }`, `DecodeStalled`, `MediaSourceFailed { stage }`, `TransportFallback`,
`FallbackExhausted` (the single permitted fallback also failed), `AudioUnavailable`, `Timeout`,
`ClosedByUser`, `Internal`.

Per-tile lifecycle rules: open on tile mount/stream start; close on unmount/layout change/stop;
**maximum 9 concurrent video consumers** (16 not approved); at most one fallback attempt per open;
every new media request obtains its token through the bridge; reconnect uses bounded backoff and a
supervisor signal, never a hot loop; tile teardown must be idempotent and must be proven not to leave
engine consumers or WebRTC peers behind (C08 acceptance tests).

### 5.2 Renderer (TypeScript) contract

- Two modules only for playback: MSE (default) and WebRTC (fallback + audio). No HLS module until a
  separate decision.
- Renderer→core: only the §5.1 closed inventory (C07 shell commands `device_list`,
  `layout_get/set`, `settings_get/set`, `about_info`, `snapshot_dir_pick`, `engine_status`,
  `shutdown` + C08 player commands `player_open/close/set_muted/refresh_capability/report_stats`)
  over the runtime remote Tauri capability; no other Tauri JS API dependency. The renderer subscribes
  only to `engine-status`, `player-directive` and `session-revoked` (§3.8.3) using the granted
  `core:event:allow-listen`/`allow-unlisten` permissions, and unlistens on teardown. A denied invoke
  surfaces `UiIpcDenied` in the UI/diagnostic channel and is treated as a build/config failure (C08
  test asserts success under the production capability).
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
- No token in URLs, no token in `postMessage` payloads beyond the typed bridge command, no token in
  `console.log`/error text; CSP-compatible (no eval/inline remote); no third-party player library is
  added without a new decision (HLS.js would be a new dependency, see Q7).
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
  (`EngineRestarted`), with bounded restart policy. Each reopen obtains a fresh capability token
  (§3.2); the supervisor must expose the new engine origin to the app shell so the asset-server CSP is
  regenerated, and must not reuse a token minted for the previous engine instance.
- Shutdown/stop terminates the job and leaves no engine/ffmpeg child and no listening socket
  (C02 measurable precedent: `no_orphans=true`, exit 0 for graceful and signal paths).
- Media/session registration for SD playback, dual-lens and per-tile streams goes through the Rust
  core's control client (signed requests), not through the WebView.
- **App shell guarantees (C08, not the engine supervisor):** the desktop shell owns the loopback
  asset server, its CSP/security headers (including the Tauri IPC origin in `connect-src`), the
  runtime-port navigation lock and the runtime remote Tauri capability of §3.8.3 with the complete
  §5.1 inventory/event permissions. It must keep `tauri.conf.json` `app.windows` empty (or
  `create:false`), bind the app port and start the asset server, generate and `add_capability` the
  capability, and only then create the `main` window programmatically (Tauri's setup creates
  config-declared windows before the user setup closure, so a config window would be navigated before
  the capability exists). It must send the exact engine and IPC origins in the CSP, fail closed on a
  bind failure (retry on a new port), and never load any other origin in the main window. These are
  C08 acceptance items in B9.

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
- No telemetry/analytics. Stats travel over the §5.1 `player_report_stats` command into the Rust core;
  C08 must provide a **dev-only** local export (feature-gated, never shipped) that writes
  `PlaybackStats` JSON/JSONL to a chosen local file for C14 — not a new HTTP endpoint and not a new
  IPC command outside the closed §5.1 set.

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
engine port, generated capability URL pattern, permission/invoke list, event subscriptions and
window-creation-order/CSP/IPC-path assertions used during the run. B9 (production integration,
incl. capability construction/inventory invokes/events, preflighted capability request, IPC path
without CSP violation, window-after-capability order, navigation pinning) is a **C08 acceptance
test**, not a C14 device test; its synthetic evidence must be attached to the C14 pack as a
precondition.

---

## 7. Gate outcome

### 7.1 Status

**PROVISIONAL — architecture approved for implementation, release NOT approved.**

This ADR freezes the player path so C07/C08 can build against it and C10 has a target contract. It
does **not** approve a release, does not claim feature parity, and does not claim any real-device or
macOS capability. The evidence gap is environmental (no camera, no account, no macOS hardware, no
24 h run), not a reason to stall implementation; it is a reason to keep every claim conditional.

Repair round 1 (C04-R01…R10) and repair round 2 (C04-R2-01…R2-04 + the C07 16-up alignment) make
the record **buildable and testable** (renderer→core channel with the complete command inventory,
event path, permission names, window creation order and IPC/CSP origin; CORS/preflight contract;
fallback/multi-unmute/token-lifecycle evidence items; proxy removal; provenance/precision fixes). They
do **not** convert any unmeasured item into a measured one: B9 and B13–B15 remain BLOCKED until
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
| B9 | Product integration route: loopback UI + runtime remote Tauri capability with the complete §5.1 command inventory/event channel + programmatic window-after-capability order + exact-origin CORS + preflighted capability header + establish-only tokens + asset-server CSP (incl. Tauri IPC origin) and navigation pinning | C03 used test-only `api.origin: "*"`, sent no capability header, had no remote capability/IPC/event path, no production CSP and no window-order constraint; C10 token/CORS layer does not exist yet | C08 integration test with synthetic media and production config: capability built without panic + inventory invokes + event listen/unlisten + no CSP violation + config has no auto-created window + preflight with `X-CamDeck-Capability` + navigation to another loopback port blocked; then C14 confirm on device |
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
- The complete renderer IPC inventory, core→renderer event channel, IPC transport/CSP path and
  window-creation order are **not** claimed verified until C08's B9 evidence exists.
- macOS is **not** claimed supported in any form.
- The C03 numbers describe one Windows host with synthetic 640x360 media in an active RDP session;
  they are not a product performance guarantee.

---

## 8. Consequences and review triggers

- **C07** builds UI against the frozen transport/per-codec policy: per-tile mute default, explicit
  unsupported/degraded states (no infinite spinner), 1/4/9 layouts, no 16-up claim. It implements its
  required command set exactly as §5.1 (`device_list`, `layout_get/set`, `settings_get/set`,
  `about_info`, `snapshot_dir_pick` as an app-owned native picker, `engine_status`, `shutdown`) plus
  the events of §3.8.3; it must not add commands or use Tauri JS APIs outside that closed inventory.
  Fullscreen is the DOM Fullscreen API + native shell behaviour (there is no generic window command).
  `snapshot_dir_pick` returns a path that `settings_set` validates; no arbitrary path enters the
  renderer. Multi-unmute UI is gated on T19 (if C14 fails, C07 restricts concurrent unmute and that
  change is recorded). The 16-layout code is implemented behind the disabled-by-default
  `deferred_16_grid` flag and must not be exposed or claimed in 1.0 (§3.6).
- **C08** implements `PlayerBackend` (§5.1), the renderer modules (§5.2), the loopback UI origin and
  asset-server CSP (including the Tauri IPC origin in `connect-src`), the runtime remote Tauri
  capability with the complete inventory permissions (`build.rs` app manifest + `CapabilityBuilder` +
  `Manager::add_capability`), the programmatic window-after-capability order, the event channel and
  the capability-token hand-off. It must land the C08 tests behind B9: capability construction
  without panic and ACL invoke of the inventory from the loopback page, event listen/unlisten, no CSP
  violation / no `postMessage` fallback on a real invoke, `OPTIONS` preflight with
  `X-CamDeck-Capability`, navigation pinned to the runtime port, and the token-lifecycle (T20) plus
  fallback fault-injection (T18) suites. Its first acceptance test remains the production integration
  route (B9).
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
  cutting required functionality; macOS WebKit fails the codec matrix; the runtime remote Tauri
  capability proves unusable (then the same-origin HTTP control variant needs its own ADR update); a
  media reverse proxy becomes necessary (same condition); or a real-device security review requires a
  native decoder for a security reason.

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
| Tauri buildability facts (C04-R01) | `poc/tauri-player/web/src/config.ts:11-20`, `poc/tauri-player/src-tauri/capabilities/default.json`, `poc/tauri-player/src-tauri/tauri.conf.json`; installed crate sources `tauri 2.13.0` (`src/webview/mod.rs` `is_local_url`/`Origin::Remote`/`!is_local` ACL check; `src/ipc/capability_builder.rs` `CapabilityBuilder`; `Manager::add_capability`) and `tauri-utils 2.11.0` (`acl/capability.rs` `remote`/`local`; `acl/resolved.rs` `ExecutionContext::Remote`); `tauri-build 2.8.0` `Attributes::app_manifest`/`AppManifest::commands` |
| Tauri repair-round-2 facts (C04-R2-01..04) | permission id generation `tauri-utils 2.11.0 src/acl/build.rs` (`allow-{command.replace('_','-')}`) and `src/acl/identifier.rs` (alphanumeric+hyphen only); window order `tauri 2.13.0 src/app.rs` (`fn setup`: `create:true` config windows built before the user setup closure); IPC transport `tauri 2.13.0 scripts/core.js` (`convertFileSrc` → `http://ipc.localhost/<cmd>` on Windows, `ipc://localhost` elsewhere) and `scripts/ipc-protocol.js` (fetch then `window.ipc.postMessage` fallback); core event permissions `tauri 2.13.0 permissions/event/autogenerated/reference.md` (`core:event:allow-listen`, `core:event:allow-unlisten`); C07 brief `.agent-local/briefs/C07.md` (commands, shutdown line, dialog plugin, 1/4/9/16 layouts) |
| Engine CORS/preflight facts (C04-R02) | pinned engine source `<EVID>/C02-review/r3/build-pinned/source/internal/api/api.go` (`Origin == "*"` → `middlewareCORS`, ACAH `Authorization, Content-Type`), `internal/mp4/mp4.go` (`api/stream.mp4` handler is method-agnostic), `internal/webrtc/server.go` (`OPTIONS → 204`) |
| C04 review r1 (repair provenance) | `<EVID>/C04-review/review-verdict.json`; Appendix C below |

## Appendix B — Reuse/reproduction note

The C03 harness (`scripts/poc/c03_measure.mjs`, `poc/tauri-player/`) is the reference for a C14
real-device runner: reuse its in-page measurement primitives (`requestVideoFrameCallback` frame
counter, `getVideoPlaybackQuality`, `RTCPeerConnection.getStats` audio energy), its process-tree
sampler and its sink/JSON schema. Do **not** reuse its synthetic RTSP camera fixtures for the
real-device run; C14 must drive the production engine config with a real camera/account. The PoC app
under `poc/` is not the product app and must not be shipped (ADR-0001 §7).

## Appendix C — Repair rounds 1 and 2: finding disposition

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
| C04-R2-01 (high) closed renderer command set contradicts C07; reverse path unspecified; dialog decision missing | §5.1 now freezes the **complete** renderer command inventory: C07 `device_list`, `layout_get/set`, `settings_get/set`, `about_info`, `snapshot_dir_pick`, `engine_status`, `shutdown` + C08 `player_open/close/set_muted/refresh_capability/report_stats`; the single runtime capability includes every generated permission plus `core:event:allow-listen/allow-unlisten`; a second capability is explicitly unnecessary (same window/page/trust domain). §3.8.3 freezes the core→renderer event contract (`engine-status`, `player-directive` with Close/SetMuted/RefreshCapability, `session-revoked`). `snapshot_dir_pick` is decided as an app-owned native picker (**no dialog plugin**, no `dialog:*` permission in 1.0); a plugin would need an explicit capability/ADR update. §8 C07/C08 consequences, the AppManifest list and B9 updated to one contract. C07 account switch/logout remains UI/mock state in C07; real account commands are a future recorded inventory extension. |
| C04-R2-02 (medium) underscore permission ids invalid/panic | §3.8.3 and §5.1 use the generated hyphenated identifiers (`allow-device-list`, `allow-layout-get`, …, `allow-player-open`, `allow-player-report-stats`) and cite the tauri-utils `allow-{command.replace('_','-')}` rule and the ACL identifier charset; the AppManifest list is the single source. B9 adds a C08 smoke test: construct the capability (no panic), `add_capability`, invoke inventory commands from the loopback page (allowed), assert an unlisted command denied. |
| C04-R2-03 (low) config-window creation precedes capability | §3.8.3/§5.3 freeze the implementation constraint: `tauri.conf.json` `app.windows` empty (or `create:false`); main window created programmatically only after port bind + asset server + `add_capability`; cites Tauri setup order (`create:true` config windows built before the user setup closure). B9 asserts the config constraint and that the first page load can invoke. |
| C04-R2-04 (low) CSP blocks Tauri IPC first fetch | §3.8.1/§3.8.3/roll-up and §5.3 now include the Tauri IPC origin in `connect-src` (`http://ipc.localhost` Windows default; `https://ipc.localhost` only if the https scheme is enabled; `ipc:` on macOS/WKWebView) while keeping exact app/engine origins and no port wildcard; the `window.ipc.postMessage` fallback is explicitly **not** the contract, and B9 asserts zero CSP violation/no fallback on a real invoke. |
| C07 16-up alignment (note) | §3.6 freezes that C07 may implement the 16-layout code but behind a disabled-by-default `deferred_16_grid` flag; 1.0 UI must not expose or claim 16-up; enabling needs Q1 + C14 evidence + ADR update; §8 C07 consequences and plan D4 updated. |
