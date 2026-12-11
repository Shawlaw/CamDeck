# Camera controls: PTZ directions and physical power (#36)

Status: implemented on `task/camera-controls`; real-camera verification is deferred to the
owner. This document is the record that ships with the code for the **#36 inventory
extension**, following the same mechanism as `player_diagnostics` (#35): a new command on
the existing loopback control API, the same envelope/typed-error surface, a regenerated
Rust↔TS contract fixture, and a count assertion in both contract tests.

## 1. Why a new command, and what stayed frozen

`ptz_move` keeps its **existing wire shape** (`streamId`, `pan`, `tilt`, `zoom`): the
renderer already emits it and the frozen contract is not rewritten. Only its *meaning* is
tightened — one finite single axis at `-1.0`/`+1.0` (or all zero for stop) is a direction;
zoom, diagonal, infinite, non-numeric and out-of-range input is refused before anything is
sent.

Physical power is a different operation from playback: the tile's stop button still only
stops local playback, and a playing tile is not required. It gets one additive command:

```jsonc
// command: "camera_power_set"
// payload
{ "deviceId": "<opaque control id>", "on": true }
// result (an acknowledgement only — never a presented on/off state)
{ "accepted": true }
```

Command inventory after the extension: **36** commands (`COMMANDS` in
`apps/desktop/src-tauri/src/ipc/types.rs`, `COMMAND_NAMES` in
`apps/web/src/ipc/types.ts`, `apps/desktop/src-tauri/tests/ipc_contract.rs`,
`apps/web/tests/ipc-contract.spec.ts`, fixture `apps/web/tests/fixtures/ipc_contract.json`).
CSP, CORS, capability semantics, storage policy, engine patches, `engine/upstream.lock.toml`
and lockfiles are unchanged.

## 2. Authorization binding (renderer ids are opaque)

The renderer never supplies a Xiaomi device id, a URL, an RPC method or a secret. Each
signed-in account session derives a **random per-session key**; the cached device list of
that account gets one opaque `controlId` per physical device, a MAC over the core-owned
device id. Properties:

- ids are stable for the login session, different after every new login, never persisted
  and never logged;
- only **owned primary** slots get one: a shared/read-only device gets none, and a dual-lens
  camera gets exactly one (power belongs to the physical device, so the switch is not shown
  twice);
- the core resolves an id back against *the current account's own cache* (cache-owner Arc
  identity, not just an account id), derives the device id internally, and re-checks the
  binding immediately before a send.

Refused before any send: unknown/stale ids, signed-out state, expired session, fixed-lens
cameras for PTZ (power is still allowed), shared read-only devices, and the device list
could not be refreshed. The renderer's error is always the typed class
(`invalid_argument` / `cloud` / `camera`), never raw engine or cloud text.

## 3. Account-transition lock

`AppState` owns the account-transition lock:

- a camera control takes the **read** guard for its bounded operation (step + stop, or the
  power RPC);
- account switch, logout, QR confirmation, engine reconciliation, engine start/stop and
  shutdown take the **write** guard;
- a transition announces itself **before** it waits for the write guard, and that
  announcement is cleared only **after** the write guard has been released, so it covers a
  transition that is active *or queued behind another transition* (two account transitions
  can overlap: engine stop/start, logout and switch all take the guard);
- a control observes that state before and after trying the read guard, so a control
  submitted while a transition is active or pending returns
  `{ "code": "camera", "detail": { "reason": "busy" } }` promptly instead of queueing
  behind (or barging ahead of) the writer. The no-transition state is restored only when no
  transition is in flight and none is queued;

The QR long poll is deliberately **not** a transition for its whole duration: the cloud
network wait happens without the write guard (`AccountSession::poll_qr_begin` in
`crates/micloud`), and only the bounded confirmation (`finish_qr_login`: secret-store write,
active-account install, engine reconcile) takes it. Camera controls therefore keep working
while the owner is still scanning, and a control submitted during the confirmation is
refused with `busy`.

A QR confirmation is also bound to the login attempt that produced it: the attempt ends
when the owner logs out, switches account, or starts a new QR session, and a confirmation
held across any of those installs nothing, persists nothing and returns the existing
ended-attempt answer (`expired`/`timeout`) instead of a protocol error. A repeated
confirmation after a successful install returns the same typed answer. No IPC command or
payload shape changes.

One physical control per device is in flight at a time (`ControlGate`); a duplicate
submission for the same device is refused with `busy`, released on every error path.

## 4. PTZ path: local engine first, conditional cloud fallback

The local route is the pinned, capability-gated `POST /api/xiaomi/ptz?dir=<…>`
(`resolveCamera` in `engine/patches/03-security.patch`): the stream is recovered from the
`ptz` capability token, the engine looks up the registered `xiaomi://` source and derives
the device internally. The core only uses it for a stream the engine actually accepted and
was restarted with for the current account plan.

- A step is bounded: after a move the core sends the matching `stop` on the same route,
  **including on uncertain outcomes**, so a direction cannot persist.
- A move is never re-sent after a timeout or any uncertain outcome.
- `409` (no active MISS session), `404` (engine does not know the stream) and a
  stopped/unavailable engine are the only answers that permit the fallback to the account's
  existing MiCloud direction method (`set_motor`, then `motor_control` only on a structured
  rejection). A rejection or an uncertain outcome never falls through to a second send.
- `200` with a mismatched `did`/`dir` acknowledgement is not success; `502`/timeout/transport
  errors are reported as `unconfirmed`.

## 5. Power path

`camera_power_set` resolves the opaque target, then calls the existing `set_power` path with
the fixed `on`/`off` argument. One request per action, no retry policy and no 401 replay (a
physical mutation may have executed even when the acknowledgement was lost). A timeout is
reported as `unconfirmed` (`camera`/`unconfirmed`) and never blindly retried. An
acknowledgement is **not** presented as the camera being on or off; the panel says the
request was acknowledged and the device's actual state is not proven.

## 6. UI

One **single** camera-controls trigger in the tile toolbar covers both capabilities: it
reuses the old PTZ slot for PTZ-capable cameras and is also rendered for power-only devices.
This is required by the C19 layout budget — the nine-up toolbar at the 960×640 minimum fits
exactly ten compact controls; an eleventh permanent button wraps and breaks the 56 px chrome
budget (`scripts/ui/c18_tile_layout.mjs` still measures the widest toolbar). Shared
read-only slots have no control target and show no trigger.

The panel (`apps/web/src/components/CameraControlsPanel.vue`) is keyboard reachable
(focus moves into it; Escape closes), has Chinese and English labels, shows in-progress and
localized error states, and asks for confirmation before powering a camera **off**. The
tile's stop button still only stops local playback.

## 7. Tests and limits

Mock-transport/mock-service coverage:

- `crates/micloud`: one bounded step + stop, no retry/replay after timeout, fallback only on
  a structured rejection, exact `on`/`off` payload, timeout → unconfirmed; control-id
  binding and the refusal matrix (unknown, signed-out, expired, fixed lens, shared, account
  switch, logout, stale cache).
- desktop: direction mapping refusals, local engine step/stop (`camera_controls.rs` fixture
  server verifies the capability token), 409/404 fallback, rejection, uncertain outcome,
  duplicate-in-flight gate, account-transition `busy` (single transition under 100 ms;
  two overlapping transitions keep every control `busy` — deterministic regression test
  plus the 60-round overlapping-transition probe expecting zero executed controls),
  inventory = 36, fixture regeneration.
- `crates/micloud`: QR split regression tests (`qr_attempt_binding.rs`): a poll never
  installs, the confirmation installs exactly once, a persistence failure fails closed, and
  a confirmation held across a logout, an account switch or a new QR session installs
  nothing.
- web (`npm run verify`): panel open/close, direction buttons, in-progress, typed error,
  power-off confirmation, one strict power command, acknowledgement-only copy, stale-session
  refusal, shared device has no trigger.

Known limits (honest, no real hardware was touched):

- Real-camera verification of PTZ speed/stop behaviour, the local MISS path when a stream is
  actively playing, and the actual `set_power` effect is **deferred to the owner's isolated
  run**. No real account, device id, token or command was used in development or tests.
- A PTZ move and a C25 two-step SD seek share the engine's control lock (`ctrlMu`). A PTZ
  command issued while a compound seek is running is queued behind it (normally 0.4–2 s, up to
  the two-step budget and possibly longer on UDP), while this shell's PTZ request budget is
  2.5 s (`PTZ_HTTP_TIMEOUTS` in `apps/desktop/src-tauri/src/camera_controls.rs`). The tile can
  therefore report a timeout or `unconfirmed` first while the engine still executes the queued
  step after the seek. Do not send PTZ during an SD seek, and treat a PTZ timeout as possibly
  executed (the existing uncertain-outcome copy already does not claim otherwise).
- The cloud `set_power`/`set_motor` request/response shapes are pinned by the ported client
  and its mock transport, not by a live device.
- An uncertain outcome is reported, not resolved: the UI does not poll for a later state.
