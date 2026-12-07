# Upstream inventory — CamDeck v0.4.4 (source, structure, feature surface)

Static inventory of the **upstream** CamDeck codebase that the Rust/Tauri rewrite must
replace. This document is analysis, not a plan.

- **Baseline release tag:** `v0.4.4` → commit `8c5312809f805c6e5caa08323ac07c88eaab0b14`
  (recorded in [`tools.lock.toml`](../../tools.lock.toml)).
- **Worktree HEAD used for all `file:line` references:** `9d73ac0` (`task/c01-inventory`),
  i.e. `v0.4.4` + the fork-bootstrap commit + upstream NAS commit `1c49596`.
- **Divergence to keep in mind:**
  `server.py` and `static/index.html` in HEAD already contain the post-`v0.4.4` NAS/Docker
  work (`git diff --stat v0.4.4 HEAD -- server.py` = `+931/−…`, `static/index.html` `+567`).
  `desktop_app.py`, `micloud.py`, `mpv_player.py`, `qt_compat.py`, `device_profiles.json`
  are byte-identical to `v0.4.4`. Re-confirm a line number against the tag if you quote
  it in a security review.
- **Method:** read-only static analysis (`read`/`grep`). **No upstream Python, installer or
  downloaded binary was executed.** Release binaries were only downloaded, hashed and
  unzipped — see [release-artifacts.md](release-artifacts.md).
- No credential, `passToken`, `ssecurity`, `serviceToken`, device id or MAC is reproduced
  anywhere in `docs/upstream/`; placeholders are written as `<passToken>` etc.

---

## 1. Top-level tree

| Path | Bytes | Lines | Role | Entry point |
|---|---:|---:|---|---|
| `desktop_app.py` | 429530 | 9954 | Native Qt6 desktop client (PySide6/PySide2), all UI + tile/stream orchestration | `main()` at `desktop_app.py:9916` |
| `server.py` | 119855 | 2880 | Headless Web/NAS backend: go2rtc supervisor, HTTP API, auth, media library, SD proxy | `main()` at `server.py:2797`; handler `AppHandler` at `server.py:1544` |
| `micloud.py` | 27542 | 650 | Mi Cloud / Xiaomi SSO client: QR login, RC4-drop1024 signed CoreApi/MiotApi, PTZ, cloud events | `QRLoginSession` `micloud.py:104`, `MiCloudClient` `micloud.py:243`, CLI `micloud.py:556` |
| `mpv_player.py` | 30902 | 809 | ctypes wrapper for libmpv (API 2.x): HWND embedding (Win), OpenGL FBO (macOS) | `MpvPlayer` `mpv_player.py:436`, `load_libmpv()` `mpv_player.py:150` |
| `qt_compat.py` | 11617 | 425 | PySide6 (Qt6) / PySide2 (Qt5) compatibility shim, enum-group proxy, DPI helpers | import-level; API selection at `qt_compat.py:103` |
| `device_profiles.json` | 10894 | 565 | 35 camera model profiles: `video_encoding.codec`, `audio_encoding`, `ptz_direction`, `miss_version`, `full_encrypt` | parsed by `server.py:156` |
| `static/index.html` | 106277 | 2432 | Single-file Web UI for the NAS/Docker edition (MSE/WebRTC/HLS, timeline, media library) | served by `server.py:2014` |
| `THIRD_PARTY_NOTICES.txt` | 3451 | 67 | Third-party licence notices (7 components) | — (see [licensing.md](licensing.md)) |
| `LICENSE` | 1098 | 21 | MIT | — |
| `README.md` | 13151 | 168 | Product/feature/bench documentation (Chinese) | — |
| `FORK.md` | 1186 | 22 | Fork declaration (fork-added) | — |
| `AGENTS.md` | 3152 | 62 | Fork engineering rules (fork-added) | — |
| `tools.lock.toml` | 4316 | 81 | Fork pins: toolchains, upstream SHAs, patch/licence hashes (fork-added) | — |
| `Cargo.toml` / `Cargo.lock` | 990 / 3790 | 43 / 163 | Rust workspace skeleton (fork-added) | `crates/` |
| `rust-toolchain.toml` | 286 | 7 | Rust toolchain pin (fork-added) | — |
| `build_win10_installer.py` | 26788 | 674 | Build Windows x64/x86 Setup.exe + Portable.zip (embeddable CPython, PySide, libmpv, go2rtc) | `main()` `build_win10_installer.py:657` |
| `build_mac_app.py` | 29326 | 748 | Build self-contained `CamDeck.app` + DMG (Python runtime + PySide6 + relocated libmpv/dylibs) | `main()` `build_mac_app.py:665` |
| `build_mac_swift.py` | 3818 | 112 | Build **preview-only** pure-Swift macOS app `CamDeckSwift.app` | `main()` `build_mac_swift.py:28` |
| `build_ios_app.py` | 14084 | 334 | Generate Xcode project and build a signed iOS app | `main()` `build_ios_app.py:301` |
| `Dockerfile` | 2899 | 76 | Multi-arch NAS image: Go stage rebuilds patched go2rtc, runtime stage Python 3.12 + ffmpeg + tini | `ENTRYPOINT` `Dockerfile:75` |
| `docker-compose.yml` | 2365 | 52 | NAS compose file (`network_mode: host`, `./data:/data`) | — |
| `start_win.bat` | 484 | 18 | Windows launcher (embedded runtime or system Python) | `start_win.bat:5,13` |
| `start_mac.command` | 338 | 9 | macOS launcher | `start_mac.command` |
| `stop_service.py` | 923 | 31 | POSTs `127.0.0.1:8787/api/shutdown` | `stop_service.py:8` |
| `.gitignore` / `.dockerignore` | 984 / 321 | 53 / 30 | ignore rules | — |
| `.git` | 58 | 1 | gitdir pointer (worktree) | — |

### Directories

| Path | Files | Bytes | Role |
|---|---:|---:|---|
| `engine_patch/` | 11 | 183677 | Pinned base commit + 91 KB patch + 8 new Go files for the go2rtc engine |
| `installer/` | 3 | 15682 | NSIS scripts (`imicamera_win10.nsi`, `camdeck_launcher.nsi`) + icon generator |
| `ios_native/` | 11 | 458982 | SwiftUI iOS app sources + Xcode project + privacy manifest (**source only**) |
| `macos_native/` | 3 | 78390 | SwiftUI macOS preview sources (**source only**) |
| `Packages/` | 5 | 112044 | Swift package `CamDeckCore` (camera models, go2rtc client, HLS proxy, RTSP player) |
| `tests/` | 3 | 117798 | `unittest` suites: 60 desktop playback tests, 2 dual-lens, 5 NAS/server |
| `docs/` | 6 | 5706872 | Screenshots + NAS guide + doorbell/cloud export guide |
| `assets/` | 5 | 647671 | App icons (`.png`, `.ico`), logo (`.png`, `.svg`) |
| `tools/` | 2 | 18051 | Windows benchmark harness (`bench_win_compare.ps1/.bat`) |
| `crates/` | 16 | 22053 | Fork Rust skeleton (`core` has real code; others are stubs) |
| `.github/` | 5 | 15811 | Docker + macOS CI workflows, issue templates |

`server.py` imports `micloud` (`server.py:53`); `desktop_app.py` imports `server as backend`
**and** `mpv_player` **and** `micloud` (`desktop_app.py:91-103`). There is no third-party
Python dependency: stdlib + PySide + libmpv only (`server.py:10`).

---

## 2. `micloud.py` — the protocol core (source of truth for the Rust port)

Zero-dependency Xiaomi client. Module docstring states the protocol it implements
(`micloud.py:1-7`): QR login via `account.xiaomi.com/longPolling/loginUrl` (`sid=xiaomiio`)
and RC4-drop1024 signed HTTP for `CoreApi`/`MiotApi`.

### 2.1 Crypto / signing primitives

| Function | Line | Purpose |
|---|---|---|
| `strip_xiaomi_prefix` | `micloud.py:39` | Strip `&&&START&&&` from SSO JSON |
| `rc4_drop1024` | `micloud.py:46` | Pure-Python RC4 with 1024-byte keystream drop ("RC4DropCoder") |
| `generate_nonce` | `micloud.py:71` | 8 random bytes + big-endian minutes → base64 (nonce) |
| `signed_nonce` | `micloud.py:79` | `base64(sha256(b64d(ssecurity) ‖ b64d(nonce)))` |
| `generate_enc_signature` | `micloud.py:86` | `base64(sha1(METHOD&uri&k=v…&s_nonce))` over sorted params |
| `encrypt_rc4` / `decrypt_rc4` | `micloud.py:95` / `micloud.py:100` | RC4 with `s_nonce` as key |

Signing order inside `request_rc4` (`micloud.py:298-351`) — this is the exact sequence the
Rust `crates/micloud` implementation must reproduce bit-for-bit:

1. `params = {"data": compact_json(payload)}` (`:313`, `:317`)
2. `params["rc4_hash__"] = generate_enc_signature(path, "POST", s_nonce, params)` (`:318`)
3. encrypt every value with RC4(s_nonce) (`:319`)
4. `enc_params["signature"] = generate_enc_signature(path, "POST", s_nonce, enc_params)` (`:320`)
5. add `ssecurity`, `_nonce` (`:321-322`), urlencode body (`:324`)
6. headers: `User-Agent`, `x-xiaomi-protocal-flag-cli: PROTOCAL-HTTP2`,
   `MIOT-ENCRYPT-ALGORITHM: ENCRYPT-RC4`, cookie
   `userId/yetAnotherServiceToken/serviceToken/locale/timezone/…` (`:325-337`)

A twin GET variant exists for SmartCamera business APIs (`_request_rc4_get`,
`micloud.py:405-446`); it additionally accepts a plain `#EXTM3U` playlist body
(`micloud.py:444`).

### 2.2 Classes and methods

`QRLoginSession` (`micloud.py:104`) — one asynchronous QR flow:

| Member | Line | Notes |
|---|---|---|
| `__init__` | `micloud.py:107` | random `deviceId` (16 chars), `CookieJar` + opener |
| `start()` | `micloud.py:121` | `GET https://account.xiaomi.com/longPolling/loginUrl?…` (`:141`), `qs=?sid=xiaomiio&_json=true`, `callback=https://sts.api.io.mi.com/sts` (`:126-127`); parses `qr`, `loginUrl`, `lp` (`:157-159`) |
| `_poll_loop()` | `micloud.py:169` | 240 s deadline, long-poll `lp` URL with 65 s timeout (`:170-178`); on `code==0` collects `userId`, `passToken`, `ssecurity`, `location` then follows `location` and reads `serviceToken` cookie (`:181-205`); transient codes `70016/70022/87001` (`:208`); expiry → `expired` (`:229`) |
| `to_dict()` | `micloud.py:232` | status projection for UI/HTTP (`id/status/error/qr_url/loginUrl/userId`) |

`MiCloudClient` (`micloud.py:243`):

| Method | Line | Behaviour |
|---|---|---|
| `__init__` | `micloud.py:246` | holds `user_id`, `service_token`, `ssecurity`, `pass_token`, `on_token_refreshed` callback |
| `refresh_service_token()` | `micloud.py:260` | `GET https://account.xiaomi.com/pass/serviceLogin?sid=xiaomiio&_json=true&passive=true&hidden=false&userId=…` with cookies `userId`+`passToken` (`:266-273`); follows `location`, scrapes `serviceToken` cookie (`:280-286`); persists via callback (`:291-295`) |
| `request_rc4()` | `micloud.py:298` | signed POST to `REGION_HOSTS[region] + path`, 15 s timeout, one 401 retry after refresh (`:343-345`) |
| `get_devices()` | `micloud.py:353` | `POST /v2/home/device_list_page`, `limit=200`, paging via `has_more`/`next_start_did`, max 10 pages (`:356-375`) |
| `rpc()` | `micloud.py:377` | `POST /home/rpc/{did}` with `{id, method, params}` |
| `_validate_rpc_response()` | `micloud.py:382` | unwraps `code`/`error` both at top level and inside `result` |
| `set_power()` | `micloud.py:397` | `set_power ["on"|"off"]` |
| `miot_action()` | `micloud.py:401` | `POST /miotspec/action` `{did, siid, aiid, in}` |
| `_request_rc4_get()` | `micloud.py:405` | signed GET for `business.smartcamera.*` hosts |
| `_normalize_region()` | `micloud.py:449` | allowlist `cn,de,i2,ru,sg,us`, else `ValueError` |
| `_smartcamera_biz_host()` | `micloud.py:456` | `business.smartcamera.api.io.mi.com` (cn) / `<region>.business…` |
| `get_cloud_events()` | `micloud.py:460` | `GET /common/app/get/eventlist`, 24 h window, `limit≤50`, event-type label map `micloud.py:486-499`, returns `fileId/createTimeMs/durationSec/eventType/isAlarm` |
| `get_cloud_m3u8()` | `micloud.py:523` | `GET /common/app/m3u8` (`videoCodec: H265`) → HLS playlist text |
| `ptz_move()` | `micloud.py:535` | direction map `up=0,down=1,left=2,right=3,stop=4` (`:540`); tries `set_motor` then falls back to `motor_control` (`:544-553`) |

### 2.3 Region / host table

`REGION_HOSTS` (`micloud.py:29-36`): `cn→https://api.io.mi.com/app`,
`de→https://de.api.io.mi.com/app`, `i2`, `ru`, `sg`, `us` follow the
`https://<region>.api.io.mi.com/app` pattern. SSO endpoints are global
(`account.xiaomi.com`), the STS callback is `https://sts.api.io.mi.com/sts`.

### 2.4 User agents

Two fixed UAs (`micloud.py:26-27`): API calls impersonate the Android Mi Home client
(`APP/xiaomi.smarthome APPV/62830`), SSO/QR calls impersonate the iOS Mi Home client
(`APP/com.xiaomi.mihome APPV/6.0.103 …`). Note the protocol typo
`x-xiaomi-protocal-flag-cli` is **intentional** and must be preserved.

### 2.5 Error handling (what the port must classify, not stringify)

- Missing/invalid `serviceToken`+`ssecurity` → attempt refresh, else
  `RuntimeError("Missing serviceToken/ssecurity; please re-login.")` (`micloud.py:306-308`).
- HTTP 401 → one refresh + one retry (`micloud.py:343-346`, `:438-441`).
- Cloud rejection: `code != 0` → `RuntimeError` with `code`/`message`
  (`micloud.py:385-386`); nested device error inside `result` (`micloud.py:389-395`).
- Unsupported region → `ValueError` (`micloud.py:451-452`).
- PTZ: only a *structured* rejection triggers the `motor_control` fallback; a transport
  error propagates (`micloud.py:547-553`).

### 2.6 CLI surface

`python micloud.py --cloud-events <cfg> <region> <did> <model> [--uid U]` (`micloud.py:618`)
and `--cloud-m3u8 <cfg> <region> <did> <model> <fileId> [--is-alarm]` (`micloud.py:635`).
Both read the plaintext `config.json`, refresh tokens and **write them back**
(`_make_persist_cb`, `micloud.py:571-602`, atomic `os.replace` with `0600` on POSIX only,
`micloud.py:587-595`).

### 2.7 Device / capability model upstream

- Device list = Xiaomi cloud list (`micloud.py:353`) merged with the go2rtc engine's own
  source list (`server.py:1301-1410`). Codec label comes from
  `device_profiles.json` `video_encoding.codec` (`server.py:1349-1350`, `:1379-1380`);
  PTZ availability from `ptz_direction` (`server.py:1362`, `:1392`).
- **Dual-lens** is a Python-side model: a 26-entry allowlist
  `KNOWN_DUAL_LENS_MODELS` (`server.py:169-196`), `is_dual_lens_camera()`
  (`server.py:213`) and `expand_dual_lens_cameras()` (`server.py:225`) which synthesises a
  second logical camera `cam_<did>_ch2` with `channel=2` and `lens_role=fixed`
  (`server.py:257-270`). The engine then serves that channel with
  `sdStorageChannel()` (channel 2 → storage channel 10, see §6).
- **Shared accounts:** *there is no shared-account logic in the source.* Only
  `getVirtualModel: false` (`micloud.py:358`) is sent; there is no family/shared-user API,
  no per-device owner check and no fallback when the logged-in account does not own the
  device's `passToken`. Treat "shared devices work" as **unconfirmed** — see
  [unconfirmed.md](unconfirmed.md) item U1.

---

## 3. `server.py` — routes, auth and supervisors

Full route table with auth class and keep/restrict/remove verdict is in
[protocol-endpoints.md](protocol-endpoints.md) §2. Structure here:

| Component | Line | Role |
|---|---|---|
| `_resolve_data_dir()` | `server.py:56` | data dir = `$CAMDECK_DATA_DIR` → macOS `~/Library/Application Support/CamDeck` → install dir if writable → `%LOCALAPPDATA%\CamDeck\data` |
| `CONFIG_PATH` / `GO2RTC_YAML` | `server.py:91-92` | **plaintext** `config.json` (accounts+tokens+desktop prefs) and `go2rtc.yaml` (passTokens) |
| `load_config` / `save_config` | `server.py:303`, `server.py:321` | JSON read/write; atomic write with `0600` on POSIX (`_write_private_atomic`, `server.py:274`) |
| `_is_allowed_qr_url` | `server.py:413` | SSRF allowlist: https, no creds, port 443/None, host `xiaomi.com`/`mi.com` or `*.xiaomi.com`/`*.mi.com` |
| `write_go2rtc_yaml` | `server.py:463` | generates engine config; API listener forced to `127.0.0.1` (`:471`) |
| `_redact_log_line` | `server.py:504` | masks `passToken|serviceToken|ssecurity|V1:…` in engine logs (`_LOG_SECRET_RE` `server.py:498`) |
| `Go2RTCManager` | `server.py:518` | downloads (opt-in only) and supervises the engine; port selection `:646-688`; start `:752`; kill-tree `:715` |
| `RecordingManager` | `server.py:907` | ffmpeg subprocess recorder (RTSP → MP4 copy) for the Web/NAS UI |
| `Go2RTCStreamRecorder` | `server.py:989` | zero-CPU fMP4 recorder pulling engine `/api/stream.mp4`; used by the desktop app |
| `WebAuthManager` | `server.py:1169` | optional HMAC cookie/Basic auth, enabled **only** by `CAMDECK_PASSWORD` (`:1183`); 30-day token (`:1173`), 10 failures/60 s (`:1174-1175`) |
| `_discover_and_register_cameras` | `server.py:1301` | merges engine sources + cloud devices, registers streams in the engine |
| `get_micloud_client` | `server.py:1453` | builds a client from config, refreshes once, persists refreshed tokens |
| `AppHandler` | `server.py:1544` | HTTP/1.1 handler; host/Origin/DNS-rebinding guards `:1696-1762`; auth gate `:1768` |
| `/go2rtc/*` same-origin proxy | `server.py:1774-1985` | exposes only playback endpoints + WS tunnel; **not** the engine config/API |
| `main()` | `server.py:2797` | env/arg parsing, `ThreadingHTTPServer`, signal/atexit cleanup |

Bind defaults: loopback (`127.0.0.1:8787`) for desktop, `0.0.0.0` only in Docker
(`server.py:2805`). Engine ports: API 1984 (always loopback), RTSP 8554, WebRTC 8555
(`server.py:99-102`, `server.py:463-481`).

---

## 4. `desktop_app.py` — Qt feature surface

Qt6 (PySide6) on Windows x64/macOS, Qt5 (PySide2) on Win32 x86 via `qt_compat.py`.
Bottom-up structure:

| Area | Line(s) | Evidence |
|---|---|---|
| Enums (`TileState`, `GestureState`, `BootState`, `WindowMode`) | `desktop_app.py:39-69` | tile lifecycle incl. `BACKOFF_RETRY` (`:46`) |
| Playback speeds `1 / 4 / 16` | `desktop_app.py:82` | `PLAYBACK_SPEEDS` |
| Vector icon engine (no image assets at runtime) | `desktop_app.py:340-600` | `_draw_vec_icon_paths`, `_VectorIconEngine` |
| QSS theme builder (dark/light) | `desktop_app.py:786` | `build_app_qss` |
| `WorkerThread` | `desktop_app.py:1838` | background jobs (cloud calls) on `QThread` |
| `PtzJoystickWidget` / `PtzFloatingOverlay` / `PtzPopupDialog` | `desktop_app.py:1913` / `2067` / `2174` | PTZ joystick + overlay |
| `LoginDialog` | `desktop_app.py:2194` | 3 tabs: QR (`:2217-2239`), password+2FA (`:2246-2288`), passToken (`:2464`) |
| `_make_win_surface_mouse_passthrough` | `desktop_app.py:2517` | lets Qt receive clicks over the mpv child HWND |
| cursor-anchored zoom math | `desktop_app.py:2564-2631` | `_is_zoom_modifier`, `compute_cursor_zoom_pan` |
| `CameraTileWidget` | `desktop_app.py:2631` | the tile: player lifecycle, toolbar, gestures, snapshot, record |
| tile state machine / reconnect | `desktop_app.py:3501`, `:3568`, `:3709` | `BACKOFF_RETRY` transitions; `_poll_mpv` `:3686` |
| `take_snapshot` | `desktop_app.py:4022` | libmpv `screenshot-to-file` → `<snapdir>/<cam>_<ts>.jpg` |
| `toggle_record` | `desktop_app.py:4106` | `backend.Go2RTCStreamRecorder` → `<recdir>/<cam>_<ts>.mp4` (`:4127`) |
| `Timeline24hWidget` / `SDTimelineWidget` | `desktop_app.py:4179` / `4250` | SD-card timeline painting/hit-testing |
| `CloudHLSProxy` | `desktop_app.py:4714` | rewrites Xiaomi cloud HLS into `/key.key` + `/seg_N.mp4` so any libmpv/FFmpeg plays it |
| `PlaybackDialog` | `desktop_app.py:4814` | standalone libmpv dialog with scrubber + 1×/2×/4× |
| `CloudEventsDialog` (doorbell/cloud events) | `desktop_app.py:5097` | paging, decrypted thumbnails, embedded libmpv |
| `PlaybackDrawerWidget` | `desktop_app.py:5624` | bottom SD drawer: day picker, zoom, `1×/4×/16×`, "live" button, PTZ |
| `SettingsDialog` | `desktop_app.py:6479` | media dirs, account/region, fit mode, animation, streaming, autoplay, sharp scaling, engine status/about |
| `DragTopBar` | `desktop_app.py:6847` | custom chrome / drag-to-reorder |
| `MainWindow` | `desktop_app.py:6879` | everything else below |
| ⇢ boot state machine | `desktop_app.py:6890`, `:8468-8500` | `IDLE→STARTING_ENGINE→FAST_BOOTING→SYNCING_CLOUD→RUNNING`, `ENGINE_FAILED`, `NO_ACCOUNT` |
| ⇢ UI prefs load/save | `desktop_app.py:6940-6993`, `:7789` | persisted under `config.json:"desktop_prefs"` (theme, layout, fit, volume, sharp scaling, `active_streams`, …) |
| ⇢ sidebar (device list) | `desktop_app.py:7115-7195`, `:8961-9000` | 228 px fluted sidebar, per-camera rows, PTZ/fixed lens badges (`:8983`) |
| ⇢ account combo + region combo | `desktop_app.py:7145-7160`, `:6600-6650` | account switch `_on_account_changed` `:8600`, region `_on_region_changed` `:8604` |
| ⇢ layout buttons + mode | `desktop_app.py:6947`, `:7223-7227` | five modes: `grid-1`, `grid-4`, `grid-9`, `hero-lr`, `hero-tb` — **no 16-grid exists** |
| ⇢ fullscreen / immersive | `desktop_app.py:7258`, `:7344`, `:9716`, `:9732` | F11 button + shortcut, `_toggle_fullscreen` |
| ⇢ keyboard shortcuts | `desktop_app.py:7340-7345` | `S` sidebar, `H` immersive, `Ctrl+R` playback, `Ctrl+,` settings, `F11` fullscreen, `Esc` exit modes; tile-level `Space/M/Up/Down` at `:4961-4964` |
| ⇢ layout math | `desktop_app.py:9189-9260` | `_compute_stage_rects` for all five modes |
| ⇢ layout switch | `desktop_app.py:9437-9442` | `_set_layout_mode` (persists prefs) |
| ⇢ dual-lens toggle | `desktop_app.py:9524`, `:9095` | context menu "启用/隐藏双摄第 2 镜头" |
| ⇢ PTZ dispatch | `desktop_app.py:9573`, `:9656-9680` | engine `/api/xiaomi/ptz` first, MiCloud `ptz_move` fallback on 409/404 |
| ⇢ close behaviour | `desktop_app.py:9778-9845` | hide instantly, finalise recordings, wait ≤2.5 s for workers, kill engine, save prefs |
| `main()` | `desktop_app.py:9916` | HiDPI setup `:9897`, theme bootstrap from `config.json`, `QApplication` |

**Not present anywhere in the Qt client:** two-way talk / microphone capture, account
logout / account deletion, 16-grid, any privacy-policy UI, telemetry, auto-update.

---

## 5. `mpv_player.py` + `qt_compat.py` — how video works today

There is **no mpv IPC and no browser video surface** in the desktop client. Video is
in-process libmpv driven through `ctypes` against the C client/render API
(`mpv_player.py:1-8`, enum tables `mpv_player.py:36-74`):

| Concern | Line | Implementation |
|---|---|---|
| library load | `mpv_player.py:150-331` | `libmpv-2.dll` (Win) / `libmpv.2.dylib` (macOS), `CAMDECK_LIBMPV_PATH` override, `preload_libmpv()` `:160` |
| context + options | `mpv_player.py:475-531` | low-latency profile, `cache=no`, RTSP/TCP, `hwdec=d3d11va,dxva2,auto-safe` or `videotoolbox` (`:357-433`) |
| Windows surface | `mpv_player.py:436` + `desktop_app.py:2517` | real child HWND via `wid`, `vo=gpu`; Qt gets mouse events through a passthrough window |
| macOS surface | `mpv_player.py:532-594` | `vo=libmpv` + `render_context` into a `QOpenGLWidget` FBO (`MPV_RENDER_API_TYPE_OPENGL`) |
| commands/props | `mpv_player.py:599-693` | `loadfile`, `stop`, `video-zoom`/`video-pan-x/y`, fit modes, sharp scaling |
| audio | `mpv_player.py:704-714` | mute = `mute=yes` + `aid=no` (skips audio decode entirely); volume 0-100 |
| snapshot / record | `mpv_player.py:716-732` | `screenshot-to-file`; `stream-record` (declared but the desktop app uses `Go2RTCStreamRecorder` instead) |
| events | `mpv_player.py:734-768` | `mpv_wait_event` 10 ms budget; log lines scrubbed of URLs (`:751`) |
| stats | `mpv_player.py:784-795` | codec/size/hwdec/fps/time-pos/frames (metrics live here for C03/C04) |

`qt_compat.py` selects `PySide6` else `PySide2` (`qt_compat.py:103-113`), proxies Qt6
scoped enum groups for Qt5 (`_QtNamespaceCompat`, `qt_compat.py:84-116`), and provides
`bind_shortcut`, pixmap loading and DPI helpers (`qt_compat.py:312-425`). It is a
build-compat shim only; it contains no protocol logic and **should not** be ported.

The NAS/Web edition is the opposite design: the browser receives MSE/WebRTC/HLS from the
engine through the same-origin `/go2rtc/*` proxy (`server.py:1774-1825`), and
`static/index.html` renders it. So upstream has **two independent player stacks** — libmpv
(desktop) and browser MSE/WebRTC (NAS) — which is why the fork's player decision (C04) has
to pick one primary and one fallback.

---

## 6. `engine_patch/` — what the 91 KB patch does

`engine_patch/BASE_COMMIT` = `e220416fd477324be6d4e85491b1b2903a8bf4ee`
(= go2rtc `v1.10.0`). Build is reproducible: `engine_patch/build_engine.py:31-49` clones
the pinned repo, `git apply` the patch, copies `new_files/`, then `go build -trimpath
-ldflags=-s -w` with `CGO_ENABLED=0` (`engine_patch/build_engine.py:76-91`). The Docker build performs
the same steps (`Dockerfile:20-28`).

### 6.1 Patched upstream files (17 files; the patch file is 3 275 lines, of which +2 400 / −174 changed lines)

| File | Hunks | +/− | Purpose of the hunk group |
|---|---:|---:|---|
| `internal/api/api.go` | 5 | 108/2 | loopback-only DNS-rebinding middleware, listener address tracking, `EnsureListener()` re-bind after iOS suspend |
| `internal/api/config.go` | 2 | 66/1 | 0600 atomic config write; restore redacted `xiaomi` tokens instead of dropping them when the UI saves config |
| `internal/app/config.go` | 1 | 26/1 | `WriteConfigFile0600` + token-preserving merge |
| `internal/rtsp/rtsp.go` | 3 | 71/14 | RTSP listener liveness/`EnsureListener()` re-bind, `serveRTSP` refactor |
| `internal/streams/api.go` | 4 | 5/5 | stream API uses new `Snapshot()`/locking |
| `internal/streams/producer.go` | 1 | 21/4 | `HasReadyConsumer()` so producers survive when only RTSP consumers are attached |
| `internal/streams/streams.go` | 1 | 10/0 | `Snapshot()` under lock (race fix) |
| `internal/xiaomi/xiaomi.go` | 10 | 262/4 | new routes `api/xiaomi/{timeline,playback,ptz,events,events/img,events/clip,events/m3u8,events/seg}`, `DELETE /api/xiaomi` (logout), passToken POST, keep-alive retry, MISS `vendor ID 4` params (`init_string`, `crc_key`) |
| `pkg/core/node.go` | 2 | 23/0 | `HasReadyConsumer` supporting API |
| `pkg/h265/rtp.go` | 1 | 5/1 | `DefaultSkipAggregation`: emit single-NALU RTP instead of RFC 7798 AP for Android Media3 compatibility |
| `pkg/rtsp/consumer.go` | 1 | 1/0 | arrangement for the h265 flag |
| `pkg/xiaomi/cloud.go` | 4 | 109/5 | `CloseIdleConnections`, `Ssecurity`, `Cookies`, `HTTPClient`, `SmartCameraSignedURL`, `SmartCameraGET` |
| `pkg/xiaomi/crypto/crypto.go` | 3 | 26/4 | `DecodeInPlace` (decrypt in place, one less allocation per frame) |
| `pkg/xiaomi/miss/client.go` | 7 | 330/11 | `WriteRDT`/`ReadRDT(Timeout)`, audio-codec cache hint, SD index request builders |
| `pkg/xiaomi/miss/cs2/conn.go` | 13 | 238/46 | `DialOptions` (LAN → WAN P2P → cloud relay), reliable-write/`DrainRDT`, CS2 `vendor 4` handshake |
| `pkg/xiaomi/miss/cs2/conn_test.go` | 1 | 9/0 | test fixture for the new framing |
| `pkg/xiaomi/miss/producer.go` | 6 | 1090/76 | the big one: SD timeline/seek/live-switch, PTZ, 4×/16× fast-forward PLL, session registry, audio-codec cache |

### 6.2 `new_files/` (8 files, applied on top of the patch)

| File | Bytes | Purpose |
|---|---:|---|
| `internal/xiaomi/events.go` | 25052 | Xiaomi cloud-event / doorbell API: paged event list, AES-decrypted JPEG thumbnails (`/miot/camera/app/v1/img`), HLS `m3u8` + segment proxying, region-aware `smartCameraHost()` |
| `pkg/xiaomi/miss/cs2/wan.go` | 24717 | WAN transport for CS2: directory server (`dirPort 32100`), UDP hole punching, cloud relay fallback |
| `iosbridge/main.go` | 1398 | `c-shared` bridge (`Go2RTCStart`) so the iOS app can embed the engine in-process |
| `internal/xiaomi/events_test.go` | 3060 | event-list parsing/decrypt tests |
| `pkg/xiaomi/miss/cs2/wan_test.go` | 6501 | WAN handshake/framing tests |
| `pkg/xiaomi/miss/producer_test.go` | 22062 | producer session/seek/PLL tests |
| `internal/api/api_loopback_test.go` | 2952 | DNS-rebinding middleware negative tests |
| `internal/streams/api_race_test.go` | 2596 | `go test -race` regression for the streams API |

SHA-256 of every asset in this directory matches `tools.lock.toml`
`[engine_patch_assets]` (verified — see §9). The engine patch is **not** layered
separately from local modifications: upstream go2rtc changes and CamDeck changes are
squashed into one `git apply`-able diff, which is exactly what C02/C10 must split.

### 6.3 Engine-side Xiaomi auth (important for the port)

The engine owns a second, independent auth path. `pkg/xiaomi/cloud.go` does the SSO login
and `internal/xiaomi/xiaomi.go:apiAuth` accepts **username+password+captcha/verify**
(`go2rtc_camdeck.patch` hunk at `internal/xiaomi/xiaomi.go` `@@ -307,6 +349,26 @@`) or a
`userId`+`passToken` pair, then persists the token with
`app.PatchConfig([]string{"xiaomi", uid}, token)` → **plaintext `go2rtc.yaml`**. The
desktop app's password login deliberately goes through this endpoint instead of
`micloud.py` (`desktop_app.py:2416-2431`), so 2FA/captcha semantics live in Go, not Python.

---

## 7. Packaging — what a release actually contains

| Artifact | Built by | Contents / notes |
|---|---|---|
| `CamDeck-<ver>-Win10-x64-Setup.exe` | `build_win10_installer.py` → NSIS `installer/imicamera_win10.nsi` | Per-user install to `%LOCALAPPDATA%\CamDeck` (`installer/imicamera_win10.nsi:48`), `RequestExecutionLevel user` (`:52`), SxS LZMA. Payload: Python sources (`:124-134`), `static/`, `bin/` (patched `go2rtc_sd4.exe` + `libmpv-2.dll` + Vulkan fallback), `assets/`, optional `camdeck_ui/`, embedded `runtime/` (CPython 3.12 + trimmed PySide6 + shiboken) (`:136-149`). Migrates a legacy `%LOCALAPPDATA%\ImiCameraViewer\config.json` (`:152-157`). Uninstaller optionally deletes `config.json`/`go2rtc.yaml`/`snapshots`/`recordings` (`:233-245`). |
| `CamDeck-<ver>-Win10-x64-Portable.zip` | `build_win10_installer.py` + `installer/camdeck_launcher.nsi` | Same tree + `CamDeck.exe` launcher + `Launch_CamDeck.bat`; 97 files, 213 510 880 B uncompressed (see [release-artifacts.md](release-artifacts.md)). |
| `CamDeck-<ver>-Win10-x86-{Setup.exe,Portable.zip}` | same scripts, `--arch x86` | Qt5/PySide2 + CPython 3.10 + 32-bit libmpv + `go2rtc_win32.exe`. |
| `CamDeck-<ver>-macOS-arm64.dmg` | `build_mac_app.py` (+ `.github/workflows/build-macos.yml`) | `CamDeck.app` with relocatable CPython 3.11, trimmed PySide6 Qt frameworks, `libmpv.2.dylib` + all transitive Homebrew dylibs relocated into `Contents/Frameworks` (`build_mac_app.py:405-482`), patched `go2rtc` (`:509-514`), Mach-O launcher (`:529`). Verified for zero external dylib/rpath leaks (`:564-600`). `MIN_MACOS_VERSION=14.0` (`:31`). Not notarised — see [unconfirmed.md](unconfirmed.md) U6. |
| (no artifact) | `build_mac_swift.py` | `dist/CamDeckSwift.app` — "pure native Apple Silicon Swift 6 macOS **preview**"; not published in any release. |
| (no artifact) | `build_ios_app.py` | Generates `ios_native/CamDeck.xcodeproj` and builds a signed iOS app from `ios_native/` + `Packages/CamDeckCore`; requires an Apple team id; not published in any release. |
| `ghcr.io/lovemelong1/camdeck` | `Dockerfile` + `.github/workflows/build-docker.yml` | `linux/amd64` + `linux/arm64`; runtime = Python 3.12-slim + ffmpeg + tini; ports 8787/8554/8555; `/data` volume; `CAMDECK_DOCKER=1`. |

Windows installer file-set (staging list): `desktop_app.py, qt_compat.py, mpv_player.py,
server.py, micloud.py, stop_service.py, device_profiles.json, start_win.bat, README.md,
LICENSE, THIRD_PARTY_NOTICES.txt` + `static/ bin/ assets/ [camdeck_ui/] runtime/`
(`installer/imicamera_win10.nsi:124-149`). macOS bundle stages the same Python set plus
`Contents/Resources/{python,PySide6,bin,static,assets}` (`build_mac_app.py:485-527`).

Total shipped payload is dominated by binaries, not by CamDeck code: for the x64 Portable
zip, `libmpv-2.dll` is 121.8 MB uncompressed (57 %), `go2rtc_sd4.exe` 21.4 MB (10 %),
PySide6+CPython the rest; all Python sources together are < 1 MB. This is the size budget
input for C04 (see [release-artifacts.md](release-artifacts.md) §4).

---

## 8. iOS / macOS native sources — status

These are **upstream source trees that ship in the repo, not a ported product**:

- `ios_native/` (11 files, 459 KB): SwiftUI `IOSAppStore.swift`, `IOSContentView.swift`,
  `CamDeckIOSApp.swift`, `Info.plist`, `PrivacyInfo.xcprivacy`, Xcode project, one
  `Vendor/libgo2rtc.h` header bridging the Go engine (`engine_patch/new_files/iosbridge/main.go`).
- `macos_native/` (3 files, 78 KB): `ImiCameraProApp.swift`, `AppStore.swift`, `ContentView.swift`.
- `Packages/CamDeckCore/` — Swift package with `CameraModels.swift`, `Go2RTCClient.swift`,
  `LocalCloudHLSProxy.swift`, `RTSPStreamPlayer.swift` (85 KB).

Facts, stated plainly:

1. The **shipped** macOS release is the *Python + PySide6 + libmpv* bundle
   (`build_mac_app.py`); the Swift macOS app is a separate, unpublished preview
   (`build_mac_swift.py:2`).
2. The **shipped** Windows releases are the Python + Qt bundles; no Swift is involved.
3. The iOS app is source-only: no iOS artifact appears in any GitHub release (checked all
   10 releases via API — only Windows and macOS assets exist).
4. Therefore **none of these natives were "migrated"**. They are archived reference
   material in Git history from `v0.4.4` (`8c53128`) and must be listed in the port matrix
   as `deferred`/`not-applicable`, not as parity work.

---

## 9. Verification performed for this document

All commands run in a dedicated git worktree of this repository. The checker count below is re-measured at the current main head: the earlier figure of 512 predates `docs/upstream/tracker.md`, which added an eighth per-file hygiene check (459 citations + 54 checks = 513).
(PowerShell 7 / git 2.53 / gh 2.96). Exit codes are PowerShell `$LASTEXITCODE` unless the
command is a built-in.

| # | Command (abridged) | Exit | Result |
|---|---|---:|---|
| 1 | `git rev-parse HEAD`, `git rev-list -n1 v0.4.4` | 0 | `9d73ac0…`, `8c5312809f805c6e5caa08323ac07c88eaab0b14` |
| 2 | `Get-FileHash … -Algorithm SHA256` over the 13 assets pinned in `tools.lock.toml` | 0 | all 13 match `[engine_patch_assets]` / `[licenses]` byte-for-byte |
| 3 | `py -3 -c "from pathlib import Path; print(len(Path(f).read_bytes().splitlines()))"` for every top-level file | 0 | size/line table §1; line counts are `splitlines()` (blank lines included): `static/index.html` = 2432, `desktop_app.py` = 9954, `server.py` = 2880, `micloud.py` = 650. Byte sizes are the CRLF working tree; LF git blobs are smaller (e.g. `THIRD_PARTY_NOTICES.txt` 3 384 B blob vs 3 451 B worktree) |
| 4 | `Select-String -Path engine_patch/go2rtc_camdeck.patch -Pattern '^diff --git'` | 0 | 17 patched files; hunk/± counts §6.1 |
| 5 | `py -3 scripts/analysis/check_upstream_docs.py` | 0 | `RESULT PASS — 513 check(s) passed`; **459** `file:line` citations resolve (75 credential-flow, 98 feature-matrix, 152 inventory, 8 licensing, 97 protocol-endpoints, 4 release-artifacts, 25 unconfirmed), TSV 7 columns × 45 rows |
| 6 | `gh api repos/lovemelong1/CamDeck/releases --jq …` | 0 | 10 releases; `v0.4.6` newest at observation time (baseline stays `v0.4.4`); assets/hashes in [release-artifacts.md](release-artifacts.md) |
| 7 | Local SHA-256 of `CamDeck-0.4.4-Win10-x64-Portable.zip` and `…-Setup.exe` | 0 | both equal the GitHub API `digest` **and** `SHA256SUMS.txt` |
| 8 | `Get-AuthenticodeSignature` on `Setup.exe`, `CamDeck.exe`, `go2rtc_sd4.exe` | 0 | all three `NotSigned` |

## 10. Citation checker

`scripts/analysis/check_upstream_docs.py` (added by this task) parses every
`path:line`-style reference in `docs/upstream/*.md|tsv` and asserts the file exists in
the repo and has that many lines; it also validates the `feature-matrix.tsv` header,
column count, `port_target` enum, duplicate ids and deferred/not-applicable justifications,
and scans for leaked-secret patterns. Run:

```
py -3 scripts/analysis/check_upstream_docs.py        # or: python3 … on macOS/Linux
```

Exit code `0` = all citations resolve, TSV valid. Current output at this commit
(`py -3 scripts/analysis/check_upstream_docs.py`):

```
INFO  checking 8 files in docs/upstream/
INFO  credential-flow.md: 75 file:line citations
INFO  feature-matrix.tsv: 98 file:line citations
INFO  inventory.md: 152 file:line citations
INFO  licensing.md: 8 file:line citations
INFO  protocol-endpoints.md: 97 file:line citations
INFO  release-artifacts.md: 4 file:line citations
INFO  tracker.md: 0 file:line citations
INFO  unconfirmed.md: 25 file:line citations
INFO  feature matrix rows: 45

RESULT PASS — 513 check(s) passed
```

i.e. 459 `file:line` citations across 8 files plus 54 schema/hygiene checks (46 matrix + 8 per-file hygiene); exit code `0`.
This is the mechanical guard against stale `file:line` evidence.
