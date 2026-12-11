# C10 — engine threat surface vs C01 D1–D15 (kept / removed)

- Task: C10, branch `task/c10-engine-min`, engine base `e220416` (go2rtc v1.10.0);
  C10b hardening follow-up on branch `task/c10b-engine-hardening` (preflight order,
  `rtsps:`/`rtspx:` removal, RTSP `#transport=` restriction and removal of the
  upstream insecure-TLS HTTP client); C10c follow-up on branch
  `task/c10c-multi-consumer` (race-free multi-consumer fan-out and a per-stream
  consumer cap; the C08 single-consumer engine hypothesis is refuted — see the
  kept-surface table and `docs/engine/minimisation.md` §7.4).
- Input list: `docs/upstream/protocol-endpoints.md` §3 (C01 danger list D1–D15)
- Evidence: `<repo>/.agent-local/evidence/C10/`, `.../C10b/` and `.../C10c/`
  (gitignored); every removal is backed by a check in
  `engine/tests/negative_matrix.py` (112 checks, exit 0), every kept surface by
  `engine/tests/media_matrix.py` (9 checks, exit 0) and the multi-consumer fan-out by
  `engine/tests/multi_consumer.py` (23 checks, exit 0), or a Go test in
  `engine/patches/03-security.patch` / `04-minimal.patch` / `05-integration.patch`
  (C10c adds `pkg/core/fanout_test.go` for the fan-out/teardown interleaving). C21's
  `06-diagnostics.patch` adds no surface: it logs from the MISS producer, and the config
  validator admits exactly one module key at `info` (`docs/engine/minimisation.md` §12). C22's
  `07-init-from-keyframe.patch` adds no surface either: it changes when the mp4 init segment is
  built, not which routes or parameters exist (§13). C25's `08-two-step-seek.patch` adds no
  surface: the only route it touches is the existing `POST /api/xiaomi/playback?action=seek`,
  whose success JSON is unchanged and which now answers 504/422 when a compound seek's camera
  stays silent; the route test seam is an unexported package variable, the two new log lines
  are numbers and short codes, the camera session is still the single configured one, and no
  new parameter, token, URL or goroutine per packet is added; the keyframe windows are
  camera-clock relative, so a camera RTC cannot widen them (§14).
- Scope statement: C10 minimises the **Go engine**. Several D-items are Python/desktop
  server-scope (`server.py`, `docker-compose.yml`) and are **not** claimed as fixed here;
  they stay open for the tasks that port or retire that surface. They are marked
  "not engine" instead of being counted as done.

| ID | C01 finding | C10 engine status | Evidence |
|---|---|---|---|
| D1 | Engine HTTP API has no auth and includes config-write and stream CRUD | **FIXED (engine part)** — `/api/config` (GET/POST/PATCH), `/api/log`, `/api/restart`, `/api/exit`, `GET/PUT/PATCH/DELETE /api/streams`, `/api/streams.dot`, `/api/preload`, `/api/schemes` are not registered (404); the stream registry is immutable at runtime; the only control surface is HMAC-signed `GET /control/health`; media needs capability tokens. The Python proxy part remains outside the engine. | negative `removed.*` (44 routes → 404), `control.*`, `dynamic.*`; `33_endpoint_inventory.json` |
| D2 | `/api/stream/info?src=` unvalidated passthrough | **FIXED (engine equivalent)** — no stream info route; `streams.GetOrPatch` only resolves already-registered ids and never creates a stream from request data; URL-shaped ids are refused with 404. | `dynamic.mp4`, `dynamic.frame`, `dynamic.webrtc` → 404 |
| D3 | `/api/stream/quality` trusts a client-supplied `base_url` | **FIXED (engine equivalent)** — Xiaomi timeline/playback/PTZ resolve the camera from the registered stream id; a client-supplied `did` must match the configured stream; no URL from the renderer reaches the engine. | `kept-gate.timeline`, `scope.wrong-stream`; code `resolveCamera` in `03-security.patch` |
| D4 | `/api/settings/media` creates an arbitrary directory | not engine (Python `server.py`); no engine file-write surface exists. Not claimed fixed. | — |
| D5 | Shell-outs (explorer/open/xdg-open/Stop-Process/taskkill, spawned browsers) | **FIXED (engine part)** — `exec:`/`echo:`/`expr:` sources, the `ffmpeg:` source, the daemon self re-exec and the exec-based device probing are not compiled or registered; the engine itself spawns only a pinned absolute `ffmpeg.bin` for the snapshot helper. Python shell-outs are not engine scope. | `pipe-refused.exec-source` → exit 2; `go list -deps` has no `internal/exec`/`internal/echo`/`internal/expr`; `ffmpeg` helper compiles `os/exec` for one fixed command |
| D6 | Unauthenticated engine binary download | not engine (Python `server.py`); the engine never downloads anything. Not claimed fixed. | — |
| D7 | Arbitrary file write via record/upload/snapshot paths | not engine (Python `server.py`); the engine writes no file (config is memory-only, no recorder). Not claimed fixed. | `config.not-written` (cwd stays empty) |
| D8 | File delete without confirmation | not engine (Python `server.py`). Not claimed fixed. | — |
| D9 | Verbose diagnostics leak (UIDs, paths, engine URL, arch) | **FIXED (engine part)** — `GET /api` (app.Info incl. config path), `/api/stack`, `/api/ffmpeg` are removed; `log.level` is restricted to info/warn/error by the config validator (trace/debug rejected, so paths/UIDs are not logged); errors/status bodies are generic and never echo tokens. | `removed.GET./api`, `removed.GET./api/stack`, `removed.GET./api/ffmpeg`, `pipe-refused.verbose-log` |
| D10 | Auth opt-in, off by default; Docker binds 0.0.0.0 | **FIXED (engine part)** — the engine has no unauthenticated mode: it refuses to start without a `CAMDECK-PIPE/1` session key; every listener must be a loopback IP literal (wildcard/hostname/LAN → exit 2); WebRTC falls back to a loopback UDP mux. Docker/compose binding is not engine scope. | `pipe-refused.empty-stdin`, `*.wildcard-api`, `sockets.idle-loopback`, `41_sockets_media.json` |
| D11 | Plaintext credential stores (`config.json`, `go2rtc.yaml`) | **FIXED (engine part)** — the engine never reads or writes a config file: YAML arrives in memory over the pipe, `app.PatchConfig` is fail-closed, the `/api/config` and `/api/xiaomi` credential-write routes are gone, and `internal/app/storage.go` keeps credential placeholders in memory only. Durable storage is the Rust supervisor's OS secret store (C05). | `config.not-written`; `removed./api/config`, `removed./api/xiaomi`; pipe/config code |
| D12 | Remote power-off and PTZ reachable with a session cookie, no confirmation | **PARTIAL (engine part)** — the engine PTZ endpoint requires a `ptz` capability token bound to the stream; the unauthenticated `/api/xiaomi` login/token-delete surface is removed. Confirmation UX/audit log is app scope (C07/C08). | `scope.read-token-for-ptz` → 403; `removed./api/xiaomi` → 404 |
| D13 | RTSP relay without auth by default (`8554`) | **FIXED** — no default RTSP listener; a listener must be an explicit loopback address, credentials (when configured) apply to every peer, and the product config renders `rtsp.listen: ""`. | `sockets.idle-loopback` (no `:8554`); `pipe-refused.*` for non-loopback; media matrix uses the loopback RTSP camera explicitly |
| D14 | FFmpeg transcoder stream `ffmpeg:<id>#video=h264` pulls in the ffmpeg module | **FIXED** — the `ffmpeg:` source and `/api/ffmpeg` route are removed, device/hardware probing is not called, and the snapshot helper only runs an absolute `ffmpeg.bin` pinned by the supervisor (no PATH lookup; fails closed when unset). | `pipe-refused.relative-ffmpeg` → exit 2; Go test `TestTranscodeFailsClosedWithoutPinnedBinary`; `go list -deps` has no `internal/ffmpeg/device|hardware` |
| D15 | `/go2rtc/*` proxy is a general tunnel | not engine (Python `server.py`); the engine's own WebSocket API (`/api/ws` and its `mse`/`mp4`/`mjpeg`/`hls`/`webrtc` handlers) is removed, so there is no general engine tunnel left to forward to. Not claimed as a Python fix. | `removed.GET./api/ws` → 404; `go list -deps` has no `internal/api/ws`/`gorilla/websocket` |

## TLS verification invariant (C10b)

Upstream `pkg/tcp/dial.go` dialled `rtspx://` — and `rtsps://` when the host was an IP
literal — with `InsecureSkipVerify: true`, and `internal/rtsp` registered producers for
both schemes. That contradicted the SECURITY invariant "TLS verification is never
disabled". C10b (patch **03**) removes both schemes from `allowedSourceSchemes`, does not
register their producers, and reduces `pkg/tcp.Dial` to plain `rtsp`/`rtmp` with no TLS
branch at all. Process-level refusals: `pipe-refused.rtsps-source`,
`pipe-refused.rtspx-source` (exit 2); Go tests:
`TestValidateEngineConfigRejectsDangerousSurfaces`, `TestDialRejectsTLSWrappingSchemes`.

Repair round 1 closes the second reachable path found by the review: an allowed `rtsp:`
source could carry a `#transport=wss://…`/`#transport=httpx://…` fragment, which reached
the upstream WebSocket client and the generic HTTP client whose `httpx:`/https-IP
branches used `InsecureSkipVerify`. Now:

- `validateStreamSource` refuses any RTSP `#transport=` value outside
  `{empty, tcp, udp}` (`internal/camdeck/config.go`), and the WebSocket transport branch
  is removed from `pkg/rtsp/client.go`, so `pkg/tcp/websocket` disappears from the shipped
  dep graph (369 packages);
- `pkg/tcp/request.go` no longer contains `insecureConfig`/`InsecureSkipVerify`/the
  `secureKey` context: `httpx:` is refused explicitly and every https request uses the
  system trust store with a `ServerName` check;
- process-level refusals `transport-refused.wss` and `transport-refused.httpx` prove
  exit 2, no listener and **no dial**; Go tests `TestDialRejectsNonPlainTransport` and
  `TestDoRefusesInsecureHTTPX`.

Accepted residual (recorded, not over-claimed): the PSK-only DTLS package
`pkg/tutk/dtls` is **not in the shipped minimal engine** — it is compiled only in the
non-shipped C02 reference build, its only importer is `pkg/wyze` (excluded from the
minimal build), and the compiled `pkg/tutk` used by the Xiaomi legacy/MISS paths imports
no `crypto/tls` or `pion/dtls`. That package sets `InsecureSkipVerify` for a PSK-only
DTLS handshake whose PSK is derived from the Wyze ENR/MAC (`CalculateAuthKey`/
`DerivePSK`), not a Xiaomi pass-token; with PSK-only ciphers there is no X.509
certificate to verify. The shipped invariant (no executable `InsecureSkipVerify` in the
compiled module packages) therefore holds; C10b does not change this package.

## Removed engines surface (negative-test index)

Every row below fails if reintroduced; the check id is in
`20_negative/20_negative_matrix.json`.

| Surface | Check |
|---|---|
| `/api/config` (all methods) | `removed.GET/POST/PATCH./api/config` |
| `/api/log`, `/api/restart`, `/api/exit`, `/api`, `/api/stack`, `/api/ffmpeg` | `removed.…` |
| `/api/streams*`, `/api/preload`, `/api/schemes` | `removed.…` |
| `/api/stream` publish, HLS/MJPEG/ASCII/Y4M/TS/AAC/FLV, `/api/ws` | `removed.…` |
| ONVIF/homekit/hass/tuya/wyze/dvrip/v4l2/alsa/ngrok/pinggy | `removed.…` |
| `/api/xiaomi` (login/token CRUD) and `/api/xiaomi/events*` | `removed.…` |
| `exec:`/`http:`/`tcp:`/`rtsps:`/`rtspx:` sources, non-loopback listeners, wildcard CORS, STUN/TURN, verbose log, relative ffmpeg, oversize/truncated/trailing handshake | `pipe-refused.{exec,http,tcp,rtsps,rtspx}-source`, `pipe-refused.{wildcard-api,wildcard-origin,external-stun,verbose-log,relative-ffmpeg,oversize-config}`, `pipe-refused.{empty-stdin,wrong-version,bad-digest,trailing-data,truncated-body}` → exit 2 |
| RTSP `#transport=` selecting WebSocket/httpx (insecure-TLS client) | `transport-refused.{wss,httpx}` → exit 2, no listener, no dial |
| Unauthenticated media/signalling | `unauth.*` → 401 |
| Invalid/expired/foreign token | `token.*` → 401 |
| Wrong stream/op | `scope.*` → 403 |
| Dynamic stream registration from a URL | `dynamic.*` → 404 |
| Non-loopback Host/Origin/cross-site | `transport.*` → 403 |
| Wildcard CORS/preflight; foreign-Host or cross-site preflight | `cors.*` (valid preflight 204; `cors.preflight-foreign-host`, `cors.preflight-cross-site`, `cors.preflight-foreign-origin` → 403) |
| Config written to disk | `config.not-written` |
| Wildcard sockets / RTSP default | `sockets.idle-loopback`, `sockets.no-wildcard` |
| Consumer beyond the per-stream cap (resource-exhaustion path) | `consumer-cap.oversubscribed` → 503 + `Retry-After: 1`; `consumer-cap.replay-at-cap` → 503; `consumer-cap.released-slot` → 200 |

## Kept surface (positive-test index)

| Surface | Check |
|---|---|
| H.264 / H.265 fMP4 (MSE) | `mse.h264`, `mse.h265` |
| H.264 / H.265 WebRTC signalling, loopback ICE | `webrtc.h264`, `webrtc.h265` |
| G.711 WebRTC (PCMA) | `webrtc.g711` |
| G.711 over MSE unsupported (documented) | `mse.g711` |
| JPEG snapshot | `snapshot.h264` |
| Control API signed health + server proof | `control.health`, `control.signed` |
| Xiaomi timeline/playback/PTZ capability gates | `kept-gate.timeline`, `scope.*` |
| Exact-origin CORS + preflight | `cors.preflight`, media matrix `preflight 204` |
| CAMDECK-PIPE/1 bootstrap | Go `pipe_test.go` / `app_test.go`, `control.health` in media matrix |
| Multi-consumer fan-out (N MSE + WebRTC consumers on one camera/stream) | `multi_consumer.py`: 12 MSE (`mse.*`) + 4 real WebRTC (`webrtc.*`) consumers all receive media; C08's grid trace (`videos: 1`) shows the renderer never opened tiles 1–8 |

