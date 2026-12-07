# C08 — player integration, control API and lifecycle (implementation record)

- Status: **PASS_WITH_BLOCKED** — the frozen loopback route, CSP, exact-origin engine CORS,
  capability flow, snapshot, mute/audio consumer, engine supervision, restart/CSP
  regeneration and teardown are implemented and measured end-to-end on loopback with
  synthetic media. **4-up/9-up concurrent live decoding is BLOCKED by the C10b minimal
  engine's synthetic RTSP producer attach (only one concurrent consumer receives frames;
  see §9).** Real device/account acceptance remains BLOCKED (no authorized device).
- Task: C08, branch `task/c08-integration`, base `c5f5281` + rebase onto `origin/main`
  `9b8da81` (C10b merge).
- ADR: `docs/adr/0004-player-decision.md` (frozen; implemented, not re-decided).
- Engine: layered C10b build from `engine/patches` (03-security
  `c7dae8bc73ed96c8f5a1bd5d80ce2f4220d46a8037d007b4258d546cb4bdd3d3`, 194,437 B), built
  by `scripts/engine/build_engine.py`: windows/amd64 **13,947,904 B** SHA-256
  `6542d25ba70350e53ab2e6a8954da056c43b93862f19fe22c051552434bf650e`.
- Evidence: `.agent-local/evidence/C08/` (gitignored): `e2e/99_summary.json`,
  `e2e/10_csp.json`, `e2e/11_engine_cors_and_tokens.json`, `e2e/20_grids.json`,
  `e2e/30_snapshot.json`, `e2e/40_fallback.json`, `e2e/50_reconnect.json`,
  `e2e/60_secret_scan.json`, `e2e/70_cleanup.json`,
  `engine_build_provenance_c10b.json`, `90_exit_codes.txt`, test logs.

## 1. Frozen route (implemented as frozen, not re-opened)

ADR-0004 §3.8 freezes: the app is served from a loopback HTTP origin, the renderer talks to
the Rust core over the same-origin `POST /api/ipc` control API, and the renderer talks to
the engine's own loopback origin with `X-CamDeck-Capability`. C08 implements exactly that:

| Piece | Implementation |
|---|---|
| Loopback asset/control server | `apps/desktop/src-tauri/src/server/mod.rs` (existing C07 shell), CSP rebuilt **per response** from the current exact app + engine origins |
| Control API inventory | 16 frozen C07 commands + the recorded C08 extension (`engine_start/stop`, `stream_open/close/reconnect`, `snapshot_take`, `ptz_move`, `dual_lens_switch`, `events_poll`) — same envelope, validation, 64 KiB bound, typed errors, no second channel |
| Engine CORS origin | `crates/engine/src/config.rs` renders `api.origin` = the exact `http://127.0.0.1:<app_port>` (C08 additive requirement, C10 §9.3); the engine port is known before the server starts |
| Engine streams | `streams:` rendered from `StreamRegistration` (opaque id → loopback `rtsp://127.0.0.1:<port>/…` only); the renderer never supplies a URL |
| Snapshot | `ffmpeg.bin` pinned absolute when configured; the core fetches `/api/frame.jpeg` with a snapshot capability and writes inside the picked directory |
| CSP/navigation | frozen source list, runtime-port-pinned navigation lock, empty Tauri capability set, `__TAURI_INTERNALS__.invoke` denied |
| Core→renderer | `events_poll` only (no Tauri events/SSE/WebSocket), full frozen queue semantics in `crates/player/src/events.rs` |

### 1.1 Measured CSP (E2E run, `e2e/10_csp.json`)

```
default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self';
media-src 'self' blob: http://127.0.0.1:<app> http://127.0.0.1:<engine>;
connect-src 'self' http://127.0.0.1:<app> http://127.0.0.1:<engine>;
font-src 'self'; worker-src 'self'; object-src 'none'; base-uri 'none';
frame-src 'none'; form-action 'none'
```

Assertions (all PASS): the served header equals the frozen list byte-for-byte for the
runtime ports; no `data:`, no `http://127.0.0.1:*`, no `http://ipc.localhost`; the `<meta>`
copy is present; a `fetch` to a *different* loopback port produces a real CSP violation
(`Connecting to 'http://127.0.0.1:<other>/' violates … connect-src …`); the exact engine
origin is not blocked. The page origin equals the served origin and Tauri app commands are
denied.

### 1.2 Measured engine CORS / preflight / token contract (`e2e/11_engine_cors_and_tokens.json`)

Against the real supervisor-started C10b engine, with `Origin` = the exact app origin:

| Request | Result |
|---|---|
| `OPTIONS /api/stream.mp4?src=…` + `Access-Control-Request-Headers: x-camdeck-capability` | **204**, `Access-Control-Allow-Origin` = exact app origin (never `*`), `Vary: Origin`, `Allow-Headers` includes `Content-Type` and `X-CamDeck-Capability` |
| `OPTIONS /api/webrtc?src=…` | **204** |
| preflight with a foreign loopback `Origin` | **403** |
| `GET /api/stream.mp4` with a valid capability | **200** + fMP4 bytes (measured 82–268 KiB per 2 s segment) |
| same request without a capability | **401** |
| valid token minted for another stream | **403** |
| token older than its TTL | **401** |

C10b behaviour accounted for: an invalid-origin/host preflight is refused with 403; only a
valid pinned-origin preflight is 204. Stream sources are plain `rtsp://127.0.0.1:<port>/…`
(no `rtsps:`/`rtspx:`, no `#transport=` fragment).

## 2. Token flow (single source)

1. `issue_capability {streamId, scope}` is the **only** token source (`crates/security`
   `token::issue`, `c1.` format, TTL 60 s, one stream + READ op). The shell stores the
   binding for the next `stream_open` and returns the grant over the control-API body.
2. `stream_open {streamId, tile, transport, muted}` consumes the pending binding and
   registers the tile session in `crates/player::MediaSessionRegistry` (≤ 9 concurrent,
   one fallback per open, bounded reconnect).
3. The renderer writes the token only into `X-CamDeck-Capability` on the media/signalling
   request. `MediaRequest`/`CapabilityBinding`/`CapabilityToken` are redacted in `Debug`;
   the token is never serialized, logged, put in a URL or persisted.
4. The engine verifies establishment-only: 401 missing/invalid/expired, 403 wrong
   stream/op.
5. `RefreshCapability` (polled directive) or a renderer 401 triggers exactly one new
   `issue_capability`; a second failure surfaces `CapabilityExpired`.
6. `session-revoked` (logout/account switch) closes every tile and clears in-memory grants.

## 3. Lifecycle / state machine

Per tile (renderer controller + core registry): `idle → connecting → (ready/playing |
reconnecting | error | stopped | unsupported)`.

- Open on tile mount/stream start; close on unmount/layout change/stop; close is
  idempotent and a closed tile keeps no engine consumer.
- MSE (`/api/stream.mp4`) is primary; `requestVideoFrameCallback` counts presented frames,
  `getVideoPlaybackQuality` supplies decoded/dropped, first-frame latency is measured from
  open. Each bounded segment (4 s) is followed by a fresh capability + new `MediaSource`
  (continuous playback without a second stream object).
- One bounded fallback: a recoverable MSE-class failure switches to WebRTC
  (`/api/webrtc`, `iceServers: []`); a second transport failure is terminal
  (`FallbackExhausted`). A 401/403 is a token problem and never a fallback trigger.
- Reconnect uses the core's bounded plan (`stream_reconnect`: 500 ms → 1 s → 2 s → 4 s →
  8 s, max 5 attempts) and is never a hot loop.
- Mute is per tile and defaults to muted; unmuting opens a WebRTC audio-only consumer and
  closes it again on mute.
- Dual lens: the core records the selected lens and returns the lens-suffixed engine
  stream the renderer must reopen; the renderer never constructs a source.
- Engine restart: the supervisor restarts with a new ephemeral port; the monitor updates
  the shared CSP origin per response and pushes `engine-status` + per-tile `Close`
  directives; tiles reopen with a fresh capability.

## 4. Error taxonomy

`crates/player::PlayerError` (stable, no secrets in `Display`/`Debug`/wire):
`EngineUnreachable`, `SignallingRejected{status}`, `MseRejected{status}`,
`CapabilityRejected`, `CapabilityScope`, `CapabilityExpired`, `ControlApiDenied`,
`ControlApiUnavailable`, `CodecUnsupported{codec,reason}`, `DecodeStalled`,
`MediaSourceFailed{stage}`, `TransportFallback`, `FallbackExhausted`, `AudioUnavailable`,
`Timeout`, `ClosedByUser`, `Internal`. HTTP mapping: 401 → `CapabilityRejected`, 403 →
`CapabilityScope`, other MSE/signalling statuses keep the transport class. The renderer
maps failures to fixed IPC error codes; no raw message, URL or token reaches the UI.

## 5. What C10/C11 must preserve

- **C10/C10b**: `api.origin` exact-origin CORS (never `*`), `Vary: Origin`, OPTIONS → 204
  before handlers, `X-CamDeck-Capability` in `Allow-Headers`, 401/403 token contract, the
  `CAMDECK-PIPE/1` stdin handshake + signed `/control/health` server proof, loopback-only
  listeners and mDNS-disabled ICE. C08's `crates/engine` renders `api.origin`, `streams`
  and an absolute `ffmpeg.bin`; a change to the engine config schema must keep these.
- **C11**: ship the engine binary built by `scripts/engine/build_engine.py` from the pinned
  layers; never ship `camdeck-mock-sidecar`, test fixtures, synthetic media, evidence or
  logs. Keep `CAMDECK_E2E*`/`CAMDECK_CAPABILITY_TTL_SECS` seams debug-only (they are
  `cfg(debug_assertions)`-gated) and keep the Tauri capability set empty and
  `app.windows` empty (programmatic window creation after the control server exists).
- **C09/C14**: SD playback/recording must reuse the same capability verifier and the same
  control-API inventory rules; no second token implementation, no proxy verifier.

## 6. Synthetic-only / environment notes

- All media is synthetic (`ffmpeg` testsrc2 → loopback RTSP → engine → fMP4/WebRTC).
  There is no real account, device, cloud call or non-loopback socket.
- The E2E primes each engine stream with a long-lived loopback consumer because the C10b
  minimal engine can race its synthetic RTSP producer attach (see §9); the priming
  consumer is test equipment and is stopped during teardown.
- The renderer exposes a diagnostics-only `window.__CAMDECK_E2E__` snapshot
  (frames/transport/mute/error codes only, no tokens/URLs/paths) for the E2E driver.

## 9. BLOCKED / findings (honest)

1. **4-up/9-up concurrent live decoding — BLOCKED by the engine's synthetic RTSP producer
   attach.** With 9 distinct synthetic loopback RTSP sources and 9 stream ids, only one
   tile decodes frames (`e2e/20_grids.json`: 1-up PASS with 10–20 frames and 640×360;
   4-up and 9-up mount 4/9 tiles but only `demo-cam-01` reports frames; the others stay at
   0). A sequential probe of nine stream ids against one synthetic camera also returned
   init-segment-only responses for most ids, so this is not a renderer/UI limit. C10's
   media matrix only ever exercised one concurrent consumer. **C10 must confirm/fix
   multi-consumer producer attach (or C08 must register per-tile sources differently) and
   re-run this E2E.** The 16-grid remains deferred/placeholder-only by design.
2. **MSE→WebRTC fallback and post-restart tile recovery — BLOCKED on the same limitation.**
   The fault-injection run reaches `webrtc` selection but the transport session reports a
   typed `internal` error with no frames (`e2e/40_fallback.json`), and after the engine
   restart only the single working stream recovers. Engine restart itself, the new-port
   detection and the CSP regeneration are measured PASS (`e2e/50_reconnect.json`).
3. **Real-device acceptance — BLOCKED** (no authorized device/account). C14 must measure
   real codecs, latency, 9-up on real cameras, audio audibility and macOS/WebKit.
