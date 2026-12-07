# Upstream protocol & endpoint inventory

Two protocol surfaces exist upstream and both must be replaced by the Rust sidecar
design:

1. **Xiaomi cloud** (internet): SSO/QR login + RC4-signed CoreApi/MiotApi + SmartCamera
   business APIs + MISS/CS2 P2P (the P2P part lives in the Go engine).
2. **Local**: a loopback HTTP control API (go2rtc) plus, for the NAS edition, CamDeck's own
   HTTP server on `127.0.0.1:8787` / `0.0.0.0:8787`.

References are to worktree HEAD `9d73ac0` (see [inventory.md](inventory.md) §0 for the
`v0.4.4` divergence note). No real token/device id appears here; placeholders only.

---

## 1. Xiaomi cloud endpoints (present in source)

### 1.1 Login / SSO

| # | Host + path | Method | Purpose | Auth / params | Source |
|---|---|---|---|---|---|
| C1 | `https://account.xiaomi.com/longPolling/loginUrl` | GET | Create QR login session | `qs=?sid=xiaomiio&_json=true`, `sid=xiaomiio`, `_qrsize=240`, `callback=https://sts.api.io.mi.com/sts`, `serviceParam={checkSafePhone:false,…}`, `_locale=zh_CN`, `_dc=<ms>`; UA = iOS Mi Home; cookie `deviceId=<random16>` | `micloud.py:121-155` |
| C2 | session `lp` URL returned by C1 | GET | Long-poll for "scanned/confirmed" | 65 s timeout, repeat until 240 s deadline; returns `code,userId,passToken,ssecurity,location` | `micloud.py:169-217` |
| C3 | session `location` URL returned by C2 | GET | Exchange for `serviceToken` cookie | cookie jar only, no body parsed | `micloud.py:187-199` |
| C4 | `https://account.xiaomi.com/pass/serviceLogin` | GET | Refresh `serviceToken` from `passToken` | `sid=xiaomiio&_json=true&passive=true&hidden=false&userId=<uid>`; cookie `userId`+`passToken` | `micloud.py:260-296` |
| C5 | location URL from C4 | GET | Read new `serviceToken` cookie | — | `micloud.py:280-286` |
| C6 | `https://sts.api.io.mi.com/sts` | (callback only) | STS callback target declared in C1 | not called directly by source | `micloud.py:127` |

### 1.2 Signed cloud API (RC4-drop1024)

Region bases (`micloud.py:29-36`): `cn=https://api.io.mi.com/app`,
`de|i2|ru|sg|us=https://<region>.api.io.mi.com/app`.
Every request: `POST` with form body `data`, `rc4_hash__`, `signature`, `ssecurity`,
`_nonce`; header `MIOT-ENCRYPT-ALGORITHM: ENCRYPT-RC4`
(`micloud.py:298-351`, signing sequence in [inventory.md](inventory.md) §2.1).

| # | Path | Method | Purpose | Params | Source |
|---|---|---|---|---|---|
| C7 | `/v2/home/device_list_page` | POST | Device list (own account) | `getVirtualModel:false, getHuamiDevices:0, get_split_device:false, support_smart_home:true, limit:200, next_start_did`; paginates by `has_more` | `micloud.py:353-375` |
| C8 | `/home/rpc/{did}` | POST | Classic MiIO RPC | `{id:<rand>, method, params}` — used for `set_power`, `set_motor`, `motor_control` | `micloud.py:377-379`, `:397`, `:535-553` |
| C9 | `/miotspec/action` | POST | MIoT action (newer models) | `{did, siid, aiid, in[]}` | `micloud.py:401-403` |

### 1.3 SmartCamera business API (signed GET)

Host: `https://business.smartcamera.api.io.mi.com` for `cn`, else
`https://<region>.business.smartcamera.api.io.mi.com` (`micloud.py:456-458`).
Same RC4 signature scheme but method `GET` and params in the query string
(`micloud.py:405-446`).

| # | Path | Purpose | Params | Source |
|---|---|---|---|---|
| C10 | `/common/app/get/eventlist` | Motion/doorbell event list | `did, model, doorBell, eventType:"Default", beginTime, endTime, limit≤50, needMerge, sortType:DESC, region, language` | `micloud.py:460-521` |
| C11 | `/common/app/m3u8` | HLS playlist for one event clip | `did, model, fileId, isAlarm, videoCodec:"H265"` | `micloud.py:523-533` |

### 1.4 Engine-side cloud calls (Go, added by the patch)

| # | Host + path | Purpose | Source |
|---|---|---|---|
| C12 | `https://<region>.processor.smartcamera.api.io.mi.com/miot/camera/app/v1/img` | Event thumbnail (AES-decrypted JPEG) | `engine_patch/new_files/internal/xiaomi/events.go:488-495` |
| C13 | `…business.smartcamera…/common/app/m3u8` | HLS playlist | `engine_patch/new_files/internal/xiaomi/events.go:597-605`, `:736-744` |
| C14 | `…business.smartcamera…/common/app/get/eventlist` | Event list (engine version, paging + cache) | `engine_patch/new_files/internal/xiaomi/events.go:302-325` |
| C15 | `smartCameraHost()` host builder | `business`/`processor` sub-domain + region | `engine_patch/new_files/internal/xiaomi/events.go:139-145` |
| C16 | CS2 directory server, UDP port **32100** | WAN P2P / relay directory | `engine_patch/new_files/pkg/xiaomi/miss/cs2/wan.go:22-31` |
| C17 | `pkg/xiaomi/cloud.go` `SmartCameraSignedURL` / `SmartCameraGET` | generic RC4-signed GET helpers | `engine_patch/go2rtc_camdeck.patch` (hunks `@@ -448,6 +465,93 @@ func (c *Cloud) UserToken()`) |

**Not present:** no Mi Home "family/shared user" API, no device-sharing endpoint, no
`/home/device_list` v1, no telemetry/reporting endpoint, no OTA/update endpoint.
Evidence: the loose grep `grep -inE 'share|共享|家人' micloud.py server.py desktop_app.py`
returns exactly **one** incidental hit — `server.py:79`, the Linux XDG data path
`Path.home()/".local"/"share"/"camdeck"` — which is a filesystem path segment, not sharing
logic. A sharing-semantics pattern
(`grep -inE 'shared|sharing|share_|family account|共享账号|家人共享|device_share'`) returns
0 hits, and `shareToken|sharedDevice|sharingList|familyList` also returns 0. The substantive
conclusion — there is no shared/family-account implementation — stands.

---

## 2. CamDeck local HTTP server (`server.py`) — route table

Auth column: **public** = always reachable; **session** = gated by `WebAuthManager` only
when `CAMDECK_PASSWORD` is set (`server.py:1183`), i.e. **off by default on the desktop
loopback and off by default in Docker unless the operator sets it**; **origin** = every
POST also requires a trusted `Host`/`Origin`/`Sec-Fetch-Site` (`server.py:2229-2262`).

Verdict for the Rust rewrite: **keep** = keep the capability (re-implement as typed IPC),
**restrict** = keep but narrow/tighten, **remove** = drop entirely.

### 2.1 GET

| Route | Auth | Purpose | Source | Verdict |
|---|---|---|---|---|
| `/api/health` | public | engine readiness + version | `server.py:1995-2001` | keep |
| `/api/auth/status` | public | auth flags, username, docker mode, version | `server.py:2003-2012` | restrict (leaks username/version; needed only for web UI) |
| `/`, `/index.html` | public | serve web UI | `server.py:2014-2017` | remove (no web UI in rewrite) |
| `/go2rtc/*` | session | same-origin proxy of whitelisted engine playback endpoints (`video-stream.js`, `video-rtc.js`, `/api/ws`, `/api/stream.{mp4,m3u8,mjpeg}`, `/api/frame.jpeg`, `/api/hls/*`) | `server.py:1774-1825`, `:2023-2025` | restrict (browser player is a C04 decision; if kept, must stay an allowlist exactly like this) |
| `/api/status` | session | verbose diagnostics: platform, arch, engine URL, RTSP port, **account UIDs**, region, ffmpeg presence, media dirs | `server.py:2027-2060` | restrict (drop UIDs/paths/host details; verbose diagnostics is a danger item) |
| `/api/media` | session | list snapshots/recordings (≤100 each) | `server.py:2062-2064`, `:1492-1527` | keep |
| `/media/snapshots/<name>` | session | serve file with Range + `download=1` | `server.py:2066-2070`, `:1573-1648` | restrict (basename-only today; keep size/type allowlist) |
| `/media/recordings/<name>` | session | same | `server.py:2072-2076` | restrict |
| `/api/login/qr/poll?id=` | session | poll QR session; on success persists account **and restarts engine** | `server.py:2078-2106` | keep (re-implement as IPC event) |
| `/api/qr_image?url=` | session | SSRF-guarded proxy of the QR PNG | `server.py:2108-2139`; allowlist `server.py:413-424`; redirect guard `:1530-1537`; type/size caps `:1540-1541` | restrict (keep allowlist semantics exactly) |
| `/api/cameras?uid=&region=` | session | merge engine + cloud device list, register streams | `server.py:2141-2162`, `:1301-1409` | keep |
| `/api/sd/timeline?stream_id=` | session | SD-card segment list from engine | `server.py:2164-2186` | keep |
| `/api/sd/status?stream_id=` | session | current playback position | `server.py:2188-2210` | keep |
| `/api/stream/info?src=` | session | engine `/api/streams?src=` passthrough (arbitrary `src` string) | `server.py:2212-2225` | restrict (only registered stream ids; today `src` is unvalidated) |

### 2.2 POST

| Route | Auth | Purpose | Source | Verdict |
|---|---|---|---|---|
| `/api/auth/login` | public | password login → HMAC session cookie (`HttpOnly; SameSite=Lax; 30 d`), rate-limited 10/min | `server.py:2282-2312` | restrict (web-only; secrets must move to OS store) |
| `/api/auth/logout` | public | clear cookie (does **not** log out of Xiaomi) | `server.py:2314-2328` | keep (semantics clarified) |
| `/api/sd/play` | session | register `sd_<sid>_<gen>` engine stream at `timestamp` + `speed∈{1,4,16}` | `server.py:2330-2371` | keep |
| `/api/sd/stop` | session | delete playback stream | `server.py:2373-2381` | keep |
| `/api/login/qr/start` | session | create `QRLoginSession`, kill previous ones | `server.py:2383-2394` | keep |
| `/api/login/password` | session | forward form to engine `/api/xiaomi` (captcha/2FA handled in Go) | `server.py:2396-2417` | restrict (password transits a loopback HTTP body; must be IPC/memory) |
| `/api/login/token` | session | store `<userId>+<passToken>` from user input, save config, restart engine | `server.py:2419-2441` | restrict (fail-closed secret store) |
| `/api/stream/quality` | session | rewrite `xiaomi://…subtype=` and PATCH engine stream; `base_url` must be `xiaomi://` | `server.py:2443-2470` | restrict (scheme check is the only validation; no host allowlist) |
| `/api/stream/h264` | session | register `ffmpeg:<id>#video=h264#audio=opus` transcoder stream | `server.py:2472-2488` | restrict (spawns engine ffmpeg module; optional in rewrite) |
| `/api/snapshot` | session | engine `/api/frame.jpeg` → file | `server.py:2490-2508` | keep |
| `/api/snapshot/upload` | session | accept browser `data:` base64 → file (16 MiB JSON cap) | `server.py:2510-2532` | restrict |
| `/api/record/start` | session | ffmpeg recorder → MP4 | `server.py:2534-2548`, `:920-959` | restrict |
| `/api/record/stop` | session | stop recorder | `server.py:2550-2555` | keep |
| `/api/record/upload` | session | raw body → file, **up to 2 GiB**, ext ∈ {mp4,webm,mkv} | `server.py:2557-2591` | restrict (hard quota + disk check) |
| `/api/settings/media` | session | **create arbitrary directory** and persist `media_dir` | `server.py:2593-2609` | remove (replace with OS file dialog + validated path) |
| `/api/media/open-folder` | session | run `explorer`/`open`/`xdg-open` on the media dir | `server.py:2611-2624`, `:381-389` | remove (shell-out surface) |
| `/api/media/delete` | session | unlink a file in media dir (basename-guarded) | `server.py:2626-2638` | restrict (confirm + trash, no silent unlink) |
| `/api/camera/power` | session | `set_power` on a camera | `server.py:2640-2659` | keep |
| `/api/camera/ptz` | session | `ptz_move` direction | `server.py:2661-2680` | keep |
| `/api/shutdown` | session + loopback-only + not-Docker | stop recorders, engine, server | `server.py:2682-2697` | restrict (single-instance IPC only) |

Auth/origin mechanics: public sets `_PUBLIC_GET_PATHS` / `_PUBLIC_POST_PATHS`
(`server.py:1653-1654`); host/DNS-rebinding checks `server.py:1696-1751`; POST origin/CSRF
`server.py:2229-2262`; JSON body cap 16 MiB (`server.py:1650`); stream-id regex
`^[a-zA-Z0-9_-]{1,80}$` (`server.py:1651`).

### 2.3 Engine (go2rtc) local API — the real control surface

The engine HTTP API is bound to `127.0.0.1:1984` unconditionally
(`server.py:471`, enforced by `write_go2rtc_yaml`) and has **no authentication of its
own**. Endpoints used by upstream code, including the ones the CamDeck proxy deliberately
does *not* expose:

| Endpoint | Used by | Source |
|---|---|---|
| `GET /api` | readiness probe | `server.py:581`, `:691` |
| `GET /api/xiaomi` (list sources) | camera discovery | `server.py:1305` |
| `GET /api/xiaomi` (list UIDs) | `/api/status` | `server.py:2029` |
| `POST /api/xiaomi` (password or passToken login) | web + desktop login | `server.py:2399-2405`, `desktop_app.py:2418` |
| `DELETE /api/xiaomi?id=<uid>` (logout, patch-added) | — (never called by CamDeck) | `go2rtc_camdeck.patch` hunk `@@ -224,6 +254,18 @@ func apiXiaomi` |
| `GET /api/xiaomi/timeline?src=` | SD timeline | `server.py:2176` |
| `GET/POST /api/xiaomi/playback?did=&channel=` | SD play/pause/seek | `server.py:2201`, `desktop_app.py:8111-8172` |
| `POST /api/xiaomi/ptz?…` | PTZ (MISS path) | `desktop_app.py:9656` |
| `GET /api/xiaomi/events`, `/events/img`, `/events/clip`, `/events/m3u8`, `/events/seg` | doorbell/cloud events | `desktop_app.py:5351`, `:5514`; routes added in `go2rtc_camdeck.patch` |
| `GET/PATCH/DELETE /api/streams` | register/replace/remove streams | `server.py:1483-1489`, `desktop_app.py:8069-8683` |
| `GET /api/stream.mp4`, `/api/stream.m3u8`, `/api/stream.mjpeg`, `/api/frame.jpeg`, `/api/hls/*`, `/api/ws` | media delivery | `server.py:1793-1823` |
| `GET /api/config`, `POST /api/config`, `POST /api/restart`, `GET /api/log` (upstream go2rtc, reachable on loopback) | **not used by CamDeck but present in the engine** | upstream go2rtc `internal/api/*` (base `e220416…`), extended by patch `internal/api/config.go` |

`.github`/Docker expose `8787` (web+proxy), `8554` (RTSP, optional auth via
`CAMDECK_RTSP_USER/PASSWORD`), `8555` (WebRTC tcp/udp) (`Dockerfile:70`,
`server.py:463-481`).

---

## 3. Danger list (input for C10 — engine minimisation / attack-surface removal)

Ranked by how directly a Rust rewrite must *not* copy them. Each item names the upstream
evidence.

| ID | Danger | Evidence | Required treatment |
|---|---|---|---|
| D1 | **Engine HTTP API has no auth and includes config-write + stream CRUD.** `GET/POST /api/config` can rewrite the whole engine config (including the `xiaomi:` passTokens) and `PATCH /api/streams` can point any stream at any URL the engine supports. CamDeck's proxy hides these, but any local process (or a browser page via a loopback request, mitigated only on the go2rtc side by the patch's `middlewareLoopbackHost`) can reach `127.0.0.1:1984`. | `server.py:471`, patch `internal/api/api.go` (`middlewareLoopbackHost`), patch `internal/api/config.go` | Remove `/api/config`, `/api/log`, `/api/restart`; replace stream CRUD with a typed, token-authenticated IPC; sidecar must not expose a config surface. |
| D2 | **`/api/stream/info?src=` is an unvalidated passthrough** of an attacker-supplied `src` into the engine stream API. | `server.py:2212-2225` | Restrict to registered stream ids (regex exists but is not applied here). |
| D3 | **`/api/stream/quality` trusts a client-supplied `base_url`**; the only check is `scheme == "xiaomi"`. A crafted `xiaomi://<user>:<secret>@<attacker-host>?…` is handed straight to the engine. | `server.py:2443-2470` | Rebuild the URL server-side from the camera registry; never accept a URL from the renderer. |
| D4 | **`/api/settings/media` creates an arbitrary directory** (any path the user process can write) and persists it. | `server.py:2593-2609` | Remove; use OS folder picker + validate against a root allowlist. |
| D5 | **Shell-outs**: `explorer`/`open`/`xdg-open` on media folders; `powershell Stop-Process` + `pkill -f` to kill engines; spawning Edge/Chrome with `--app=` and a custom `--user-data-dir`. | `server.py:381-389`, `server.py:715-742`, `server.py:2755-2794` | No shell, no `exec`; process kill via OS handle of our own child only. |
| D6 | **Unauthenticated engine binary download** when `CAMDECK_ALLOW_UPSTREAM_GO2RTC=1` and not packaged: `urlretrieve` + `zipfile.extractall` with **no hash/signature check**. | `server.py:546-577` | Never download; ship a signed sidecar and verify its hash at start. |
| D7 | **Arbitrary file write**: 2 GiB `record/upload` body, base64 `snapshot/upload`, recorder output paths from config. | `server.py:2510-2532`, `:2557-2591` | Quota + fixed root + extension allowlist + disk-space check. |
| D8 | **File delete without confirmation** (`/api/media/delete` unlinks). | `server.py:2626-2638` | Confirmation + OS trash. |
| D9 | **Verbose diagnostics leak** (`/api/status` returns account UIDs, absolute paths, engine URL, arch). | `server.py:2027-2060` | Strip identifiers; diagnostics behind debug flag. |
| D10 | **Auth is opt-in and off by default**. Desktop binds loopback (acceptable), Docker binds `0.0.0.0` with no password unless `CAMDECK_PASSWORD` is set — the compose file ships that line commented out. | `server.py:1183`, `:2805`; `docker-compose.yml:39-41` | Fail-closed: bind loopback, IPC auth token required, no "off by default" network mode. |
| D11 | **Plaintext credential stores**: `config.json` (`passToken`,`ssecurity`,`serviceToken`) and `go2rtc.yaml` (`xiaomi:` uid→passToken). Both are written by normal operation. | `server.py:91-92`, `:490-495`; `micloud.py:571-602`; patch `internal/xiaomi/xiaomi.go` `PatchConfig` | OS secret store only, fail closed — see [credential-flow.md](credential-flow.md). |
| D12 | **Remote power-off and PTZ** endpoints are reachable with a session cookie and no confirmation. | `server.py:2640-2680` | Keep capability, add explicit confirm + audit log. |
| D13 | **RTSP relay without auth by default** (`8554` bound to `bind_host`, credentials optional). | `server.py:463-481`, `:122-127` | Loopback or authenticated RTSP only. |
| D14 | **FFmpeg transcoder stream** `ffmpeg:<id>#video=h264#audio=opus` exposed as a route; pulls in the engine's `ffmpeg` module. | `server.py:2472-2488` | Optional, disabled in the minimal build. |
| D15 | **`/go2rtc/*` proxy is a general tunnel** (WebSocket) plus an upstream-path forwarder; wrong allowlist entry = full engine API exposure. | `server.py:1774-1825`, `:1872-1985` | If a browser player is kept, re-implement as an explicit verb+path table, no raw path pass-through. |

Not danger items (verified absent upstream): no `eval`/`exec` of Python, no `os.system`,
no `shell=True`, no dynamic plugin loading, no `pickle`, no `yaml.load`, no bind to
non-loopback outside Docker, no remote-code/OTA path.
