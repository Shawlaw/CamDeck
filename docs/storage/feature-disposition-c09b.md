# C09b feature disposition — VID-14/15/16/17

Base: `task/c09b-recording` on `a880d7b` (+ the parked C09 storage crate cherry-picked).
All evidence is under `.agent-local/evidence/C09b/`; every row names the command that
produces it.

| Matrix id | Feature (upstream label) | Disposition | Proof (command → artifact) | Reason / limit |
|---|---|---|---|---|
| **VID-14** | Snapshot (JPG) | **implemented** | `cargo test --lib` (desktop) → `cargo_test_lib_4.log`; product probe `snapshot` → `99_product_probe.json` (`snapshot`), `32_snapshot.jpg`, `33_snapshot_sidecar.json`; ffprobe mjpeg 640×360; sidecar has `complete:true`, dimensions, SHA-256; `store_snapshot` path is the only writer. | The existing `snapshot_take` capability/token path and IPC shape are unchanged; the JPEG now goes through the storage crate (atomic, disk reserve, dimensions, sidecar). |
| **VID-15** | Local recording (MP4) | **implemented** | Product probe `recording.clean` → `99_product_probe.json`, `30_recording.mp4`, `31_recording_sidecar.json`; ffprobe h264/640×360/≈5 s/frame count; failure paths `recording.tile`, `recording.engine-crash`, `recording.disk-full`, `recording.budget`, `recording.recovery` in the same artifact; Rust unit tests `cargo_test_lib_4.log` assert the ledger returns to zero on every path. | Single engine connection per recording (one read capability, ≤300 s TTL). An engine restart finalizes the file as `engine_crash` (incomplete) rather than reconnecting with a stale token. Budget is 2 concurrent recordings; a tile already recording is never given a second reader. A stale process-crash `.part` is recovered at startup as `-incomplete.mp4` (`interrupted`). |
| **VID-16** | SD-card playback timeline | **equivalent (live path deferred)** | Route verification `routes.timeline.gated`/`timeline.auth` in `99_product_probe.json`; product client fixture checks `sd.timeline`; Rust tests `sd::tests::timeline_is_converted_to_milliseconds_and_days_are_validated`; UI `tests/recording-sd.spec.ts`. | Service + UI are implemented against the verified engine contract (`GET /api/xiaomi/timeline?src=<registered stream>`, read capability, Xiaomi-only source). A synthetic camera is not a `xiaomi://` stream, so the real-device timeline is **deferred to C14** (owner-authorized account + camera). The typed refusal `streamId/sd_unavailable` is recorded instead of simulating a timeline. |
| **VID-17** | SD seek and 1x/4x/16x speed | **equivalent (1x) / deferred (4x, 16x)** | `sd.seek` fixture check + Rust `seek_uses_seconds_and_supported_speeds…`; UI `sd-seek`/`sd-speed-4` tests; route verification `routes.playback.gated`/`playback.auth`. | `POST /api/xiaomi/playback?action=seek&ts=<s>&speed=<n>` is verified as a capability-gated route; `1x` seek semantics are the verified contract. `4x`/`16x` are forwarded but the MISS-side speed semantics are unverified without a device, so they are marked deferred in the UI copy and this table. Any other speed is rejected locally (`invalid_argument speed=unsupported`). |

## What is BLOCKED

* **Real-device SD playback (VID-16/17 end-to-end)** — blocked on a real Xiaomi account /
  camera SD card (the engine route only resolves `xiaomi://` sources). Not a missing core
  component; the C16 account path exists, but the synthetic-only rule for this task forbids
  a real device run. C14 (or an owner-authorized local run) must verify timeline accuracy,
  seek position and 4x/16x speed on hardware.
* **Cross-platform runtime** — unchanged from C05/C08: this evidence is Windows-only
  (the recorder uses no platform-specific API, but macOS/Linux runtime evidence does not
  exist on this host).

## What C14 must verify

1. Real account + camera: `sd_timeline` returns plausible runs; `sd_seek` lands within the
   requested run; `sd_live` returns to live; 4x/16x speed semantics.
2. A 30-minute recording: monotonic growth, no memory growth (the reader is bounded to
   64 KiB/chunk), clean stop playable by an external player, engine restart mid-recording
   → `engine_crash` incomplete sidecar.
3. WebView2 origin budget: 9-up playback (5×MSE + 4×WebRTC) plus 2 recordings must not
   exhaust the 6-connection origin cap — the recorder's sockets are server-side, so the
   renderer count must stay at 5; C14's socket evidence should show 0 extra page-origin
   connections.
4. Sidecar secret scan on real files (no token/account/path fields) and no media files in
   git or release artifacts.
