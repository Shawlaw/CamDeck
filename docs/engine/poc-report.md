# C02 — Reproducible engine build + synthetic RTSP → WebRTC/MSE PoC

- Status: **PASS_WITH_FINDINGS** (functional matrix green; two documented findings, see §10)
- Task: C02 (engine reproducible PoC), branch `task/c02-engine-poc`, base `9d73ac0`
- Date: 2026-12-07
- Review: repair round 1 (review `c02-review-r1`) — C02-R01 single flags pin, C02-R02 host OS
  header, C02-R03 lock timestamp, C02-R04 always-run process cleanup; evidence refreshed.
- Review: repair round 2 (review `c02-review-r2`) — C02-R2-01 track and terminate the
  signal-shutdown engine too, strict `all_terminated`, final post-cleanup manifest,
  signal-instance-never-healthy regression (evidence `53_cleanup_signal_failure_path.txt`).
- Machine: host `Windows-11-10.0.28000-SP0` (from `00_environment.json` / `05_provenance_*.json`),
  pinned Windows SDK `10.0.26100.0`, Go `go1.27.4 windows/amd64`, ffmpeg `8.0.1` (gyan.dev essentials)
- Evidence: `<repo>/.agent-local/evidence/C02/` (gitignored). Every claim below maps to one of
  the files in the index in §12; the sha256 of each evidence file is in
  `99_evidence_manifest.json`.

Scope: prove that the pinned upstream go2rtc commit + the unmodified CamDeck patch can be
built reproducibly, and that the resulting engine can ingest a synthetic RTSP source and serve
it over WebRTC signalling and MSE/fMP4 on loopback. Out of scope: browser/WebView2 decode,
real cameras, 1/4/9-stream grids, patch layering/trimming (C10), packaging/signing (C10/C15).

---

## 1. Pinned inputs and verification

| Input | Pin | Result |
|---|---|---|
| go2rtc base commit (`engine_patch/BASE_COMMIT`) | `e220416fd477324be6d4e85491b1b2903a8bf4ee` == `v1.10.0` | ✅ verified in clone (`git cat-file`, `git tag --points-at`) |
| `engine_patch/go2rtc_camdeck.patch` SHA-256 | `b0362b9a382db8a6ae39f50f6542f418ef1fee806052687019dd4c6ac1f86aac` | ✅ verified by builder and against `tools.lock.toml` |
| `engine_patch/BASE_COMMIT` SHA-256 | `8424d7d9b2209e516ddf7cd0440bcd3922c7bc57ce2956ad6006b297cf65c28e` | ✅ verified |
| `engine_patch/new_files/**` (8 assets) + `engine_patch/build_engine.py` | hashes in `tools.lock.toml [engine_patch_assets]` | ✅ verified |
| Go toolchain | `1.27.4` | ✅ `go version` = `go version go1.27.4 windows/amd64` |
| CamDeck baseline | `v0.4.4` = `8c5312809f805c6e5caa08323ac07c88eaab0b14` | recorded in `engine/upstream.lock.toml` |

Pin enforcement is tested negatively: with a lock file whose patch hash is tampered, the
builder prints `PIN MISMATCH: locked patch asset sha256 mismatch ...` and exits **2** without
producing an output (`09_pin_refusal_test.txt`).

`git apply --check` **exit 0 (empty stdout/stderr)** and `git apply` **exit 0** are recorded for
the patched tree; 17 files are modified and 8 new files are copied from
`engine_patch/new_files/` (`06_patch_apply_check.txt`, `05_provenance_*.json`).

Source tree construction: a `--no-checkout` mirror clone of `git@github.com:AlexxIT/go2rtc.git`
(HTTPS to github.com was blocked on this network, SSH worked), then for each build a fresh
independent local clone (`--no-hardlinks --no-checkout`) checked out at the pinned SHA, verified
clean (`git status --porcelain` empty), patched, new files copied. Every provenance record stores
the applied file list and the post-patch `git status --porcelain`.

---

## 2. Build method and deliberate deviations from `engine_patch/build_engine.py`

`scripts/engine/build_engine.py` (Python 3 stdlib only) is the C02 replacement for the upstream
reference script. It verifies pins, materialises a pristine tree from a supplied clone, records
`git apply --check` **then** `git apply`, copies `new_files/**`, builds with the pinned flags and
emits a JSON provenance record.

| Upstream reference script | C02 script | Why |
|---|---|---|
| clones on every run, `git checkout -f` | builds from a supplied clone into a *fresh* work tree | two independent clean builds must be comparable |
| `git apply` only | `git apply --check` recorded, then `git apply` | acceptance requires the check output |
| build without `-buildvcs=false` | **`-buildvcs=false`** | binary must not depend on git state |
| runs `go test -race` before building | tests are a separate, explicit step | `-race` needs cgo, unavailable here |
| flags `-trimpath -ldflags=-s -w` | pinned flags `CGO_ENABLED=0 GOTOOLCHAIN=local go build -trimpath -buildvcs=false -ldflags=-s -w` | single authoritative flags pin (`tools.lock.toml` + `engine/upstream.lock.toml`), see §3.1 |
| no provenance | JSON provenance (go version, base SHA, patch SHA, files, flags, size, SHA-256) | auditability |
| pins not verified | refuses to build on any pin/lock mismatch (exit 2) | fail closed |

---

## 3. Reproducibility results

Five **independent** source trees at the same pinned commit were built for windows/amd64:

| Build | Source tree | Go cache | Size (bytes) | SHA-256 |
|---|---|---|---|---|
| A | fresh clone A + patch | warm | 21 406 720 | `9baef1a3cd4754f0d09c54c5a0fa0cb552802a22d2c0121b5834f17bb1b0ecc0` |
| B | fresh clone B + patch | warm | 21 406 720 | `9baef1a3cd4754f0d09c54c5a0fa0cb552802a22d2c0121b5834f17bb1b0ecc0` |
| C | fresh clone C + patch | **empty `GOCACHE` (cold)** | 21 406 720 | `9baef1a3cd4754f0d09c54c5a0fa0cb552802a22d2c0121b5834f17bb1b0ecc0` |
| D | fresh clone D + patch (after the final script edit) | warm | 21 406 720 | `9baef1a3cd4754f0d09c54c5a0fa0cb552802a22d2c0121b5834f17bb1b0ecc0` |
| E | fresh clone E + patch (post-repair recheck, C02-R01..R04) | warm | 21 406 720 | `9baef1a3cd4754f0d09c54c5a0fa0cb552802a22d2c0121b5834f17bb1b0ecc0` |

**All five hashes are identical**, including the cold-cache build, i.e. the output depends only
on pinned inputs + toolchain + flags (`06_build_matrix.json`, `05_provenance_*.json`,
`07_build_log.txt`, `07_build_recheck.txt`).

### 3.1 Single authoritative flags pin (`-buildvcs=false` correction)

C02 review round 1 (C02-R01) found that `tools.lock.toml [upstreams].engine_build_flags` still
listed the upstream invocation **without** `-buildvcs=false`, although the C02 builder pins it.
The two invocations were measured on the same patched tree to make the consequence explicit
(`07_tools_lock_flags_diff.txt`):

| Invocation on the same dirty/patched tree | Size (bytes) | SHA-256 |
|---|---|---|
| `CGO_ENABLED=0 GOTOOLCHAIN=local go build -trimpath -ldflags=-s -w` (old `tools.lock.toml` value) | 21 407 744 | `a033391b6766b819c057373328f538d000873665008f48bef273f2473a12bd49` |
| `CGO_ENABLED=0 GOTOOLCHAIN=local go build -trimpath -buildvcs=false -ldflags=-s -w` (pinned) | 21 406 720 | `9baef1a3cd4754f0d09c54c5a0fa0cb552802a22d2c0121b5834f17bb1b0ecc0` |

Without `-buildvcs=false`, Go stamps the dirty VCS state into the binary, so the hash is not
reproducible from the pinned source inputs alone. `tools.lock.toml` was corrected to the actual
invocation and now names `scripts/engine/build_engine.py` as the authoritative builder; the same
flags are recorded in `engine/upstream.lock.toml [build].flags`. One flags pin, two records.

Cross-compilation (same flags, CGO disabled):

| Target | Method | Size (bytes) | SHA-256 |
|---|---|---|---|
| darwin/arm64 | cross-compile from windows/amd64 | 20 027 794 | `b99f3dfc983804f1504f9c0fe8c157b8d5eacfd28cacdc59fc771a2b53a4bb42` |
| linux/amd64 | cross-compile from windows/amd64 | 20 914 336 | `05eda64201282d557393276c30ddc40784c296418748c810f936b281769355b9` |

Both are **cross-compiled only** — no macOS/Linux runtime was used (BLOCKED, see §10). The
windows/amd64 binary was executed for all runtime checks below.

Build environment note: the module cache had to be populated once via
`GOPROXY=https://goproxy.cn,direct` (proxy.golang.org and direct GitHub HTTPS were unreachable
from this network). After that, `go build` needs no network. A pristine-GOMODCACHE/offline build
was not exercised → CI must prove offline/air-gapped reproducibility from a pinned module set.

---

## 4. `go test` / `go vet` results (command + exit code)

Tree: build A source (pinned base + full CamDeck patch).

| Command | Exit | Result |
|---|---|---|
| `CGO_ENABLED=0 GOTOOLCHAIN=local go test -count=1 ./internal/api/... ./internal/xiaomi/... ./pkg/xiaomi/miss/... ./internal/streams/...` | **1** | `internal/api` ok (5.0s), `internal/xiaomi` ok (3.4s), `pkg/xiaomi/miss` ok (4.0s), `pkg/xiaomi/miss/cs2` ok (5.0s); **`internal/streams` FAIL** — `TestWriteConfigFile0600TightensExisting0644: file mode = 0666, want 0600` |
| `go vet ./...` | **1** | 8 findings, all in upstream code (`pkg/bits` method signatures, `pkg/mqtt`, `pkg/webrtc` unkeyed `RTCPeerConnection` struct literals / unreachable code) |
| `go test -race -count=1 ./internal/api/...` | **2** | `go: -race requires cgo; enable cgo by setting CGO_ENABLED=1` |

Interpretation (`10_go_test_vet.log`, `11_vet_unpatched_base.log`, `13_go_os_chmod_windows.txt`):

- The `internal/streams` failure is **environmental**: `go doc os.Chmod` states that on Windows
  only the owner-writable bit is honoured, so a file created with `0644` reads back as `0666`;
  the test asserts POSIX `0600`. It is not a product defect. **CI must run this test on Linux.**
- The 8 `go vet` findings are **pre-existing upstream**: the exact same 8 lines are produced by
  `go vet ./...` on the unpatched base commit `e220416…` (`11_vet_unpatched_base.log`), so the
  CamDeck patch does not introduce them.
- `-race` is unavailable because this portable toolchain has `CGO_ENABLED=0`; **CI must run
  `-race` on Linux** (Docker Hub was unreachable from this host, so this run could not execute
  Linux tests at all — see §10).

### Note on the failing `internal/streams` test

The test is part of `engine_patch/new_files/internal/streams/api_race_test.go`, i.e. CamDeck
added it. It is meaningful on POSIX and will run in Linux CI; on NTFS it must be skipped or
adjusted (candidate follow-up for C10).

---

## 5. Synthetic stream verification

### 5.1 Why the literal `ffmpeg -f rtsp -rtsp_flags listen` recipe was not used

Two ffmpeg facts were verified and recorded before choosing the topology:

1. The RTSP **muxer has no `listen` option** — `ffmpeg -h muxer=rtsp` lists
   `rtpflags/rtsp_transport/min_port/max_port/buffer_size/pkt_size/...` but no `rtsp_flags`
   (`20_ffmpeg_rtsp_muxer_options.txt`, `contains_listen_option: false`).
2. The RTSP **demuxer** `-rtsp_flags listen` waits for a *publisher*: when a normal RTSP client
   connects and sends DESCRIBE, ffmpeg answers
   `Unexpected command in Idle State DESCRIBE ... RTSP: Unexpected Command` and exits
   (`21_ffmpeg_rtsp_demuxer_listen_probe.txt`).

So ffmpeg cannot serve a pull-able RTSP stream on this build; the oldest supported direction is
ffmpeg **publishing** into an RTSP server. The PoC therefore uses a synthetic camera process:

```
ffmpeg (lavfi clips) --RTSP ANNOUNCE/RECORD/RTP over TCP--> camera instance (go2rtc)
        --RTSP DESCRIBE/SETUP/PLAY, RTP over TCP--> engine under test
        --WebRTC signalling / MSE-fMP4--> this script (loopback HTTP client)
```

The camera is a second, isolated instance of the **same engine binary** (config with
source-less streams that accept RTSP publish), which makes the engine's real RTSP **client**
source path (`rtsp://127.0.0.1:<port>/<name>`) the tested path — the same code path used for
production cameras. It is a synthetic camera, not a real device; real-device coverage remains C14.

### 5.2 Configuration (temporary files, `02_engine_configs.yaml`)

Both processes bind loopback only, WebRTC has **no STUN/TURN** (`ice_servers: []`), loopback-only
ICE filters (`filters: {loopback: true, networks: [udp4]}`), and `srtp.listen: ""` disables the
SRTP/HomeKit listener. Streams are registered as
`rtsp://127.0.0.1:<camera-rtsp>/<h264|h265|g711>#backchannel=0`. Ports are chosen dynamically
(free-port scan) — the exact set for the recorded run is in `60_metrics.json` (`port_map`).

Media is generated with ffmpeg lavfi (`01_media_generation.json`):

| Source | Clip | RTSP payload |
|---|---|---|
| h264 | `testsrc2=640x360@30`, libx264, 10 s, 30-frame GOP | H264/90000 |
| h265 | `testsrc2=640x360@30`, libx265, 10 s | H265/90000 |
| g711 | `sine 440 Hz @8 kHz`, mono, `pcm_alaw`, 10 s | PCMA/8000 |

### 5.3 Result matrix (`summary.json`, `matrix`)

| Source | WebRTC signalling | MSE / fMP4 |
|---|---|---|
| H.264 | **PASS** — SDP answer: `m=video ... sendonly`, H264/90000; 1 ICE candidate `127.0.0.1:… typ host`; consumer sender codec `h264`, 529 RTP packets pushed | **PASS** — HTTP 200, 1 022 702 bytes, ffprobe `h264` **117 frames** in a 4 s capture |
| H.265 | **PASS** — SDP answer: `m=video ... sendonly`, H265/90000; 1 loopback host candidate; consumer sender codec `hevc`, 146 RTP packets | **PASS** — HTTP 200, 259 107 bytes, ffprobe `hevc` **110 frames** |
| G.711 A-law | **PASS** — SDP answer: `m=audio ... sendonly`, PCMA/8000 (video `inactive`); 1 loopback host candidate; consumer sender codec `pcm_alaw`, 36 RTP packets | **UNSUPPORTED** — HTTP 500 `streams: codecs not matched: audio:PCMA => video:H264, video:H265, audio:AAC` |

Additional evidence captured for each source (`10_rtsp_publishers.json`,
`22_webrtc_<src>_streams.json`, `30_mse_<src>_response.json`, `31_mse_<src>_ffprobe.json`):

- the camera instance reports a real producer per stream (`format_name: rtsp`,
  `protocol: rtsp+tcp`, `bytes_recv/packets` increasing, remote `127.0.0.1`);
- the engine's `/api/streams` shows the stream with an **active** producer
  (`format_name: rtsp`, `protocol: rtsp+tcp`, `remote_addr: 127.0.0.1:<camera-rtsp>`,
  `medias: ["video, recvonly, H264"]` etc.) and a `webrtc/whep` consumer with the expected
  sender codec and non-zero packet counters — this proves data actually flowed, not just SDP
  negotiation;
- every SDP answer contains exactly **one** ICE candidate, `127.0.0.1:<webrtc-port> typ host`;
  no `srflx`/`relay`/`prflx` candidates exist (no STUN/TURN configured);
- H.264/H.265 answers list both offered video payload types (96 H264, 99 H265) because the
  transceiver keeps the offered codec set; the authoritative "which codec is actually sent" is
  the consumer sender codec in `/api/streams` (`h264` / `hevc`).

G.711 × MSE is a **real product limitation, not a test bug**: the fMP4 consumer only accepts
AAC audio and the unmodified build has no transcoding path. Options for C10/C03: (a) accept
WebRTC-only audio for G.711 cameras, (b) add an explicit AAC transcode source, or (c) expose
a PCM/PCMA polyfill in the renderer. It is recorded as UNSUPPORTED (not PASS) and the exact engine
error is in `30_mse_g711_response.json`.

WebRTC verification is **signalling-level**: SDP answer, ICE candidates, consumer/sender wiring
and RTP packet counters. Actual browser decode (WebView2 / Chromium) is C03/C04 scope. H.265
WebRTC is only meaningful on Safari/WebKit (the build registers H265 for that path); Chromium
and WebView2 will not decode H.265 — that must not be promised by C04 without a separate check.

---

## 6. Network / loopback proof

- Config assertion: no `stun:`/`turn:` server, every `listen:` is `127.0.0.1`, every stream
  source is `rtsp://127.0.0.1:…` (`03_config_loopback_check.json`, all PASS).
- Runtime socket snapshot via `Get-NetTCPConnection`/`Get-NetUDPEndpoint` per PID
  (`40_network_sockets.json`):
  - all configured listeners (API, RTSP, WebRTC UDP mux) are bound to `127.0.0.1`;
  - all TCP connections are loopback→loopback (engine ↔ camera);
  - **no non-loopback unicast remote endpoint was observed** (`external_endpoints: []`);
  - however, once WebRTC consumers exist, pion/ice opens **wildcard UDP mDNS sockets**
    (3× `0.0.0.0:<ephemeral>` + 3× `[::]:<ephemeral>` in the recorded run). Config cannot
    disable this; go2rtc does not set `SetICEMulticastDNSMode`. This is the one binding-surface
    finding of C02 (see §10, proposed C10 fix). Two `0.0.0.0:<port>` TCP rows are
    `Get-NetTCPConnection` duplicate rows of loopback outbound sockets (same port has a
    `127.0.0.1` entry); they are listed as `tcp_listener_artifacts`, not as wildcard listeners.

Conclusion: the test itself used loopback only and configured no STUN/TURN; strict
"every engine socket is bound to 127.0.0.1" is **not** satisfied by the unmodified upstream
because of pion mDNS. This must be fixed (or explicitly accepted) before C10/C12 close the
security boundary.

---

## 7. Metrics (recorded run, `60_metrics.json`)

| Metric | Value |
|---|---|
| PoC wall clock (media generation + 3 sources × WebRTC/MSE + shutdown checks) | 30.2 s |
| Engine binary size (windows/amd64) | 21 406 720 bytes |
| Engine RSS peak / mean (serving 3 consumers, 1 RTSP client per stream) | 33.9 MB / 26.7 MB |
| Engine RSS right after start | 15.5 MB |
| WebRTC SDP exchange latency per source | 0.82–0.85 s |
| MSE capture per source | 4 s (`duration=4`), 1.02 MB (H264) / 0.26 MB (H265) |
| Graceful stop (`POST /api/exit?code=0`) | exit code **0** for both instances |
| Signal stop (`CTRL_BREAK_EVENT` → `SIGINT`) | exit code **0**, log line `exit with signal: interrupt`, no orphan process |

No orphan child processes: `children_before_shutdown` is empty for both instances, both PIDs are
gone after shutdown (`pids_alive_after_shutdown: false`), no leftover children were found and
`no_orphans: true`; the signal instance likewise reports `pid_alive_after_signal: false`
(`50_shutdown.json`, `51_signal_shutdown.json`). The always-run `finally` block tracks
**all three** instances (`camera`, `engine`, `signal`): `92_cleanup.json` lists each PID
with `alive_after_cleanup: false`, has `tracked_engines: [camera, engine, signal]` and
computes `all_terminated` strictly over every *started* entry (never-started instances are
recorded as not alive).

The cleanup path itself is tested negatively (C02-R04): with a fake engine that answers
`-version` but never becomes healthy, the script exits **1** after ~24 s and its `finally`
block terminates the started process; `tasklist` afterwards reports no `fake_engine.exe`
(`52_cleanup_failure_path.txt`, demo `92_cleanup.json`). ffmpeg publishers are owned by the test harness
and are terminated after the run.

The signal-instance-never-healthy path is regression-tested too (C02-R2-01): a wrapper engine
delegates `-version` and the camera/engine configs to the pinned binary, but a config under a
`signal` directory segment never serves HTTP. The full matrix and the camera/engine graceful
stop pass, then the signal `wait_health` raises; the script exits **1**, `92_cleanup.json`
contains `signal` with `started: true` and `alive_after_cleanup: false`, and `tasklist`
afterwards shows neither `wrapper_engine.exe` nor the delegated engine
(`53_cleanup_signal_failure_path.txt`, demo `.agent-local/evidence/C02-signal-cleanup-demo/`).
The evidence manifest is written twice: an interim snapshot during the run and a final
post-cleanup snapshot (`phase: "final (written after process cleanup)"`) that also covers
`92_cleanup.json` and the copied `90_*.log` files.

---

## 8. Security-hardening observations for C10

1. **pion mDNS wildcard sockets** (finding above): add
   `s.SetICEMulticastDNSMode(ice.MulticastDNSModeDisabled)` in `pkg/webrtc.NewServerAPI`
   (and optionally set `candidate` filters) so a loopback-only engine never binds `0.0.0.0`.
2. **G.711 audio vs MSE**: decide transcode policy; the mp4 consumer only supports AAC, so
   G.711-only cameras cannot use the MSE/HLS path as-is.
3. The CamDeck patch already contains loopback/security middleware (`middlewareLoopbackHost`,
   listen-address tracking) — C02 did not exercise those unit tests on Windows beyond `go test`
   results above (the `internal/api` package passed, including the added loopback test file).
4. Patch layering (`engine/patches/01-camdeck`, `02-compat`, `03-security`, `04-minimal`,
   `05-integration`) is **not started**; C02 intentionally ships and builds the unmodified
   upstream patch (`engine/upstream.lock.toml [engine.patch]`).

---

## 9. Repository hygiene

- `08_repo_binary_policy.json`: no tracked `bin/` or `*.exe/*.dll/*.so/*.dylib/*.a` files;
  `git check-ignore -v bin/go2rtc_sd4.exe` matches `.gitignore:/bin/*.exe`.
- Engine clones, media, logs and evidence live under `.agent-local/` (gitignored).
- Only source artifacts are committed: `scripts/engine/build_engine.py`,
  `scripts/engine/poc_stream_check.py`, `engine/upstream.lock.toml`, this report.
- Nothing was pushed; all work is on `task/c02-engine-poc`.

---

## 10. Limitations / BLOCKED

| Item | Status | Detail |
|---|---|---|
| darwin/arm64 runtime | **BLOCKED** | cross-compiled only; no macOS hardware in this run. Binary hash is recorded, but "engine runs on macOS" is unverified until C14. |
| linux/amd64 runtime | **BLOCKED** | cross-compiled only. Docker Hub was unreachable from this host (`failed to resolve reference ... golang:1.27.4: dial tcp ...`), so Linux `go test`/`-race` and a Linux engine run could not be executed here. **CI must run `go test -race` and the full package set on Linux.** |
| `go test -race` locally | **BLOCKED** | portable toolchain is `CGO_ENABLED=0`; `go test -race` exits 2 with `-race requires cgo`. |
| `internal/streams` permission test on Windows | **FAIL (environmental)** | NTFS chmod semantics; see §4. Must run/skip on Linux. |
| G.711 × MSE/HLS | **UNSUPPORTED** | fMP4 consumer accepts AAC only; exact error recorded. Product decision needed. |
| Browser-side decode (WebView2, MSE, H.264/H.265) | **NOT TESTED** | C03/C04 scope; this PoC proves server-side delivery and SDP negotiation only. |
| Real camera RTSP dialects (Hikvision/Dahua/Tapo/…) | **NOT TESTED** | C14 real-device run (owner-authorized, de-identified metrics only). |
| Strict loopback-only binding | **FINDING (not satisfied)** | pion mDNS wildcard UDP sockets; no egress observed and all configured listeners are loopback. Fix proposed for C10. |
| 1/4/9-stream concurrency, CPU/GPU, long-run stability | **NOT TESTED** | C03/C04. |
| Offline build from empty module cache | **NOT TESTED** | module cache was populated once over the network (`goproxy.cn`); CI must pin modules and prove an offline build. |

---

## 11. What C03/C04 still need

- **C03 (engine integration into the app)**: spawn/supervise the built binary, health-check
  `/api`, embed the real WebRTC/MSE client in WebView2 and verify decoded frames (not just SDP),
  cover 1/4/9 streams, idle CPU/RSS, crash/restart and orphan handling.
- **C04 (player)**: MSE/fMP4 + WebRTC decode in the actual renderer; H.264 is the safe baseline;
  H.265 must be feature-detected (WebView2/Chromium cannot decode it); G.711 audio needs a
  decision because MSE cannot carry PCMA; frame-drop/latency measurement.
- **C10 (patch layering)**: split the upstream patch, add the mDNS-disable hardening, decide
  transcoding policy, and make sure the security middleware tests run on Windows and Linux.
- **C11 (CI)**: reproduce the three identical windows hashes on the exact commit, run
  `go test -race` on Linux, `go vet` diff against the pinned baseline (8 known findings),
  and publish the binary only as a draft artifact.
- **C14 (real devices)**: validate the RTSP client path against real cameras, de-identified.

---

## 12. Evidence index and reproduction

Evidence root: `<repo>/.agent-local/evidence/C02/` (outside the worktree, gitignored).

| File | Content |
|---|---|
| `00_environment.json` | engine binary size/SHA-256, host, ffmpeg/ffprobe/go2rtc versions |
| `01_media_generation.json` | ffmpeg lavfi commands, exit codes, output sizes, ffprobe metadata |
| `02_engine_configs.yaml` | exact camera/engine configs used (temporary, loopback only) |
| `03_config_loopback_check.json` | no STUN/TURN, all listeners/sources loopback |
| `04_engine_start.json` | PIDs of camera + engine instances |
| `05_provenance_*.json` | full builder provenance for builds A, B, C (cold cache), D, E (post-repair recheck), mac, linux |
| `06_build_matrix.json` | per-target size/SHA-256 for five windows builds + two cross-compiles, flags, equal-hash verdict |
| `06_patch_apply_check.txt` | `git apply --check` / `git apply` output + applied file list |
| `07_build_log.txt` | raw builder log for the A/B/C/mac/linux build invocations |
| `07_build_recheck.txt` | post-repair windows/amd64 rebuild: same size/SHA-256 as canonical |
| `07_tools_lock_flags_diff.txt` | `-buildvcs=false` correction: old vs pinned flags hash on the same tree (C02-R01) |
| `08_repo_binary_policy.json` | no tracked binaries; `/bin/` gitignore proof |
| `09_pin_refusal_test.txt` | builder exits 2 on tampered lock (no output) |
| `10_go_test_vet.log` | go test / vet / race command outputs and exit codes |
| `10_rtsp_publishers.json` | ffmpeg RTSP publish commands + camera-side producers |
| `11_vet_unpatched_base.log` | `go vet ./...` on unpatched base (same 8 findings → attribution) |
| `13_go_os_chmod_windows.txt` | `go doc os.Chmod` — explains the NTFS test failure |
| `20_ffmpeg_rtsp_muxer_options.txt` | RTSP muxer has no `listen` option |
| `20_webrtc_<src>_offer.sdp` | minimal SDP offers (H264+H265+PCMA+PCMU) |
| `21_ffmpeg_rtsp_demuxer_listen_probe.txt` | ffmpeg demuxer `listen` rejects DESCRIBE |
| `21_webrtc_<src>_answer.sdp` | raw SDP answers (codecs, directions, candidates) |
| `22_webrtc_<src>_streams.json` | `/api/streams` with active producer + consumer sender counters |
| `30_mse_<src>_response.json` | MSE HTTP status/headers/bytes (and G.711 error text) |
| `31_mse_<src>_ffprobe.json` | ffprobe of captured fMP4 (codec, frame count) |
| `40_network_sockets.json` | per-PID TCP listeners/connections + UDP endpoints, wildcard analysis |
| `50_shutdown.json` | graceful `/api/exit?code=0` — exit code 0, children before/after, `no_orphans: true` |
| `51_signal_shutdown.json` | CTRL_BREAK_EVENT → `exit with signal: interrupt`, exit code 0, PID gone, no children |
| `52_cleanup_failure_path.txt` | failed-run demonstration: fake engine never healthy, exit 1, no surviving process (C02-R04) |
| `53_cleanup_signal_failure_path.txt` | signal-instance-never-healthy wrapper reproduction: signal PID tracked and terminated, exit 1 (C02-R2-01) |
| `92_cleanup.json` | always-run cleanup for camera/engine/signal: per-PID `alive_after_cleanup`, strict `all_terminated`, `tracked_engines` |
| `60_metrics.json` | wall clock, RSS samples, binary sizes, port map |
| `90_engine.log`, `90_camera.log` | engine stdout/stderr for the recorded run |
| `summary.json` | machine-readable matrix, checks, findings, limitations |
| `99_evidence_manifest.json` | SHA-256 of every evidence file; final snapshot is refreshed after cleanup so it includes `92_cleanup.json` and `90_*.log` |

Reproduction commands (from the worktree, evidence/scratch paths as used here):

```powershell
# 1. engine source mirror (SSH; HTTPS was blocked on this network)
git clone --no-checkout git@github.com:AlexxIT/go2rtc.git <scratch>/src/upstream-clone

# 2. two clean builds + cross-compiles (path to portable Go first)
$env:PATH = "<toolcache>/go/go1.27.4/go/bin;" + $env:PATH
$env:GOPROXY = "https://goproxy.cn,direct"   # only needed to populate the module cache once
py -3 scripts/engine/build_engine.py --target windows/amd64 --clone <clone> `
  --work <scratch>/build-a --output <scratch>/bin/go2rtc-a.exe --provenance <scratch>/provenance-a.json
py -3 scripts/engine/build_engine.py --target windows/amd64 --clone <clone> `
  --work <scratch>/build-b --output <scratch>/bin/go2rtc-b.exe --provenance <scratch>/provenance-b.json
py -3 scripts/engine/build_engine.py --target darwin/arm64 --clone <clone> `
  --work <scratch>/build-mac --output <scratch>/bin/go2rtc-darwin-arm64 --provenance <scratch>/provenance-mac.json
py -3 scripts/engine/build_engine.py --target linux/amd64 --clone <clone> `
  --work <scratch>/build-linux --output <scratch>/bin/go2rtc-linux-amd64 --provenance <scratch>/provenance-linux.json

# 3. tests (no -race locally; use Linux CI for -race)
cd <scratch>/build-a/source
CGO_ENABLED=0 GOTOOLCHAIN=local go test -count=1 ./internal/api/... ./internal/xiaomi/... ./pkg/xiaomi/miss/... ./internal/streams/...
go vet ./...

# 4. synthetic stream verification (loops back to 127.0.0.1 only)
py -3 scripts/engine/poc_stream_check.py --engine <scratch>/bin/go2rtc-a.exe `
  --outdir <repo>/.agent-local/evidence/C02 --workdir <scratch>/poc-work
```

`go2rtc -version` output for the built binary: `go2rtc version 1.10.0+dev. () windows/amd64`
(`-buildvcs=false` means the revision string is empty by design).



---

## C10 supersedes (added by task C10, 2026-12-07 — C02 text above is unchanged)

C02 shipped the engine as `pinned base + engine_patch/go2rtc_camdeck.patch` and recorded
two findings to be fixed later (wildcard pion mDNS sockets; RTSP/`:8554` and the
config-write/CRUD surface). **C10 supersedes that build for shipping purposes:**

- the engine is now built from five layered patches (`engine/patches/01-camdeck` …
  `05-integration`), applied and hash-verified in order by
  `scripts/engine/build_engine.py` (default mode); the frozen upstream patch in
  `engine_patch/` is untouched and still reproducible with `--reference-patch`;
- minimal build: **13,947,904 B** windows/amd64, SHA-256
  `6542d25ba70350e53ab2e6a8954da056c43b93862f19fe22c051552434bf650e`, two independent
  clean builds identical (C02 reference: 21,406,720 B / `9baef1a3…`). The C10 pre-C10b
  build was 13,965,312 B / `1e9bc42f…`; C10b removed the insecure TLS dial branch and
  the upstream insecure HTTP client, so the hardened hash is the current one;
- module dep graph 494 → 369 packages; 47 upstream HTTP routes removed; config-write/CRUD,
  `exec:`/URL sources, HLS/WebSocket/ONVIF/homekit/hass/RTMP/hardware/tunnel modules are
  not compiled; `/api/config`, `/api/log`, `/api/restart`, `/api/exit` answer 404;
- the engine now starts only from a `CAMDECK-PIPE/1` stdin handshake (session key +
  in-memory YAML); media/signalling require per-stream capability tokens
  (`X-CamDeck-Capability`, 401/403 semantics) and the control API is HMAC-signed
  (`GET /control/health` with a server proof);
- exact-origin CORS/preflight implements ADR-0004 on the Go side (never `*`); C10b runs
  the loopback Host/Origin/Sec-Fetch-Site checks before the 204 preflight answer, so a
  foreign-Host or cross-site preflight is 403 (ADR-0004 §5.4.2);
- C10b also removed the `rtsps:`/`rtspx:` sources and the `pkg/tcp.Dial`
  `InsecureSkipVerify` branch (TLS verification is never disabled); repair round 1
  additionally refuses RTSP `#transport=wss://…`/`httpx://…` fragments (they reached the
  upstream WebSocket/insecure-HTTP client) and removes the upstream
  `httpx:`/https-IP `InsecureSkipVerify` client, so no certificate-based TLS path in the
  shipped engine disables verification;
- pion mDNS is disabled and WebRTC binds a loopback UDP mux: **no wildcard UDP sockets,
  loopback-only ICE candidates** (`40_sockets_idle.json`, `41_sockets_media.json`);
- synthetic matrix re-run on the minimal engine: H.264/H.265 MSE + H.264/H.265/G.711
  WebRTC PASS, G.711 MSE still UNSUPPORTED (unchanged), JPEG snapshot PASS. Evidence:
  `<repo>/.agent-local/evidence/C10/` (`summary.json`, `20_negative/`, `21_media/`).

Details, the D1–D15 kept/removed map and the C08 re-validation list are in
`docs/engine/minimisation.md` and `docs/engine/threat-surface.md`.
