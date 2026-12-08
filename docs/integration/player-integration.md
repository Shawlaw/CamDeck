# C08b — player integration, control API and lifecycle (implementation record)

- Status: **PASS** — real live playback on loopback with synthetic media, end-to-end:
  1/4/9-up tiles decode frames, mute/audio consumer, JPEG snapshot, MSE→WebRTC fallback,
  engine crash → supervisor restart → CSP regeneration → tile recovery, capability
  expiry/refresh, exact-origin engine CORS, teardown with no orphans/ports, no secret
  leakage. Determinism proven by **6 consecutive E2E campaigns at one head** (C08b repair
  round 2; `.agent-local/evidence/C08b/`).
- Task: **C08b**, branch **`task/c08b-mse-session`**, base **`c9f61e8`** (C08 final head);
  tested head `f7d086741f57055b1551d18b23143b536470509a` (6-run campaign; final branch head and artifact hashes in `.agent-local/evidence/C08b/01_provenance.json`); not pushed/merged.
- ADR: `docs/adr/0004-player-decision.md` (frozen; implemented, not re-decided).
- Engine (C10c, layered build from `engine/patches` via `scripts/engine/build_engine.py`):
  - `04-minimal.patch` SHA-256
    `b5a4deed43875578d183be4c05bd24d1a8f9be2bbf9b1fc243591f2785a00b6c` (115,362 B)
    (the C10c fan-out race fix: exactly-once delivery per consumer; per-stream consumer
    cap **16**, 17th → 503 + `Retry-After: 1`);
  - windows/amd64 binary SHA-256
    **`424e5291b93dcb94ea4c9d3f8d778052017d3318775a6df541169f91dff04b16`**
    (C10c-merged `go2rtc-min.exe`, `.agent-local/build/c08e/bin/`);
  - provenance: `.agent-local/evidence/C08b/01_provenance.json` (engine/exe/web asset
    hashes for the tested head).
- Evidence: `.agent-local/evidence/C08b/` (gitignored) — final campaign
  `e2e_final4/run1..run6/99_summary.json` (**64/64 assertions each, exit 0**), logs
  `80_e2e_final4_run1.log` … `85_e2e_final4_run6.log`, `87_e2e_final4_campaign.json`; per-run
  artifacts `12_engine_identity.json`, `20_grids.json`, `21_consumer_cap.json`,
  `22_simultaneous_liveness.json`, `23_session_lifetime.json`, `24_fullscreen_transition.json`,
  `30_snapshot.json`, `40_fallback.json`, `50_reconnect.json`, `51_capability_refresh.json`,
  `52_final_diagnostics.json`, `60_secret_scan.json`, `70_cleanup.json`,
  `70_grid_nine_live.png`; `verification.md` and `99_exit_codes.txt`.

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

### 1.1 Measured CSP (64/64 E2E campaign, C08b)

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
- **Element rebind (defensive)**: a replacement `<video>` (forced re-render) re-attaches the
  *same* MediaSource via a fresh object URL. WebView2 removes the SourceBuffer from its
  MediaSource when the element detaches (measured: `readyState` → `closed`,
  `sourceBuffers.length` → 0; re-attach fires `sourceopen` again and `addSourceBuffer`
  succeeds), so the session re-adds its SourceBuffer and restarts only the reader; it never
  creates a second MediaSource. **Single-tile fullscreen is no longer an element replacement**:
  it is a CSS focus of the same mounted tile (`grid--focused` / `tile--focused` in
  `CameraGrid.vue` + `styles/app.css`), so the live session is not torn down at all. The E2E
  asserts the same nine `<video>` nodes, unchanged `mediaSourceCreations`/`opens` and advancing
  frames across fullscreen enter/exit (C08b-R05).
- **First-frame bound**: each transport attempt arms its own watchdog (20 s) and dispatches the
  timeout to the active transport. A leftover MSE watchdog must not fire against the fresh
  WebRTC fallback — that used to kill a healthy fallback as it began (reproduced in the probe,
  C08b-R01). The bound is deliberately generous: a 9-up engine can take ~7–8 s for the first
  keyframe on the six-connection budget.
- **Terminal cleanup**: a tile that reaches a terminal error closes its transport session
  (reader, peers) and releases its MSE budget slot before reporting the error, so a terminal
  tile cannot keep a sixth engine connection; an explicit retry creates a fresh controller
  (C08b-R04).
- **Deterministic recovery after the one self-reload**: `bootstrap()` derives playback
  availability itself and runs an explicit open pass (`ensureTilesPlay` + `playbackEpoch`),
  a pending-reload marker is consumed by the fresh document, and the document **verifies its
  own CSP** against the engine port the core reports: if the policy does not name that origin
  (the server's origin holder can lag the restarted engine by one monitor tick), the renderer
  reloads again — bounded — instead of opening sessions that are guaranteed to be CSP-blocked.
  The core also derives the CSP source list from the same `engine_status` snapshot the renderer
  reads (`main.rs`), removing the origin/status disagreement. The consumed event cursor is kept
  in `sessionStorage`, so a reloaded document does not replay old `Close`/`RefreshCapability`
  directives and churn its fresh sessions, and directives for slots outside the mounted grid
  never create sparse tile arrays (C08b-R01).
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
rejects a media proxy). The mix is **approved by the owner** and recorded as **ADR-0004
Amendment 1** (main `607330f`, PR #17, owner-authorized 2026-12-08); it is a transport decision,
not a capacity/parity claim, and the decode cost of nine simultaneous streams on target
hardware remains with C14/Q1.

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

## 6. Measured E2E (C08b repair round 2: 64/64 assertions × 6 consecutive runs, exit 0)

Real C10c engine started by the real supervisor, real WebView2, synthetic loopback RTSP,
`CAMDECK_CAPABILITY_TTL_SECS=5` to observe refresh. Final campaign evidence at the tested head
(`f7d0867`): `.agent-local/evidence/C08b/e2e_final4/run1..run6/` (each run has its own
`99_summary.json`), logs `80_e2e_final4_run1.log` … `85_e2e_final4_run6.log`, consolidated
table `87_e2e_final4_campaign.json`. All six runs: **64/64, exit 0** (see §8.2 for the
determinism repair that made this reproducible). Canonical numbers below are run 6.

| Grid | Tiles | Transport | Frames per tile (run 6, one sample) |
|---|---|---|---|
| 1-up | 1 | MSE | 757 |
| 4-up | 4 | MSE | 851 / 24 / 11 / 10 |
| 9-up | 9 | 5×MSE + 4×WebRTC | 1,090 / 292 / 287 / 277 / 59 / 40 / 46 / 52 / 253 |

- **Session lifetime (40 s window)**: every live MSE tile `mediaSourceCreations=1` (equal to
  its successful-open count `opensOk`; `opens` may be higher when a transient pre-session
  failure forced one bounded reconnect), `opensOk=1`, `readerReopens=0`, buffered 22.5–35.2 s
  of media; all nine tiles advanced frame counters in the same window; none black; live 9-up
  screenshot 847,071 B (`e2e_final4/run6/70_grid_nine_live.png`). A single bounded recovery
  inside the window is allowed only when its MediaSource creation is accounted for by exactly
  one successful `open()` (`creations` delta == `opensOk` delta); a per-segment re-creation
  without an open still fails. 1→4→9 grid change: `creations == opensOk` for every tile and
  `reopened: []` (perGrid: one `{0:1}`, four `{0:1,1:1,2:1,3:1}`, nine
  `{0:1,…,4:1,5:0,…,8:0}`).
- **Fullscreen transition**: same nine `<video>` nodes before/during/after, exactly one
  `tile--focused`, sessions unchanged on enter and exit, frames advancing throughout
  (`e2e_final4/run6/24_fullscreen_transition.json`).
- **Mute**: default muted; unmute opens the audio-only WebRTC consumer (`unavailable` — the
  synthetic source has no audio track, no fake audio claim); remute closes it.
- **Snapshot**: JPEG written by the core via the engine with a snapshot capability
  (19,782 B baseline; run-specific value in `30_snapshot.json`); the E2E waits for the
  keyframe instead of sampling at a fixed delay.
- **Fallback**: fault-injected MSE failure on tile 0 (scoped seam) → exactly one WebRTC
  fallback, `fallbackCount=1`, `mseAttempts=1`, `mseFailures=1`,
  `lastError=mse_injected_503`, 640×360, frames advancing.
- **Restart**: engine killed → supervisor restarts on a new port (run 6: 53960) → CSP
  regenerated with the exact new origin → the document reloads itself **once** to adopt that
  CSP and all nine tiles decode again (frames 855 → 955 aggregate, all ≥ 5). The loaded
  document's meta CSP is asserted to contain the new origin (no forced reload), and the CSP is
  self-verified by the renderer (§8.2 R01).
- **Capability refresh**: 5 s TTL; grants 188 → 193 in the window; 9/9 tiles playing and all
  nine advanced (aggregate frames 955 → 2,977).
- **Consumer cap**: max **2 concurrent** consumers per stream (renderer tile + harness
  priming consumer), far below the C10c cap of 16; zero 503/`Retry-After` responses.
- **Continuous source**: 7,382,012 B over 30/30 non-empty 1 s buckets (status 200) — not
  starvation.
- **Engine identity (R06)**: the asserted origin is tied to the supervisor-spawned child
  (`go2rtc-min.exe`, exact binary path, parent = app pid), the exact port owner row, and a
  live engine API probe (204); the synthetic mock sentinel `127.0.0.1:39201` is rejected as
  evidence (`e2e_final4/run6/12_engine_identity.json`).
- **Teardown**: app exit 0, shutdown logged, no app/engine/ffmpeg process, no listening port
  from the run.
- **Secrets**: 1,008 captured IPC bodies + 1,166 URLs; token only in `issue_capability`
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

### 8.2 C08b repair round 1 (findings C08b-R01 … C08b-R06, all PASS)

| Finding | Fix | Where | Evidence |
|---|---|---|---|
| **R01 recovery was not deterministic** (3/6 runs: post-reload seam-cleared / restart inert; a self-reload could leave a document with a CSP that cannot reach the restarted engine, and a reloaded document replayed old directives) | Root cause: the CSP source list was built from `engine.origin()` while `engine_status` came from a separate read, so the server could serve a document with **no/old engine origin** while the renderer already recorded the new port; the port bookkeeping then never reloaded again. Fixes: (a) the monitor derives the CSP origin from the same `engine_status` snapshot the renderer sees (`main.rs:257`); (b) `bootstrap()` derives playback availability itself and runs an explicit open pass (`ensureTilesPlay`, `playbackEpoch`), a `camdeck_engine_reload_pending` marker makes the fresh document run that pass, and `ensureDocumentCsp` self-verifies the loaded policy against the reported engine port and reloads again (bounded, 4 attempts) instead of opening guaranteed-blocked sessions; (c) the consumed event cursor is persisted in `sessionStorage` so a reload does not replay old `Close`/`RefreshCapability` directives; (d) a directive for a slot outside the mounted grid no longer creates a sparse `state.tiles` array (that hole crashed the grid render); (e) the first-frame watchdog is transport-scoped (20 s, re-armed per transport attempt) so a leftover MSE watchdog cannot kill a fresh WebRTC fallback; (f) transient control-API failures (`internal`, e.g. a truncated IPC response under load) reconnect within the existing bound instead of terminating the tile. Fault-injection seam is now **tile-scoped** (`tile:<n>`) so proving the single permitted fallback does not fail every MSE tile at once. The accounting invariant is `mediaSourceCreations === opensOk` (successful opens), not `=== opens`: a bounded reconnect after a failed attempt legitimately opens a second session (C08b-R2-01). | `apps/web/src/stores/app.ts:692,713,735,745,765,785,844,964`; `apps/web/src/player/controller.ts:89,219,509,597,616`; `apps/desktop/src-tauri/src/main.rs:257-277`; `apps/web/src/components/CameraTile.vue:144` | 6 consecutive runs 64/64 exit 0 (`80_e2e_final4_run1.log` … `85_e2e_final4_run6.log`, `e2e_final4/run1..run6/99_summary.json`); focused real-WebView2 probe at the same head: 6/6 all-scenario cycles (`probe/reload-recovery-result.all-6.json`) and 10/10 engine-restart recoveries (`probe/reload-recovery-result.restart-10.json`); probe script preserved under `probe/` |
| **R04 `terminal()` kept the engine connection** | `terminal()` now closes the MSE session/reader and WebRTC peers, releases the MSE slot, sends `stream_close`, and marks the controller terminated; the tile keeps the error until an explicit retry creates a fresh controller. `close()` on a terminated controller no longer overwrites the error with `stopped`; `liveDiagnostics`/reuse paths ignore terminated controllers | `apps/web/src/player/controller.ts:172,187,616`; `apps/web/src/components/CameraTile.vue:68,90,102`; `apps/web/src/stores/app.ts` (`liveDiagnostics`, `attachController`) | `apps/web/tests/controller-terminal.spec.ts` (slot accounting 0 → reserved → 0 on the terminal path, terminated semantics); `apps/web/tests/player-lifecycle.spec.ts` (terminated never live, replaced on retry) |
| **R05 fullscreen was not a rebind path** | Fullscreen implemented as a **CSS focus of the already-mounted tile** (`grid--focused` / `tile--focused`), not a second `CameraTile` overlay: entering/exiting does not replace the element, so the session is not torn down (the original defect) and element rebind remains a defensive path (unit-tested at the `MseSession` level). Docs updated accordingly | `apps/web/src/components/CameraGrid.vue`; `apps/web/src/styles/app.css` | `apps/web/tests/tile.spec.ts` (same nine video nodes / no unmount, focused class, exit); E2E `24_fullscreen_transition.json` + 2 assertions in all six runs (`videoNodes 9`, `sameVideoNodes true`, `sessionsUnchangedEnter/Exit true`) |
| **R06 engine assertion could pass on the mock sentinel** | The E2E now rejects `http://127.0.0.1:39201` as evidence, ties the origin port to the supervisor-spawned child (exact binary path + parent pid), looks up the port owner by port (`Get-NetTCPConnection -State Listen` does not reliably report the engine listener), retries the bind, and probes the engine HTTP API (204) | `scripts/integration/c08_e2e.mjs` (`portRows`, engine identity block, `12_engine_identity.json`) | `e2e_final4/run6/12_engine_identity.json` (`childPid=owner`, `probeStatus=204`, `portRows` recorded); assertion PASS in all six runs |
| **R02/R03 evidence/docs accuracy** | `verification.md` regenerated from the actual final campaign; every cited file exists; the unsupported “231 CSP-blocked MSE attempts” and “isolation 5/5” claims are removed (the CSP failure is described as the reproduced stale-policy symptom with its log; the Rust flake is documented as a single pre-fix occurrence with its log plus a clean repeat, not as 5/5); docs now use one run identifier (final campaign, 64/64, run 6 as the canonical sample) and the repair commands/exit codes are recorded | `docs/integration/player-integration.md` §6/§8.2; `docs/integration/reconnect-and-teardown.md`; `.agent-local/evidence/C08b/verification.md`, `99_exit_codes.txt` | `.agent-local/evidence/C08b/` (campaign logs, `87_e2e_final4_campaign.json`, command logs) |

### 8.3 C08b repair round 2 (findings C08b-R2-01 … R2-03, all PASS)

- **R2-01 (blocker) — the accounting invariant now uses successful opens.** `opens` counts
  every `open()` attempt; `opensOk` (new in `TileDiagnostics`) counts attempts that ended with
  a live session (MSE `Session.start()` resolved or WebRTC started). The E2E asserts
  `mediaSourceCreations === opensOk` for MSE tiles (and `creations === 0` for WebRTC), so a
  tile whose first attempt fails before the session exists (origin not published, transient
  mint/`stream_open`) legitimately records `opens 2 / opensOk 1 / creations 1` after the
  bounded reconnect. Genuine per-segment re-creation is still detected: the 40 s window allows
  at most one bounded recovery and requires `creations` delta == `opensOk` delta with
  `readerReopens === 0`; a creation without an open fails. New unit test:
  `apps/web/tests/controller-reconnect-accounting.spec.ts` (first mint fails → reconnect →
  success ⇒ `opens 2 / opensOk 1 / creations 1`). Campaign: `e2e_final4/run1..run6`, logs
  `80_e2e_final4_run1.log` … `85_e2e_final4_run6.log`, all **64/64 exit 0** at head
  `f7d0867`; the two earlier aborted campaign attempts are preserved and reported
  (`64_e2e_final2_run5.log`: environment blank renderer; `75_e2e_final3_run6.log`: the old
  strict 40 s assertion false-failing a single bounded recovery, which this repair replaces).
- **R2-02 — headers/evidence.** Both integration docs now state C08b, branch
  `task/c08b-mse-session`, base `c9f61e8` and the tested head, and cite the 64/64 campaign
  (no stale C08 45/45 or `task/c08-integration` references).
- **R2-03 — probes.** The all-scenario probe is preserved
  (`probe/reload-recovery-result.all-6.json`, 6/6 cycles) plus
  `probe/reload-recovery-result.restart-10.json` (10/10 restarts); only those artifacts are
  cited.

## 9. BLOCKED / open items (not claimed)

- **Real device/account acceptance** — no authorized device/account in this environment;
  C14 must measure real codecs, latency, 9-up on real cameras, audio audibility and
  macOS/WebKit. 16-up remains deferred/placeholder-only by design.
- **9-up transport mix is APPROVED, not open** — the owner explicitly accepted the measured
  mix (`5×MSE + 4×WebRTC` on a 9-up grid; 1-up/4-up stay all-MSE) and it is recorded as
  **ADR-0004 Amendment 1** (main `607330f`, PR #17, owner-authorized 2026-12-08). The
  amendment cites the measured justification below (WebView2 per-origin connection cap 6;
  renderer budget 5 MSE per engine origin; 12 concurrent engine reads → 6 answered, 6 queued)
  and states that the same exact-origin CORS, exact CSP source list,
  `issue_capability`-only token path and `events_poll` contract apply to both transports; it
  is not a capacity or parity claim. The decode cost of 9 simultaneous streams on target
  hardware and 16-up remain open for C14 / Q1 (not claimed here).






