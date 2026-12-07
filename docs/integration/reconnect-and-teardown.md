# C08 — reconnect, restart and teardown

Measured on the loopback E2E (`scripts/integration/c08_e2e.mjs`, synthetic media only,
C10b engine `6542d25b…`). Raw evidence: `.agent-local/evidence/C08/e2e/`.

## 1. Bounded reconnect (renderer + core)

- Core plan: `stream_reconnect {tile}` → `{attempt, delayMs, terminal, accepted}`.
  Delays: **500 ms, 1 s, 2 s, 4 s, 8 s** (cap 8 s), max **5 attempts**
  (`crates/player/src/lib.rs`, unit-tested).
- A renderer failure first asks the core for the plan, then reopens with a **fresh**
  `issue_capability` token. There is no hot loop: a tile that exhausts the budget becomes
  terminal (`error`) and surfaces the typed code.
- Transport failures use the single permitted MSE→WebRTC fallback before reconnect;
  token errors (401/403) never fall back.

## 2. Engine crash / restart

Measured: the E2E force-kills the supervisor-owned engine process
(`taskkill /F <pid>`), then observes:

| Step | Measured |
|---|---|
| crash detected, supervisor restarts | PASS — `engine_status` returns `ready` on a **new ephemeral port** within the 45 s budget |
| CSP regenerated for the new engine origin | PASS — the next `/` response contains `http://127.0.0.1:<new_port>` and still no wildcard |
| stream consumer recovery | **BLOCKED** — only the single working synthetic stream recovers (see `player-integration.md` §9) |

Restart policy: 3 restarts, 300 ms base delay, 2 s cap (supervisor defaults used by the
shell). Each restart uses a fresh port, fresh handshake and fresh YAML; the session key is
kept for the app lifetime so in-flight tokens remain verifiable, and every reopen mints a
new capability anyway.

## 3. Teardown

Order: window close (`CloseRequested`) → `AppState::shutdown` → supervisor `stop()` (Job
Object terminate + reap) → shared engine origin cleared → loopback UI server stopped →
process exits. The same path runs on `ExitRequested`/`Exit` and is idempotent.

Measured after closing the window (`e2e/70_cleanup.json`):

| Check | Result |
|---|---|
| app process exited | PASS (exit code 0) |
| no app process remains | PASS |
| no engine (`go2rtc-min.exe`) process remains | PASS |
| no ffmpeg process remains | PASS |
| no listening port from the run remains (app origin, engine origins, camera/RTSP ports) | PASS |
| `loopback UI server stopped` logged | PASS |

The E2E's own camera instances / publishers / priming consumers are test equipment: they
are stopped **before** the orphan assertions, so only processes the app was responsible for
are counted. A leftover harness process or port fails the run.

## 4. Secret hygiene at teardown

`e2e/60_secret_scan.json` scans every captured page request URL, every captured control-API
response body and all captured shell stderr:

- capability tokens appear **only** in `issue_capability` response bodies (the frozen
  token source) — no other response, URL, log or UI text contains one;
- no `c1.` token and no pipe-handshake text in the captured logs;
- the session key is never exposed to the renderer (only the core mints tokens).

## 5. Known limitation recorded for C10/C11

The C10b minimal engine's synthetic RTSP producer attach only serves one concurrent
consumer in this topology; 4-up/9-up live decoding is therefore BLOCKED pending an engine
fix (or a different per-tile source registration). This is an engine-scope finding, not a
renderer lifecycle defect: open/close/mute/snapshot/reconnect-plan/CSP-restart/teardown are
all measured.
