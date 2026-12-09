# Real Xiaomi account: login and camera playback

Status: **C16, owner-authorized real-account smoke test.** The owner scans a Xiaomi account
QR code in their own presence; no credential is ever requested, recorded or transmitted by
this project. This page documents the architecture and its precise limits so the manual
smoke test in [`real-account-smoke.md`](./real-account-smoke.md) can be read for what it
proves.

## 1. Login chain (implemented)

```text
webview (same origin)                desktop shell (Rust)               Xiaomi cloud
─────────────────────                ────────────────────               ────────────
account_qr_start ───────────────▶ AccountSession::start_qr
                                     └─ POST account.xiaomi.com/longPolling/loginUrl
                                     ◀── {qr image url, lp url, loginUrl}
{ sessionId, qrPngUrl } ◀─────────
GET /api/qr/<id>.png ────────────▶ loopback asset route
                                     └─ fetch the allowlisted QR image
                                        (qr.xiaomi.com/mi.com/sts.api.io.mi.com)
                                     └─ serve PNG same-origin, no-store, 404 after expiry
account_qr_poll {sessionId} ─────▶ AccountSession::poll_qr  ── long-poll (65 s) ──▶
                                     pending / confirmed / expired / failed
                                     on confirmed:
                                       ├─ token set → OS secret store (fail closed)
                                       ├─ account marker → OS secret store
                                       └─ build signed MiCloudClient (region `cn` default)
account_session_status ──────────▶ signedIn + Account (never a token)
device_list ─────────────────────▶ signed /v2/home/device_list_page (cache 30 s)
```

Hard properties:

* **No token in the WebView.** The control API returns `{state, failure, account}`; the
  account id is the only personal value, `displayName` is empty for a QR login.
* **No token on disk in the app directory.** `crates/micloud` writes the four-value token
  set and the "active account" marker only through `camdeck_security::SecretStore`
  (Windows Credential Manager / Keychain). A store failure fails the login and leaves no
  in-memory session (`services/account.rs` / `AccountSession::install_login`).
* **No token in logs, argv, environment or error text.** Cloud errors are mapped to typed
  codes (`CloudFailure`); `Debug` for the engine account plan is `<redacted>`.
* **Host allowlist.** Every server-supplied URL (SSO location, long-poll, QR image) is
  validated by `crates/micloud`'s `EndpointSet`; the QR image additionally has to match
  `region::is_allowed_qr_image_url` in production.
* **CSP unchanged.** The served policy is still the frozen list with `img-src 'self'`
  (no `data:`, no wildcard, no `ipc.localhost`).
* **Region.** C16's frozen command shapes carry no region argument, so this build uses
  `cn` (upstream's default, `server.py:318`). The enforced test
  `crates/micloud/tests/account_session.rs::wrong_region_is_a_typed_error_not_an_empty_device_list`
  sends `device_list` to the `/us/app/...` endpoint against the verifying mock cloud; the
  mock refuses, and the test requires `Err` from the client, so a cloud **refusal** cannot be
  silently swallowed into an empty list. What the test does not cover is how a real non-`cn`
  account's cloud answers: a `200` response with an empty device list would still be surfaced
  as an empty list. That live behaviour is an owner-manual smoke observation (the runbook
  names a region mismatch as the first thing to check), and a region selector is follow-up
  work.

## 2. Media path (implemented, engine-native)

The patched minimal engine allows exactly two stream source schemes:

```go
var allowedSourceSchemes = map[string]bool{"rtsp": true, "xiaomi": true}
```

The real Xiaomi pull is the engine's own `xiaomi:` source. It needs two things:

1. the account pass token in the engine config section `xiaomi: { "<uid>": "<passToken>" }`;
2. a stream source `<streamId>: "xiaomi://<uid>:<region>@<camera-ip>?did=<did>&model=<model>"`
   (the exact shape upstream CamDeck builds at `server.py:1374`; validated by the engine's
   `internal/camdeck/config.go` sample and by the `pkg/xiaomi` producer).

There is **no equivalent loopback `rtsp://` URL**: Xiaomi consumer cameras speak the
proprietary MISS/CS2 protocol, not RTSP. The engine's `xiaomi:` producer is the only
supported path; a media proxy was rejected by ADR-0004 §4 #13/#14 and is not added.

What this build does:

* `crates/engine` gained `StreamRegistration::xiaomi` (validated scheme/authority/query)
  and `EngineConfig::with_xiaomi_secret` (pass token accepted only as a zeroizing
  `camdeck_security::SecretBytes` and rendered only into the **in-memory** YAML sent to the
  child's inherited stdin, never a file/argv/env/log; values that cannot be rendered safely
  are refused).
* On `confirmed` (and at startup after `restore()`), the shell builds the plan from the
  cached device list and calls `EngineControl::configure_account`, then restarts the engine
  (bounded, its own loop is unchanged) so the new in-memory YAML is delivered at spawn.
  Tiles continue to use `issue_capability` → `stream_open` exactly as before.
* **Not every cloud record is a camera** (C16f). Upstream keeps only records whose model
  contains `camera` or `ipc` (case-insensitive, `server.py:1371`); the port now applies the
  same rule in `device::expand_dual_lens`, so the owner's speaker, vacuum, TV, lamps, plug and
  scale create no rail row, no tile, no layout slot and no engine stream. The device count the
  UI shows is the filtered camera count. A filtered record is **not listed anywhere** in the
  app; it remains visible only in the raw Mi Home account. The plan diagnostic below records
  the filtered count so the difference between "21 devices" and "N camera tiles" is explicit.
* **A camera with no LAN address is still streamed** (C16f). The old code skipped it because
  `localip` had to parse as an IP. The source now keeps the upstream URL shape with an empty
  host (`xiaomi://<uid>:<region>@?did=<did>&model=<model>`): the engine's `xiaomi://` handler
  performs its cloud MISS lookup from the userinfo and the patched CS2 producer falls back to
  WAN direct / Xiaomi cloud relay (`cs2.DialOptions`, proven by the engine's
  `TestHandshakeWANDirectP2P`; a non-empty host must be an IP literal). This is a structural
  protocol decision, not a claim that a particular camera will be reachable: a legacy/TUTK
  camera or an account without relay credentials fails at play time and the tile reports that
  the engine has no video, never a fabricated "device error". A `localip` that is present but
  is not an IP literal is still skipped (`unsafe_lan_host`).
* **Plan diagnostics (C16f)**: every account reconcile logs one names/codes-only line
  `stage=stream_plan total=… filtered=… cameras=… built=… skipped=… cloud_only_cameras=…
  reasons=unsafe_id:…,unsafe_model:…,non_numeric_uid:…,unsafe_lan_host:…`. `built` counts
  engine streams (a dual-lens camera contributes two) while `cloud_only_cameras` counts
  cameras built without a LAN host (the same camera contributes one), which is why the label
  names the unit explicitly. The non-numeric account-id case is checked in the plan (the
  engine's `xiaomi:` section requires a numeric uid), so a bad account id is reported as a
  reason instead of silently registering nothing. The startup log also prints
  `player=<implementation> registered_streams=<n>`, which makes the C16f release regression
  ("real player installed, streams actually registered") visible in the owner's own stderr.
* **Release player resolution (C16f)**: `main` builds the player before the engine starts (the
  account plan must be in the engine's first spawn). The player is therefore selected
  **structurally** from the engine implementation (`EngineControl::supports_playback`: real
  `SupervisorEngine` → `DesktopPlayer`; `UnintegratedEngine`/mocks → the honest placeholder),
  never from `origin()/session_key()` and never from an environment seam. A release build with
  the supervisor always installs the real player; the placeholder remains only for a build
  that genuinely has no engine.

### What is proven and what is not

Proven by automated tests (`cargo test -p camdeck-micloud`, `cargo test -p camdeck-engine`,
`cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml`):

* the full QR → confirmed → secret store → device list → engine-plan chain against the C06
  verifying mock cloud (`crates/micloud/tests/account_session.rs`);
* the same-origin QR route, typed commands, CSP and closed payloads through the real
  loopback HTTP server, including a QR PNG decoded back to the Xiaomi login URL
  (`apps/desktop/src-tauri/tests/account_e2e.rs`, `server` unit tests);
* engine config rendering for `xiaomi:` streams + pass tokens, including rejection of
  malformed sources/tokens.

**Not proven automatically (manual smoke):** a real account scanning a real QR and a real
camera producing frames through the engine. That requires the owner's account, their
camera on the same network, and the engine binary; it is the runbook step, not CI evidence.

### Residual risks / limits to state honestly

* The account pass token is handed to the engine child over the inherited pipe (the same
  channel as the session key). The engine's own cloud calls are outside `crates/micloud`'s
  transport; the engine config validator keeps egress to its fixed Xiaomi hosts, but this
  is a second cloud client by design (upstream's engine-native path), not a new proxy.
* The QR image is fetched by the shell from Xiaomi's allowlisted image host — the only
  egress introduced by the login UI besides the documented SSO/API hosts.
* Engine restart on login/logout changes the engine port; the existing monitor regenerates
  the CSP and the UI recovers (bounded), as in C08.
* Camera topology (LAN reachability, relay availability, model support) is a property of
  the camera/account, not of this build. A camera that the Mi Home app plays but the engine
  cannot address shows a tile error, and the runbook records the engine's typed status.

## 3. Live protocol finding (release build, 2026-12-08)

The release try build (`scripts/try/run-camdeck.ps1 -Verify`) created a **real** Xiaomi QR
session and served the live QR PNG through the same-origin route (`200`, `image/png`,
`Cache-Control: no-store`, valid PNG signature). That check exposed one real-protocol
mismatch: Xiaomi's live long-poll host is a regional subdomain of the SSO apex
(`c3.lp.account.xiaomi.com`), which the C06 allowlist rejected. `crates/micloud/src/region.rs`
now accepts subdomains of the already-allowlisted `account.xiaomi.com` (HTTPS/443/no
userinfo, TLS verified, no other pattern widened), with unit tests for the accepted live
hosts and rejected look-alikes. Details: `.agent-local/evidence/C16/08_live_protocol_findings.md`.

What remains manual: the owner's scan/confirm and a real camera frame. See
[`real-account-smoke.md`](./real-account-smoke.md).
