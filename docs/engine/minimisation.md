# C10 — minimal Go engine: layered patches, removed surface, C05 pipe/token, C04 CORS, mDNS fix

- Status: **PASS_WITH_BLOCKED** (functional, security and media matrices green on the
  layered build; `-race`, macOS runtime and the C08 E2E remain blocked — see §11)
- Task: C10 (engine minimisation), branch `task/c10-engine-min`, base
  `9ed805f` (`main` with C01/C02/C03/C05/C06/C12 merged)
- C10b follow-up (branch `task/c10b-engine-hardening`, base `c5f5281`): fixed the two
  non-blocking review observations that violated a frozen clause/invariant — the CORS
  preflight now runs **after** the loopback Host/Origin/Sec-Fetch-Site checks
  (ADR-0004 §5.4.2), and the `rtsps:`/`rtspx:` sources are removed together with the
  insecure TLS dial branch, so the rtsps/rtspx path can no longer disable TLS
  verification. Repair round 1 also closes the reachable `#transport=` → WebSocket →
  upstream `httpx:`/https-IP insecure-client path and removes that insecure client.
- C10c follow-up (branch `task/c10c-multi-consumer`, base `3a68368`): the C08 E2E
  hypothesis that the minimised engine serves only one concurrent consumer per
  registered stream was **refuted** by a direct probe (12 MSE + 4 real WebRTC consumers
  all receive media from the same synthetic camera). Three latent fan-out defects were
  fixed anyway in layer 04: `pkg/core` child reads were unsynchronised while consumers
  attach/detach, and the `Receiver.Input` snapshot copied only the slice header — which
  aliases the backing array that `Node.RemoveChild` compacts in place, so a teardown
  during fan-out could skip one consumer and deliver another twice (C10c-R01); and the
  per-stream consumer count was unbounded (a token holder could exhaust engine memory /
  camera RTSP slots). The engine now has a bounded fan-out contract:
  `MaxConsumersPerStream = 16`, the 17th consumer is refused with **503 +
  `Retry-After: 1`** (RTSP: session closed), and a released slot is reusable. C08's
  observed single-tile grid is **not** this engine path: its own trace has `videos: 1`
  and slots 1–8 with `deviceId: null` (renderer slot assignment), so C08 must fix the
  renderer and re-run the E2E against this build. Every hash/size below is the
  post-C10c value.
- Date: 2026-12-07 (C10c evidence 2026-12-08)
- Engine base: `AlexxIT/go2rtc` `e220416fd477324be6d4e85491b1b2903a8bf4ee` (v1.10.0)
- **DAG deviation (recorded):** C10 was started before C08 by lead decision because its
  inputs were already merged. C08 must re-run its E2E and its port/capability checks
  against this engine (§9.3); C10's acceptance is engine-local and is met here.
- Evidence: `<repo>/.agent-local/evidence/C10/` for C10 (gitignored),
  `<repo>/.agent-local/evidence/C10b/` for the C10b re-verification and
  `<repo>/.agent-local/evidence/C10c/` for C10c — `99_summary.json`,
  `99_evidence_manifest.json` (SHA-256 of every evidence file), `10_layer_apply.txt`,
  `11_build_a.json`/`12_build_b.json`, `20_negative/`, `21_media/`, `30_go_test.txt`,
  `31_go_vet.txt`, `32_deps_{base,c02,final}.txt`, `33_endpoint_inventory.json`,
  `40_sockets_idle.json`, `41_sockets_media.json`; C10c adds `22_multi/` (12 MSE + 4 WebRTC
  consumers, cap) and the re-run `20_negative/` + `21_media/` matrices.

This document supersedes the C02 statement that the engine is built from a single frozen
upstream patch. C02's report is kept unchanged; a "C10 supersedes" note is appended to
`docs/engine/poc-report.md`. The frozen upstream patch in `engine_patch/` is untouched and
remains reproducible (`build_engine.py --reference-patch`).

---

## 1. Layered patches

The engine source is produced by applying eight reviewable diffs to a pristine checkout of
the pinned base commit, in this order. Each patch is verified against
`engine/upstream.lock.toml` before `git apply --check`, and the check must pass before
`git apply` is run. There is no fuzzy application.

| # | Patch | SHA-256 | Bytes | What / why |
|---|---|---|---:|---|
| 1 | `01-camdeck.patch` | `c78a8152da678a93654fa2180afbb6cd04c2776024a271faa80f32c2c2d12329` | 156,136 | Xiaomi local/cloud protocol core (MISS/CS2 producer, cloud client, events, timeline, PTZ), split **by file** out of the frozen upstream patch. No content is rewritten. |
| 2 | `02-compat.patch` | `f8d986377c42016f6b965dae569fcbaaa93b78ee3a7a794c5c793cf20a582563` | 21,507 | Remaining upstream-patch hunks: H.265 RTP, RTSP consumer, node/config/loopback compatibility, C02 tests. Together with 01 this reproduces the C02 binary byte-for-byte. |
| 3 | `03-security.patch` | `c7dae8bc73ed96c8f5a1bd5d80ce2f4220d46a8037d007b4258d546cb4bdd3d3` | 194,437 | New: `internal/camdeck` (HMAC, capability tokens, control API, exact-origin CORS, loopback config validator), endpoint enforcement, removal of config-write/CRUD/exec/URL/RTSP-default/verbose-diagnostics surfaces, pion mDNS wildcard fix, C10b: loopback checks run before the CORS preflight 204, `rtsps:`/`rtspx:` sources and the insecure TLS dial branch removed; repair r1: non-tcp/udp RTSP `#transport=` fragments and the upstream `httpx:`/https-IP insecure HTTP client removed. |
| 4 | `04-minimal.patch` | `b5a4deed43875578d183be4c05bd24d1a8f9be2bbf9b1fc243591f2785a00b6c` | 115,362 | Build only the product modules (app/api/streams/rtsp/webrtc/mp4/mjpeg/xiaomi/ffmpeg); drop HLS, WebSocket API, hardware/device capture, third-party camera modules, tunnels; trim ffmpeg to a snapshot helper and MJPEG to `/api/frame.jpeg`. C10c adds element-copy child snapshots in `pkg/core` (with the deterministic `RemoveChild`-during-`Input` regression test), the per-stream consumer cap (16) with explicit 503/RTSP refusal, and concurrent-attach tests. |
| 5 | `05-integration.patch` | `489a9e6f5b524200fc95db3014a80a3ff4414f79e1ae96038bbd8e3783a6d03c` | 19,438 | `CAMDECK-PIPE/1` stdin bootstrap: session key + in-memory YAML, EOF-required, digest-checked; no config file, path or flag; handshake tests. |
| 6 | `06-diagnostics.patch` | `c04da8c45e10ef527d7613c04a48576e5fdee60a98cf7cf21fffd08ce0bcdb91` | 76,521 | C21, pure additions (§12): the MISS producer's dial and SD-seek keyframe lines (module `miss`), and the config validator admits exactly `log.miss: info`. No existing media-path line changes. |
| 7 | `07-init-from-keyframe.patch` | `2e7eb16bb6a5cb235228b6a75b6fdc8cb56529f672751cfdf23648a8adf613e2` | 68,783 | C22 (§13): the mp4 consumer builds its fMP4 init segment at its own first keyframe, from that keyframe's in-band VPS/SPS/PPS when they differ from the producer codec's sets, and sends `Content-Type` only once that init is resolved. No route, parameter or authentication change. |
| 8 | `08-two-step-seek.patch` | `5fbac609d3e257f97df66b5cb4de52ff90376366c0883a6245b4c39b415c5faa` | 69,000 | C25 (§14): a seek from live to a non-zero in-file offset is primed at the recording's start and only then moved to the requested position; nothing is forwarded before the position keyframe, a silent prime/position fails with 504/422 and re-dials live, and a live switch is a no-op on an already-live producer. No new route, token or second camera session. |

Order, base SHA and per-patch hashes are pinned in `engine/upstream.lock.toml`
(`[engine.patch.layers]`). `scripts/engine/build_engine.py` applies the layers by default
and only falls back to the C02 reference patch with `--reference-patch`.

Evidence that the patch set is complete and reproducible:

- `10_layer_apply.txt` is the C10 evidence for layers 01–05 on a pristine `e220416` tree
  (579 tracked files + 26 patch-added files = 605 files compared, 0 differences against the
  C10 development tree). It does not cover layers 06–08: for every build, each layer's
  `git apply --check`/`git apply` exit code (and the applied order, base commit and patch
  SHA-256) is recorded in that build's provenance JSON (`patch.applied_in_order`,
  `patch.git_status_after_patches`), which is how C25's eight-layer tree is proven;
- `11_build_a.json` / `12_build_b.json` (re-run by C10c): two independent clean source
  trees built by the builder produce the **same** binary, `windows/amd64` 13,954,048 B,
  SHA-256 `424e5291b93dcb94ea4c9d3f8d778052017d3318775a6df541169f91dff04b16`
  (C10b's build was 13,947,904 B / `6542d25b…`; the hash changes because layer 04 now
  carries the C10c fan-out fix and cap). **Since C25 (§14) the shipped binary is the
  eight-layer build: 14,008,832 B /
  `aba8d92856b0f20df6d3609020260cc460ff37dd04d09a1374f6bf7dcf1a1957` (the seven-layer C22
  build was 13,996,032 B / `da2d9d87157ee1228d874d7ddd0f90ad73ee029422216d76d0633924d23e1d15`,
  the six-layer C21 build 13,980,160 B / `29e5d130…`);**
  every earlier hash in this document is the historical record of its own step;
- with only layers 01+02 applied the build still reproduces the C02 reference binary
  21,406,720 B / SHA-256 `9baef1a3…` exactly.

---

## 2. Security minimalisation (03 + 04)

### 2.1 Removed

| Removed surface | Patch | Evidence (negative test in `engine/tests/negative_matrix.py`) |
|---|---|---|
| `GET/POST/PATCH /api/config` (whole config read + **write**) | 03 | endpoint inventory + `removed.GET./api/config`, `removed.POST.…`, `removed.PATCH.…` → 404 |
| `GET/DELETE /api/log`, `POST /api/restart`, `POST /api/exit` | 03 | `removed.…` → 404 |
| `GET /api`, `GET /api/stack`, `GET /api/ffmpeg` (verbose diagnostics, D9) | 03/04 | `removed.…` → 404; `log.level` now restricted to info/warn/error by the config validator |
| Stream CRUD `PUT/PATCH/POST/DELETE /api/streams`, `GET /api/streams`, `GET /api/streams.dot`, `GET/PUT /api/preload`, `GET /api/schemes` | 03 | `removed.…` → 404; dynamic stream registration removed (`streams.GetOrPatch` only resolves registered ids) |
| `POST /api/stream` (unauthenticated publish), `http:`/`https:`/`httpx:`/`tcp:` URL sources | 03 | `removed.POST./api/stream` → 404; startup config with `http://`/`tcp://` source exits 2 (`pipe-refused.http-source`, `pipe-refused.tcp-source`) |
| `rtsps:`, `rtspx:` sources (TLS-wrapping RTSP) and the upstream `tcp.Dial` `InsecureSkipVerify` branch | 03 (C10b) | startup config with either scheme exits 2 (`pipe-refused.rtsps-source`, `pipe-refused.rtspx-source`); the handlers are not registered and `pkg/tcp` only dials plain `rtsp`/`rtmp`; Go tests `TestValidateEngineConfigRejectsDangerousSurfaces` / `TestDialRejectsTLSWrappingSchemes` |
| RTSP `#transport=` values other than empty/`tcp`/`udp`, and the upstream `httpx:`/https-IP insecure HTTP client | 03 (C10b repair r1) | config with `#transport=wss://…` or `#transport=httpx://…` exits 2 with no listener and no dial (`transport-refused.wss`, `transport-refused.httpx`); the WebSocket transport is not compiled and `pkg/tcp/request.go` has no insecure TLS config (`httpx:` refused explicitly); Go tests `TestValidateEngineConfigRejectsDangerousSurfaces` (`transport-*` cases), `TestDialRejectsNonPlainTransport`, `TestDoRefusesInsecureHTTPX` |
| `exec:`, `echo:`, `expr:`, `ffmpeg:` sources, the `ffmpeg` API/device/hardware probing, self re-exec daemon mode | 03 (registration) + 04 (build) | `pipe-refused.exec-source` → exit 2; `go list -deps` no longer contains `internal/exec`, `internal/echo`, `internal/expr`, `internal/ffmpeg/{device,hardware}`; snapshot helper runs only an absolute `ffmpeg.bin` |
| `/api/xiaomi` credential CRUD (login with password/pass-token over HTTP, token delete) and `/api/xiaomi/events*` cloud-clip endpoints | 03 | endpoint inventory; `removed.GET./api/xiaomi`, `removed.GET./api/xiaomi/events` → 404 |
| HLS (`/api/stream.m3u8`, `/api/hls/*`), MJPEG/ASCII/Y4M streams, RTMP/FLV, ONVIF (`/onvif/*`), homekit, hass, WebTorrent, wyoming, ngrok/pinggy tunnels, hardware capture, WebSocket API (`/api/ws` and the `mse`/`mp4`/`mjpeg`/`hls`/`webrtc` WS handlers) | 04 | `removed.…` → 404 for every route; `go list -deps` no longer contains `internal/hls`, `internal/api/ws`, `gorilla/websocket`, `internal/onvif`, `internal/rtmp`, … |
| Static web UI (`www` embed) and TLS/Unix listeners on the API | 03 | the `www` embed and `crypto/tls` listener code are not compiled; endpoint inventory has no `/` route |
| Default RTSP listener `:8554`, wildcard CORS `origin: "*"`, default external STUN servers (`stun.cloudflare.com`, `stun.l.google.com`), wildcard UDP mDNS sockets | 03 | `pipe-refused.wildcard-api`, `pipe-refused.external-stun`, `pipe-refused.wildcard-origin` → exit 2; `40_sockets_idle.json` has no `:8554` and no wildcard endpoint; `41_sockets_media.json` has no `0.0.0.0`/`[::]` UDP socket |

The config file is never written: `app.PatchConfig` is fail-closed, the CRUD routes are
gone, and the engine's working directory stays empty in the negative matrix
(`config.not-written`). Xiaomi pass tokens exist in the in-memory YAML only.

Accepted TLS residual (recorded, not over-claimed): the Xiaomi local protocol's
PSK-only DTLS package `pkg/tutk/dtls` is **not in the shipped minimal engine**: it is
compiled only in the non-shipped C02 reference build, its only importer `pkg/wyze` is
excluded from the minimal build, and the compiled `pkg/tutk` used by the Xiaomi
legacy/MISS paths imports no `crypto/tls`/`pion/dtls`. Its PSK comes from the Wyze
ENR/MAC (`CalculateAuthKey`/`DerivePSK`), not a Xiaomi pass-token, so with PSK-only
ciphers there is no X.509 certificate whose verification could be disabled.

### 2.2 Kept (each with a positive test)

| Kept surface | Positive evidence |
|---|---|
| Xiaomi local/cloud protocol (`xiaomi://` source, MISS/CS2 producer) | config validator accepts it; `kept-gate.timeline` reaches the handler with a valid token (502 without a camera, i.e. past the auth gate); C06 golden vectors unchanged (C06 tests) |
| RTSP/TCP pull (`rtsp:` source only; `rtsps:`/`rtspx:` refused) | synthetic media matrix: engine pulls H.264/H.265/G.711 over plain `rtsp:` from the loopback camera instance; the TLS-wrapping schemes are covered by the negative tests above, not by the media matrix |
| MSE fMP4 `/api/stream.mp4`, `/api/frame.mp4` | H.264 and H.265 ffprobe PASS in `21_media/21_media_matrix.json` |
| WebRTC signalling `POST /api/webrtc` | H.264, H.265 and G.711 SDP answers PASS, one loopback host candidate each |
| H.264/H.265/AAC/PCMA/PCMU codec set | media matrix; C02 codec list unchanged |
| JPEG snapshot `/api/frame.jpeg` (VID-14) | `snapshot.h264` PASS: 200 `image/jpeg`, valid JPEG magic, snapshot capability required |
| SD timeline `/api/xiaomi/timeline`, `/api/xiaomi/playback`, PTZ `/api/xiaomi/ptz` (VID-16/17/11) | capability-gated: timeline/playback require `read` on the stream, PTZ requires `ptz`; `did` must match the registered stream; an unregistered URL or foreign `did` is refused (`kept-gate`, `scope.*`, `dynamic.*`) |
| Control API `GET /control/health` | `control.signed` 200 + `X-CamDeck-Server-Proof` verified; `control.unsigned/stale/wrong-host` → 401 |

---

## 3. C05 contract on the Go side

### 3.1 `CAMDECK-PIPE/1` (stdin)

`internal/camdeck/pipe.go` implements the reader that C05's Rust supervisor writes:

- one bounded line (≤512 B including `\n`), exactly four space-separated fields;
- version must be exactly `CAMDECK-PIPE/1`;
- session key must be the **canonical** 43-character unpadded base64url encoding of
  32 bytes (a second encoding of the same bytes is rejected);
- announced body length 1…256 KiB, body read exactly, SHA-256 compared in constant time;
- the next read must be EOF (trailing bytes → refuse);
- the key lives in memory only: no log line, no file, no environment, no wire value.

`app.Init` takes **no config argument**: `os.Args` must be exactly `[binary_path]`, the
handshake is read from stdin, the YAML is validated in memory, and the engine exits 2 on
any error. There is no unauthenticated mode. Tests: `internal/camdeck/pipe_test.go`,
`internal/app/app_test.go`, plus process-level refusals
(`empty-stdin`, `wrong-version`, `bad-digest`, `trailing-data`, `bad-key`,
`oversize-config`, `missing-api`, `wildcard-*`, `exec-source`, `http-source`,
`verbose-log`, `relative-ffmpeg` — all exit 2, no listener, no file, key not in stderr).

### 3.2 Capability tokens

`internal/camdeck/token.go` verifies the C05 `c1.<claims-b64url>.<mac-b64url>` format:
HMAC over `b"camdeck-fork/capability-token/v1\0" || claims-b64` keyed with the
session key; claims `{"v":1,"s":<stream>,"e":<expiry>,"o":<ops>,"n":<nonce>}` with unknown
fields rejected; stream ids 1…128 printable ASCII; ops bits 1/2/4 (read/snapshot/ptz).
Verification order is structure → version → MAC (constant time) → claims → expiry →
scope. Status mapping is the frozen C04 contract:

- **401** absent, malformed, tampered, foreign-key or expired token;
- **403** valid token bound to another stream or lacking the operation.

The token is accepted from `X-CamDeck-Capability` (the ADR-0004 header) or the equivalent
`Authorization: Bearer` transport used by `crates/engine/src/client.rs`; two different
tokens in one request are rejected.

Enforced on `/api/stream.mp4`, `/api/frame.mp4` (read), `/api/frame.jpeg` (snapshot),
`POST /api/webrtc` (read), `/api/xiaomi/timeline` + `/api/xiaomi/playback` (read),
`/api/xiaomi/ptz` (ptz). Cross-language compatibility is proven end-to-end: the Python
matrices mint tokens exactly as `crates/security/src/token.rs` does and the Go engine
accepts them; tampered/expired/foreign tokens are rejected with the expected status.

### 3.3 Signed control API

`internal/camdeck/control.go` implements `GET /control/health`: `X-CamDeck-Timestamp`
(±30 s), `X-CamDeck-Nonce` (16 lowercase hex), `X-CamDeck-Signature` = HMAC over
`GET /control/health / <ts> / <nonce> / <Host>` with the request domain; the response
carries `X-CamDeck-Server-Proof` = HMAC over `<status> / <nonce>` with the response domain.
This matches `crates/security/src/mac.rs` and `crates/engine/src/client.rs` (the Rust
lifecycle tests are the contract reference). Unsigned, stale, wrong-path, wrong-Host and
wrong-method requests are refused. Replay inside the ±30 s window is the accepted residual
documented in ADR-0002 §4.

---

## 4. C04 CORS / preflight contract

`MiddlewareCORS` is implemented in `internal/camdeck/config.go` (there is no
`internal/camdeck/cors.go`); the request pipeline order is assembled in
`internal/api/api.go` (`newAPIHandler`). It implements the frozen contract on the Go
side:

- `Access-Control-Allow-Origin` is the **exact** pinned app origin (`api.origin`), never
  `*`; `Vary: Origin` is always set;
- `OPTIONS` from the pinned origin returns **204 before** any media/signalling handler,
  with `Access-Control-Allow-Methods: GET, POST, OPTIONS`, `Access-Control-Max-Age: 600`
  and `Access-Control-Allow-Headers: Content-Type, X-CamDeck-Capability`;
- an `Origin` that is not exactly the pinned origin is refused with **403** before the
  handler;
- the upstream `Host` / `Origin` / `Sec-Fetch-Site` middleware is unchanged
  (`middlewareLoopbackHost`) and is the **outer** wrapper — it runs *before* the CORS
  preflight short-circuit, so a preflight with a foreign `Host` or
  `Sec-Fetch-Site: cross-site` is **403** and never receives a 204 CORS answer
  (ADR-0004 §5.4.2: "the checks must still run for the preflight", fixed by C10b);
- the config validator refuses `api.origin: "*"`, a non-loopback origin, `https` (no TLS
  listener) and paths/queries in the origin.

With no pinned origin no CORS header is emitted at all, so a browser cross-origin request
fails closed. **C08 must render `api.origin`** (the exact loopback app origin) in the
in-memory YAML; the C05 renderer currently does not (see §9.3).

---

## 5. pion mDNS wildcard fix

`pkg/webrtc/api.go` now calls `s.SetICEMulticastDNSMode(ice.MulticastDNSModeDisabled)` and
`internal/webrtc` binds an ephemeral **loopback UDP mux** (`127.0.0.1:0`) when no WebRTC
listener is configured, always includes the loopback candidate and never gathers host
candidates on other interfaces.

Measured on the layered build (`40_sockets_idle.json`, `41_sockets_media.json`):

- idle: only `127.0.0.1:<api>` TCP listener and the loopback UDP mux; **no `:8554`**;
- during an active MSE stream and a fresh WebRTC peer connection: every TCP listener,
  TCP peer and UDP endpoint is `127.0.0.1`/`::1`; **zero wildcard UDP sockets**
  (C02 measured 3 wildcard mDNS pairs per WebRTC consumer);
- every WebRTC SDP answer has exactly **1 loopback host ICE candidate**; no LAN/IPv6
  link-local candidate is emitted (this was a real finding of this task: without a mux,
  pion gathered host candidates on every interface).

Residual: DTLS/ICE media is not established by the synthetic harness; it verifies
signalling, candidate and socket state, as C02 did. Browser decode remains C03/C08.

---

## 6. Before / after

| Metric | C02 reference (single patch) | C10 minimal (layers 01–05) | Delta |
|---|---:|---:|---:|
| `go list -deps .` packages | **494** | **369** | **−125** |
| Windows/amd64 binary | 21,406,720 B | **13,947,904 B** | **−7,458,816 B (−34.84 %)** |
| HTTP endpoints registered (source inventory) | **51** (upstream) | **8** | **47 upstream routes removed**; the final 8 = 4 upstream media routes kept (`/api/stream.mp4`, `/api/frame.mp4`, `/api/frame.jpeg`, `/api/webrtc`) + 3 new Xiaomi control routes + `/control/health` |
| Default listeners | API `:1984`, RTSP `:8554`, WebRTC `:8555`, wildcard mDNS UDP | API: configured loopback only; RTSP: **disabled by default**; WebRTC: loopback ephemeral mux; no wildcard UDP | no unauthenticated network listener |
| Flags | build-identical (2 clean builds) | build-identical (2 clean builds) | reproducible |
| Module deltas (examples) | `internal/exec`, `internal/http`, `internal/hls`, `internal/onvif`, `internal/rtmp`, `internal/hass`, `internal/homekit`, `internal/webtorrent`, `internal/wyoming`, `internal/api/ws`, `gorilla/websocket`, `internal/ffmpeg/{device,hardware}` present | **absent from the build** | see `32_deps_*.txt` |
| Remaining package of note | `os/exec` + `pkg/shell` | still present, but only for (a) the pinned absolute `ffmpeg.bin` snapshot helper and (b) the Xiaomi PCM/backchannel helper; no `exec:`/shell source is registered | documented residual, no source surface |

Endpoint inventory detail is in `33_endpoint_inventory.json` (kept: `/api/frame.jpeg`,
`/api/frame.mp4`, `/api/stream.mp4`, `/api/webrtc`, `/api/xiaomi/{timeline,playback,ptz}`,
`/control/health`).

---

## 7. Tests

### 7.1 Go tests / vet

Command and exit codes (canonical patched tree, `builder-a/source`; re-run by C10b on
the hardening build):

```
CGO_ENABLED=0 GOTOOLCHAIN=local go test -count=1 ./internal/camdeck/... ./internal/api/... \
  ./internal/streams/... ./internal/mp4/... ./internal/mjpeg/... ./internal/webrtc/... \
  ./internal/ffmpeg/... ./internal/rtsp/... ./internal/xiaomi/... ./internal/app/... \
  ./pkg/core/... ./pkg/webrtc/... ./pkg/tcp/... ./pkg/rtsp/...
exit 0
```

`30_go_test.txt` records the full output (including the new
`internal/api/cors_order_test.go`, the `rtsps`/`rtspx` config refusals,
`pkg/tcp/dial_test.go`, `internal/streams/multi_consumer_test.go` and
`pkg/core/fanout_test.go`). `go vet ./...` exits **1** with exactly the same 8
pre-existing upstream findings as C02 (`pkg/bits`, `pkg/mqtt`, `pkg/webrtc`); no new
finding was introduced (`31_go_vet.txt`). `-race` is **BLOCKED**: it requires cgo,
which is disabled on this host; CI must run it on Linux.

`pkg/core/fanout_test.go::TestReceiverInputSnapshotSurvivesRemoveChild` is the
deterministic C10c-R01 regression test: the first child removes its sibling during
fan-out, so a header-only `Receiver.Input` snapshot delivers `[0 2 3 3]` while an
element copy delivers `[0 1 2 3]`. It fails on the pre-repair patch and passes on this
one without `-race` (`34_fanout_regression.txt`).

### 7.2 Negative matrix (`engine/tests/negative_matrix.py`)

**112 checks, 0 failed, exit code 0** on the layered build
(`20_negative/20_negative_matrix.json`). It covers: 18 bootstrap/pipe/config refusals
(exit 2, no listener, no file, no key in stderr; incl. `rtsps`/`rtspx`/`tcp` sources and
a truncated body); 2 RTSP `#transport=` refusals (config with `#transport=wss://…` or
`#transport=httpx://…` → exit 2, no listener, **no TCP dial to the transport target**;
`20_negative/13_transport_refusals.json`); 44 removed endpoints → 404; 7 unauthenticated
media/signalling endpoints → 401; 4 invalid token classes → 401; 5 scope violations →
403; 4 kept endpoints pass the gate with a valid token; 3 URL-shaped unregistered stream
ids → 404 (no dynamic registration); method gating → 405; 5 control API checks (signed
200 + proof, unsigned/stale/wrong Host 401, POST 405); 5 Host/Origin/Sec-Fetch-Site
refusals → 403; 5 CORS/preflight checks: valid preflight 204 with exact ACAO +
`Vary: Origin` + ACAM + ACAH + max-age, foreign-Host preflight **403**, cross-site
preflight **403**, foreign-origin preflight 403, exact-origin GET keeps ACAO + Vary
(`20_negative/12_cors_matrix.json`); config-not-written (the main config also carries a
valid `#transport=tcp` stream, so the transport restriction does not over-block); idle
socket inventory (loopback only, no `:8554`).

C10c adds 6 checks on a live synthetic camera stream (`20_negative/14_consumer_cap.json`):
the multi-consumer path still answers 401 without a token, 403 for a token bound to
another stream and 401 for an expired token; 16 concurrent consumers are accepted, the
17th gets **503 + `Retry-After: 1`**, a replayed bearer token cannot bypass the cap, and
a released slot is reusable (200). Regression control: the same matrix run against the
pre-C10b binary (`1e9bc42f…`) fails exactly the six C10b checks (both preflights return
204 with the exact ACAO; `rtsps`/`rtspx` configs and `#transport=wss`/`#transport=httpx`
configs are accepted and the old engine starts) — `22_negative_old_binary/…`, 6 failed.

### 7.3 Synthetic media matrix (`engine/tests/media_matrix.py`)

**9 checks, 0 failed, exit code 0** (`21_media/21_media_matrix.json`,
`21_media/23_feature_matrix.tsv`), topology identical to C02: ffmpeg → loopback RTSP
camera instance (the same layered binary) → engine under test → fMP4/WebRTC client.

| Source | MSE fMP4 | WebRTC | Snapshot |
|---|---|---|---|
| H.264 | **PASS** — 200, ffprobe `h264`, 1,075,126 B, preflight 204 | **PASS** — `video sendonly H264`, 1 loopback candidate | **PASS** — 200 `image/jpeg`, valid JPEG |
| H.265 | **PASS** — 200, ffprobe `hevc`, 254,159 B, preflight 204 | **PASS** — `video sendonly H265`, 1 loopback candidate | — |
| G.711 A-law | **UNSUPPORTED** — 500 `codecs not matched` (unchanged C02 finding, no transcode path) | **PASS** — `audio sendonly PCMA`, 1 loopback candidate | — |

The media matrix also runs the C05 control health check with the signed protocol and the
socket snapshots during MSE and WebRTC (§5).

### 7.4 Multi-consumer probe (`engine/tests/multi_consumer.py`, C10c)

**23 checks, 0 failed, exit code 0** (`22_multi/99_summary.json`). One synthetic RTSP camera
(the same layered binary, ffmpeg publish-only stream) is pulled by the engine under test;
the probe then runs:

| Phase | Consumers | Result |
|---|---|---|
| MSE | **12** concurrent, 12 distinct registered stream ids, 12 distinct valid tokens | every consumer: preflight 204, HTTP 200, `moov`=1, `moof`/`mdat` ≥ 248, ~2.1 MB in 8 s |
| WebRTC | **4** concurrent real ICE/DTLS/SRTP clients, 4 distinct stream ids/tokens | every consumer: HTTP 201, 1 loopback host candidate, track opened, ~2,060 RTP packets / ~1.8 MB in 6 s |
| cap | 16 concurrent MSE consumers on one stream | 17th request **503 + `Retry-After: 1`**; replayed token also 503; released slot → 200 |

This directly refutes the C08 hypothesis: the engine serves more than one consumer per
registered stream, including real WebRTC media (not signalling only). C08's grid trace
(`20_grids.json`, `99_summary.json`) shows only one tile ever opened (`videos: 1`,
slots 1–8 `deviceId: null`), which is renderer slot assignment, not the engine.

The Go regression test `pkg/core/fanout_test.go` (C10c-R01) covers the fan-out/teardown
interleaving deterministically without `-race`; it is part of the `go test` command in
§7.1 and the lock.

---

## 8. Reproduction

```powershell
$env:PATH = "<repo>/.agent-local/toolcache/go/go1.27.4/go/bin;" + $env:PATH
$env:CGO_ENABLED = "0"; $env:GOTOOLCHAIN = "local"

# layered build (two independent clean trees must hash identically)
py -3 scripts/engine/build_engine.py --clone <go2rtc-clone> `
  --work <scratch>/build-a --output <scratch>/bin/go2rtc-a.exe `
  --provenance <scratch>/provenance-a.json
py -3 scripts/engine/build_engine.py --clone <go2rtc-clone> `
  --work <scratch>/build-b --output <scratch>/bin/go2rtc-b.exe `
  --provenance <scratch>/provenance-b.json

# negative matrix (exit 0 expected)
py -3 engine/tests/negative_matrix.py --engine <scratch>/bin/go2rtc-a.exe `
  --outdir .agent-local/evidence/C10/20_negative --workdir <scratch>/neg

# synthetic media matrix (exit 0 expected; ffmpeg/ffprobe on PATH)
py -3 engine/tests/media_matrix.py --engine <scratch>/bin/go2rtc-a.exe `
  --outdir .agent-local/evidence/C10c/media --workdir <scratch>/media

# C10c multi-consumer probe (12 MSE + 4 real WebRTC consumers; exit 0 expected).
# --engine-source is the materialised engine tree (<scratch>/build-a/source); the probe
# builds engine/tests/webrtc_probe.go inside that tree's pinned module for the WebRTC
# clients, so no second dependency lock is introduced.
py -3 engine/tests/multi_consumer.py --engine <scratch>/bin/go2rtc-a.exe `
  --engine-source <scratch>/build-a/source `
  --outdir .agent-local/evidence/C10c/multi --workdir <scratch>/multi

# C02 reference build reproduction (optional)
py -3 scripts/engine/build_engine.py --reference-patch --clone <go2rtc-clone> `
  --work <scratch>/ref --output <scratch>/bin/go2rtc-ref.exe
```

The builder refuses to build (exit 2) when a patch hash, the order or the base commit in
`engine/upstream.lock.toml` does not match; it records both `git apply --check` and
`git apply` exit codes per layer in the provenance JSON.

---

## 9. C08 compatibility gate / what C08 must re-validate

9.1 The minimal engine still satisfies the C02 feature matrix (§7.3) and the C04 media
contract (§4): exact-origin preflight, capability header, 401/403 semantics, loopback
listeners and WebRTC answers on the new engine. C10b removed only the `rtsps:`/`rtspx:`
source schemes; the product renders plain `rtsp:` and `xiaomi:` sources, so C08 needs no
config change for that.

9.2 The engine now **requires** the C05 handshake before it starts. The Rust supervisor
already writes `CAMDECK-PIPE/1` and health-checks `/control/health`; the mock sidecar and
the lifecycle tests encode the same contract (`crates/security`, `crates/engine`).

9.3 C08 must, against this engine:

1. run its E2E (supervisor starts the real engine, health check, media playback) and
   confirm `CAMDECK-PIPE/1` + `/control/health` + `X-CamDeck-Server-Proof` still work;
2. render **`api.origin`** (the exact loopback app origin) in `EngineConfig::render_yaml`,
   otherwise browser media requests are refused by the exact-origin contract (fail closed);
3. if snapshot (VID-14) is required, pin **`ffmpeg.bin`** as an absolute path in the YAML
   (forward slashes or escaped backslashes on Windows; double-quoted `C:\...` YAML
   interprets `\f` as an escape); with no pin the snapshot endpoint fails closed;
4. re-check its ports/capability checks against the minimal engine, as required by the
   C10-before-C08 deviation;
5. keep `X-CamDeck-Capability` as the media header (or the `Authorization: Bearer`
   equivalent); the engine accepts both but rejects two different tokens;
6. **rebuild against the C10c engine hash** (C10b was built in parallel with C08):
   `engine/patches/04-minimal.patch` and `engine/upstream.lock.toml` changed, the
   windows/amd64 binary is now 13,954,048 B /
   `424e5291b93dcb94ea4c9d3f8d778052017d3318775a6df541169f91dff04b16`, and a stale C10b
   binary (13,947,904 B / `6542d25b…`) or C10 binary (13,965,312 B / `1e9bc42f…`) must
   not be used as evidence. The preflight order change is behaviour-visible only for
   invalid preflights (now 403 instead of 204); a valid pinned-origin preflight still
   returns 204 with the same headers.
7. **fix the renderer's grid slot assignment before re-running 4-up/9-up.** The C08
   `20_grids.json`/`99_summary.json` trace shows `videos: 1` and slots 1–8 with
   `deviceId: null`: only slot 0 was ever assigned/opened, so the engine was never asked
   for tiles 1–8. The engine-side multi-consumer hypothesis is refuted by
   `22_multi/99_summary.json` (12 MSE + 4 WebRTC consumers all receive media). Check
   `bootstrap()`/`autoFillGrid()`/persisted-layout handling in `apps/web/src/stores/app.ts`
   (with `rememberLayout: true` a one-slot persisted layout keeps a one-slot grid) and
   re-run the E2E with the C10c binary; the engine cap is 16 consumers per stream, well
   above the 9-up grid.

---

## 10. Kept/removed mapping vs C01 D1–D15

See `docs/engine/threat-surface.md` for the full table. Engine-side summary: D1
(config write/CRUD), D2 (URL passthrough), D3 (client-supplied source URL), D9 (verbose
diagnostics), D11 (plaintext config writes), D12 (unauthenticated PTZ), D13
(unauthenticated RTSP), D14 (ffmpeg transcode source) are fixed or removed in the engine;
D10 is fail-closed (loopback + mandatory token). D4–D8 and D15 are Python/server-scope and
outside the Go engine — they are not "fixed by C10" and must be handled where the Python
surface is ported (C07/C11/C14). This distinction is stated explicitly rather than counting
out-of-scope items as done.

---

## 11. BLOCKED

| Item | Reason |
|---|---|
| `-race` Go tests | `-race` needs cgo; `CGO_ENABLED=0` on this host. Run `go test -race` for the touched packages in Linux CI. |
| darwin/arm64 runtime verification | No macOS hardware in this environment; C10 only builds windows/amd64 (cross-compile not claimed). |
| C08 E2E | C08 was not merged when C10 started (recorded DAG deviation); C08 must re-run against this engine (§9.3). |
| Full real-time browser decode | Out of C10 scope (C03/C08); the matrix is signalling + fMP4 container + socket evidence, as C02. |

---

## 12. C21 — the diagnostics layer (`06-diagnostics.patch`)

- Date: 2026-12-10
- Why: on the owner's cameras an SD seek was acknowledged in 7 ms and never produced a
  recording, and another camera's recording looked enlarged at an unchanged decoder size.
  The engine is the only place that sees the recording's keyframes and parameter sets, and
  it logged nothing about them.
- What the layer adds (pure additions, no existing media-path line changed):
  - `INF miss: dial` once per successful `miss.Dial`: the camera `model`, `channel`,
    `protocol`, `hostless` (cloud-relay source) and `quality` that were requested;
  - `INF miss: seek keyframe` exactly once per seek / live switch, for the keyframe that
    passed every filter: `mode`, `codec`, `ts_delta` (distance from the seek target, or
    from the wall clock for live), the **cached** geometry the fMP4 init segment is built
    from versus the geometry the keyframe carries **in-band** (`cached_*` / `frame_*`:
    coded size and the conformance window or frame crop in pixels), `frame_ps`, and
    `ps_changed` when any in-band VPS/SPS/PPS differs from its cached counterpart;
  - `WRN miss: seek keyframe rejected` at most once per seek per reason
    (`playback_ts_not_epoch`, `stale_playback_tail`, `live_ts_drift`);
  - the config validator admits exactly `log.miss: info`; every other module key, every
    other value for `miss`, `format`, `output` and `level: trace|debug` stay refused with
    the same error shape and without echoing the value.
- Supervisor side: `crates/engine/src/config.rs` renders `log: {level: warn, miss: info}`;
  `pkg/xiaomi/miss` had no logger before, so module `miss` carries only these lines. They
  appear on the engine's **stdout** (go2rtc's default output), which the supervisor
  captures, redacts and tags like stderr.
- Privacy: fields are numbers, booleans, short codes and the camera model. `ts_delta` is a
  clamped difference; a device id, URL, host, IP, user id, token or absolute Unix timestamp
  is never emitted (did-sentinel tests for all three lines; free-form values pass
  `diagCode`, which discards anything containing `: / @ %`, whitespace, a long purely
  numeric value or an IPv4 shape).
- Pin: `windows/amd64` 13,980,160 B / SHA-256
  `29e5d13056ee821d3b5e6734086fd92246f3667f7dbc7186e52c22d063aba494` (+26,112 B vs C10c);
  369 module dependencies, unchanged.
- Verification (`.agent-local/evidence/C21-engine/`, gitignored): `go test` exit 0 for the
  lock package set (14 new tests / 32 sub-tests: hand-computed chroma-scaled SPS crops for
  H.265 and H.264, real x265/x264 vectors, malformed input never panics, every line,
  once-per-seek rate limit, did sentinel); `go vet ./pkg/xiaomi/miss/...` exit 0 and
  `go vet ./...` the same 8 pre-existing upstream findings; `media_matrix.py` 9/9 and
  `multi_consumer.py` 23/23 on this build; `negative_matrix.py` 111/112 on the stock harness
  because this host's `Get-NetTCPConnection` now reports the listener row with `State=2` —
  the unmodified pinned C10c binary fails the same single check, and a scratch harness copy
  that classifies `State=2` as a listener gives 112/112 (the repository harness is
  unchanged; its socket classification is a follow-up); end to end 28/28 with the real
  binary through the CAMDECK-PIPE handshake and a scratch-only synthetic loopback MISS/CS2
  camera: all seven `miss:` lines with `miss: info`, only the Warn lines with `level: warn`
  alone, and `miss: debug`, `xiaomi: info`, `format: json` refused with exit 2. Five
  builds from independent clean trees (three by the patch author, two through
  `scripts/engine/build_engine.py`) are byte-identical.
- Not proven: anything on a real camera. The synthetic camera reproduces the protocol and
  scripted timestamps/parameter sets only.

---

## 13. C22 — the init segment from each consumer's first keyframe (`07-init-from-keyframe.patch`)

- Date: 2026-12-10
- Why: the owner's camera streams live H.265 at 1920×1080 but records H.265 at 3840×2160
  (layer 06: `cached_w=1920 cached_h=1080 frame_w=3840 frame_h=2160 ps_changed=true`). An
  in-place SD seek keeps the producer, so the renderer's fresh MSE consumer per seek received
  an init segment built from the LIVE parameter sets and the 4K recording was shown in a 1080p
  frame. Upstream dials a dedicated playback stream per seek so go2rtc probes the codec from
  the recording; the minimised engine has no stream CRUD (§ threat-surface), so the init is
  taken from each consumer's own first keyframe instead. No camera session is added.
- What the layer changes (`pkg/mp4`, `internal/mp4`; +1,796/−54):
  - the consumer's fMP4 init segment (`ftyp`+`moov`: `hvcC`/`avcC`, `tkhd` size) is built when
    its **first accepted video keyframe** arrives, from the VPS/SPS/PPS that keyframe carries
    in-band when they differ from the codec's `sprop-*` sets (the track codec is rebuilt
    exactly as `AVCCToCodec` does, for both the muxer and the sender); when the sets are equal
    the init is byte-identical to the previous implementation's; with no in-band sets the
    codec's own sets are used;
  - the init is written into the consumer's buffer before the first fragment, so the wire stays
    `ftyp+moov` → `moof/mdat`; `Content-Type` is set only once the init is resolved (`OnInit`),
    so it names the codec the client actually receives;
  - senders start in `WriteTo` instead of `AddTrack`, so a keyframe can never build the init
    before every track was added; the audio-only consumer keeps the eager init; no goroutine,
    timer, I/O, route, parameter or authentication change; malformed AVCC never panics and
    keeps the codec's sets when nothing can be rebuilt;
  - independent-review fixes (revision 1): `OnInit` runs only while `WriteTo` is writing (a
    `writing` flag under the consumer mutex), so the response headers are never touched after
    the handler may return; an in-band parameter set replaces the cached one only when it is
    structurally plausible (NAL type, payload after the header, last RBSP byte non-zero — the
    stop bit is the last set bit, so a zero-padded or truncated tail is caught, while a cut
    that happens to end on a non-zero byte is not; SPS
    parseable with a plausible size, H.265 SPS at least three bytes past the shortest prefix the
    decoder accepts) — any failing set skips the whole replacement. Known limit: VPS/PPS have
    no syntax decoder in this tree, so a truncation ending on a non-zero byte is not detected;
  - independent-review fix (revision 2, C22-R06): the init build now runs on the sender goroutine,
    outside `net/http`'s panic recovery, so `writeInitLocked` contains a panic itself (deferred
    recover inside the callee; the caller still releases the consumer mutex): the write buffer is
    closed, no `OnInit` runs and the request aborts exactly as the six-layer code did when the
    serving goroutine panicked; the *merged* sets (in-band where carried, cached otherwise) pass
    the same structural validation before any override. A malformed cached parameter set from a
    broken camera/SDP therefore no longer kills the shared engine process.
  - By design, an in-band SPS/VPS/PPS that fails the structural validation is treated as absent:
    the consumer keeps the codec's cached sets, so an implausible "recording" set produces the
    pre-C22 picture rather than a broken init segment. Residual: a truncation that happens to
    end on a non-zero byte is not detected for VPS/PPS (no syntax decoder in this tree), and the
    contained failure ends as an empty 200 without `Content-Type`, which the renderer reports as
    a terminal `codec` error instead of a retryable `fetch` failure.
- Renderer side (same change, C22 "codec from the stream"): the SourceBuffer MIME is the
  `Content-Type` of the media response itself — the engine answers only once its producer is
  up — and an unmeasured `stream_open` codec (`probed=false`, the 2 s probe) is no longer
  treated as H.264. That removed the owner's reconnect storm (10 s camera login → probe
  timeout → H.264 decoder on an H.265 stream → WebRTC fallback → camera re-login refused).
- Pin: `windows/amd64` 13,996,032 B / SHA-256
  `da2d9d87157ee1228d874d7ddd0f90ad73ee029422216d76d0633924d23e1d15` (+15,872 B vs C21);
  module dependencies unchanged.
- Verification (`.agent-local/evidence/C22-engine/`, gitignored): `go test` exit 0 for
  `./pkg/mp4/... ./internal/mp4/...` (11 tests / 24 sub-tests: the in-band override for H.265
  and H.264 with the resulting `tkhd`/`stsd`/`hvcC` parsed, equal sets byte-identical, no
  in-band sets → codec's, malformed input never panics, nothing before the first keyframe) and
  the lock's package set (18 tests / 43 sub-tests after the review fixes, plus the
  `internal/mp4` HTTP test that a malformed cached set ends only its own request and the next
  healthy consumer is served); `gofmt` clean;
  `go vet` for the touched packages exit 0 and
  `go vet ./...` the same 8 pre-existing upstream findings; `media_matrix.py` 9/9,
  `multi_consumer.py` 23/23 and `c09b_product_probe.py` 25/25 (including the real fMP4
  recorder reading `/api/stream.mp4`) on this build; `negative_matrix.py` 111/112 for the
  host issue recorded in §12. Twelve builds from independent clean trees (four by the patch
  author, two through `scripts/engine/build_engine.py`, per revision) are byte-identical. A
  synthetic MISS camera end to end (`.agent-local/evidence/C22-engine-e2e-r2/`, captured on the
  pinned binary): the fixture streams live H.265 1920×1088 and a recording built from the real
  x265 3840×2160 parameter sets; a new consumer's `hvcC` SPS and `tkhd` are live (1920×1088) →
  recorded (3840×2160) → live across seek and return to live, while the previous binary keeps
  the live SPS after the seek; an existing consumer's init prefix stays byte-identical through
  the switches. The first such run (`.agent-local/evidence/C22-engine-e2e/`) was captured on
  revision 0, before the in-band validation existed, with a syntactically incomplete recorded
  SPS, and is superseded.
- Not proven: an in-place seek on a real camera with this build. The owner's 4K-recording
  camera is the acceptance test: after a seek the tile's `video_size` record should change to
  the recording's size and the picture should show the full frame.


---

## 14. C25 — two-step in-place SD seek (`08-two-step-seek.patch`)

- Date: 2026-12-11
- Why: the owner's 4K-recording camera (`e0ffaa8c`, `chuangmi.camera.81ac1`) is silent after an
  in-place switch **from live** to playback at a non-zero in-file offset: six seeks at 25–53 s
  were acknowledged in a few milliseconds, no recording frame arrived, and the pending 10 s read
  timeout re-dialled the camera (`C25-owner-retest/ANALYSIS.md`). The same camera plays an
  in-place playback command at offset 0 (5/5) and switches position **inside an established
  playback** (2/2, offsets 57 and 27). Upstream avoids the problem on Windows by dialling a
  dedicated playback stream per seek; the fork keeps one camera session (no second session, no
  stream CRUD), so the seek is split into two commands on the same connection.
- What the layer changes (`pkg/xiaomi/miss` `producer.go`/`producer_diag.go`,
  `internal/xiaomi/xiaomi.go`):
  - `Producer.SeekPlayback` keeps the existing target resolution and the existing **single**
    command when the producer is already in playback or the resolved offset is 0. From live to
    `offset > 0` it now primes `StartPlayback(fileStart, 0, 0, speed, channel)`, consumes and
    drops the first playback keyframe, waits `seekPrimeSettle` (400 ms), sends
    `StartPlayback(fileStart, 0, offset, speed, channel)` and accepts only a recording
    keyframe inside a camera-clock window (prime `fileStart−10 s … target+10 s`, position
    `target ± 10 s`). Success is returned only after that keyframe was dispatched to the
    senders; nothing is forwarded to any consumer between the prime command and it.
  - One atomic stage (`none → prime → settling → position`, plus a cleanup-only `failing`
    stage) is the only arbiter; every **deciding** transition is a compare-and-swap, so the
    waiting `SeekPlayback`, the reader goroutine and the settle goroutine can never both
    decide a seek. Entering `prime` (under `ctrlMu`, before `seeking` is published) and the
    final cleanup are plain stores. The wait is bounded by `seekPrimeTimeout` +
    `seekPrimeSettle` + `seekPositionTimeout` (4 + 0.4 + 4 s), and each deadline starts at the
    monotonic time its command was written, so a wall-clock change during a seek cannot
    extend it. Timeouts and tolerance are named package-level variables (overridable in
    tests).
  - Every failure of the compound path — a silent prime, a silent position, **or a playback
    command that could not be written** — closes the camera client after restoring nothing
    else: on UDP a failed write does not prove the camera did not receive the command, so a
    producer whose flags say "live" while the camera may be in playback is exactly the state
    this layer exists to avoid, and a re-dial is the only state indistinguishable from a
    working live producer. The client is closed before the pre-seek flags are restored (under
    `dispatchMu`, so a frame already read is dropped), one
    `WRN miss: seek failed stage=prime|position waited_ms=<n>` line is written, and go2rtc
    re-dials at once instead of waiting out the 10 s read timeout. The single-command path
    (a seek inside playback or at offset 0) keeps the previous restore-and-report behaviour.
  - Both stages judge a keyframe only against the recording's own timeline, never against the
    host clock: prime accepts `fileStart−10 s … target+10 s`, position accepts `target ± 10 s`
    (an earlier frame that still lies inside the file counts as the stale tail). Live video —
    camera uptime seconds, `ts == 0`, or a Unix wall clock that is not near the target —
    therefore cannot prime the seek or satisfy the position, even when the camera RTC is
    minutes or hours away from the host clock. Residual: when the target itself is within one
    window of the camera's "now", a live frame and a recording frame are indistinguishable by
    timestamp.
  - Stale keyframes of the primed playback are dropped and counted; the accepted keyframe line
    gains `tail_keyframes=<n>` (reset at every seek and live switch) and a new
    `INF miss: seek primed offset_seconds=<n>` line marks the primed keyframe. Both stay
    numbers/short codes: no id, URL, host or absolute time.
  - `Producer.SwitchToLive` returns without sending anything when the producer is neither in
    playback nor seeking. Restarting an already-live stream is silent for the read timeout on
    the owner's camera, and closing the drawer after a failed seek used to run it every time
    (the 11:19 run: `sd live accepted` with `pre_playback=false`, then the producer vanished).
  - `POST /api/xiaomi/playback?action=seek` maps `miss: playback start timeout` to HTTP **504**
    and `miss: playback position timeout` to **422**; every other error keeps 502. For a seek
    **from live to a non-zero offset** the success JSON is unchanged and is returned only after
    the position keyframe was dispatched. A seek inside playback or at offset 0 is still one
    command that is acknowledged after the write, with no position/timeout protection
    (unchanged since C22). The Rust core maps 504 → `playback_start_timeout`, 422 →
    `playback_position_timeout`.
- Timing facts the caller must know: the 4 s position budget starts when the command is
  written, so on UDP (where the CS2 write waits up to 5 × 1 s for an ACK) it includes that ACK
  wait — a write that takes long enough leaves little of the budget for the frame. The prime
  write itself can block too (the same ACK wait on UDP; on TCP it is bounded by the socket
  write deadline), and it is issued while `ctrlMu` is held, so the route's worst total can
  exceed the 8.4 s bound — the same class of behaviour the single-command path already has.
  PTZ shares `ctrlMu` with the seek, so a PTZ command issued during a compound seek is
  delayed by up to that bound.
- Wire format: unchanged — same MISS/CS2 commands and `StartPlayback` JSON, no new route,
  parameter, token, goroutine per packet or second camera session; the only new goroutine is
  the one settle goroutine per compound seek (400 ms).
- Pin: `windows/amd64` 14,008,832 B / SHA-256
  `aba8d92856b0f20df6d3609020260cc460ff37dd04d09a1374f6bf7dcf1a1957` (+12,800 B vs C22);
  supersedes the seven-layer build 13,996,032 B /
  `da2d9d87157ee1228d874d7ddd0f90ad73ee029422216d76d0633924d23e1d15`. Module dependencies
  unchanged.
- Verification (`.agent-local/evidence/C25-engine-implementation/`, gitignored):
  - `go test` with the lock's package set exit 0, including 19 new tests / 48 sub-tests
    (`pkg/xiaomi/miss/producer_seek_test.go`, `internal/xiaomi/playback_status_test.go`):
    prime-then-position with only the target keyframe forwarded, both timeouts (flags
    restored, camera client closed exactly once), stale-tail dropping inside the window,
    one-command seeks from playback and at offset 0, nothing written to a consumer during
    prime/settling, `SwitchToLive` no-op when live, still switching from playback, serialised
    behind a compound seek and a no-op after a failed one, both write errors closing the
    session, live frames ignored at both stages (Unix now, ±300 s RTC drift, `ts == 0`,
    uptime seconds) with the `classifySeekFrame` boundary table
    (`TestClassifySeekFrameBoundaries`: `fileStart−10`, `target−10`, `target+10` accepted;
    `fileStart−11`, `target+11` rejected), the per-seek tail reset, the 504/422 mapping incl.
    wrapped errors, and a real `apiPlayback` httptest over a registered stream + capability
    token that asserts the 504/422/502 status codes and the unchanged success JSON.
    Two of the three round-3 regression tests are deterministic: the settle goroutine's job
    identity, and the failing stage dropping frames with the client closed before the flags
    are restored. The third, `TestSeekDeadlineOnlyFailsItsOwnStage`, is a behavioural test:
    it holds for the current implementation but does not deterministically recreate the old
    defect, which only triggers when a stage migration falls between the deadline read and
    the expiry check of the same loop iteration; it is therefore not counted as regression
    coverage for that defect;
  - `gofmt` clean for all seven touched files (LF-normalised; the layer also removes the two
    pre-existing top-level spacing deviations in `internal/xiaomi/xiaomi.go`); `go vet` for
    the touched packages exit 0 and `go vet ./...` the same 8 pre-existing upstream findings;
  - synthetic MISS camera end to end on the real binaries (fixture
    `.agent-local/build/c25/fixture/fake_camera.go` models the owner's camera: live + playback
    at offset 0 plays, live + playback at offset > 0 is acknowledged and silent, in-playback
    commands switch position; real x265 1080p live and 4K recording vectors):
    the **previous pinned binary** (`da2d9d87…`) reproduces the owner's failure — HTTP 200 ack,
    `is_playback=true seeking=true`, no keyframe line, nothing at the consumer, the pending
    read timeout at **10.0 s**, one re-dial, stream live again; the new binary seeks the same
    target with the prime keyframe at +47 ms, the position keyframe (`ts_delta=0`,
    `frame_w=3840`, `ps_changed=true`, `tail_keyframes=0`) at +0.40 s, zero media boxes
    forwarded before it, no re-dial, and a fresh consumer whose `hvcC` is the 4K recording's
    SPS; a camera silent even at offset 0 → **504** at 4.00 s
    (`seek failed stage=prime waited_ms=4000`), a camera that plays the start but never
    switches → **422** at 4.40 s (`seek failed stage=position waited_ms=4000`), both with zero
    media boxes between the prime command and the recovery, the stream live again and the
    existing consumer resumed;
  - re-run on this build: `media_matrix.py` 9/9, `multi_consumer.py` 23/23, `c09b_product_probe.py`
    25/25, `negative_matrix.py` 111/112 (the host socket-classification issue recorded in §12);
  - two builds from independent clean trees through `scripts/engine/build_engine.py` are
    byte-identical and equal the pin; the previous binary `da2d9d87…` is recorded as
    superseded.
- Not proven: a real camera. The owner's retest is the acceptance test: an in-place seek from
  live to a non-zero offset should now show the recording at that position, and a camera that
  stays silent at the start or at the position should produce the 504/422 failure instead of a
  frozen tile.
- Known limit, upper bound (not covered by the 422 guarantee): a position keyframe more than
  10 s **after** the target is rejected as outside the window, so the seek fails with a
  false **422** and re-dials. This happens when the switched stream does not start on an
  IDR within 10 s, for example a GOP longer than 10 s; typical camera GOPs are 1–2 s, so the
  risk is low, but it is a new source of 422. Only synthetic streams exercise it; a real
  camera with an unusually long GOP is unverified.
- Known limit, lower bound (not covered by the 422 guarantee): the position window's lower
  bound is a fixed 10 s before the target, but the primed playback advances at the requested
  speed, so
  the offset below which the primed playback's own next keyframe already satisfies the
  window grows with speed: roughly 11 s at 1x, 13–14 s at 4x and 21–28 s at 16x (plus the
  400 ms settle and the switch latency). A seek below that offset can be acknowledged with
  200 before the camera switches. If the camera then **keeps playing the primed position**,
  frames keep arriving, the read timeout does not fire, and the tile shows that position
  until the file ends or the user acts; only if the camera **falls silent** does the 15 s
  playback read timeout re-dial. A mitigation would be to tighten the lower bound for small
  offsets, or to re-dial when no new frame arrives shortly after the ack; both are left for
  a follow-up rather than added here.
- Follow-ups recorded by the review, deliberately not changed here: the source comment that
  narrates the review history ("seekLooksLive was replaced by classifySeekFrame") should be
  reduced to a plain statement of the current rule; and `classifySeekFrame`'s default branch
  returns Accepted for an unknown stage (every call site guards the stage first), which a
  future refactor could tighten.
