# Player open questions — C04

Only questions that genuinely need an owner decision or real hardware. Everything else is frozen in
`docs/adr/0004-player-decision.md` (ADR-0004) or is C14 execution detail in
`docs/decisions/player-device-test-plan.md`. Nothing here is a generic TODO; each item says what is
blocked until it is answered and which default C04 used in the meantime.

---

## Q1 — Is 16-up grid in 1.0 scope? (owner / product scope)

DESIGN §交互 lists grid sizes 1/4/9/**16**, but C01 found no 16-grid anywhere in upstream
(`docs/upstream/feature-matrix.tsv` VID-04), and C03 measured only 1/4/9 — including a
~6-concurrent-decoder cap (six tiles start at ~111 ms, three at ~11.07 s). 16-up is therefore neither
parity work nor evidence-backed, and the core `GridSize` enum already contains `Sixteen`.

**Need from owner:** whether 16-up is a 1.0 requirement, a 1.x target, or a design aspiration to drop.
If it is required, C14 must prove 16 concurrent decodes on target hardware before the player
architecture is expanded; otherwise C04 keeps 16-up out of the 1.0 claim (deferred, not dropped).
C07 ships the 16 layout only as an explicitly labelled experimental/deferred layout with placeholders;
live 16-up in a 1.0 artifact requires the owner decision + C14 evidence + an ADR update (ADR-0004
§3.6).
**C04 default until answered:** 1/4/9 only; 16-up deferred and not claimed; C07 shows the labelled
experimental layout only.

## Q2 — What is the H.265 product contract? (owner; affects C10/C11)

Measured: H.265 MSE works only when the OS provides an HEVC decoder
(`Microsoft.HEVCVideoExtension 2.5.48.0` on the test host) and presented at **8.8 fps with 47.2 %
drops** on that host; H.265 WebRTC is not negotiable from WebView2/Chromium; the engine *can* answer
H.265 WebRTC (C02 SDP) but only WebKit/Safari might use that, unverified.

**Need from owner:** pick one:
(a) ship H.265 as a **conditional** feature — supported only if the OS extension is present and C14
proves real-time; otherwise an explicit unsupported state, excluded from the release claim (C04
default); or
(b) require H.265 to work universally at 1.0, which implies an engine-side H.265→H.264 transcode or a
native decoder — both currently rejected in ADR-0004 for size/licence/security reasons and would need a
new decision with measurements.
Also confirm whether requiring the free Microsoft HEVC Video Extension is acceptable for the supported
matrix (it is not present on all corporate/N editions).
**C04 default until answered:** (a), with C14 D7 as the deciding evidence.

## Q3 — Does the 15 MB installer target include the engine sidecar? (owner; size/product priority)

The measured MSI is **1.90 MiB**, but it contains only the app shell. The engine sidecar is
**21,406,720 B raw**; app shell + engine would be 23,397,376 B before compression, so whether the full
installer stays ≤ 15 MB is unmeasured and depends on engine compression and C10 trimming. If the target
is interpreted as "installer bytes on disk", it may be unreachable without cutting functionality or
trimming the engine — and DESIGN forbids trading function for size without a decision.

**Need from owner:** confirm the interpretation (compressed installer vs installed bytes vs sum of
artifacts) and the priority if the bundled installer exceeds 15 MB (C10 trimming scope, deferring a
feature, or accepting a documented overshoot with C15 sign-off).
**C04 default until answered:** the ≤ 15 MB claim is NOT made for the full product; C11 measures the
bundled installer and C10 reports the trimmed size before any size claim.

## Q4 — Who authorizes and runs the real-device test, on which account and cameras? (owner / C14)

No real camera, account or token exists in this environment; C14 cannot start without an authorized
account and hardware. SECURITY requires an isolated local run and de-identified evidence, and a
dedicated Xiaomi/Mi Home account is strongly recommended (shared/family accounts need explicit owner
authorization).

**Need from owner:** authorization record (date window, executor, machine), dedicated account or
explicit approval for the existing account, camera models/firmware to test (at least one H.264 and one
H.265, PTZ, dual-lens, SD-card), and the evidence storage location. Without this, every real-device
item in ADR-0004 §7 stays BLOCKED.
**C04 default until answered:** BLOCKED; no real-device claim.

## Q5 — macOS floor and hardware availability; is WKWebView-only acceptable? (owner / C14)

There is no macOS hardware here. The engine arm64 binary exists only as a cross-compile
(20,027,794 B) and has never run; Tauri uses WKWebView/WebKit, whose codec matrix is different, and the
20 MB DMG target is tight (raw engine alone is 20.0 MB before app/compression). C05's macOS secret-store
backend and process cleanup are also unverified (ADR-0002).

**Need from owner:** which Apple Silicon machine will be used, the minimum macOS version to support,
and whether a **WKWebView-only** player is acceptable if WebKit fails part of the matrix — or whether a
native AVPlayer fallback is a hard requirement (that would reopen the player decision with a licence/
size/notarisation budget).
**C04 default until answered:** macOS is BLOCKED and unclaimed; no native/AVPlayer backend approved.

## Q6 — Is dual-transport audio (MSE video + WebRTC audio) acceptable, and what A/V sync is required? (owner/acceptance)

ADR-0004 chooses WebRTC PCMA/PCMU audio-only consumers for unmuted tiles because G.711 cannot travel in
MSE without an engine ffmpeg AAC transcode (measured working but rejected for cost/dependency). The
combination MSE video + WebRTC audio is **not yet measured**; sync and the cost of two engine consumers
per unmuted tile are unknown. The product default is muted, which hides the risk in most sessions.

**Need from owner:** confirm this is acceptable versus (a) budgeting the ffmpeg AAC transcode as a
product path, or (b) accepting a first-version mute-only player (audio deferred). Also confirm the
multi-unmute expectation: C04 now freezes that multiple tiles **may** be unmuted (parity with
upstream's per-tile mute), with the 1/4/9 multi-unmute cost/sync measured by C14 T19; if the owner
would accept a one-unmuted-tile cap instead, that restriction can be adopted up front. Confirm the A/V
drift threshold C14 should enforce (C04 proposes ≤ 500 ms at 1-up; surveillance audio does not need
lip-sync).
**C04 default until answered:** dual transport with mute default, multi-unmute permitted subject to
T19; C14 D6 decides whether it is usable.

## Q7 — Is cloud-event / doorbell clip playback (VID-18/VID-19) in 1.0, and how should it be played? (owner / follow-up decision)

C01 lists cloud event/doorbell playback as `required` (VID-18), but it uses Xiaomi HLS clips through
the engine's cloud-event routes; the libmpv-era implementation (VID-19, `desktop_app.py:4714`)
rewritten HLS into `key.key` + `seg_N.mp4` for libmpv. C03 did not measure HLS at all and ADR-0004
does not decide it. A WebView2 player cannot play HLS without an added library (e.g. HLS.js, a new
dependency) or an engine-side remux, and the libmpv proxy is not carried over.

**Need from owner:** whether VID-18/VID-19 are required for 1.0 and, if yes, the preferred approach
(MSE + HLS.js with a dependency/licence review, or engine-side remux to fMP4). This needs its own
small decision; it must not be silently dropped. C14 D13 is only a probe, not a decision.
**C04 default until answered:** not covered by ADR-0004, not claimed; follow-up decision required
before 1.0 if the feature is in scope.

## Q8 — Do H.265 recordings have to be playable in-app? (owner/acceptance)

The recording path copies the engine stream (`/api/stream.mp4`) to MP4, so an H.265 camera produces an
HEVC MP4. Under ADR-0004 the app has no native player and H.265 MSE is conditional, so in-app playback
of an HEVC recording is not guaranteed (an external player is).

**Need from owner:** is "recorded HEVC files are valid and playable externally, not necessarily in-app"
acceptable, or must recordings be transcoded to H.264 (cost/complexity) or restricted to H.264 cameras?
**C04 default until answered:** record the stream as-is; state the in-app limitation; C14 D11 records
the actual behaviour.

## Q9 — Windows baseline and acceptance thresholds (owner/acceptance)

DESIGN/C01 do not pin the minimum Windows version (10 22H2 vs 11), the reference hardware class, or
the numeric acceptance thresholds. C04 proposed thresholds in ADR-0004 §6 (e.g. 1-up H.264 MSE first
frame p50 ≤ 750 ms / p95 ≤ 1500 ms, 9-up all tiles ≤ 8 s, 24 h RSS ≤ 1.25× the 1 h value) based on the
C03 measurements, but these are proposals.

**Need from owner:** confirm the Windows floor, the reference machine class, and whether the proposed
thresholds (or owner-adjusted ones) are the acceptance criteria — including the new fallback-switch
(T18), multi-unmute (T19) and reconnect-after-TTL (T20) thresholds added by the C04 repair round. A
threshold change must be recorded with the reason in the C14 report.
**C04 default until answered:** the ADR-0004 §6 thresholds stand as proposals; C14 reports against
them and flags any owner deviation.

---

### Not open questions (already decided or explicitly out of scope)

- Primary/fallback transports, no native/mpv backend, mute default, loopback-origin integration,
  rejection of external STUN/TURN and of the G.711→AAC transcode: frozen in ADR-0004.
- Renderer→core channel: the same-origin loopback control API (`POST /api/ipc`, C07's 16-command
  inventory, empty Tauri capability set, typed envelopes, exact Host/Origin/cross-site checks,
  POST+JSON, 64 KiB bound, no CORS), the polled directive mechanism, the residual same-user risk and
  the decision that no app-instance secret is warranted for 1.0: frozen in ADR-0004
  §3.8.3/§5.1/§5.2; C08's B9 test owns the proof and C14's security review may reopen the residual.
- Engine media contract: exact-origin CORS/`OPTIONS` preflight with `X-CamDeck-Capability`,
  establishment-only token semantics and the no-proxy-in-1.0 decision: frozen in
  ADR-0004 §3.2/§3.8/§5.4; C10/C08 tests own the proof.
- The C07 command semantics (`snapshot_dir_pick` native picker — no dialog plugin, programmatic
  window-after-server order, **the exact final CSP source list** — no `http://127.0.0.1:*` wildcard and
  no Tauri IPC origin) are frozen; C08 extends the same control API with its recorded supervisor/player
  inventory extension, keeps the C07↔C08 contract fixture in sync, and implements the frozen
  `events_poll` schema. Account switch/logout already exist in the C07 inventory; the real C06/C08
  account backend still has to be wired behind them.
- 1/4/9 grid semantics, PTZ/dual-lens control plane, snapshot/recording/SD plumbing ownership
  (Rust core): frozen or assigned to C08; only their real-device behaviour is unmeasured.
- NAS/Docker web edition (NET-01), RTSP relay (NET-02), iOS/macOS native preview apps: deferred by C01,
  not player-decision scope.
