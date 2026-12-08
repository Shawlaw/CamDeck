# CamDeck Fork — joint acceptance report (DRAFT)

**Status: DRAFT — not a release, not a release authorization, not a parity claim.**
Prepared by the lead agent from the repository's own evidence. Every claim below is backed by
a merged pull request, an independent review verdict bound to a base/head SHA, and an artifact
under `.agent-local/evidence/` (gitignored, retained outside the public history).

- Repository: `Shawlaw/CamDeck` (public fork of `lovemelong1/CamDeck`, MIT)
- Baseline ported: upstream **v0.4.4** (`8c531280…`); engine **go2rtc `e220416` (v1.10.0)**
- Merged PRs at the time of writing: **19** (see §2)
- GitHub Actions: **disabled** (`enabled:false`) — BY DESIGN until the owner authorizes
- Releases/tags: **none**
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
| C01 | upstream inventory: behaviour, protocol, credential, licence, release hashes, 45-feature matrix, D1–D15 danger list | #2 `7f3d0af4` | PASS (r3) |
| C02 | reproducible engine build (`9baef1a3…`, 5 identical builds) + synthetic RTSP/WebRTC/MSE matrix | #3 `2578cefb` | PASS (r3) |
| C03 | measured WebView2 playback PoC; found the Tauri-origin rejection | #6 `31506bd2` | PASS (r3) |
| C04 | **player architecture decision (HIGH GATE)** — PROVISIONAL | #9 `532e8b3f` | PASS for architecture-to-implement; release NOT approved |
| C05 | **security foundation (HIGH GATE)**: OS secret store, Job Object supervisor, pipe handshake, HMAC control channel, capability tokens | #4 `02986bf5` | PASS |
| C06 | **Xiaomi cloud port (HIGH GATE)**: signing, RC4, QR/SSO, 43 golden vectors, verifying mock; found+fixed a sign-out/refresh race | #8 `9ed805fa` | PASS (r3) |
| C07 | product UI + Tauri shell, exact-origin CSP, typed control API, 16-up gated | #10 `5b7755fb` | PASS (r3) |
| C08 | live playback integration: player, events_poll, control API, teardown | #18 `56cf794a` | r1 FAIL (10) → repaired in C08b |
| C08b | MSE session lifetime, WebView2 connection budget, restart recovery determinism | #18 `56cf794a` | PASS (r3, reviewer's own 6×64/64) |
| C10 | **engine minimisation (HIGH GATE)**: −34.8 % binary, 51→8 endpoints, no wildcard sockets | #11 `c5f52812` | PASS |
| C10b | engine hardening: CORS preflight order, TLS-verification invariant (reachable bypass closed) | #12 `9b8da817` + #14 `f32997d5` | PASS (r3) |
| C10c | fan-out race + teardown lock + bounded consumers (refuted C08's engine hypothesis) | #15 `3d93f051` | PASS (r2) |
| C11 | **CI (HIGH GATE)**: 3 SHA-pinned workflows, packaging, SBOM/artifact verification, Actions stay off | #13 `3a68368e` | PASS (r3) |
| C12 | vendored IssueTask v1 contract + dry-run consumer (109 tests) | #5 `ac336091` | PASS (r3) |
| C13 | cross-repo wiring + caller-contract enforcement | #16 `c10a42b5` | r1–r4 FAIL, budget exhausted |
| C13b | authorization binding, fail-closed lock loader, reusable-pin verification | #16 `c10a42b5` | PASS |
| C16 | **real Xiaomi QR login (owner-prioritized)**, secret-store session, engine `xiaomi:` stream path, local try build | #19 `a880d7b2` | PASS (r2) |
| C09 | storage crate: atomic media writes, retention off, ffprobe-proven | branch `task/c09-storage` (parked, storage half) | storage verified; wiring in C09b |
| C09b | recording/snapshot/SD wiring + UI | in flight | — |
| C14 | real device / macOS / 24 h soak | **BLOCKED** | no authorized hardware/account run |
| C15 | this report | draft | — |

### DAG deviations (recorded, not hidden)

1. C10 (engine) ran before C08 (integration) by lead decision; C08 then re-validated the
   engine, and C10c was created after C08's evidence exposed a real fan-out defect.
2. Four follow-up tasks (C08b, C10b, C10c, C13b, C16b) exist because the review budgets
   (3 repair rounds per task) were exhausted while real defects were still being found. The
   follow-ups each had a fresh review budget and their own PASS verdict.
3. C16 was inserted ahead of C09/C15 by explicit owner priority ("I want to scan and watch").

## 3. Security posture (verified)

- Credentials: Windows Credential Manager via `crates/security` (chunked, zeroized,
  fail-closed — an unavailable store fails the operation rather than falling back to plaintext).
- Tokens: capability tokens are the only media/signalling authorisation; `issue_capability` is
  the single minting path; tokens never appear in URLs, logs, non-grant IPC responses or on
  disk (scans recorded in C08b/C16 evidence). The cloud pass token is a zeroizing `Secret`
  delivered to the engine only over the inherited stdin pipe, redacted in every `Debug`/`Display`.
- Network: loopback-only listeners; no wildcard sockets; mDNS disabled; ICE candidates
  loopback-only; TLS verification never disabled (`rtsps:`/`rtspx:` removed, the reachable
  `#transport=` bypass closed, the non-shipped PSK-DTLS path recorded as a scoped residual).
- Browser boundary: exact-origin CORS (never `*`, `Vary`, `OPTIONS → 204` only after the
  loopback checks), exact CSP source list (no `data:`, no wildcard, no IPC origin), empty Tauri
  capability set, closed payload shapes, release builds free of debug seams.
- CI: read-only, every action pinned to a verified 40-hex SHA, packaging workflows cannot
  publish or upload releases.

## 4. Known limitations and open risks

| Item | State |
|---|---|
| ≤15 MB installer target | **not claimable for the full product**: the app shell is ~6.3 MB but the engine sidecar is 13.3 MB (13,954,048 B). Recorded, not hidden. |
| 9-up transport mix | owner-approved: 5×MSE + 4×WebRTC (ADR-0004 Amendment 1). An all-MSE 9-up grid is unreachable in WebView2 (per-origin connection cap is 6). |
| Decode cost of 9 simultaneous streams on target hardware | **unmeasured** → C14 |
| 16-up grid | deferred/placeholder only (needs Q1 + ADR update + C14) |
| macOS runtime (WKWebView, Keychain) | **unverified** → C14 |
| Login | QR only; region fixed to `cn`; no credential/2FA/captcha UI; non-`cn` accounts fail with a typed error |
| Loopback control API | same-user non-browser processes can reach it (browser-origin protections only); recorded residual for C14 to reopen |
| Distribution | no installer, no signing, no notarisation, no attestations; packaging workflows unproven until first owner-dispatched run |
| Cross-repo callers (UpstreamSync watch, AgentLoop) | `BLOCKED_DEPENDENCY`: neither authority publishes a `workflow_call` reusable workflow; AgentLoop also has no repository-level licence |
| 16/9-up and real-device acceptance | owner's own smoke run is the only real-device evidence path today |

## 5. Local try build (owner, unsigned)

```
pwsh -File scripts/try/run-camdeck.ps1            # builds web + release exe, stages the pinned engine, launches
pwsh -File scripts/try/run-camdeck.ps1 -SkipBuild # launch the staged build
pwsh -File scripts/try/run-camdeck.ps1 -SkipBuild -Verify   # automated self-check
```

Staged at `dist/try/` (`camdeck-desktop.exe` + `camdeck-engine.exe`). `-Verify` prints
`VERIFY PASSED` with the frozen CSP header+meta, live `POST /api/ipc`, and a live same-origin
QR PNG. Runbook: `docs/integration/real-account-smoke.md`. The build is **unsigned**; Windows
may warn on first launch.

## 6. What a 1.0 release would still require

1. **Owner authorization** for a release (never granted; the ADR is PROVISIONAL and the 9-up
   decision is the only design authorization on record).
2. **C14 evidence on target hardware**: real camera frames, macOS runtime, 9-up decode cost,
   24 h soak, the device test plan (`docs/decisions/player-device-test-plan.md`).
3. Installer + signing + notarisation + attestations, with the release workflow reviewed and
   SHA-pinned; Actions enabled by the owner with the documented permission model.
4. C09b (recording/SD) accepted with its feature-disposition table.
5. A licence and notice freeze: re-audit third-party components against `THIRD_PARTY_NOTICES.txt`, confirm no copyleft/unknown-licence component entered the tree (the GPL-enabled libmpv path was already rejected in C04), and keep the upstream MIT notices intact.
6. Resolution or explicit acceptance of every limitation in §4, including the engine size
   target and the loopback control-API residual.

## 7. Evidence index

Per task, under `.agent-local/evidence/<TASK>/`: `verification.md` (claims → commands →
exits → artifacts), the raw logs/JSON, and a hashed manifest. Per task review, under
`.agent-local/evidence/<TASK>-review/`: the schema-valid verdict JSON bound to
`base_sha`/`head_sha`, the reviewer's notes, and the attack scripts. Review verdicts are
validated against `contracts/issue-task/v1/verdict.schema.json`.

## 8. Sign-off (draft — unsigned)

| Role | Name | Date | Statement |
|---|---|---|---|
| Lead (implementation) | lead agent | — | reports the state above; no release authorization claimed |
| Independent reviewers | per task, see §2 | — | verdict per task, bound to base/head |
| Project owner | — | **pending** | required for any release, for Actions enablement, and for accepting §4's limitations |
