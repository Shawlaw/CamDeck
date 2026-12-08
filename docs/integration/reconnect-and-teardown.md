# C08 — reconnect, restart and teardown

Measured on the loopback E2E (`scripts/integration/c08_e2e.mjs`, synthetic media only,
C10c-merged engine, **60/60 assertions, exit 0**; C08b head). Raw evidence:
`.agent-local/evidence/C08b/e2e/`.

## 1. Bounded reconnect (renderer + core)

- Core plan: `stream_reconnect {tile}` → `{attempt, delayMs, terminal, accepted}`;
  delays **500 ms, 1 s, 2 s, 4 s, 8 s** (cap 8 s), max **5 attempts**
  (`crates/player/src/lib.rs`, unit-tested).
- The renderer asks for the plan, then reopens with a **fresh** `issue_capability` token;
  no hot loop. Exhaustion makes the tile terminal with a typed code.
- One MSE→WebRTC fallback precedes reconnects; token errors (401/403) never fall back.
  A fallback WebRTC establishment failure caused by an unreachable engine is treated as
  transient and reconnects within the budget; the reconnect budget resets when the engine
  origin changes (restart).
- **Inside** one MSE session a dropped response is retried with a bounded reader backoff
  (250/500/1000/2000 ms, fresh capability per reopen) and **without** replacing the
  MediaSource; only an exhausted reader reports `mse_read_exhausted` to the reconnect path.

## 2. MSE session lifetime (C08b)

`GET /api/stream.mp4` without `duration` stays open until the client drops, so each live tile
holds one long-lived reader and one `MediaSource` for its whole session (details in
`player-integration.md` §4.1). The E2E requires `mediaSourceCreations === 1` and
`readerReopens === 0` for every live MSE tile across a 40 s window; the 1→4→9 grid change
never re-creates a MediaSource.

WebView2 allows **6 concurrent HTTP/1.1 connections per origin** (measured with 12 concurrent
engine requests: 6 answered, 6 queued forever; `C08b/05_connection_limit_probe.json`). The
renderer therefore reserves at most **5** long-lived MSE connections per engine origin and
opens the remaining tiles on the permitted WebRTC transport; the sixth connection stays free
for `POST /api/webrtc`, reader reconnects and teardown. Without that budget, six MSE readers
starve WebRTC signalling and fallback tiles stay at 0 frames (reproduced in C08b run 1).

## 3. Engine crash / restart

Measured: the E2E force-kills the supervisor-owned engine process, then observes:

| Step | Measured |
|---|---|
| crash detected, supervisor restarts | PASS — `engine_status` is `ready` on a **new ephemeral port** |
| CSP regenerated for the new engine origin | PASS — next `/` response contains the exact new origin, no wildcard |
| document adopts the new per-document CSP | PASS — the **loaded document's** meta CSP contains the new origin after one self-reload; the E2E asserts this before waiting for frames |
| tiles reopen and keep decoding | PASS — all 9 tiles reopen on the 5 MSE + 4 WebRTC mix and resume decoding |

Restart policy: 3 restarts, 300 ms base delay, 2 s cap. Each restart uses a fresh port and
handshake; the session key stays for the app lifetime, and every reopen mints a new
capability. The CSP is per document, so the reload is required to accept the new exact
engine origin — the *source list* is unchanged, only the runtime origin.

Reload determinism: the renderer stores the last **ready** engine port in `sessionStorage`
(`camdeck_engine_reload_port`) and reloads when a later ready status reports a different
port. Comparing against the previous poll is not enough: with the 5 s engine-status poll it
is easy to catch the restart window (`state: starting`, `port: null`), which used to lose the
port change, keep the stale CSP and block every request to the new origin. That race was
observed once in C08b (231 CSP-blocked MSE attempts, 0 frames) and is now covered by the E2E
assertion on the document's meta CSP. A local reconnect ceiling
(`MAX_LOCAL_RECONNECT_CYCLES = 8`, reset by a decoded frame) bounds any remaining failure
loop even though each `stream_open` gives the core a fresh session handle.

## 4. Capability expiry/refresh (5 s TTL in the E2E)

PASS: `issue_capability` grants increased 199 → 208 during the observation window, 9/9
tiles were playing and all 9 tiles advanced (aggregate frames 63–91 → 262–302 per tile). A capability
older than its TTL is refused by the engine with **401** (also measured directly).

## 5. Teardown

Order: window close → `AppState::shutdown` → supervisor `stop()` (Job Object terminate +
reap) → shared engine origin cleared → loopback UI server stopped → process exit. The same
path runs on `ExitRequested`/`Exit` and is idempotent.

Measured after closing the window (`e2e/70_cleanup.json`):

| Check | Result |
|---|---|
| app process exited | PASS (exit code 0) |
| no app process remains | PASS |
| no engine (`go2rtc-min.exe`) process remains | PASS |
| no ffmpeg process remains | PASS |
| no listening port from the run remains (app origin, old/new engine origins, camera/RTSP ports) | PASS |
| `loopback UI server stopped` logged | PASS |

The E2E's own camera instances / publishers / priming consumers are test equipment: they
are stopped **before** the orphan assertions, so only processes the app was responsible for
are counted. A leftover harness process or port fails the run.

## 6. Secret hygiene at teardown

`e2e/60_secret_scan.json` scans every captured page request URL (1,308), every captured
control-API response body (866) and all captured shell stderr:

- capability tokens appear **only** in `issue_capability` response bodies (the frozen
  token source) — no other response, URL, log or UI text contains one;
- no `c1.` token and no pipe-handshake text in the captured logs;
- the session key is never exposed to the renderer (only the core mints tokens).

## 7. Events channel lifecycle (C08-R02)

- `events_poll {afterSeq}` acknowledges the renderer cursor (`EventQueue::acknowledge`), so
  delivered terminal entries are pruned; a cursor behind the retained window gets
  `resyncRequired: true`, a cursor ahead is clamped without churn.
- Logout/account switch revokes the session: consumers closed, capabilities dropped, sticky
  `session-revoked` event retained until acknowledged.
- `stream_open` emits the core's authoritative `set_muted` directive (the only core→renderer
  mute path).

## 8. Release hardening (C08-R04)

All developer/evidence seams are `#[cfg(debug_assertions)]`: a release build ignores
`CAMDECK_E2E`, `CAMDECK_E2E_STREAMS`, `CAMDECK_ENGINE_BIN`, `CAMDECK_ENGINE_WORKDIR`,
`CAMDECK_FFMPEG_BIN`, `CAMDECK_UI_PORT`, `CAMDECK_MOCK_SCENARIO`,
`CAMDECK_CAPABILITY_TTL_SECS`, starts no engine from the environment and serves a random
loopback port. Proof: `scripts/integration/c08_release_seams.mjs` (9/9, exit 0), which also
verifies the production web bundle has no renderer fault-injection seam.

## 9. Consumer concurrency and the WebView2 connection budget

The C10c engine caps concurrent consumers per stream at **16** (17th → 503 +
`Retry-After: 1`). Measured max **2 concurrent** consumers per stream (the renderer tile
plus the harness priming consumer), far below the cap; zero 503 responses. Released slots
are reusable: the 1 → 4 → 9 grid growth reopens tiles with fresh sessions and all of them
decode.

The browser side is the tighter limit: WebView2 opens at most **6 concurrent HTTP/1.1
connections per origin** (measured with 12 concurrent real `/api/stream.mp4` requests:
6 answered, 6 queued forever). The renderer therefore keeps at most **5** long-lived MSE
connections per engine origin (`MSE_MAX_SESSIONS_PER_ORIGIN`) and opens the 9-up overflow on
the permitted WebRTC transport; the sixth connection stays free for `POST /api/webrtc`,
reader reconnects and teardown. Without the reservation, six readers starve signalling and
fallback tiles never play (reproduced in C08b run 1).


