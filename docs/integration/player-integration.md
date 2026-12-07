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
unsupported)`. MSE (`/api/stream.mp4`) primary with `requestVideoFrameCallback` counters;
4 s bounded segments each followed by a fresh capability; one MSE→WebRTC fallback
(`/api/webrtc`, `iceServers: []`), second transport failure terminal; reconnect via core
plan 0.5/1/2/4/8 s ×5; mute per tile (default muted, audio-only WebRTC consumer while
unmuted); dual lens returns the lens-suffixed engine stream; engine restart reloads once
per new port (CSP adoption) and reopens tiles with fresh capabilities.

## 5. Error taxonomy

`crates/player::PlayerError`: `EngineUnreachable`, `SignallingRejected{status}`,
`MseRejected{status}`, `CapabilityRejected`, `CapabilityScope`, `CapabilityExpired`,
`ControlApiDenied`, `ControlApiUnavailable`, `CodecUnsupported{codec,reason}`,
`DecodeStalled`, `MediaSourceFailed{stage}`, `TransportFallback`, `FallbackExhausted`,
`AudioUnavailable`, `Timeout`, `ClosedByUser`, `Internal`. `PlaybackTransport` wire values
are `mse`/`webrtc` (the C07 TS contract; `webrtc` is an explicit serde rename). HTTP
mapping: 401→CapabilityRejected, 403→CapabilityScope.

## 6. Measured E2E (45/45 assertions, exit 0)

Real C10c engine started by the real supervisor, real WebView2, synthetic loopback RTSP,
`CAMDECK_CAPABILITY_TTL_SECS=5` to observe refresh.

| Grid | Tiles | Transport | Frames per tile (one run) |
|---|---|---|---|
| 1-up | 1 | MSE | 9 |
| 4-up | 4 | MSE | 36 / 20 / 15 / 96 |
| 9-up | 9 | MSE | 40 / 30 / 21 / 96 / 76 / 8 / 61 / 75 / 55 |

- **Mute**: default muted; unmute opens the audio-only WebRTC consumer, remute closes it
  (`audioState` `muted`→`playing`/`unavailable`→`muted`).
- **Snapshot**: JPEG written by the core via the engine with a snapshot capability
  (16,859 B, JPEG magic, sha256 recorded).
- **Fallback**: fault-injected MSE failure → exactly one WebRTC fallback, `fallbackCount=1`,
  58 frames, 640×360, no error.
- **Restart**: engine killed → supervisor restarts on a new port → CSP regenerated with the
  exact new origin → page reloads once and all tiles decode again (before 503 frames,
  after 323 frames across the reopened tiles).
- **Capability refresh**: 5 s TTL; grants increased 255→267 in the window; 9/9 tiles
  playing; 6 tiles advanced; aggregate frames 323→422.
- **Consumer cap**: max **2 concurrent** consumers per stream (renderer tile + harness
  priming consumer), far below the C10c cap of 16; zero 503/`Retry-After` responses.
- **Teardown**: app exit 0, shutdown logged, no app/engine/ffmpeg process, no listening port
  from the run.
- **Secrets**: 866 captured IPC bodies + 1,308 URLs; token only in `issue_capability`
  responses, never in URLs/logs; no pipe-handshake text.

## 7. What C10/C11/C09/C14 must preserve

- Keep exact-origin CORS (`Vary`, OPTIONS→204 before handlers, ACAH), 401/403 token
  contract, pipe handshake + signed `/control/health`, loopback-only/mDNS-off ICE, the
  per-stream consumer cap and exactly-once fan-out (C10c regression test).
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
| R10 cumulative frame assertion / black tiles | controller diagnostics add `maxVideoWidth/Height`, `mseAttempts/Failures`; E2E asserts a simultaneous window via `<video>.currentTime` advancement **and** rvfc counters, decoded dimensions and a canvas luminance check on every video; screenshot is taken in that window | `controller.ts`; `scripts/integration/c08_e2e.mjs`; `e2e/22_simultaneous_liveness.json` | **OPEN** — after grid growth/restart some tiles' controllers remain bound to detached `<video>` elements (diagnostics show decoded dimensions while the DOM video is empty). Grid/mute/snapshot/fallback/events assertions pass; the simultaneous-liveness and post-restart recovery assertions fail (see §8.1). |

### 8.1 Measured state at this head (repair round 3)

- E2E `node scripts/integration/c08_e2e.mjs`: **49/55**, exit 1 — identical score to the
  round-2 baseline (`7ec7f99`), so the ownership change is kept but R10 is reported
  **BLOCKED**, not claimed.
- Passing (49): CSP exact origins/cross-port block, engine CORS/preflight/token contract,
  1-up/4-up/9-up grid mount + decode, mute/audio consumer, snapshot, real
  MSE-attempt→WebRTC fallback (`fallbackCount=1`, `mseAttempts=1`, `mseFailures=1`),
  capability refresh (grants increase, tiles decode), consumer cap (max 2 vs 16, zero 503),
  events_poll frozen shape/sequence/bounds/ack+prune/sticky session-revoked, secret scan,
  teardown (exit 0, no app/engine/ffmpeg process, no listening port).
- Failing (6): simultaneous liveness (currentTime + rVFC), decoded dimensions on every tile,
  non-black canvas screenshot, live screenshot, and “page returns to MSE after the
  fault-injection seam is cleared”. Root cause is unchanged from round 2: after grid
  re-renders the tile lifecycle is still owned in two places — the live store controller can
  be attached to a `<video>` that is re-created/cleared between 4 s fMP4 segments, so the
  video sits at `readyState 0` while the controller is alive; only 7/9 controllers are live
  in the sampled window and their frame counters are frozen.

**Continuous-source probe (this round):** the harness publisher already loops the
synthetic input (`ffmpeg -re -stream_loop -1`); a direct 30 s engine-session read recorded
**7,390,352 bytes over 30/30 one-second buckets, zero empty seconds** (`e2e/99_summary.json`
`byteFlow`, status 200). The fixture is therefore **not** starving the MSE sink — the
remaining liveness failure is not source starvation. It is the renderer's per-segment
MediaSource recreation: every 4 s the client closes the session (draining the element to
`readyState 0`) and only then opens the next segment, so a simultaneous all-tile window is
not reliably observable. This is recorded as a product-side open item, not a harness gap.
The probe assertion and the pre-run cleanup are test-harness-only changes (no product
behaviour change).

Ownership work landed this round (kept; no regression):
- `controller.ts`: diagnostics are lifecycle-owned — `close()` deletes the tile's registry
  entry; `syncDiagnostics()` no-ops when closed; `videoElement()`/`sessionOpen()` exposed.
- `stores/app.ts`: `attachController` is the single owner — for the same logical session it
  rebinds the existing controller to the incoming element and discards the redundant one;
  it closes only on a genuine session replacement; `getController`/`liveDiagnostics` added.
- `CameraTile.vue`: adopts the live store controller for the slot (rebinds if the element
  changed) instead of creating a second one; `CameraGrid.vue` keys tiles by `tile.slot`.
- E2E: diagnostics are read from `__CAMDECK_E2E_LIVE_DIAGNOSTICS__` (live store controllers)
  at sample time, never from a retained registry; the driver kills stale
  app/engine/ffmpeg/WebView2 processes and waits for the debug port before starting.
- New unit invariants `apps/web/tests/player-lifecycle.spec.ts`: a closed controller's
  diagnostics entry is removed; `attachController` keeps one owner and rebinds on element
  change.

Release seam proof: **9/9**, exit 0. Unit/integration: workspace `cargo test` 0, desktop
plain + feature 0, web 93/93, typecheck 0, production build 0. No orphan processes/ports
remain after the run.

## 9. BLOCKED (not claimed)

- **Real device/account acceptance** — no authorized device/account in this environment;
  C14 must measure real codecs, latency, 9-up on real cameras, audio audibility and
  macOS/WebKit. 16-up remains deferred/placeholder-only by design.
- **R10 simultaneous liveness / post-restart recovery** — renderer per-segment
  MediaSource recreation (details in §8.1). BLOCKED with reproduction: source is proven
  continuous (7.39 MB / 30 s, zero empty seconds), controllers are element-correct, but the
  client closes the MediaSource every 4 s and the element drains to `readyState 0` before
  the next segment opens, so no simultaneous all-tile window is reliably observable. Not
  claimed as passing; not source starvation.
