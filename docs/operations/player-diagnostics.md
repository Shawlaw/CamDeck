# Playback diagnostics — recognising and recovering a frozen camera stream

Status: implemented by C17 (branch `task/c17-observability`). Applies to the desktop shell
(`apps/desktop/src-tauri`) and the renderer player controller (`apps/web/src/player`).

The owner's question: **"如果我某个摄像头视频流卡住了，能从日志判定吗？用户能手动恢复吗？"**
Before C17 the answer was no to both: no playback log existed, the engine child's
stdout/stderr were discarded, the renderer statistics were write-only, and a frozen picture
produced no event, no state change and no log line.

## 1. Where the record is

| Item | Value |
|---|---|
| Live file | `%APPDATA%\io.camdeckfork.desktop\player-diagnostics.log` |
| One rotation slot | `player-diagnostics.log.1` |
| Live-file cap | 256 KiB (`MAX_SESSION_DIAGNOSTICS_BYTES`) |
| On-disk bound | ~512 KiB (live + rotation, plus at most one line that crossed the cap) |
| Rotation | at the cap the live file is renamed to `.log.1` (previous `.1` replaced); only one slot exists |
| Encoding | UTF-8, one line per record, no control characters, ≤ 512 characters per line |

The same directory already holds `login-diagnostics.log` (C16c) and
`device-diagnostics.log` (C16d); all three use the same bounded/rotated/redacted policy.

In-app: **Settings → 播放诊断 (Playback diagnostics)** reads the tail through the typed
control API and offers **复制诊断** (copy). The clipboard payload is exactly the redacted
lines — no full path, no token, no URL — so it can be pasted into an issue or a chat.

## 2. Line format

```text
{RFC3339 UTC} source=<player|engine|shell> event=<name> k=v k=v ...
```

Engine output lines carry the child's text in a quoted field:

```text
2026-12-09T14:10:38.903Z source=engine event=engine_output stream=stderr line="warn src=<url>"
```

Event catalog (values are names/numbers only):

| `source` | `event` | Fields | Meaning |
|---|---|---|---|
| shell | `app_start` | `channel`, `diagnostics_file` | process start; names the build channel |
| shell | `engine_selected` | `implementation` = `supervisor`/`placeholder`/`none` | which engine seam this build installed |
| shell | `player_resolved` | `player`, `registered_streams` | which player is active and how many streams reached it |
| engine | `engine_start` | `attempt` | supervisor is starting the child |
| engine | `engine_running` | `attempt`, `pid`, `port` | health check passed (loopback port) |
| engine | `engine_exit` | `attempt`, `exit_code`, `stop_requested` | the child exited (code `-1` = unavailable) |
| engine | `engine_restart` | `attempt`, `delay_ms`, `reason` | bounded restart scheduled |
| engine | `engine_failed` | `attempts`, `class`, `exit_code` | restart budget exhausted, no more spawns |
| engine | `engine_start_failed` | `attempt`, `class` | a spawn/health step failed before running |
| engine | `engine_start_rejected` | `class` = `binary_missing`/`working_dir` | nothing was spawned |
| engine | `engine_stop_requested` / `engine_stopped` | — | explicit stop / watchdog ended |
| engine | `engine_output` | `stream` = `stdout`/`stderr`, `line` | captured child output (redacted) |
| engine | `engine_output_truncated` | `forwarded_lines` | the per-child 2000-line budget was reached |
| player | `stream_open` | `tile`, `stream` (8-hex fingerprint), `transport`, `codec` (`h264`/`h265`/`unknown`), `probed`, `codec_string` | one session opened. `probed=false`/`unknown` means the core's 2 s codec probe timed out while the engine was still connecting the camera (C22): the tile then takes the codec from the media response itself and no longer opens an H.264 decoder by default |
| player | `first_frame` | `tile`, `first_frame_ms`, `transport`, `presented_frames` | the stream really decoded |
| player | `phase` | `tile`, `from`, `to`, `code`, `transport`, `presented_frames` | every renderer phase transition |
| player | `reader_reopen` | `tile`, `count`, `presented_frames` | HTTP reader re-opened inside the same MediaSource |
| player | `stall` | `tile`, `phase`, `transport`, `stall_seconds`, `presented_frames`, `decoded_frames`, `dropped_frames`, `width`, `height`, `code` | frames stopped advancing while the tile claimed ready |
| player | `stall_recovered` | `tile`, `presented_frames`, `transport` | frames started advancing again on their own |
| player | `stream_reconnect` | `tile`, `attempt`, `delay_ms`, `terminal` | one reconnect plan (each attempt) |
| player | `stream_close` | `tile`, `phase`, `code`, `transport`, `presented_frames`, `stalled` | teardown, with the last phase/error code as the reason |
| player | `engine_observed` | `state`, `port`, `reason` | the shell's engine observation changed |
| player | `session_revoked` | `reason` = `logout`/`account_switched` | session revoked |
| player | `player_shutdown` | — | app shutdown closed every player session |

The stream id is **never** written: `stream=deadbeef` is an 8-character SHA-256 prefix, enough
to tell two streams apart within a run and not reversible into a device id or source URL.

## 2.1 Main-flow records (C21)

The table above is the playback and engine lifecycle. C21 makes every other step of the main
flow leave a record in the same file, because a release build has no console and the startup
facts used to exist only on stderr.

| `source` | `event` | Fields | Meaning |
|---|---|---|---|
| shell | `account_restore` | `result` = `restored`/`none`/`error`, `code` | outcome of restoring the stored account at startup |
| shell | `recording_recovery` | `recovered`, (`code`) | interrupted recordings finalized before any writer opened the directory |
| shell | `stream_plan` | `result`, `total`, `filtered`, `cameras`, `built`, `skipped`, `cloud_only_cameras`, `unsafe_id`, `unsafe_model`, `non_numeric_uid`, `unsafe_lan_host`, (`code`) | how the device list became engine streams; a plan that fails carries its typed code |
| shell | `stream_registered` | `stream` (8-hex fingerprint), `model`, `lan` = `true`/`false`/`-` | one per registered stream: the camera's product model and whether it dials a LAN host (`false` is the cloud-relay path); non-Xiaomi sources report `-` |
| shell | `streams_registered` | `registered`, `refused` | the plan's streams that reached the player, and how many the engine constructor refused |
| shell | `account_engine` | `step` = `configure`/`register`/`stop`/`start`, `result` = `error`, `code` | a failed step of applying the account to the engine (a successful restart is `engine_running`) |
| shell | `data_source` | `source` = `live`/`mock`, `channel`, `streams` | which device service the app runs on |
| ipc | `op` | `op`, `elapsed_ms`, (`device`/`stream` fingerprint), (`pan`/`tilt`/`zoom` in hundredths), (`on`), `result` = `ok`/`error`, (`count`), (`state`), (`bytes`), (`code`) | one record per device or camera operation: `device_list`, `device_reconnect`, `account_switch`, `account_logout`, `account_qr_start`, `engine_start`, `engine_stop`, `ptz_move`, `camera_power_set`, `dual_lens_switch`, `snapshot_take`, `recording_start`, `recording_stop`; **any refused `sd_*` command** also leaves this record (for a service-level refusal, in addition to the richer `sd` line) |
| player | `video_size` | `tile`, `width`, `height`, `previous_width`, `previous_height`, `transport` | the decoder's natural size changed |
| player | `replacement` | `tile`, `seq`, `result` = `swapped`/`failed`/`refused`/`skipped`, `reason`, `replacements`, `transport` | one finished make-before-break session replacement (SD seek or return to live); `seq` is the tile's attempt counter; `reason` is a closed code such as `no_frame`, `start_timeout`, `mint_timeout`, `candidate_error`, `cancelled`, `busy` (another swap in flight), `budget` (MSE exception taken), `no_session` (WebRTC or stopped tile), `recovering`, `closed` |
| sd | `timeline` | `stream`, `accepted`, `segments`, `days`, `elapsed_ms`, (`code`), `pre_active`, `pre_playback`, `pre_seeking`, `pre_speed` | timeline read; `pre_*` is the engine's playback state observed right before the request |
| sd | `seek` | `stream`, `speed`, `elapsed_ms`, `accepted`, `reason`, `offset_seconds`, (`pre_*`) | seek acknowledged (`offset_seconds` is the in-file offset the engine selected for the recording file it snapped to) or its typed code. Since C25, `accepted=false reason=invalid_argument:playback_start_timeout` means the camera did not start playback even at the recording's start; `…playback_position_timeout` means playback started there but the chosen position never delivered a frame. Both are definite engine decisions, not generic timeouts |
| sd | `live` | `stream`, `elapsed_ms`, `accepted`, (`code`), (`pre_*`) | return to live acknowledged or its typed code |
| sd | `playback` | `stream`, `op` = `seek`/`live`, `since_ms`, `result` = `ok`/`error`, `active`, `playback`, `seeking`, `speed`, `position_offset_s`, (`code`) | the engine's playback state sampled 1.5 s and 6 s after an acknowledged seek, and 1.5 s after a return to live. `position_offset_s` is `ts − start_time`; the pinned engine sets `start_time` to the accepted seek target, so this is elapsed playback since that target, **not** an in-file offset |

`account_qr_poll` and `issue_capability` repeat every few seconds and playback (`stream_*`),
SD and statistics commands already write the richer records above, so none of them is repeated
as an `ipc op` line on success. **Any refused `sd_*` command leaves an `ipc op` line** — for a
refusal before the SD service (expired session, unknown id, no SD integration) it is the only
record; for a service-level refusal it accompanies the richer `sd` line, so that one failure
intentionally appears as two records (C21-R13). An accepted seek whose follow-up request is
refused also supersedes the pending playback samples of the previous seek.

C25 note on the seek records: the engine now switches from live to a non-zero offset in two
bounded steps (prime playback at the recording's start, then seek to the chosen position) and
acknowledges only after a recording keyframe at that position was dispatched. A successful seek's
`elapsed_ms` is therefore no longer a sub-100 ms acknowledgement: on the final engine build's
synthetic camera the prime keyframe arrived at about +47 ms and the position keyframe at about
+0.40 s (another harness measured a 0.40–0.50 s successful answer); the roughly
1–2 s product expectation is a design target, not measured on a real camera. The renderer's picture
swap starts only afterwards (it may need one more recording keyframe before the new picture
appears).

The two definite failures are `event=seek accepted=false` with
`reason=invalid_argument:playback_start_timeout` / `…playback_position_timeout`. On the
TCP/loopback synthetic camera their `elapsed_ms` is about 4000–4050 ms for a 504 and about
4400–8400 ms for a 422 (prime immediate vs the 4 + 0.4 + 4 s budget). Those are measurements and
design budgets, **not hard upper bounds**: on UDP the CS2 write ACK wait can extend them (engine
`docs/engine/minimisation.md` §14); the hard bound is the core's 50 s request deadline. Because
the seek was not acknowledged they produce **no** `event=playback` samples, and the renderer
neither starts a replacement nor queries `sd_playback_status`. The engine closes the camera
client and then restores the pre-seek playback flags; go2rtc dials the camera again inside the
same stream, the consumer stays attached and the tile keeps its frozen last frame until live
frames return (on the synthetic camera, live frames had resumed within the 1.5 s sample after
the failure; possibly the C17 stall chip if the freeze crosses 12 s). Closing the drawer sends no
`sd_live`.

Reading an SD seek that "does not work":

1. `event=seek accepted=true` only proves the command was written to the camera.
2. `event=seek accepted=false reason=invalid_argument:playback_start_timeout` and
   `…playback_position_timeout` are the engine's two-step seek deciding the failure itself:
   the camera did not start playback even at the recording's start, or playback started there
   but the chosen position never delivered a recording keyframe. In both cases the engine
   closed the camera client and then restored the pre-seek playback flags when it answered.
   There is no `event=playback` follow-up (the seek was not acknowledged), the renderer makes no
   `sd_playback_status` query and starts no decoder replacement, and closing the drawer sends no
   `sd_live`. On the TCP/loopback synthetic camera expect `elapsed_ms` around 4000–4050 for a 504
   and 4400–8400 for a 422; on UDP the write-ACK wait can exceed that (engine
   `docs/engine/minimisation.md` §14), with the core's 50 s request deadline as the hard bound.
   go2rtc re-dials the camera inside the same stream: the consumer stays attached and the tile
   keeps its frozen last frame until live frames return (on the synthetic camera, within the
   1.5 s sample after the failure); if the freeze crosses 12 s, the C17 `stall` line/chip appears
   and clears when frames resume. These are definite; a lost acknowledgement or a client timeout
   is not.
3. `event=playback op=seek since_ms=6000 seeking=true` means the engine is still waiting for
   its first recording keyframe six seconds later — the camera never started the recording.
   `seeking=false` with an advancing `position_offset_s` between the two samples means frames
   are flowing and any remaining problem is in the picture, not the command.
4. `event=replacement result=failed reason=no_frame` records a decoder replacement failure.
   After a seek, the drawer also inspects the engine's playback state to identify whether the
   camera delivered recording frames.
   A `replacement result=failed reason=start_timeout` that follows an acknowledged `event=live`
   while the tile was playing is benign for the return itself: the engine acknowledged live, the
   existing picture was kept and the drawer was already closed, so only the failed background
   decoder refresh is recorded. It does not by itself prove that live frames are flowing — a
   picture that stalls after the switch is reported by the C17 `stall` line and the tile's
   frozen-picture chip.
5. After a failed picture swap for an **acknowledged** seek (and only then — the two C25 reasons
   above are already definite and never query), the drawer reads `sd_playback_status`
   once. Only a valid, matching, active producer with `playback=true` and `seeking=true` proves
   no recording keyframe arrived and gives “回放未开始”. A valid active producer with
   `playback=true` and `seeking=false` gives “摄像头已开始回放，但画面切换失败”. A missing
   producer (`active=false`), `playback=false`, a failed read, a reply for a different stream,
   or contradictory flags gives “回放状态未知”: the camera could have briefly played and stopped
   before the read, so those samples cannot prove “not started”. The confirmed position remains
   visible only when playback is confirmed; it is withheld while the swap or status read is still
   pending. The status query is read-only, and any retry uses the selected time.
   In the IPC response, `positionOffsetMs` is relative to the accepted seek target. The pinned
   engine can report that target as `ts` while still waiting for a recording keyframe, so the
   IPC returns `null` for the offset until playback is confirmed.
6. `event=engine_output` lines from the `miss` module (next section) say what the engine saw
   in the stream itself: which keyframe was accepted or rejected after the seek, and whether
   the recording's parameter sets differ from the live ones.

Absolute recording times are never recorded: the SD lines carry counts, durations and the
engine's bounded position since the accepted seek target (the seek line's `offset_seconds` is
the in-file offset the engine selected). Device and stream ids are reduced to the same 8-hex
fingerprint used by the playback records, so `stream_registered` ties a camera's model to every
later record about that stream.

## 3. What a stalled stream looks like

C22 note on a slow camera start: the owner's 2026-12-10 22:50 run shows the pattern this
change removed — `stream_open … codec=unknown probed=false`, then `mse_append`, a WebRTC
fallback that cannot carry H.265 (`webrtc_signalling_500`), and `mse_request` on every retry
while the engine logged `streams: miss: auth: …` six times (the camera refusing re-logins
while the tile kept tearing its session down). Since C22 the renderer waits for the media
response's `Content-Type` (start phase bounded at 30 s), opens the decoder the stream
announces, adopts that codec as the measured one, and only then starts the 20 s first-frame
watchdog, so a 10 s camera login produces one `stream_open`, a `first_frame` and no reconnect.
The engine answers `/api/stream.mp4` only once its producer is up; a 5xx during that wait is
still the ordinary `mse_request` reconnect path.

- **In the log:** first a normal lifecycle (`stream_open` with the measured codec, then
  `first_frame`, then `phase to=ready`). If frames stop advancing for **12 s**
  (`STALL_AFTER_MS`) while the session still claims `ready`, one line appears:
  `source=player event=stall tile=2 phase=stalled transport=mse stall_seconds=13
  presented_frames=900 decoded_frames=905 …`. If the stream recovers, one
  `stall_recovered` line follows and the tile returns to `ready`; if the user reconnects,
  the next lines are `stream_close` then a fresh `stream_open`.
- **In the UI:** the tile stays visible (the last decoded frame is *not* replaced by a
  placeholder) and its header chip changes from the normal state to **画面卡住 · N 秒**
  ("Frozen · N s") with the full explanation as its tooltip. It is a distinct phase from
  `connecting` (spinner, "连接中") and from `error` (warning icon, "视频暂不可用").
- **Why a threshold:** "no frames yet" and "frames stopped" are different faults. A missing
  first frame is still the first-frame watchdog's job (20 s → transient media failure →
  bounded reconnect). The stall state is only entered after at least one frame *and* 12 s
  without a new one, which is above the slowest measured first-keyframe delivery on a loaded
  9-up grid (~7–8 s, C08b).

## 4. How the user recovers

1. **Toolbar reconnect, always present.** Every tile's action bar has a reconnect button
   (`tile-reconnect-<index>`) even when the tile looks healthy — a frozen picture with no
   affordance was the defect this task removed.
2. **Stalled chip.** The stalled tile's chip names the fault and its reconnect path is the
   same always-present button; the same action is also reachable from the phase message when
   the tile body is visible.
3. **What reconnect does:** `store.retryTile(slot)` tears the old controller down
   (`stream_close`, releasing the engine consumer and the MSE connection slot), bumps the
   playback epoch, re-runs the device reconnect for devices that are not plainly online, and
   opens a **fresh** session with a fresh capability. A merely frozen controller is never
   reused, so the picture must come from a new stream rather than the same stalled session.
4. **Automatic recovery** also works without the user: the bounded reconnect budget plus the
   stall→`ready` transition handle a transient freeze, and every attempt is visible in the
   log.

## 5. Reading the statistics (the former write-only telemetry)

`report_player_stats` was write-only: samples went into an in-memory ring buffer
(`MAX_STORED_STATS`) with no read command. C17 adds **one** additive command through the
recorded inventory mechanism:

```jsonc
// command: "player_diagnostics", payload: {} (no arguments)
{
  "logFile": "player-diagnostics.log",
  "lines": ["<redacted tail, oldest first, at most 200>"],
  "stats": [
    {
      "tile": 2, "phase": "stalled", "errorCode": null,
      "readerReopens": 0, "stalled": true, "stallSeconds": 13,
      "transport": "mse", "firstFrameMs": 640,
      "presentedFrames": 900, "decodedFrames": 905, "droppedFrames": 0,
      "width": 640, "height": 360, "audioState": "muted",
      "audioEnergy": 0, "capabilityExpiresAtMs": 1765000060000,
      "fallbackCount": 0
    }
  ]
}
```

Why a **new command** rather than an additive field on an existing one:

- `report_player_stats` is a *write* path called every 2 s per tile; returning the whole
  table from it would turn telemetry into a chatty round-trip and overload one command with
  two directions.
- Reusing `stream_open` would only expose statistics at open time (useless for a frozen
  picture) and would couple two lifecycles.
- The repository has a documented inventory-extension mechanism for exactly this: add the
  command name to `COMMANDS`, dispatch it on the same loopback control API with the same
  envelope/typed errors, regenerate the Rust↔TS contract fixture, extend the TS schema, and
  assert the new count in both contract tests. `player_diagnostics` is that extension (#35);
  the frozen 34-command set is otherwise untouched, and no frozen contract
  (`issue_capability`, `events_poll`, CORS, CSP, capability set) changed.

The command is read-only, takes no arguments (`expect_no_args`), returns only redacted
material, and is validated in TypeScript (`playerDiagnosticsSchema`, closed shape, ≤ 200
lines × 512 chars, ≤ 16 samples).

## 6. Redaction guarantees

- Player records are built from closed vocabularies and numbers: phase names, transport
  names, codec family, booleans, counters, seconds, tile index, and a hashed stream id.
  The renderer's `errorCode` is coerced to `[A-Za-z0-9_.:-]{0,64}` before it is accepted,
  and the Rust side rejects anything else (`validate_player_stats`).
- Every text field additionally passes `camdeck_engine::log::sanitize_field_value`
  (control characters → space, URL → `<url>`, token-shaped run → `<redacted>`), and the whole
  line is bounded again by the sink.
- Engine output is third-party text and is redacted by `camdeck-engine` **before** any sink
  sees it: URLs, `key=value` pairs whose key names a secret, 32+ character token-shaped runs,
  control characters, and a 512-character line bound.
- The sinks never fail a caller: a missing sink or an I/O error is ignored.
- Tests: `services::session_diagnostics::tests::token_shaped_values_in_every_player_field_never_reach_the_file`
  throws token/URL-shaped values at every field of every player event and asserts none
  reaches the file; `crates/engine/src/log.rs` tests the redactor directly;
  `crates/engine/tests/engine_log.rs` proves the real child's stdout/stderr are captured
  redacted; `player::diagnostics_tests` proves the stream id is only ever a fingerprint.

## 7. Limits and non-goals

- No telemetry: everything stays in the local app-data directory.
- The in-app tail reads the **live** file only (the rotation slot still exists on disk for a
  manual hand-over; it is not appended to the copied payload).
- Samples are per-process: restarting the app clears the latest-per-tile table, not the log.
- The real pinned Go engine's own log format was not exercised in the C17 environment (mock
  sidecar only); see `docs/security/credentials.md` §9 item 5.
- Threshold 12 s is a documented product choice, not an adaptive measurement; a camera that
  legitimately delivers fewer than one frame per 12 s would be reported as stalled (none of
  the supported live profiles do).

## 8. Measuring the live UI (development only)

When a layout or geometry complaint cannot be pinned down from a screenshot, the renderer can be
inspected directly. WebView2 exposes the Chrome DevTools Protocol if the host process is started
with the debug port:

```powershell
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=9222"
pwsh -File scripts/try/run-camdeck.ps1 -SkipBuild
```

Then, from the repository root:

```powershell
node scripts/ui/c19_live_measure.mjs   # every tile's rects, grid class, header overflow
node scripts/ui/c19_live_shot.mjs out.png   # screenshot of the real window
```

`c19_live_measure.mjs` prints the grid template, the viewport, and for each tile the `head`, `foot`,
`stage` and `video` rectangles plus the toolbar button count, the state chip text and whether the
header content overflows. That is what established that the 4-up grid's stage was still
`position: absolute` over the whole tile with `video.top` at the tile's top edge (C19).

**Security note — never in a shipped build.** `--remote-debugging-port` exposes the renderer, and
with it everything the page can do, to *any* local process, including the capability tokens the
player writes into its own request headers. It must stay a developer technique on a machine the
developer controls. CamDeck Fork does not read `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` itself and
ships no switch for it; do not add one, and do not document it as a user-facing option. This is the
same same-user residual class already recorded for the loopback control API.

