# Runbook: real Xiaomi account smoke test (owner, in person)

Purpose: prove that the **real** login and camera path works with the owner's own Xiaomi
account and camera. This is a **manual** test performed by the owner; it is not automated
evidence and CI never runs it.

Security rules for everyone involved:

* The owner scans personally. **Never** type, send, record, screenshot, paste or commit the
  Xiaomi credential, an SMS/2FA code, `passToken`, `serviceToken`, `ssecurity`, a cookie or
  the full QR login URL with its session parameters.
* Screenshots may show the QR code, the app window and the device list, but **not** the
  Windows Credential Manager contents. Redact camera names/ids and home addresses if the
  screenshot leaves this machine.
* The only logs to collect are the app's own typed status, the control-API response shape
  *without tokens* and timing measurements.

## 0. What you need

* Windows 10/11 x64 with WebView2 (already present on current Windows).
* The pinned engine binary. Its SHA-256 is the `sha256` of the `windows/amd64` target in
  `engine/upstream.lock.toml` (`scripts/try/engine-pin.ps1` reads it); the try script verifies
  the hash. The engine is a local/CI
  artifact and is not committed — build it with `scripts/engine/build_engine.py` (it requires
  `--work` and `--output`; see its `--help`), e.g. from the repository root:

  ```powershell
  py -3 scripts/engine/build_engine.py --work .agent-local/build/c10/build-a `
      --output .agent-local/build/c10/bin/go2rtc-min.exe `
      --provenance .agent-local/build/c10/provenance-a.json
  ```
* The CamDeck Fork try build: `dist/try/camdeck-desktop.exe` with `camdeck-engine.exe`
  next to it (produced by step 1).
* The camera powered on and reachable from this machine on the same LAN as the phone that
  owns the account (the engine resolves a LAN address from the cloud).
* ~10 minutes. Do not run this on a machine where you cannot clear the credential entry
  afterwards.

## 1. Build and launch the try build

From the repository root:

```powershell
# Builds web assets + release exe, stages the pinned engine next to the exe, launches.
pwsh -File scripts/try/run-camdeck.ps1 -EngineBin <path-to-go2rtc-min.exe>
```

If the pinned engine was built with `scripts/engine/build_engine.py`, omit `-EngineBin`: the
script searches `.agent-local/build`, `dist/engine` and `engine/` for a `go2rtc*.exe` whose
SHA-256 matches the pin and fails with a clear message (naming the build command and the pin
file) if none matches. From a clean checkout the script also generates the gitignored
`icons/icon.ico`, installs/bundles the web assets and builds the release exe (Python 3,
Node/npm and the Rust toolchain required). It prints the exact loopback URL it recorded, e.g.
`CamDeck Fork is running. UI URL : http://127.0.0.1:54321`.

Optional structural pre-check (does not need your account):

```powershell
pwsh -File scripts/try/run-camdeck.ps1 -SkipBuild -Verify
```

`-Verify` asserts the frozen CSP (including `img-src 'self'` and no `data:`), that
`POST /api/ipc` answers (`account_session_status`, `about_info`), and that the same-origin QR
route serves a `no-store` PNG. It must print `VERIFY PASSED`.

Expected: the app window opens and shows **“登录小米账号 / Sign in with Xiaomi”** with a QR
code (the panel auto-starts a QR session when no stored session exists). If the panel shows
an error instead, go to step 5.

## 2. Scan and confirm

1. On the phone: Mi Home / 米家 → 我的 (Profile) → scan icon → scan the QR in the app
   window.
2. Approve the login on the phone (and complete any verification the account requires —
   the owner does that on their own phone; nobody else sees it).
3. The app panel should change to “登录成功，正在加载摄像头…” and then show the device
   rail and camera grid. First device-list load can take a few seconds.

Expected timings (record them): QR creation < 2 s, poll → confirmed < 5 s after approval,
device list < 10 s. The engine restarts once after login (bounded; the UI recovers).

## 3. Open one camera

1. Click a camera in the device rail to put it in the grid (or it may auto-fill).
2. Watch the tile: it should progress to a live frame via MSE (WebRTC fallback is bounded).
3. Optional: try 4-up/9-up only if the first camera works; record how many tiles reached a
   frame.
4. Optional: snapshot (needs `ffmpeg.exe` next to the exe) and PTZ if the camera supports it.

Stop here if no camera shows a frame — capture step 5 evidence instead of retrying blindly.

## 4. Sign out (rollback) and clear the secret

1. In the app: Settings → 退出登录 / Sign out. This deletes the local token set and the
   active-account marker from the OS secret store, clears the engine account, closes tiles
   and shows the login panel again.
2. Verify the Credential Manager entry is gone:
   ```powershell
   # Read-only listing; does not print secrets beyond target names.
   cmdkey /list | Select-String "camdeck"
   ```
   Expected: no `camdeck`/`io.camdeckfork` credential targets remain.
3. Close the app window.

If the app cannot sign out, remove the entry manually with Credential Manager
(Control Panel → User Accounts → Credential Manager → Windows Credentials) and delete
`%APPDATA%\io.camdeckfork.desktop\` (settings/layout/ui-origin and the redacted
`login-diagnostics.log` — no tokens are stored there). Then restart the app and confirm it
shows the login panel (signed out).

## 5. If it fails: exactly what to capture

Capture the following into `.agent-local/evidence/C16/manual/` (git-ignored) or paste into
the task report. **Redact anything that looks like a token, cookie or 16+ character
alphanumeric string; never capture the QR login URL parameters.**

### 5.0 Start here: the redacted login diagnostics line (C16c)

The build writes one **names-only** line per login failure to

```
%APPDATA%\io.camdeckfork.desktop\login-diagnostics.log
```

(rotated once to `login-diagnostics.log.1` at 256 KiB). It is safe to paste: it holds a UTC
timestamp, the failing stage, the typed error class/message and a shape report built only
from allowlisted field/parameter/cookie **names** — never a token, cookie value or account id.

```powershell
# Print the last few diagnostic lines (safe to share verbatim).
Get-Content "$env:APPDATA\io.camdeckfork.desktop\login-diagnostics.log" -Tail 5
```

Sample (synthetic values, real format):

```
2026-12-08T14:41:07.512Z stage=confirm_payload class=protocol missing=passToken,ssecurity body_keys=[code,cUserId,location,desc] location_query=[ssecurity] cookies=[serviceToken,cUserId,deviceId] error="cloud protocol violation: incomplete QR login payload: missing passToken,ssecurity"
```

How to read it:

| Field | Meaning |
|---|---|
| `stage=confirm_payload` | The long-poll returned `code:0` but the payload did not yield a usable token set. This is a **cloud response shape** issue for this client to handle, not a broken local component. |
| `stage=confirm_status` | The long-poll returned a non-zero, non-transient `code` (see `class`). |
| `stage=session_lifecycle` `class=timeout` | The polled session had already ended (expired/finished). The UI shows "the login session expired — scan a new QR code"; this is never a broken local component. |
| `stage=credentials` | The extracted values could not be stored (e.g. over the 32 KiB secret cap). |
| `missing=…` | Required login fields that were absent from every source. |
| `body_keys=[…]` | Expected body keys that were present (names only). |
| `location_query=[…]` | Expected `location` query parameter names that were present. |
| `cookies=[…]` | Allowlisted cookie names the jar held after following `location`. |

The same shape summary is shown in the login panel under the failure text (`diagnostic
(field names only, no tokens): …`) and in `account_qr_poll`'s `detail` field.

### 5.0b If the next scan still fails: send exactly this

Nothing else is needed, and none of it can carry a token (C16c guarantees the line is
names-only and the panel text is an enum):

1. the last `login-diagnostics.log` line(s) — copy them verbatim:
   ```powershell
   Get-Content "$env:APPDATA\io.camdeckfork.desktop\login-diagnostics.log" -Tail 3
   ```
2. the panel screenshot (the failure text plus the `diagnostic (field names only, no
   tokens):` line is enough; the QR code may be visible);
3. these values only:
   ```powershell
   git rev-parse HEAD                               # build under test
   (Get-FileHash -Algorithm SHA256 dist\try\camdeck-engine.exe).Hash   # engine build
   ```
   plus the timestamp of the failed scan (the diagnostic line already carries it).

Explicitly **do not** send: a token, `ssecurity`, `passToken`, `serviceToken`, an account
id, a cookie, Credential Manager contents, or the QR login URL with its parameters. The
diagnostic line never contains them, so there is no reason to capture anything else.

Capture the following into `.agent-local/evidence/C16/manual/` (git-ignored) or paste into
the task report. **Redact anything that looks like a token, cookie or 16+ character
alphanumeric string; never capture the QR login URL parameters.**

1. **Where it stopped**: no QR panel / QR not scannable / scan rejected / stuck “等待扫码” /
   confirmed but device list error / device list empty / tile error.
2. **Typed status without secrets** — run these from PowerShell against the printed URL:
   ```powershell
   $o = "http://127.0.0.1:<port>"
   function C($cmd,$payload=@{}) {
     Invoke-WebRequest "$o/api/ipc" -Method POST -ContentType application/json `
       -Headers @{Origin=$o} -Body (@{command=$cmd;payload=$payload}|ConvertTo-Json -Compress) `
       -UseBasicParsing | Select-Object -ExpandProperty Content
   }
   C account_session_status
   C about_info
   C engine_status
   C device_list @{refresh=$true}
   ```
   Save the JSON. It contains `code`/`reason` enum values (e.g.
   `{"ok":false,"error":{"code":"cloud","detail":{"reason":"auth_expired"}}}`), never a
   token. Record `signedIn`, `authState`, `region`, `devices[].state` and the error code.
3. **Cloud error code + timing**: the response `error.detail.reason` and how long the step
   took. If the QR image itself is missing, record `GET /api/qr/<sessionId>.png` status
   (expect 200 while pending, 404 after expiry) — the session id is not a secret.
4. **Engine state**: `engine_status` (`state`, `reason`, `port`) and whether the app printed
   `camdeck-desktop: engine origin=...` (visible when launched from a console). Record any
   line starting with `camdeck-desktop:` — these are redacted by construction; do not add
   more context that includes tokens.
5. **Screenshot** of the app window with the error panel/toast (QR visible is fine; no
   Credential Manager, no devtools network tab).
6. **Versions**: head SHA printed by `git rev-parse HEAD`, Windows build,
   `camdeck-engine.exe` SHA-256 (`Get-FileHash`), and whether `ffmpeg.exe` was present.

Interpretation guide:

| Symptom | Typed code / state | Meaning |
|---|---|---|
| QR panel error immediately | `cloud`/`network` or `timeout` | SSO unreachable/firewall; retry, then check proxy |
| Stuck in `pending` | — | not confirmed on the phone; QR expired → start again |
| `failed` + `rejected` | `cloud`/`rejected` | account refused the login (wrong region/risk control) |
| `failed` + `protocol` with a detail line | `protocol` | **the cloud's confirm payload did not carry a required login field** (C16c). Read `missing=` in `login-diagnostics.log` and send that one line. |
| `failed` + `not_configured` | `not_configured` | genuinely unconfigured local component (missing transport/store). C16c reserves this reason for that case only; a payload problem can no longer produce it. |
| Confirmed, device list fails | `cloud`/`auth_expired` | token unusable → sign out, sign in again |
| Confirmed, device list fails or looks empty | `cloud`/`rejected` (also `client`/`protocol`) | **region mismatch is the first thing to check**: this build is fixed to `cn`. A non-`cn` account can sign in but cannot list its devices; the enforced test `wrong_region_is_a_typed_error_not_an_empty_device_list` proves the UI gets a typed error, never a silent empty list. Sign out, record the typed code, and report it (a region selector is follow-up work). |
| Confirmed, device list fails | `cloud`/`rate_limited` | wait, retry later |
| Device list OK, tile error | `engine_status` not ready | engine binary missing/mismatch or engine crash |
| Device list OK, one tile error | tile error text | camera unreachable from LAN / model unsupported by the engine's `xiaomi:` source |

### 5.1 C16d: a refused device list now shows *why*

After C16d the home screen no longer renders a broken-looking empty grid, and a refusal is
not a generic `rejected` any more:

* `device_list` failures carry `cloudCode` (the Xiaomi business code) and a bounded
  `message` in the IPC detail; the app shows both in a styled panel with **Retry** and
  **Sign out**;
* the same evidence is appended to
  `%APPDATA%\io.camdeckfork.desktop\device-diagnostics.log`
  (`stage=device_list class=… cloud_code=… message="…"`, rotated once at 256 KiB, no token);
* an account with **zero cameras** is a successful empty list and shows the "signed in, but
  no cameras were found" panel — never an error.

When a refusal appears, record `cloudCode` and `message` verbatim in the smoke report. There
is **no documented meaning** for a device-list business code yet (the only proven codes,
`70016`/`70022`/`87001`, are QR-poll "still waiting" codes from a different endpoint —
`docs/protocol/xiaomi-cloud.md` §8.2), so the number *is* the finding. The request itself is
byte-identical to upstream v0.4.4 (§8.3), so a refusal is a server-side decision about the
account/session/region, not an encoding bug in this client.

### 5.2 C16d: what the Live view shows, and what it never tears down

The Live view has one explicit state at a time. Two of the rules matter while testing by hand:

| Situation | What you see |
|---|---|
| first load, nothing yet | a **loading** state ("正在读取设备…"), never an empty grid |
| signed in, zero cameras | the styled "no cameras found" panel with refresh + sign out |
| first load failed (nothing ever loaded) | the styled full-page error panel with the code, retry, sign in again |
| **refresh failed while cameras are playing** | **the live wall keeps playing**; a dismissible banner says the refresh failed and offers retry |
| stopped token (`invalid_credentials`) | the panel leads with **重新登录 / Sign in again** (retry cannot fix a dead token) |

**A transient refresh failure must never blank a live wall.** Check this explicitly: with
cameras playing, make the next `device_list` fail (e.g. disconnect the network for one
refresh) — the tiles must keep playing and only a banner may appear. Unmounting the grid would
close every tile session (`stream_close`), which is the regression the C16d repair fixed; the
guard test is
`apps/web/tests/home-state.spec.ts` → *"home screen: a refresh failure preserves the live wall (R1)"*.

## 5.9 Known-good result (2026-12-09)

Recorded so a future regression is recognisable as a regression rather than "it never worked".

The owner ran this runbook in person and the main path worked end to end:

- Sign-in succeeded: `signedIn: true`, `authState: valid`, `region: cn`. The install-time
  exchange logged `stage=install_refresh identity=body-userId token_source=refreshed
  refresh=succeeded`.
- The device list loaded **21** records and the model filter kept **4** cameras
  (`chuangmi.camera.81ac1`, single-lens, none shared): `stage=stream_plan total=21 filtered=17
  cameras=4 built=4 skipped=0 cloud_only_cameras=0`.
- The release build reported `player=DesktopPlayer registered_streams=4` — the real player, not
  the placeholder.
- The engine announced `Content-Type: video/mp4; codecs="hvc1.1.6.L153.B0"`; after codec
  negotiation the **owner confirmed the picture appeared**.

If you repeat this run and any of the following differ, capture the diagnostics line and report it
rather than assuming the run is expected to be flaky:

| Expect to see | Where |
|---|---|
| `stage=install_refresh identity=body-userId token_source=refreshed refresh=succeeded` | `login-diagnostics.log` |
| `player=DesktopPlayer registered_streams=<n>` with `n > 0` | startup stderr |
| `stage=stream_plan total= filtered= cameras= built= skipped=` | startup stderr |
| `codec: {family: "h265", probed: true}` on `stream_open` | IPC response |
| picture, not an endless "重连中" | the tile |

## 5.10 Optional: verify SD-card playback yourself (owner, manual)

The SD drawer is wired for real account cameras: the entry appears for every camera the engine
registered, the timeline is read from the camera's card, and a seek plays the recording in the
same tile. It has **only been exercised against synthetic engine responses**. Nobody has yet
proven that a real camera answers the timeline request, that the timestamps map to real
recordings, or that a seek lands where it should. This section is for the owner to check that by
hand; agents should not interfere.

How it behaves:

* **The tile must be showing live video.** The engine switches an already-connected camera
  session between live and recorded playback, so without an active stream for that exact lens
  the core refuses with a distinct "no active stream" message instead of letting the engine open
  a second camera session. Start the tile first, then open the drawer.
* Days and segments come from the camera. The position shown after a seek is the position the
  engine **accepted**, not the one that was requested.
* Only 1x is offered. 4x and 16x are disabled and labelled unverified.
* Closing the drawer, switching to another camera or removing the tile returns that stream to
  live first. If returning to live fails, the drawer says so and keeps a retry.
* A slow card can keep the timeline loading for up to about 90 seconds. There is no cancel yet.
* The engine reports an unsupported device, a camera timeout and a dial failure as one error, so
  all three show the same "device-side query failed" message.
* If the camera refuses an in-place read, the engine may open its own connection to the camera
  to read the card. The app does not open a second one.

What to do:

1. Open one camera tile that has been recording to its SD card for at least a few hours, and
   wait until its live picture is showing.
2. Open the SD drawer for that tile. Expect a loading phase, then a timeline with days and
   segments. If it errors, note the message shown and the `sd_timeline` result.
3. Pick a day, then seek to a point inside a segment. Expect the tile to switch from live to the
   recording and the accepted position to be shown.
4. Confirm that 4x and 16x are disabled.
5. Close the drawer and confirm the tile resumes the live picture. Then stop the tile and open
   the drawer again: expect "no active stream", not an error.

What would count as a defect: a timeline that claims segments the camera does not have; a seek
that plays unrelated footage; an accepted position nowhere near the requested one; or the tile
failing to return to live.

**Capture only de-identified facts** - the command's typed error code, counts of segments/days, the
requested versus reported timestamps, and the speed label. Do not send timestamps that identify
your home, camera names, or any frame from the recording.

The diagnostics file already holds the de-identified record of a seek: Settings → 播放诊断 →
复制诊断 copies its last 200 lines. For each seek that misbehaved, keep the `source=sd
event=seek` line, the two `event=playback` lines that follow it (the engine's playback state
1.5 s and 6 s later), the tile's `event=replacement` line and the `source=engine` lines in
between. They carry counts, durations, the in-file position and the camera's model, never an
absolute recording time or a device id (`docs/operations/player-diagnostics.md` §2.1).

## 6. What this build can and cannot do (set expectations)

Can:

* scan a real Xiaomi QR with the owner's account in this app;
* keep the session only in Windows Credential Manager (fail closed if unavailable);
* list that account's devices and reconnect/refresh them;
* ask the engine to pull one of those cameras via its native `xiaomi:` source and play it
  through the proven MSE/WebRTC player path;
* sign out and clear the stored session.

Cannot (by design in C16):

* no installer, no code signing, no auto-update;
* no username/credential/2FA/captcha login path (QR only);
* no region selector: the region is **fixed to `cn`** (upstream's default). A non-`cn`
  account signs in but cannot list devices; the UI shows a typed cloud error instead of an
  empty list. No shared/family accounts;
* SD-card playback works only while the tile is showing live video, and has **not been verified
  against a real camera's SD card** - see §5.10. Cloud event timeline and talk-back are not
  implemented at all;
* no guarantee for any specific camera model (engine `xiaomi:` support decides); a camera
  that the Mi Home app plays may still fail here and that is a recorded blocker, not a
  silent success;
* nothing is uploaded by CamDeck Fork and there is no telemetry.
