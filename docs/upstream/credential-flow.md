# Upstream credential flow (QR login → tokens → device list) and what must change

Scope: exactly what upstream CamDeck v0.4.4 (+ NAS commit) does with Xiaomi credentials,
proven from source, plus the delta the Rust rewrite must implement. References are to
worktree HEAD `9d73ac0`; `micloud.py`/`desktop_app.py` are byte-identical to tag `v0.4.4`
(`server.py` carries the later NAS additions — noted where it matters).

Nothing in this document contains a real credential. Placeholders: `<userId>`,
`<passToken>`, `<ssecurity>`, `<serviceToken>`, `<deviceId>`.

---

## 1. Executive summary

Upstream has **three credential stores, all plaintext** and **two independent auth code
paths**:

| Store | Path | Contents | Permissions |
|---|---|---|---|
| CamDeck config | `<data_dir>/config.json` | `accounts.<uid>.{userId, passToken, ssecurity, serviceToken, updated_at}`, `region`, `camera_meta`, media dirs, `desktop_prefs` | `0600` on POSIX via `_write_private_atomic` (`server.py:274-300`); **on Windows the mode is not set** (`server.py:282-285`, `micloud.py:587-590`) |
| Engine config | `<data_dir>/go2rtc.yaml` | `xiaomi:\n  "<uid>": "<passToken>"` | `0600` on POSIX (`server.py:494-495` → same helper) |
| Web session secret | `<data_dir>/.session_secret` | 64-hex HMAC key for the optional web password gate | `0600` POSIX |

`<data_dir>` resolution (`server.py:56-81`): `$CAMDECK_DATA_DIR` → (macOS `.app`) 
`~/Library/Application Support/CamDeck` → the install dir if writable → 
`%LOCALAPPDATA%\CamDeck\data` (Windows) / `~/.local/share/camdeck` (Linux).
For the Windows installer the install dir is `%LOCALAPPDATA%\CamDeck`
(`installer/imicamera_win10.nsi:48`), so `%LOCALAPPDATA%\CamDeck\config.json` is the
real-world location of the plaintext account file.

Two auth code paths:

- **QR / passToken / token refresh** are implemented in Python (`micloud.py`).
- **Username+password (+captcha/2FA "verify") login is implemented in Go** inside the
  patched engine (`desktop_app.py:2416-2431` → engine `POST /api/xiaomi` →
  `apiAuth` in `engine_patch/go2rtc_camdeck.patch`, `internal/xiaomi/xiaomi.go`).
  The engine then persists the resulting token itself through
  `app.PatchConfig([]string{"xiaomi", uid}, token)` → writes `go2rtc.yaml`.

So a Rust port that only re-implements `micloud.py` would silently lose password login,
and a port that only re-implements the Go engine's auth would lose QR login.

---

## 2. QR login, step by step (with code evidence)

```
[UI] LoginDialog QR tab
   desktop_app.py:2217-2239  (label, refresh button, tab title "米家扫码登录")
   desktop_app.py:2339-2370  start_qr(): QRLoginSession() -> sess.start() -> render PNG
   desktop_app.py:2317-2320  QTimer 1200 ms -> _poll_qr()
        |
        v
[micloud.QRLoginSession]
  1. new deviceId (16 random chars) + CookieJar        micloud.py:119
  2. GET account.xiaomi.com/longPolling/loginUrl       micloud.py:141
       params: sid=xiaomiio, qs=?sid=xiaomiio&_json=true, _qrsize=240,
               callback=https://sts.api.io.mi.com/sts, _locale=zh_CN,
               serviceParam={"checkSafePhone":false,"checkSafeAddress":false,"lsrp_score":0.0},
               _dc=<epoch_ms>
       headers: iOS Mi Home UA, Cookie: deviceId=<deviceId>; sdkVersion=3.9
     -> {code:0, qr:"<png url>", loginUrl:"…", lp:"<long-poll url>"}   micloud.py:150-159
  3. UI shows `qr` (PNG) — fetched directly on desktop
       desktop_app.py:2352 (guarded by backend._is_allowed_qr_url)
       or via the desktop app it is fetched inside the Python process
  4. background thread long-polls `lp` (65 s timeout, 240 s overall)  micloud.py:169-178
       code==0  -> {userId, passToken, ssecurity, location}            micloud.py:181-185
       70016/70022/87001 -> still waiting                              micloud.py:208-211
       desc contains "timeout" -> keep waiting                          micloud.py:213-214
       else -> status=error/expired                                     micloud.py:215-230
  5. GET `location` to make the SSO server set the serviceToken cookie micloud.py:186-196
     read cookie `serviceToken` from the jar                            micloud.py:197-199
     result = {userId, passToken, ssecurity, serviceToken}              micloud.py:200-205
        |
        v
 6. Persist account (desktop path)   desktop_app.py:2378-2400 -> POST /api/login/token
    (web path)                      server.py:2383-2394 (QR session), 2078-2106 (poll)
    store: cfg["accounts"][uid] = {userId, passToken, ssecurity, serviceToken, updated_at}
                                      server.py:2093-2100, server.py:2433-2438
    then engine restart (re-reads go2rtc.yaml)         server.py:2102, :2439
        |
        v
 7. Camera list: engine GET /api/xiaomi?id=<uid>&region=<region>   server.py:1305
    + micloud POST /v2/home/device_list_page (paging)              micloud.py:353-375
    merged, dual-lens expanded, streams registered                 server.py:1301-1409
```

Notes that matter for the port:

- The QR *image* URL is attacker-influenced (comes from the SSO response), which is why
  upstream added an allowlist (`server.py:413-424`) and a redirect guard
  (`server.py:1530-1537`, used for `/api/qr_image`; the desktop app also calls
  `_is_allowed_qr_url` before fetching). Keep that check.
- The desktop app **never sends the passToken to the engine** for QR login: it stores it in
  `config.json`, and `Go2RTCManager.start()` merges `config.json` accounts into
  `go2rtc.yaml` before launching the engine (`server.py:768-774`).
- `QRLoginSession.status` transitions are `init → waiting → success|expired|error`
  (`micloud.py:109`), and `to_dict()` exposes only `id/status/error/qr_url/loginUrl/userId`
  (`micloud.py:232-240`) — so the UI never sees the token through the poll route.

## 3. Password login (engine-side, including 2FA)

```
LoginDialog "账号密码" tab  desktop_app.py:2246-2288, submit_password() 2406-2462
  -> POST /api/xiaomi (form: username, password)          desktop_app.py:2416-2424
     or, on challenge: {captcha: <text>} | {verify: <code>}
  -> Go apiAuth(): password -> cloud login -> captcha/verify challenge -> token
     patch hunks: internal/xiaomi/xiaomi.go @@ -307,6 +349,26 @@ and @@ -353,6 +416,201 @@
  -> engine stores token: app.PatchConfig(["xiaomi", uid], token) => go2rtc.yaml (plaintext)
  -> 401 body carries the challenge JSON; desktop renders captcha image / code field
     desktop_app.py:2432-2457
  -> on success: cfg = sync_yaml_tokens_to_config()  server.py:1437-1450
     (yaml -> config.json, so the token ends up in BOTH stores)
```

`sync_yaml_tokens_to_config()` (`server.py:1437-1450`) is the bridge that copies
`go2rtc.yaml` `xiaomi:` entries back into `config.json` `accounts.<uid>.passToken` on every
request path that calls it (`server.py:1303`, `2028`, `2151`, `2413`, `1437`). Consequence:
after a password login, the same secret is written twice, in two files, in cleartext.

## 4. Token refresh

| Trigger | Code | Behaviour |
|---|---|---|
| Missing `serviceToken`/`ssecurity` before a request | `micloud.py:306-308` | refresh, else `RuntimeError("Missing serviceToken/ssecurity; please re-login.")` |
| HTTP 401 on a signed POST | `micloud.py:343-346` | refresh once, retry once (`_retry=False`) |
| HTTP 401 on a signed GET | `micloud.py:437-441` | same, `RuntimeError` if refresh fails |
| Client constructed with only `passToken` | `server.py:1475-1479` | opportunistic refresh at construction |
| Refresh success | `micloud.py:289-295` | new `ssecurity`/`serviceToken` handed to `on_token_refreshed` callback |
| Callback persistence | `server.py:1459-1466` (server) / `micloud.py:571-602` (CLI) | rewrite `config.json` atomically |

Refresh request: `GET https://account.xiaomi.com/pass/serviceLogin?sid=xiaomiio&_json=true&passive=true&hidden=false&userId=<userId>`
with `Cookie: userId=<userId>; passToken=<passToken>`, follow `location`, read the new
`serviceToken` cookie (`micloud.py:260-296`).

**No rotation/expiry handling exists upstream:** `passToken` is treated as a permanent
bearer secret, there is no re-auth prompt, no logout, and no delete-account UI (the only
"logout" route, `server.py:2314`, clears the optional *web* session cookie). The engine
patch does add `DELETE /api/xiaomi?id=<uid>` (hunk `@@ -224,6 +254,18 @@ func apiXiaomi`),
but no CamDeck code calls it.

## 5. Region / area

- `REGION_HOSTS` allowlist `cn,de,i2,ru,sg,us` (`micloud.py:29-36`) and
  `_normalize_region()` raising `ValueError` on anything else (`micloud.py:449-453`).
- Persisted as `config.json:"region"` at `server.py:2152` and `server.py:2432`; chosen in
  Settings (`desktop_app.py:6622-6638`, six options) or in the login dialog.
- Used for: API base URL, SmartCamera business host `<region>.business.smartcamera…`
  (`micloud.py:456-458`), `xiaomi://` stream URLs (`server.py:1374`), and the
  `region` field in cloud-event payloads (`micloud.py:477`).
- The engine resolves its own region from the `xiaomi://<uid>:<region>@` URL it is given
  (`server.py:1374`), so region is part of the stream URL — a value the Rust sidecar must
  validate against the allowlist too.

## 6. What is written where (full inventory)

| Data | Written by | File | Evidence |
|---|---|---|---|
| `userId, passToken, ssecurity, serviceToken, updated_at` | QR poll success | `config.json` | `server.py:2093-2100` |
| `userId, passToken, updated_at` | manual token entry (desktop) | `config.json` | `desktop_app.py:2472-2480`; server route `server.py:2433-2438` |
| `serviceToken, ssecurity` | refresh callback | `config.json` | `server.py:1459-1466`, `micloud.py:574-595` |
| `passToken` (from yaml) | `sync_yaml_tokens_to_config` | `config.json` | `server.py:1437-1450` |
| `xiaomi: {uid: passToken}` | engine start / yaml writer | `go2rtc.yaml` | `server.py:463-495`, `:768-774` |
| `xiaomi: {uid: token}` | password login | `go2rtc.yaml` | patch `internal/xiaomi/xiaomi.go` `app.PatchConfig` |
| web password HMAC key | first web login | `.session_secret` | `server.py:1194-1213` |
| `region`, `camera_meta`, `media_dir/snapshot_dir/recording_dir`, `desktop_prefs` (theme, layout, volume, stream list, smart-quality…) | normal use | `config.json` | `server.py:318`, `:321-323`, `:360-378`; `desktop_app.py:7789-7815` |
| legacy import | installer | copies `%LOCALAPPDATA%\ImiCameraViewer\config.json` + `go2rtc.yaml` | `installer/imicamera_win10.nsi:152-157` |
| Chromium profile (`--user-data-dir`) | app-mode window | `<data_dir>/app_profile/` | `server.py:2755-2790` |

Environment-provided secrets (not files, but still plaintext env vars):
`CAMDECK_PASSWORD`, `CAMDECK_USER`, `CAMDECK_RTSP_USER`, `CAMDECK_RTSP_PASSWORD`
(`server.py:1183-1192`, `:122-127`).

## 7. Required changes for the Rust rewrite (delta, not a plan)

Rules this must satisfy are in `AGENTS.md` ("Credentials live only in the OS secret store
… Failure is closed — never fall back to plaintext", "Account tokens never appear in logs,
CLI arguments, environment dumps, crash reports, issues, PRs or CI").

| # | Upstream behaviour | Required Rust behaviour |
|---|---|---|
| S1 | `config.json` holds `passToken`/`ssecurity`/`serviceToken` in cleartext | Only non-secret metadata in the app config file; secrets in Windows Credential Manager / DPAPI (or macOS Keychain) under a stable per-account key. No plaintext fallback: if the secret store is unavailable, the operation fails and the user is told. |
| S2 | `go2rtc.yaml` holds `passToken` in cleartext and the engine reads it from disk | Sidecar receives its credential via an in-memory channel (pipe/anon handle) or a per-launch ephemeral credential; never a file the engine reads, never argv, never env (`AGENTS.md`: "pipe 内存注入"). A config file may exist for non-secret engine settings only. |
| S3 | Two writers for the same secret (`config.json` + `go2rtc.yaml`) | Single writer: the Rust core owns the secret; the sidecar is a consumer. |
| S4 | Windows path sets no ACL/mode on the secret files | Secret store API only; where a file is unavoidable (non-secret), create with owner-only DACL. |
| S5 | Password/captcha login is a Python→Go HTTP form post on loopback (plaintext on the wire) | IPC request over a loopback socket with session token, or better: perform SSO in the Rust crypto module and hand only the derived token to the sidecar. Password must never be written anywhere. |
| S6 | `sync_yaml_tokens_to_config()` copies secrets between stores | Must not exist. |
| S7 | Optional web auth (`CAMDECK_PASSWORD`) is a single shared password; sessions are `v1.<exp>.<hmac>` cookies | Local-only IPC with per-process random token; if a web UI ever returns it is a separate, explicitly enabled feature with a real login, not a shared password. |
| S8 | No logout / no account removal; `passToken` lives forever | Provide explicit "sign out" that removes the secret-store entry and the engine's in-memory token; document that the Xiaomi-side session is not revoked. |
| S9 | Region chosen by the user, then trusted in URLs | Keep the `cn,de,i2,ru,sg,us` allowlist; reject unknown regions at every boundary (IPC, URL parse, sidecar). |
| S10 | Log redaction exists but is regex-based on line text (`server.py:498-505`) | Structured logging with typed fields; the secret type is unrepresentable in `Debug`/`Display`/serde; test that no log line contains a token (negative test). |
| S11 | Secrets pass through `argv` in the CLI path (`micloud.py --cloud-events <cfg>` reads a file, not argv — but `stop_service.py`/`open_desktop_window` do pass strings on argv) | No secret on argv, ever; subprocess spawns take handles/env-free config. |
| S12 | Tokens survive crash dumps / are in heap as Python `str` | `secrecy`-style zeroising wrapper; no panic payloads containing secrets; disable crash dumps that include heap, or scrub. |

Golden-vector requirements for C06 (from this analysis): the RC4-drop1024 keystream with
1024-byte drop, the `s_nonce` = `b64(sha256(b64d(ssecurity)‖b64d(nonce)))` derivation, the
two-stage signature construction (`rc4_hash__` then `signature` over **encrypted** params),
the sorted-param `sha1` signature string, and the GET variant that keeps
`MIOT-ENCRYPT-ALGORITHM` — all in `micloud.py:46-101`, `:298-351`, `:405-446`.

## 8. Unconfirmed (see also [unconfirmed.md](unconfirmed.md))

- Exact server-side lifetime/rotation semantics of `passToken` and `serviceToken`.
- Whether the SSO `location` step is mandatory on all regions (source treats it as
  best-effort: `except urllib.error.HTTPError: pass`, `micloud.py:195-196`).
- Whether shared/family devices (devices owned by another account) can stream with the
  logged-in account's token — no upstream code handles this (U1).
- Whether the engine's `vendor ID 4` MISS path (`init_string`, `crc_key`,
  `go2rtc_camdeck.patch` `getMissURL`) is required for all newer dual-lens models (U4).
