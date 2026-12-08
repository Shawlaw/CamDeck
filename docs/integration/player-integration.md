# C08 — player integration, control API and lifecycle (implementation record)

- Status: **PASS** — real live playback on loopback with synthetic media, end-to-end:
  1/4/9-up tiles decode frames, mute/audio consumer, JPEG snapshot, MSE→WebRTC fallback,
  engine crash → supervisor restart → CSP regeneration → tile recovery, capability
  expiry/refresh, exact-origin engine CORS, teardown with no orphans/ports, no secret
  leakage.
- Task: C08, branch `task/c08-integration`. Base/merge: `origin/main` **`3d93f05`** (C10c
  multi-consumer merge, PR #15); this branch is rebased on it.
- ADR: `docs/adr/0004-player-decision.md` (frozen; implemented, not re-decided).
- Engine (C10c, layered build from `engine/patches` via `scripts/engine/build_engine.py`):
  - `04-minimal.patch` SHA-256
    `b5a4deed43875578d183be4c05bd24d1a8f9be2bbf9b1fc243591f2785a00b6c` (115,362 B)
    (the C10c fan-out race fix: exactly-once delivery per consumer; per-stream consumer
    cap **16**, 17th → 503 + `Retry-After: 1`);
  - windows/amd64 binary **13,954,048 B**, SHA-256
    **`424e5291b93dcb94ea4c9d3f8d778052017d3318775a6df541169f91dff04b16`**;
  - provenance: `.agent-local/evidence/C08/engine_build_provenance_c10c_merged.json`
    (builder exit 0; pins verified against the merged `engine/upstream.lock.toml`).
- Evidence: `.agent-local/evidence/C08/` (gitignored) — `e2e/99_summary.json` (45/45
  assertions, exit 0), `e2e/10_csp.json`, `11_engine_cors_and_tokens.json`,
  `20_grids.json`, `21_consumer_cap.json`, `30_snapshot.json`, `40_fallback.json`,
  `50_reconnect.json`, `51_capability_refresh.json`, `52_final_diagnostics.json`,
  `60_secret_scan.json`, `70_cleanup.json`, `70_grid_nine_live.png`,
  `90_exit_codes.txt`, test logs.

## 1. Frozen route (implemented as frozen, not re-opened)

| Piece | Implementation |
|---|---|
| Loopback asset/control server | `apps/desktop/src-tauri/src/server/mod.rs` — CSP rebuilt **per response** from the current exact app + engine origins |
| Control API inventory | 16 frozen C07 commands + the recorded C08 extension (`engine_start/stop`, `stream_open/close/reconnect`, `snapshot_take`, `ptz_move`, `dual_lens_switch`, `events_poll`) — same envelope/validation/64 KiB bound/typed errors, no second channel |
| Engine CORS origin | `crates/engine/src/config.rs` renders `api.origin` = exact `http://127.0.0.1:<app_port>` |
| Engine streams | `streams:` rendered from `StreamRegistration` (opaque id → loopback `rtsp://127.0.0.1:<port>/…` only) |
| Snapshot | absolute `ffmpeg.bin` when configured; core fetches `/api/frame.jpeg` with a snapshot capability and writes inside the picked directory |
| Core→renderer | `events_poll` only (no Tauri events/SSE/WebSocket), full frozen queue semantics in `crates/player/src/events.rs` |
| Engine restart | monitor updates the shared engine origin; the document reloads once per new port to adopt the regenerated per-document CSP, then tiles reopen with fresh capabilities |

### 1.1 Measured CSP (45/45 E2E run)

```
default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self';
media-src 'self' blob: http://127.0.0.1:<app> http://127.0.0.1:<engine>;
connect-src 'self' http://127.0.0.1:<app> http://127.0.0.1:<engine>;
font-src 'self'; worker-src 'self'; object-src 'none'; base-uri 'none';
frame-src 'none'; form-action 'none'
```

PASS: header equals the frozen list for the runtime ports; `<meta>` copy present; no
`data:`, no `127.0.0.1:*`, no `ipc.localhost`; a fetch to a *different* loopback port is
blocked by CSP (violation recorded); after an engine restart the next response carries the
new exact engine origin (no wildcard); navigation is locked to the exact origin/port.

### 1.2 Measured engine CORS / preflight / token contract (real C10c engine)

| Request | Result |
|---|---|
| `OPTIONS /api/stream.mp4` (pinned Origin + `x-camdeck-capability`) | **204** before handler; ACAO = exact app origin (never `*`); `Vary: Origin`; ACAH includes `Content-Type`, `X-CamDeck-Capability` |
| `OPTIONS /api/webrtc` | **204** |
| preflight with a foreign loopback Origin | **403** |
| `GET /api/stream.mp4` with a valid capability | **200** + fMP4 bytes (measured 82–337 KiB per 2 s request) |
| no capability | **401** |
| valid token for another stream | **403** |
| token older than its TTL | **401** |

C10b/C10c hardening accounted for: invalid-origin/host preflight → 403; only plain
`rtsp://127.0.0.1:<port>/…` sources (no `rtsps:`/`rtspx:`, no `#transport=` fragment);
no insecure TLS client.

## 2. Token flow (single source)

`issue_capability` (`crates/security` `token::issue`, `c1.` format, 60 s, one stream + READ)
is the only token source. `stream_open` consumes the pending binding into
`crates/player::MediaSessionRegistry` (≤ 9 concurrent, one fallback per open, bounded
reconnect). The renderer writes the token only into `X-CamDeck-Capability`; `MediaRequest`
and `CapabilityBinding` redact it in `Debug`; it is never serialized/logged/put in a URL or
persisted. One refresh per 401/RefreshCapability; 401/403 never trigger fallback.

## 3. Renderer/store slot assignment (repair)

Root cause of the earlier "only slot 0 plays": `setGrid()` sliced/padded the previous slot
array instead of assigning devices, and persisted/hydrated layouts were not mapped to the
current device list, so a 1 → 4 → 9 grid change left slots 1–8 `null` and only one player
session was ever opened.

Fixed in `apps/web/src/stores/app.ts`:

- `reconcileSlots(grid, slots, devices)` — drops stale ids, fills every empty slot up to
  the grid capacity with unused devices, slices/pads to capacity;
- `applyLayout()` — applies a reconciled layout and rebuilds tile state;
- `autoFillGrid()` — fills every slot the grid can hold;
- `bootstrap()` — persisted-layout hydration maps the **current** device list into the
  slots (auto-layout grows/reconciles; a manual empty grid stays empty so the user picks);
- `setGrid()` — growing the grid (1→4→9) fills the new slots incrementally;
- `refreshDevices()`/`reconcileCurrentLayout()` — a grown device list fills slots (and
  auto-layout grows the grid); a deliberate removal is **not** undone by a refresh;
- `CameraTile` — recreates a controller when its session was closed by the core (engine
  restart) or is in `error`, so every assigned slot opens a real session.

Vitest coverage `apps/web/tests/layout-slots.spec.ts` (6 tests) + full suite **88/88**:
fresh 4-up fills 4, fresh 9-up fills 9, persisted short/stale layout refills against the
current list, 1→4→9 fills incrementally, removal frees its slot and stays empty, device
list growth fills/grows.

## 4. Lifecycle / state machine

Per tile: `idle → connecting → (ready/playing | reconnecting | error | stopped |
unsupported)`. MSE (`/api/stream.mp4`) primary with `requestVideoFrameCallback` counters; one
MSE→WebRTC fallback (`/api/webrtc`, `iceServers: []`), second transport failure terminal;
reconnect via core plan 0.5/1/2/4/8 s ×5; mute per tile (default muted, audio-only WebRTC
consumer while unmuted); dual lens returns the lens-suffixed engine stream; engine restart
reloads once per new port (CSP adoption) and reopens tiles with fresh capabilities.

### 4.1 MSE session lifetime (C08b)

The engine's `GET /api/stream.mp4` is **unbounded when no `duration` is given** (the handler
only installs a context timeout when the parameter is present), so the player uses **one
long-lived request per tile** and appends every byte into **one `MediaSource` +
`SourceBuffer` for the whole session**:

- The MediaSource is created once in `MseSession.start()`, `SourceBuffer.appendBuffer` calls are
  serialized on `updateend`, and the reader never re-creates the session. `mediaSourceCreations`
  is a per-tile counter in the E2E diagnostics and must stay `1` for a live MSE tile.
- **Backpressure**: the HTTP reader pauses above a 4 MiB queued-byte high-water mark, so a slow
  append pipeline pushes back on the engine instead of dropping fMP4 bytes (dropping an
  arbitrary response chunk would corrupt the MSE byte stream). Buffered history is trimmed from
  the front at most once a second once it is 45 s behind the playhead (keeping 25 s of history),
  so nine tiles stay inside the MSE memory budget without touching the playhead.
- **Quota errors**: `QuotaExceededError` trims `buffered` from the front (never at the
  playhead) and retries the same chunk; `updateend` is the only place a retry/append starts.
- **Reader robustness**: end-of-response/network errors re-open only the HTTP reader with a
  bounded backoff (250/500/1000/2000 ms) and a freshly minted capability; the MediaSource is
  kept. The new response restarts the fMP4 timeline at DTS 0, so only the `SourceBuffer` is
  re-added (same MediaSource) and the element seeks to the new buffered start. Exhausting the
  retries reports `read_exhausted` to the controller (fallback/reconnect).
- **Element rebind**: a replacement `<video>` (grid re-render, fullscreen overlay) re-attaches
  the *same* MediaSource via a fresh object URL. WebView2 removes the SourceBuffer from its
  MediaSource when the element detaches (measured: `readyState` → `closed`,
  `sourceBuffers.length` → 0; re-attach fires `sourceopen` again and `addSourceBuffer`
  succeeds), so the session re-adds its SourceBuffer and restarts only the reader; it never
  creates a second MediaSource.
- **Teardown**: only tile removal, stream switch or an explicit close tears the MediaSource
  down (`abort` the reader, revoke the object URL, drop the element source).

### 4.2 Transport capacity: WebView2 allows six connections per origin

WebView2's Chromium network stack opens at most **6 concurrent HTTP/1.1 connections per
origin**. Measured with 12 simultaneous `/api/stream.mp4` requests against the real engine from
the real page: exactly 6 received a response, the other 6 stayed queued forever
(`.agent-local/evidence/C08b/05_connection_limit_probe.json`). A 9-up grid therefore cannot
hold nine long-lived MSE readers on one engine origin; worse, six readers starve the
`POST /api/webrtc` signalling socket, so fallback tiles never connect (measured: 3 tiles stuck
at 0 frames after a reload).

Renderer policy (`MSE_MAX_SESSIONS_PER_ORIGIN = 5` in `apps/web/src/player/mse.ts`): five tiles
per engine origin hold a long-lived MSE session; the sixth connection is reserved for WebRTC
signalling, reader reconnects and teardown, and the remaining tiles open the permitted WebRTC
transport from the start (no failed-MSE stall, no permanent queueing). The slot is reserved
synchronously in `TileController.open()` (deterministic slot order), released on every teardown
path (close, fallback, reconnect, terminal) and never re-created while held. 1-up and 4-up grids
are therefore all-MSE; a 9-up grid is 5×MSE + 4×WebRTC. This is a platform constraint of the
frozen GET-stream contract (the minimal engine exposes no WebSocket MSE endpoint, and ADR-0004
rejects a media proxy) — recorded for the reviewer/C14 as a capacity decision, not a silent
fallback.

The capability token is still verified by the engine at request start; a long-lived request is
not re-verified, so the core's `RefreshCapability` directive keeps minting fresh tokens for the
next reader reconnect (the E2E observes the grant count grow across a short TTL).


## 5. Error taxonomy

`crates/player::PlayerError`: `EngineUnreachable`, `SignallingRejected{status}`,
`MseRejected{status}`, `CapabilityRejected`, `CapabilityScope`, `CapabilityExpired`,
`ControlApiDenied`, `ControlApiUnavailable`, `CodecUnsupported{codec,reason}`,
`DecodeStalled`, `MediaSourceFailed{stage}`, `TransportFallback`, `FallbackExhausted`,
`AudioUnavailable`, `Timeout`, `ClosedByUser`, `Internal`. `PlaybackTransport` wire values
are `mse`/`webrtc` (the C07 TS contract; `webrtc` is an explicit serde rename). HTTP
mapping: 401→CapabilityRejected, 403→CapabilityScope.

## 6. Measured E2E (C08b: 61/61 assertions, exit 0)

Real C10c engine started by the real supervisor, real WebView2, synthetic loopback RTSP,
`CAMDECK_CAPABILITY_TTL_SECS=5` to observe refresh. Evidence: `.agent-local/evidence/C08b/`
(`e2e/99_summary.json`, `e2e/23_session_lifetime.json`, `e2e/22_simultaneous_liveness.json`).

| Grid | Tiles | Transport | Frames per tile (one run) |
|---|---|---|---|
| 1-up | 1 | MSE | 594 |
| 4-up | 4 | MSE | 666 / 22 / 10 / 11 |
| 9-up | 9 | 5×MSE + 4×WebRTC | 890 / 249 / 237 / 219 / 44 / 25 / 51 / 20 / 23 |

- **Session lifetime (40 s window)**: every live MSE tile `mediaSourceCreations=1`,
  `readerReopens=0`, buffered 22.3–26.7 s of media and +1015…+1075 frames; all nine tiles
  advanced `currentTime` (+1 s) and frame counters in the same window; none black; live 9-up
  screenshot 297,727 B. 1→4→9 grid change never re-created a MediaSource (`perGrid`: one
  `{0:1}`, four `{0:1,1:1,2:1,3:1}`, nine `{0:1,…,4:1,5:0,…,8:0}`).
- **Mute**: default muted; unmute opens the audio-only WebRTC consumer (`unavailable` — the
  synthetic source has no audio track, no fake audio claim); remute closes it.
- **Snapshot**: JPEG written by the core via the engine with a snapshot capability
  (19,782 B, JPEG magic, sha256 recorded); the E2E waits for the keyframe instead of sampling
  at a fixed delay.
- **Fallback**: fault-injected MSE failure → exactly one WebRTC fallback, `fallbackCount=1`,
  `mseAttempts=1`, `mseFailures=1`, `lastError=mse_injected_503`, 640×360.
- **Restart**: engine killed → supervisor restarts on a new port (51063) → CSP regenerated
  with the exact new origin → the document reloads itself **once** to adopt that CSP and all
  tiles decode again. The last ready engine port is tracked in `sessionStorage` rather than
  compared with the previous poll: a monitor poll that catches the restart window (engine not
  ready, `port: null`) must not mask the change, otherwise the document keeps the stale CSP
  and every request to the new origin is blocked (reproduced once: 231 CSP-blocked MSE
  attempts and 0 frames). The E2E now asserts the **loaded document's meta CSP** contains the
  new engine origin before waiting for frames (no forced reload).
- **Capability refresh**: 5 s TTL; grants increased 205→214 in the window; 9/9 tiles playing
  and all 9 advanced (frames 63–91 → 262–302 per tile).
- **Consumer cap**: max **2 concurrent** consumers per stream (renderer tile + harness
  priming consumer), far below the C10c cap of 16; zero 503/`Retry-After` responses. No media
  request is refused or left queued (the 5-session MSE budget).
- **Continuous source**: 7,382,012 B over 30/30 non-empty 1 s buckets (status 200) — not
  starvation.
- **Teardown**: app exit 0, shutdown logged, no app/engine/ffmpeg process, no listening port
  from the run.
- **Secrets**: 1,075 captured IPC bodies + 1,259 URLs; token only in `issue_capability`
  responses, never in URLs/logs; no pipe-handshake text.

## 7. What C10/C11/C09/C14 must preserve

- Keep exact-origin CORS (`Vary`, OPTIONS→204 before handlers, ACAH), 401/403 token
  contract, pipe handshake + signed `/control/health`, loopback-only/mDNS-off ICE, the
  per-stream consumer cap and exactly-once fan-out (C10c regression test).
- Keep `GET /api/stream.mp4` **unbounded when `duration` is absent** (the renderer's
  long-lived MSE session depends on it; a default duration/timeout would re-create the C08
  drain bug) and keep one engine consumer per live tile.
- Keep the renderer's MSE connection budget (`MSE_MAX_SESSIONS_PER_ORIGIN = 5`) and the
  transport accounting in `report_player_stats`; C09/C14 must not open extra long-lived
  engine connections from the renderer (WebView2 caps at 6 per origin, §4.2).
- Keep the `crates/engine` rendering of `api.origin`, `streams` (plain loopback `rtsp://`
  only) and absolute `ffmpeg.bin`; keep the engine binary built by
  `scripts/engine/build_engine.py` from the pinned layers.
- C11: ship only that builder output; exclude `camdeck-mock-sidecar`, fixtures, synthetic
  media, evidence and logs; keep the Tauri capability set empty and windows created
  programmatically after the control server exists; keep `CAMDECK_E2E*`/TTL seams
  debug-gated.
- C09/C14: reuse the same capability verifier and control-API inventory; no second token
  implementation or proxy verifier.

## 8. High-gate repair round 1 (findings C08-R01 … C08-R10)

| Finding | Fix | Evidence | Status |
|---|---|---|---|
| R01 `events_poll` flattened payload | Rust `AppEvent` now serializes exactly `{seq, kind, payload:{…}}` (manual strict `Serialize`, typed `EventPayload`/`EventKind`); TS `PollEvent` union + closed outer validator + per-kind payload validators; fixture, Rust drift test and TS contract test assert the nested shape and reject a flattened field | `crates/player/src/events.rs` unit `wire_shape_matches_the_frozen_schema`; `apps/web/tests/ipc-contract.spec.ts`; E2E `80_events_poll.json` | PASS |
| R02 acknowledge never called; no `session-revoked`/mute directives | `DesktopPlayer::events_poll` calls `EventQueue::acknowledge(after_seq)`; `stream_open` emits the authoritative `set_muted` directive; `account_logout`/`account_switch` revoke the session (close consumers, drop capabilities, sticky `session-revoked`); E2E asserts backlog, sequence continuity, ≤64 events/≤64 KiB, ack drain + pruning resync, sticky terminal event | `apps/desktop/src-tauri/src/player.rs`, `state.rs`; `events.rs` `acknowledge_prunes…`, `response_is_capped_by_serialized_bytes_too`; E2E `80_events_poll.json` | PASS |
| R03 plain `cargo test` exit 101 (fixture channel) | Fixture generation normalizes `appChannel` to `mock-preview` for both feature modes | `apps/desktop/src-tauri/tests/ipc_contract.rs`; both `cargo test` and `--features mock-backend` pass | PASS |
| R04 release honours spawn seams | `CAMDECK_E2E`, `CAMDECK_E2E_STREAMS`, `CAMDECK_ENGINE_BIN`, `CAMDECK_ENGINE_WORKDIR`, `CAMDECK_FFMPEG_BIN`, `CAMDECK_UI_PORT`, `CAMDECK_MOCK_SCENARIO`, `CAMDECK_CAPABILITY_TTL_SECS` are `#[cfg(debug_assertions)]` only (release: no env read, no engine auto-start from env, random port); release proof scans the binary and launches it with every seam set | `apps/desktop/src-tauri/src/main.rs`, `player.rs`; `scripts/integration/c08_release_seams.mjs` → `seams/99_release_seams.json` (9/9, exit 0) | PASS |
| R05 renderer fault seam in production | `__CAMDECK_E2E_SEAMS__` vite define: true only for `npm run build:e2e`, false in `npm run build` (dead-code eliminated); E2E fallback assertion now requires `mseAttempts>=1 && mseFailures>=1 && fallbackCount===1` | `apps/web/src/config/e2e-seams.ts`, `vite.config.ts`, `package.json`; release proof scans production bundle | PASS |
| R06 dual lens never opens second stream | `TileState.activeStreamId`/`lens`; `dualLensSwitch` stores the core's `activeStreamId` and reopens on it; `CameraTile` opens `activeStreamId` and the dual button toggles lens 0/1; vitest proves the lens-1 stream is opened | `apps/web/src/stores/app.ts`, `CameraTile.vue`, `tests/dual-lens.spec.ts` | PASS |
| R07 `webrtc` wire value unguarded | Fixture adds `streamOpenedWebRtc` + `playerStatsWebRtc`; both drift tests validate them and reject `web_rtc`; Rust unit asserts serde values | `ipc_contract.rs`, `ipc-contract.spec.ts`, `types.rs` | PASS |
| R08 `CapabilityGrant` Debug leaks token | manual redacted `Debug` (`token: "<redacted>"`); test asserts the token never appears | `apps/desktop/src-tauri/src/ipc/types.rs` | PASS |
| R09 flag/docs mismatch | parser accepts `--debug-port` and `--debugPort` (kebab→camel normalization) | `scripts/integration/c08_e2e.mjs` | PASS |
| R10 cumulative frame assertion / black tiles | controller diagnostics add `maxVideoWidth/Height`, `mseAttempts/Failures`; E2E asserts a simultaneous window via `<video>.currentTime` advancement **and** rvfc counters, decoded dimensions and a canvas luminance check on every video; screenshot is taken in that window | `controller.ts`; `scripts/integration/c08_e2e.mjs`; `e2e/22_simultaneous_liveness.json` | **RESOLVED by C08b** — root cause was the per-4 s MediaSource re-creation, not element ownership; see §8.1 and §8.2 |

### 8.1 C08b: MSE session lifetime fix (R10 resolution)

Root cause (confirmed by C08, fixed here): `MseSession.start()` requested
`?duration=4` and `TileController.nextSegment()` closed the MSE session and created a new
`MediaSource` every four seconds (`apps/web/src/player/mse.ts` fetch URL / session teardown,
`apps/web/src/player/controller.ts` `nextSegment()`). Between segments the element drained to
`readyState 0`, so no simultaneous all-tile window existed. The source was never starving
(7,390,352 B / 30 s, 30/30 non-empty seconds).

Fix:
- `apps/web/src/player/mse.ts`: one long-lived `GET /api/stream.mp4` (no `duration`), one
  `MediaSource` + `SourceBuffer` per session, serialized appends with backpressure, bounded
  history trimming, `QuotaExceededError` trim+retry, bounded reader reopen, element rebind that
  reuses the MediaSource (fresh object URL + SourceBuffer re-add only), and teardown only on
  close. New diagnostics/evidence counters: `mediaSourceCreations`, `readerReopens`,
  `bufferedSeconds`.
- `apps/web/src/player/controller.ts`: `nextSegment()` deleted; the session owns its reader; the
  transport is selected up front and an MSE connection slot is reserved synchronously
  (`MSE_MAX_SESSIONS_PER_ORIGIN`); the reconnect cycle is locally bounded
  (`MAX_LOCAL_RECONNECT_CYCLES = 8`, reset by a decoded frame) because each `stream_open` gives
  the core a fresh session handle.
- `apps/web/src/stores/app.ts`: the engine-restart CSP adoption now tracks the last **ready**
  engine port in `sessionStorage` instead of comparing with the previous poll, so a poll that
  catches the restart window (engine not ready, `port: null`) cannot mask the port change and
  leave the document with a stale CSP (reproduced once in C08b run 3: 231 CSP-blocked MSE
  attempts, 0 frames). The E2E asserts the loaded document's meta CSP before waiting for
  frames, without forcing a reload.
- `apps/web/tests/mse-session.spec.ts` (5 tests): reader reopen keeps one MediaSource, element
  rebind keeps the same MediaSource, quota trim + same-chunk retry, close teardown, connection
  budget.

Measured with the real WebView2: a 40 s live window has every live MSE tile at
`mediaSourceCreations === 1`, `readerReopens === 0`, a continuous buffer and an advancing frame
counter; the 1→4→9 grid change never re-creates a MediaSource. On a 9-up grid, five tiles hold
the long-lived MSE session and four use the permitted WebRTC transport because WebView2 allows
only six HTTP/1.1 connections per origin (measured §4.2); all nine advance `currentTime` and
rVFC/frame counters in the same window, are non-black and decode 640×360. Full evidence:
`.agent-local/evidence/C08b/` (`05_connection_limit_probe.json`, `e2e/23_session_lifetime.json`,
`e2e/22_simultaneous_liveness.json`, `e2e/99_summary.json`).

## 9. BLOCKED / open decisions (not claimed)

- **Real device/account acceptance** — no authorized device/account in this environment;
  C14 must measure real codecs, latency, 9-up on real cameras, audio audibility and
  macOS/WebKit. 16-up remains deferred/placeholder-only by design.
- **9-up all-MSE transport** — not achievable in WebView2: Chromium allows 6 concurrent
  HTTP/1.1 connections per origin (measured, §4.2), so a nine-tile MSE grid is impossible
  under the frozen `GET /api/stream.mp4` contract. The renderer deliberately runs 5 MSE + 4
  WebRTC on 9-up and this is proven by the E2E; whether the ADR/owner accepts that transport
  mix (or wants a WebSocket/loopback media proxy instead, both currently rejected by
  ADR-0004) is an **open decision for the reviewer/owner**, not a claim of 9×MSE.


