# Backlog — agreed, not yet built

Owner decisions and deferred work that are **not** part of the C00–C16g delivery. Each entry
states what is known, what it costs, and what would have to be true before starting.

---

## B1 — Stream-quality switching (`hd` / `sd` / auto)

**Status:** agreed, queued behind C17/C18. **Upstream has this; we do not.**

Upstream exposes `/api/stream/quality` (`server.py:2443-2469`) accepting
`subtype: auto | hd | sd | 1 | 2`, rewrites the `subtype` query parameter of the `xiaomi://`
source and re-registers the go2rtc stream. Our `stream_plan` never sets `subtype` at all, so
every stream uses the engine's default.

### Why we cannot copy upstream's mechanism

Upstream re-registers at runtime through go2rtc's `/api/streams`. **The minimised engine does not
have that route** — probed against the shipped binary: `/api/streams` returns **404**, while the
xiaomi routes return 403 (present but unauthorised). Our supervisor therefore delivers the whole
YAML on the child's inherited stdin at spawn (`state.rs:321`), and changing a stream means
restarting the engine, which drops every tile.

### The chosen approach

Pre-register both variants per camera (`cam_<did>` and `cam_<did>_sd`) and switch by opening the
other stream id — no engine restart, no runtime API.

### The stream-count question, answered with evidence

The owner asked whether pre-registering doubles a backend limit. It does not:

| Concern | Finding |
|---|---|
| Is there a global stream-count cap? | **No.** Nothing in the patches limits the number of registered streams. |
| Is there a per-stream cap? | Yes: `MaxConsumersPerStream = 16` (`04-minimal.patch:1704`), enforced at `Stream.addConsumer` by reserving a slot *before* dialing (`:1555-1574`) so concurrent attaches cannot race past it. |
| Does registering a stream open a connection? | **No.** The producer dial happens in `addConsumer` (the `isNew` path); a registered stream with no consumer never dials the camera. |
| Does switching affect the other caps? | The WebView2 per-origin limit is **6 concurrent HTTP connections** (measured, `C08b/05_connection_limit_probe.json`). A switch closes the old consumer before opening the new one, so the steady-state count is unchanged. |

So the cost of pre-registration is four extra YAML lines and four extra entries in the core's
allowed-id set — **not** four extra camera connections. The cap that matters is per stream and is
not reached.

### Vendor-side session counting (the owner's real question)

The owner asked whether **Xiaomi's relay/business layer** can see one account holding several
streams at once, count them, and refuse later opens. That is a different limit from the local
engine caps above, and the honest answer is split:

| Question | Answer | Basis |
|---|---|---|
| Does pre-registering `hd` + `sd` create a vendor-visible session? | **No** | Registration does not dial: the producer dial is in `addConsumer`'s `isNew` path, so a registered stream with no consumer never contacts the camera. |
| Does *switching* create a second session? | **Yes, if it overlaps** | `hd` and `sd` are different stream ids, hence different producers and therefore **different camera connections** — unlike live + recording + snapshot, which share one session through the engine's fan-out. |
| Can Xiaomi count sessions and limit later opens? | **No evidence either way** | Nothing in `server.py`/`micloud.py` documents a per-account session cap or a "device busy / too many viewers" error path. This is unverified. |

What *is* documented is that upstream treats concurrent sessions on one camera as a hazard: for SD
playback it keeps exactly one active pipeline per camera (`_SD_ACTIVE_STREAMS[sid]`, one entry per
stream id) and, before registering a new one, **deletes the previous go2rtc stream and sleeps
0.14 s** (`server.py:2350-2356`). That gap only makes sense as "let the device-side session close
before opening another". So the vendor question is not answered by upstream — it is *avoided* by
upstream.

### Owner decision on probing the vendor limit (2026-12-09)

I offered a minimal, abortable probe (deliberately holding two sessions on one camera to see
whether Xiaomi refuses, ejects one, or does nothing). **The owner declined: "不用实测，就按你修正后的
方案来后续再实施好了."**

So do **not** probe this. The conservative design below is the agreed answer, and a future agent
must not "just try it" to find out — the experiment risks the owner's real account and device
behaviour for information that would not change the implementation either way.

### Resulting design constraint

A quality switch must be **close → wait → open**, mirroring that teardown gap, and the core must
guarantee at most one camera session per device per tile. Opening the new variant before the old
one is torn down would be the only way this feature could hold two sessions on one physical
camera, and it must not be possible by construction — not merely avoided by the UI. Whether the
switch needs the same 0.14 s gap, or a shorter one, is something only a real camera can answer, so
it belongs with B3's real-device verification.

### Control-plane requirement (owner's second question)

Yes — opening a stream id must stay in the core's control plane, and the existing architecture
already requires it: the renderer may only open ids in `set_streams`'s allowlist and only with a
capability minted by `issue_capability`. A `stream_quality` IPC command should therefore validate
that the requested variant is registered for that camera, mint the capability for it, and return
the new id plus its measured codec. The renderer must never invent a stream id.

### Known consequence

Switching tears the tile's session down and reopens it, so expect a brief reconnect. C17's stall
and reconnect observability is what makes that visible rather than mysterious.

---

## B2 — Show whether a stream is direct (LAN) or relayed (WAN/P2P)

**Status:** deferred by the owner on 2026-12-09: "显示出来是什么更重要……但你说成本高，好，我接受，那等前面几个任务都做完了我们再考虑".

**Upstream does not have this feature at all**, so there is nothing to align to.

The engine knows: `Conn.Protocol()` returns `cs2+udp` (LAN direct), `cs2+p2p`, `cs2+relay`
(Xiaomi cloud relay) or `cs2+tcp`, decided in `DialOptions` (`01-camdeck.patch` ~2083-2120) which
prefers LAN then falls back to WAN. It also accepts `transport=lan|wan|p2p|relay` in the source
URL to force a path.

But **nothing exposes the resulting mode**: no API response carries it and no log line prints it
(checked in the patches). Surfacing it therefore requires an engine patch change, which changes
the engine binary hash and invalidates the pin-bound verification of C02, C10 and C16g — the pin
in `engine/upstream.lock.toml` (currently `bd31e008…`, 13,991,424 B) and everything that asserts it would
have to be re-pinned and re-verified, including the layered patch hashes.

**Owner's framing, recorded:** automatic LAN-first-then-WAN is the natural behaviour and there is
no real scenario where a user should choose the path; only the *display* is wanted. So when this is
picked up, prefer the indicator alone and do not add a user-facing transport selector.

**Precondition before starting:** the current round of work (C17, C18, B1) merged and reviewed,
and an explicit decision to spend the engine re-pin.

---

## B3 — Real-device SD playback verification

**Status:** reachable for real account cameras since PR #38 (2026-12-10), **still unverified
against a real camera SD card**; the owner will verify manually and asked that agents not
intervene.

What exists: `sd_timeline` / `sd_seek` / `sd_live` IPC commands, `SdDrawer.vue`, and calls to the
engine's `/api/xiaomi/timeline` and `/api/xiaomi/playback`. Those engine routes were probed on the
shipped binary and return **403 (present, unauthorised)** rather than 404 — so the minimisation did
not remove them.

How it behaves now: the entry comes from the accepted engine registration, not from the model
profile; timeline and seek need an active stream for the exact registered lens, so playback works
only while the tile is showing video; the position shown after a seek is the engine's accepted
one; only 1x is offered, with 4x and 16x disabled and labelled unverified; closing the drawer
returns the stream to live. Details and limits are in `docs/storage/recording-and-sd.md`.

What is unproven: that a real camera answers the RDT timeline request, that timestamps map to real
recordings, that a seek lands where it should, and what 4x/16x mean to the camera. Recorded as
`C14` work. The manual procedure is in `docs/integration/real-account-smoke.md` §5.10.

Residual: avoiding a second camera session is a core-side rule only. The pinned engine's timeline
handler can fall back to dialling the camera when its in-place read fails.

---

## B4 — Dual-lens per-device override is a dead path

Found 2026-12-09 while verifying C16f. Upstream's `is_dual_lens_camera(model, did, camera_meta)`
(`server.py:213-222`) gives a per-device `camera_meta` override precedence over the model
heuristics. Our port keeps the parameter (`dual_lens_override: Option<bool>`) but **nothing ever
populates it**, so the override never applies.

No effect on the owner's four single-lens `chuangmi.camera.81ac1` cameras. It would matter for a
dual-lens camera whose model is neither in the 26-model list nor contains `dual`: its second lens
(and `channel=2` stream) would be missing. The model list itself is byte-identical to upstream's
(26 entries, verified by set comparison).

---

## B5 — Camera controls: what the independent review left open

Camera PTZ directions and camera power landed in PR #39 (2026-12-10). The independent review
passed with no findings and recorded three residual risks; the review of the follow-up that fixed
two of them recorded two more, both outside app-reachable paths:

| Residual | State |
|---|---|
| Two overlapping account transitions let waiting controls run instead of returning `busy` | **Fixed** in the controls follow-up. The transition flag now counts transitions that are active or queued, so the no-transition state returns only when none is pending. Pinned by a deterministic test and by the reviewer's 60-round overlap probe. |
| A QR confirmation held across a logout still installed the account. Reachable only through concurrent control-API calls; the shipped UI serialises polls. | **Fixed** in the controls follow-up. A confirmation is bound to the login attempt that produced it; `start_qr`, `logout` and `switch_account` end the attempt, and a stale confirmation installs and persists nothing. |
| Shared-device refusal is a model hook only | **Open.** `shared_from` is always `None` from the real cloud device list, so no shared device is produced today; Xiaomi's cloud remains the authoriser. |
| A panic inside an account transition would poison the transition lock, and camera controls would then return `busy` until the app restarts | **Accepted.** It needs a bug-level panic, fails closed (no command can reach a device), later transitions still run, and the counter itself does not leak. |
| At the `AccountSession` library boundary, a logout or account switch that completes during a login's awaited token refresh is undone by that login | **Accepted.** Unreachable through the app: the login confirmation, logout and account switch all serialise on the same transition lock. A caller that bypasses it must re-check the attempt after the refresh. |

Also unverified on real hardware: motor motion and stop timing for the 180 ms step, which path a
live camera prefers (local or cloud), and the real effect and latency of `set_power`.

One consequence of the profile default: a model that is not in `device_profiles.json` is treated
as PTZ-capable (`ptz_direction` defaults to `1`), so a fixed-lens camera with an unlisted model is
offered directions that cannot move it. Adding a profile entry with `ptz_direction: 0` makes the
core refuse them.
