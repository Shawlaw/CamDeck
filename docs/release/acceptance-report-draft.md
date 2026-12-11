# CamDeck Fork — joint acceptance report (DRAFT)

**Status: DRAFT — not a release, not a release authorization, not a parity claim.**
Prepared by the lead agent from the repository's own evidence. Where a task is **complete**,
its claim is backed by a merged pull request, an independent review verdict bound to a
base/head SHA, and an artifact under `.agent-local/evidence/` (gitignored, retained outside
the public history). Tasks that are **not** complete - C14 (blocked) and C15 (this draft) - are marked as such
in the task matrix and must not be read as accepted.

- Repository: `Shawlaw/CamDeck` (public fork of `lovemelong1/CamDeck`, MIT)
- Baseline ported: upstream **v0.4.4** (`8c531280…`); engine **go2rtc `e220416` (v1.10.0)**
- Merged PRs at the time of writing: **25** (`#7` docs-hygiene and `#17` ADR amendment are
  cross-cutting and outside the task matrix; `#20` C11 r3 fixes, `#21` C16b, `#23` C16c,
  `#24` C16d, `#25` C09b)
- GitHub Actions: **disabled** (`enabled:false`) — BY DESIGN until the owner authorizes
- Releases: **none**. Tags: no release tag was created by this fork; the 9 tags are 8
  inherited upstream release tags plus the fork's own `fork-baseline/v0.4.4` baseline marker,
  which marks the ported commit and is not a release.
- Distribution artifacts: none signed or published; a local unsigned try build exists (§5)

## 1. What was built

An independent fork under its own application identity with: a Rust workspace
(`core`, `security`, `micloud`, `engine`, `player`, `storage`), a Go engine reduced to the
product's needs, a Tauri 2 desktop shell, a Vue 3 UI, and a reproducible engine build system.
The product plays live cameras over loopback with MSE (WebRTC as a bounded fallback and for
audio), talks to the Xiaomi cloud through a native Rust port, and can log in by QR code with
the owner's own account.

## 2. Task acceptance matrix

| Task | Deliverable | PR / merge | Gate outcome |
|---|---|---|---|
| C00 | fork, baseline, toolchain pins, protected `main`, CI disabled after audit | #1 `67c339ec` | PASS |
| C01 | upstream inventory: behaviour, protocol, password, licence, release hashes, 45-feature matrix, D1–D15 danger list | #2 `7f3d0af4` | PASS (r3) |
| C02 | reproducible engine build (`9baef1a3…`, 5 identical builds) + synthetic RTSP/WebRTC/MSE matrix | #3 `2578cefb` | PASS (r3) |
| C03 | measured WebView2 playback PoC; found the Tauri-origin rejection | #6 `31506bd2` | PASS (r3) |
| C04 | **player architecture decision (HIGH GATE)** — PROVISIONAL | #9 `532e8b3f` | PASS for architecture-to-implement; release NOT approved |
| C05 | **security foundation (HIGH GATE)**: OS secret store, Job Object supervisor, pipe handshake, HMAC control channel, capability tokens | #4 `02986bf5` | PASS |
| C06 | **Xiaomi cloud port (HIGH GATE)**: signing, RC4, QR/SSO, 43 golden vectors, verifying mock; found and fixed a sign-out/refresh race | #8 `9ed805fa` | PASS (r3) |
| C07 | product UI + Tauri shell, exact-origin CSP, typed control API, 16-up gated | #10 `5b7755fb` | PASS (r3) |
| C08 | live playback integration: player, `events_poll`, control API, teardown | #18 `56cf794a` | r1 FAIL (10 findings) → last blocker handed to C08b |
| C08b | MSE session lifetime, WebView2 connection budget, deterministic restart recovery | #18 `56cf794a` | PASS (r3; reviewer's own 6×64/64) |
| C10 | **engine minimisation (HIGH GATE)**: −34.8 % binary, 51→8 endpoints, no wildcard sockets | #11 `c5f52812` | PASS |
| C10b | engine hardening: CORS preflight order, TLS-verification invariant (reachable bypass closed), residual scope | #12 `9b8da817` + #14 `f32997d5` | PASS (r3); verdict bound to `1d37704`, reached main patch-identically via #14 `f280caf` |
| C10c | fan-out race + teardown lock + bounded consumers (refuted C08's engine hypothesis) | #15 `3d93f051` | PASS (r2) |
| C11 | **CI (HIGH GATE)**: 3 SHA-pinned workflows, packaging, SBOM/artifact verification, Actions stay off | #13 `3a68368e` + #20 `7fe71433` | PASS (r3); #13 merged the r2 state, #20 carried the r3 fixes |
| C12 | vendored IssueTask v1 contract + dry-run consumer (109 tests) | #5 `ac336091` | PASS (r3) |
| C13 | cross-repo wiring + caller-contract enforcement | #16 `c10a42b5` | r1–r4 FAIL; repair budget exhausted |
| C13b | authorization binding, fail-closed lock loader, reusable-pin verification | #16 `c10a42b5` | PASS |
| C16 | **real Xiaomi QR login (owner-prioritized)**, secret-store session, engine `xiaomi:` stream path, local try build | #19 `a880d7b2` | PASS (r2) |
| C16b | C16 review observations (secret-only account construction) + the repository's red lint gate | #21 `a2d09b79` | PASS (r1); `XiaomiAccount` is now constructible only from a zeroizing `Secret`, and `cargo clippy -D warnings` / `cargo fmt --check` are green on `main` |
| C09 | storage crate: atomic media writes, retention off by default, ffprobe-proven | #25 `ec15222` (via C09b) | PASS (as part of C09b; 46 unit tests) |
| C09b | recording / snapshot / SD wiring + UI | #25 `ec15222` | PASS (r4-final); 25/25 product probe, ffprobe-verified artifacts |
| C14 | real device / macOS / 24 h soak | **BLOCKED** | no authorized target-hardware run |
| C15 | this report | draft | — |

### DAG deviations and follow-ups (recorded, not hidden)

1. C10 (engine) ran before C08 (integration) by lead decision; C08 then re-validated the
   engine, and C10c was created after C08's evidence showed a multi-tile failure whose probe
   refuted the engine hypothesis and exposed two latent fan-out defects worth fixing anyway.
2. Five follow-up tasks exist, for different reasons: **C08b** (C08's review failed with 10
   findings; its last blocker moved here after 3 repair rounds), **C10b** (defects the C10 gate
   review recorded as observations even though it passed with zero findings), **C10c** (it
   refuted C08's engine hypothesis by measurement and then fixed two latent fan-out defects it
   found anyway), **C13b** (C13 exhausted its 3-round repair budget), **C16b** (observations
   from C16's passing review, plus the repository's red lint gate). All five have PASS verdicts
   (C16b via `c16b-high-review-r1`).
3. C16 was inserted ahead of C09/C15 by explicit owner priority: the owner asked whether they
   could scan a QR code and watch their own camera yet, and chose to prioritize that path. The
   authorization is recorded in `.agent-local/PROGRESS.json`.
4. Two reviewed fixes were first committed inside detached review worktrees and missed by the
   branch push (C10b's residual-scope doc fix, carried later by #14; C11's r3 fixes, carried
   later by #20). Both were caught by a downstream independent review, and both are now on
   `main`. The process lesson is recorded rather than quietly fixed.

## 3. Security posture (verified)

- Credentials: Windows Credential Manager via `crates/security` (chunked, zeroized,
  fail-closed — an unavailable store fails the operation rather than falling back to plaintext).
- Tokens: capability tokens are the only media/signalling authorisation; `issue_capability` is
  the single minting path; tokens never appear in URLs, logs, non-grant IPC responses or on
  disk (scans recorded in the C08b/C16 evidence). The cloud pass token is a zeroizing `Secret`
  (C16b removed the last `String`-based constructor; a `compile_fail` doctest and a
  pointer-identity test enforce it), delivered to the engine only over the inherited stdin
  pipe, and redacted in every `Debug`/`Display` path.
- Network: loopback-only listeners; no wildcard sockets; mDNS disabled; ICE candidates
  loopback-only; TLS verification never disabled (`rtsps:`/`rtspx:` removed, the reachable
  `#transport=` bypass closed, the non-shipped PSK-DTLS path recorded as a scoped residual).
- Browser boundary: exact-origin CORS (never `*`, `Vary`, `OPTIONS → 204` only after the
  loopback checks), exact CSP source list (no `data:`, no wildcard, no IPC origin), empty Tauri
  capability set, closed payload shapes, release builds free of debug seams.
- Cloud egress: allowlisted hosts only (`*.account.xiaomi.com` for the QR long-poll subdomain,
  verified against 24 look-alike cases); no telemetry.
- CI: read-only, every action pinned to an independently verified 40-hex SHA, packaging
  workflows cannot publish or upload releases.

## 4. Known limitations and open risks

| Item | State |
|---|---|
| ≤15 MB installer target | **not claimable for the full product**: the app shell is 6,944,256 B in the `9374446` try build (`.agent-local/evidence/SD-usability/lead-current/merged-main-build/`, gitignored) but the engine sidecar is 14,008,832 B (eight-layer C25 build, `aba8d928…`). Recorded, not hidden. |
| 9-up transport mix | owner-approved: 5×MSE + 4×WebRTC (ADR-0004 Amendment 1). An all-MSE 9-up grid is unreachable in WebView2 (per-origin connection cap measured at 6). |
| Decode cost of 9 simultaneous streams on target hardware | **unmeasured** → C14 |
| 16-up grid | deferred/placeholder only (needs Q1 + ADR update + C14) |
| macOS runtime (WKWebView, Keychain) | **unverified** → C14 |
| Login | QR only; region fixed to `cn`; no password/2FA/captcha UI. A cloud **refusal** is enforced by test to surface as a typed error rather than an empty list; a real non-`cn` cloud answering `200` with an empty list would still surface as empty, so real non-`cn` behaviour stays owner-manual. **Confirmed on the owner's real account on 2026-12-09** (see §4.1). |
| Loopback control API | same-user non-browser processes can reach it (browser-origin protections only); recorded residual for C14 to reopen |
| Distribution | no installer, no signing, no notarisation, no attestations; packaging workflows unproven until the first owner-dispatched run |
| Test stability | The C08b playback campaign is 6×64/64 by both author and reviewer, but two earlier attempts were disclosed and aborted: one **63/64** on a pre-existing `events_poll` ack-quiescence assumption (a legitimate refresh directive landed between the drain and the stability poll) and one **46/64** where the first WebView2 document froze its timers (environment). Both are recorded rather than hidden. |
| Cross-repo callers (UpstreamSync watch, AgentLoop) | `BLOCKED_DEPENDENCY`: neither authority publishes a `workflow_call` reusable workflow; AgentLoop also has no repository-level licence |
| Real-device acceptance | the owner's own smoke run is the only real-device evidence path. **2026-12-09: live playback of real cameras confirmed by the owner** (§4.1). Still open: a second/offline device, macOS, 24 h soak, 9-up decode cost. |

### 4.1 Confirmed on the owner's real account (2026-12-09)

This is the first end-to-end success on real hardware and a real Xiaomi account, and it
supersedes the earlier "unverified" state for the main path. What was actually observed, in the
order it was found:

1. **QR sign-in succeeded** (`signedIn: true`, `authState: valid`, `region: cn`) once the confirm
   payload was read the way upstream reads it and the token exchange ran at install time (C16c,
   C16e). `login-diagnostics.log` records `stage=install_refresh identity=body-userId
   token_source=refreshed refresh=succeeded`.
2. **The device list loaded: 21 records, 4 of them cameras.** The other 17 are a speaker, a
   vacuum, a TV, lamps, a smart plug and a scale, all correctly filtered out by the upstream
   `camera`/`ipc` model rule (C16f). The four cameras are `chuangmi.camera.81ac1`, all
   single-lens, none shared: `stage=stream_plan total=21 filtered=17 cameras=4 built=4 skipped=0`.
3. **The shipped release build installed the real player and registered all four streams**
   (`player=DesktopPlayer registered_streams=4`) — before C16f it installed the unintegrated
   placeholder and could never play at all.
4. **A stream was fetched directly and decoded**: the engine answered
   `200`, `Content-Type: video/mp4; codecs="hvc1.1.6.L153.B0"`, i.e. H.265. The renderer had
   hard-coded an H.264 `MediaSource` MIME, which is why every tile had reconnected forever.
5. **After codec negotiation (C16g) the owner confirmed the picture appeared.** The main path —
   account → device list → engine stream → decoded frames — is proven end to end on real input.

What this does **not** establish: a second or offline camera, macOS, a 24 h soak, 9-up decode
cost, or anything about installer/signing. Those stay in C14 and in the release checklist below.
The core's 2 s codec-probe ceiling is uncalibrated against a cold cloud start. Since C22 it no
longer decides the decoder: the renderer opens the SourceBuffer with the `Content-Type` of the
media response itself (the engine answers only once its producer is up), and an unmeasured
`stream_open` codec is no longer treated as H.264. The probe still feeds the UI label. The
owner's 2026-12-10 22:50 run, where a 10 s camera login made the probe time out and the tile
cycle through four reconnects, is the recorded failure this removed; a post-C22 real-camera
run has not yet been recorded.

## 5. Local try build (owner, unsigned)

```
pwsh -File scripts/try/run-camdeck.ps1             # build web + release exe, stage the pinned engine, launch
pwsh -File scripts/try/run-camdeck.ps1 -SkipBuild  # launch the staged build
pwsh -File scripts/try/run-camdeck.ps1 -SkipBuild -Verify   # automated self-check
```

Staged at `dist/try/` (`camdeck-desktop.exe` + `camdeck-engine.exe`). `-Verify` prints
`VERIFY PASSED` after asserting the frozen CSP **response header**, live `POST /api/ipc`, and a
live same-origin QR PNG; the header **and** the injected `<meta>` copy were both verified
separately against the running release build in the C16 evidence. Runbook: `docs/integration/real-account-smoke.md`. The build is
**unsigned**; Windows may warn on first launch. It is a local loopback run, not a release.

## 6. What a 1.0 release would still require

Agreed-but-not-built work (stream-quality switching, the direct-versus-relay indicator and its engine re-pin cost, real-device SD verification, and the dead dual-lens override) is tracked with its evidence and preconditions in [`docs/backlog.md`](../backlog.md).

1. **Owner authorization** for a release (never granted; the ADR is PROVISIONAL and the 9-up
   transport decision is the only design authorization on record).
2. **C14 evidence on target hardware**: ~~real camera frames~~ (confirmed 2026-12-09, §4.1),
   still open: macOS runtime, 9-up decode cost, 24 h soak, a second/offline device, against
   `docs/decisions/player-device-test-plan.md`.
3. Installer + signing + notarisation + attestations, with the release workflow reviewed and
   SHA-pinned; Actions enabled by the owner under the documented permission model.
4. ~~C09b (recording/SD) accepted with its feature-disposition table~~ - **done** (`#25`), with
   VID-16/17 partially deferred to C14 for real-device verification.
5. A licence and notice freeze: re-audit third-party components against
   `THIRD_PARTY_NOTICES.txt`, confirm no copyleft or unknown-licence component entered the
   tree (the GPL-enabled libmpv path was rejected in C04), and keep the upstream MIT notices
   intact.
6. Resolution or explicit acceptance of every limitation in §4, including the engine-size
   target and the loopback control-API residual.

## 7. Evidence index

Per **completed** task, under `.agent-local/evidence/<TASK>/`: the raw logs/JSON and usually a
summary or manifest. The prose form varies — at the time of writing only a minority of tasks
have a `verification.md` or `SUMMARY.md` (C07, C08, C08b, C10c, C13b, C16b), while the rest
carry `99_summary.json`/manifests/logs (C01 uses `EVIDENCE.md`, and C04's decision evidence is
its ADR plus the C04 review rather than a bundle of its own); C00's verdict lives under
`evidence/C00/`. Incomplete tasks have partial or no such bundle. Per completed task review, under
`.agent-local/evidence/<TASK>-review/`: the schema-valid verdict JSON bound to `base_sha` /
`head_sha`, the reviewer's notes, and the attack scripts. Verdicts are validated against
`contracts/issue-task/v1/verdict.schema.json`.

## 8. Sign-off (draft — unsigned)

| Role | Name | Date | Statement |
|---|---|---|---|
| Lead (implementation) | lead agent | — | reports the state above; no release authorization claimed |
| Independent reviewers | per task, see §2 | — | verdict per **completed** task, bound to base/head |
| Project owner | — | **pending** | required for any release, for Actions enablement, and for accepting §4's limitations |
