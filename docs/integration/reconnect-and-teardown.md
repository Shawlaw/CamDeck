# C08 — reconnect, restart and teardown

Measured on the loopback E2E (`scripts/integration/c08_e2e.mjs`, synthetic media only,
C10c engine `424e5291…`, 45/45 assertions, exit 0). Raw evidence:
`.agent-local/evidence/C08/e2e/`.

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

## 2. Engine crash / restart

Measured: the E2E force-kills the supervisor-owned engine process, then observes:

| Step | Measured |
|---|---|
| crash detected, supervisor restarts | PASS — `engine_status` is `ready` on a **new ephemeral port** |
| CSP regenerated for the new engine origin | PASS — next `/` response contains the exact new origin, no wildcard |
| document adopts the new per-document CSP | PASS — the page reloads once per new port (sessionStorage-guarded, no reload loop) |
| tiles reopen and keep decoding | PASS — all 9 tiles back to ≥5 frames (503 → 323 frames across the reopened controllers in one run) |

Restart policy: 3 restarts, 300 ms base delay, 2 s cap. Each restart uses a fresh port and
handshake; the session key stays for the app lifetime, and every reopen mints a new
capability. The CSP is per document, so the reload is required to accept the new exact
engine origin — the *source list* is unchanged, only the runtime origin.

## 3. Capability expiry/refresh (5 s TTL in the E2E)

PASS: `issue_capability` grants increased 255 → 267 during the observation window, 9/9
tiles were playing, 6 tiles advanced and aggregate frames grew 323 → 422. A capability
older than its TTL is refused by the engine with **401** (also measured directly).

## 4. Teardown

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

## 5. Secret hygiene at teardown

`e2e/60_secret_scan.json` scans every captured page request URL (1,308), every captured
control-API response body (866) and all captured shell stderr:

- capability tokens appear **only** in `issue_capability` response bodies (the frozen
  token source) — no other response, URL, log or UI text contains one;
- no `c1.` token and no pipe-handshake text in the captured logs;
- the session key is never exposed to the renderer (only the core mints tokens).

## 6. Events channel lifecycle (C08-R02)

- `events_poll {afterSeq}` acknowledges the renderer cursor (`EventQueue::acknowledge`), so
  delivered terminal entries are pruned; a cursor behind the retained window gets
  `resyncRequired: true`, a cursor ahead is clamped without churn.
- Logout/account switch revokes the session: consumers closed, capabilities dropped, sticky
  `session-revoked` event retained until acknowledged.
- `stream_open` emits the core's authoritative `set_muted` directive (the only core→renderer
  mute path).

## 7. Release hardening (C08-R04)

All developer/evidence seams are `#[cfg(debug_assertions)]`: a release build ignores
`CAMDECK_E2E`, `CAMDECK_E2E_STREAMS`, `CAMDECK_ENGINE_BIN`, `CAMDECK_ENGINE_WORKDIR`,
`CAMDECK_FFMPEG_BIN`, `CAMDECK_UI_PORT`, `CAMDECK_MOCK_SCENARIO`,
`CAMDECK_CAPABILITY_TTL_SECS`, starts no engine from the environment and serves a random
loopback port. Proof: `scripts/integration/c08_release_seams.mjs` (9/9, exit 0), which also
verifies the production web bundle has no renderer fault-injection seam.

## 8. Consumer concurrency

The C10c engine caps concurrent consumers per stream at **16** (17th → 503 +
`Retry-After: 1`). Measured max **2 concurrent** consumers per stream (the renderer tile
plus the harness priming consumer), far below the cap; zero 503 responses. Released slots
are reusable: the 1 → 4 → 9 grid growth reopens tiles with fresh sessions and all of them
decode.
