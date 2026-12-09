# Xiaomi cloud protocol — as implemented by `crates/micloud`

Status: C06 protocol port. Everything below is implemented and tested against a loopback
mock cloud server plus golden vectors generated from the pinned upstream Python. **No real
account, token or cloud endpoint was contacted.** Live-account verification is BLOCKED (see
§13 and [ADR-0005](../adr/0005-micloud-port.md)).

Upstream citations are `file:line` at the pinned baseline `v0.4.4`
(`8c5312809f805c6e5caa08323ac07c88eaab0b14`; `micloud.py` is byte-identical to that tag,
git blob `13d90dc87b36d7bbbe0944a83f52a1d4cc4baa7a`; SHA-256
`2a2825a1deecd2a8ded99d170f337c79d6d71d3fb05eb86b8e3f3de63a913ac9`, computed with CRLF
normalized to LF so the pin does not depend on the git checkout).

| Area | State | Where |
|---|---|---|
| QR login (`longPolling/loginUrl` → `lp` → `_sign`/`location` → tokens) | ported | `crates/micloud/src/qr.rs` |
| service-token refresh + single-flight + proactive horizon | ported | `client.rs`, `token.rs` |
| RC4-drop1024 signing (`s_nonce`, `rc4_hash__`, `signature`) | ported byte-exactly | `signing.rs` |
| regions + host allowlist | ported (6 confirmed, `i3`/`tw` pattern-derived) | `region.rs` |
| device list + capability derivation + dual-lens expansion | ported | `device.rs`, `client.rs` |
| PTZ (`set_motor` → `motor_control` fallback) | ported | `client.rs` |
| username/credential + captcha/2FA login | shape + state machine only, live BLOCKED | `sso_login.rs` |
| shared / family accounts | **deferred — upstream has no implementation** | [ADR-0005](../adr/0005-micloud-port.md) |
| SmartCamera event list / thumbnails (`/common/app/get/eventlist`, `/miot/camera/app/v1/img`) | not in C06 scope; signed-GET plumbing is in place (`cloud_m3u8`, `signed_get_text`) | C08/C10 |

---

## 1. Two auth stacks upstream (and what this crate covers)

Upstream has two independent authentication implementations:

1. **Python SSO** — QR-code login and `passToken`-based service-token refresh in
   `micloud.py` (`:104-240`, `:260-296`). Ported here with golden vectors.
2. **Go engine SSO** — username+credential login with captcha/2FA inside the patched
   go2rtc engine: `desktop_app.py:2416-2431` → `POST /api/xiaomi` → `apiAuth`
   (`engine_patch/go2rtc_camdeck.patch` hunks `@@ -307,6 +349,26 @@` and
   `@@ -353,6 +416,201 @@`) → `pkg/xiaomi/cloud.go`. Ported as a **state machine + request
   shape only** (`sso_login.rs`) because the base Go source is not in this repository and
   there is no Python reference; see §13.

Regions and the signed CoreApi/MiotApi calls are shared by both stacks and are fully
ported.

---

## 2. Endpoints

### 2.1 SSO (global host `account.xiaomi.com`)

| ID | Method + path | Purpose | Upstream |
|---|---|---|---|
| S1 | `GET /longPolling/loginUrl?…` | create a QR session, returns `qr`, `loginUrl`, `lp` | `micloud.py:121-164` |
| S2 | `GET <lp>` | long-poll for scan/confirm; `65 s` timeout, `240 s` overall | `micloud.py:169-217` |
| S3 | `GET <location>` | exchange the SSO redirect for the `serviceToken` cookie | `micloud.py:186-199`, `:280-286` |
| S4 | `GET /pass/serviceLogin?sid=xiaomiio&_json=true&passive=true&hidden=false&userId=…` | refresh `serviceToken`/`ssecurity` from `passToken` | `micloud.py:260-296` |
| S5 | `GET /pass/serviceLogin?sid=xiaomiio&_json=true&_locale=zh_CN` | credential-login step 1, returns `_sign`/`qs` | Go `apiAuth` path, shape-only (§13) |
| S6 | `POST /pass/serviceLoginAuth2` | credential-login step 2 (+ `captcha`/`verify` challenge answers) | shape-only (§13) |

SSO responses are prefixed with `&&&START&&&` (`micloud.py:39-43`); the client strips it
before JSON parsing (`signing::strip_xiaomi_prefix`, `sso.rs`). Two user agents are used
verbatim from upstream: the Android Mi Home UA for signed API calls and the iOS Mi Home UA
for SSO (`micloud.py:26-27`, `client.rs` constants).

Server-provided URLs (`lp`, `location`, QR image) are **allowlist-checked before use**
(§4.2). Upstream followed any `location` (`micloud.py:188-196`) and only allowlisted the QR
image (`server.py:413-424`); the port applies the stricter rule everywhere.

### 2.2 Signed CoreApi / MiotApi (`api.io.mi.com/app`) — POST

| ID | Path | Payload (upstream order) | Upstream |
|---|---|---|---|
| A1 | `/v2/home/device_list_page` | `{getVirtualModel:false, getHuamiDevices:0, get_split_device:false, support_smart_home:true, limit:200[, next_start_did]}` | `micloud.py:353-375` |
| A2 | `/home/rpc/{did}` | `{id:<ms%1000000>, method, params:[…]}` | `micloud.py:377-379` |
| A3 | `/miotspec/action` | `{params:{did, siid, aiid, in:[…]}}` | `micloud.py:401-403` |

Device-list paging: `has_more` + `next_start_did`, at most 10 pages
(`micloud.py:356-374`, `client.rs` `MAX_DEVICE_LIST_PAGES`).

### 2.3 Signed SmartCamera GET (`business.smartcamera.api.io.mi.com`)

| ID | Path | Payload | Upstream |
|---|---|---|---|
| G1 | `/common/app/m3u8` | `{did, model, fileId, isAlarm, videoCodec:"H265"}` | `micloud.py:523-533` |
| G2 | `/common/app/get/eventlist` | event list (not in C06 scope; same signing path) | `micloud.py:460-521` |
| G3 | `/miot/camera/app/v1/img` | event thumbnail (C12/C13, same signing path) | `engine_patch/new_files/internal/xiaomi/events.go:488-495` |

The signed `GET` keeps `MIOT-ENCRYPT-ALGORITHM: ENCRYPT-RC4` (`micloud.py:424`) and puts the
parameters in the query string. It omits `ssecurity` (unlike POST) and appends `_nonce` last
(`micloud.py:411-420`).

---

## 3. Signing and encryption (byte-exact)

### 3.1 Steps

1. **nonce** = `base64(8 random bytes ‖ u32_be(now_ms / 60_000))` — 12 bytes, 16 base64
   characters (`micloud.py:71-76`; `signing::generate_nonce` / `nonce_from`). Randomness
   comes from the OS CSPRNG through `camdeck-security`, not `rand`.
2. **s_nonce** = `base64(sha256(base64_decode(ssecurity) ‖ base64_decode(nonce)))`
   (`micloud.py:79-83`; `signing::signed_nonce`). This is the RC4 key and the signature
   salt.
3. `params = {"data": compact_json(payload)}` where compact JSON is
   `json.dumps(…, separators=(",", ":"), ensure_ascii=False)` (`micloud.py:313`). Field order
   is insertion order, so the Rust payloads are typed structs whose field order matches the
   upstream dict literals (`client.rs`, `device.rs`).
4. **rc4_hash__** = `base64(sha1("METHOD&path&data=<plain JSON>&s_nonce"))` — computed over
   the *plaintext* parameters, sorted by key (`micloud.py:86-92`, `:318`).
5. Encrypt every parameter value with `RC4-drop1024(key = base64_decode(s_nonce))` and
   base64 the ciphertext (`micloud.py:46-68`, `:95-97`, `:319`).
6. **signature** = `base64(sha1("METHOD&path&<sorted encrypted k=v pairs>&s_nonce"))` — over
   the **encrypted** values (`micloud.py:320`).
7. Append `ssecurity` (POST only) and `_nonce` (`micloud.py:321-322`, `:418`).
8. Form-encode with Python `urllib.parse.urlencode` semantics (`quote_plus`: space → `+`,
   only `A-Za-z0-9_.-~` unescaped, `%XX` uppercase) and send.

RC4 is implemented here rather than pulled from a crate because the 1024-byte keystream
drop is the protocol (`signing::RC4_DROP_BYTES`). The 1024-byte boundary, 1023/1025-byte
payloads and a 4096-byte payload are covered by golden vectors.

### 3.2 Headers (`micloud.py:325-337`, `:421-432`)

```
User-Agent: Android-7.1.1-1.0.0-ONEPLUS A3010-136-1234567890ABCDEF APP/xiaomi.smarthome APPV/62830
Content-Type: application/x-www-form-urlencoded          (POST only)
Accept-Encoding: identity
x-xiaomi-protocal-flag-cli: PROTOCAL-HTTP2               ← typo is intentional
MIOT-ENCRYPT-ALGORITHM: ENCRYPT-RC4
Cookie: userId=<uid>; yetAnotherServiceToken=<st>; serviceToken=<st>;
        locale=zh_CN; timezone=GMT+08:00; is_daylight=0; dst_offset=0; channel=MI_APP_STORE
```

The header typo `protocal` and the value `PROTOCAL-HTTP2` are part of the official client
protocol and are asserted by unit test `protocol_constants_keep_the_upstream_typo` and by
the mock server (`crates/micloud/tests/support/mod.rs`, `verify_signed`).

### 3.3 Worked example (from the golden vectors)

Synthetic input: `ssecurity = base64("camdeck-c06-synthetic-ssecurity-0001")`,
`nonce = base64(bytes 0x0d… )` as recorded in `tests/micloud/golden/s_nonce.json`:

```
ssecurity_b64 = Y2FtZGVjay1jMDYtc3ludGhldGljLXNzZWN1cml0eS0wMDAx
nonce_b64     = wY2UAN0UcGUBuoFA
s_nonce_b64   = nFRWL//9PI1oCFiXMrrjeZWzhMErpWluvOhR2Q836y8=
```

For `POST /v2/home/device_list_page` with `data` =
`{"getVirtualModel":false,"getHuamiDevices":0,"get_split_device":false,"support_smart_home":true,"limit":200}`
(`tests/micloud/golden/signed_requests.json` vector `device-list-page1`):

```
rc4_hash__ = UNOwlbqwDSdztIRmuNohUnxr1To=
signature  = qu54rq84+Odv9YK+AnUUYSJ392w=
body       = data=GWFlexlEh%2BXt6MU99lBSWR9nyrfBuCbbAwVMub90fPOVnd9maKaRa6jb39Gh%2F…
```

`crates/micloud/tests/golden_vectors.rs` asserts equality of `s_nonce`, `rc4_hash__`,
`signature`, every encrypted parameter, the body and the query string.

### 3.4 Response decoding

A signed response is either plain JSON (`body` starts with `{`) or base64 RC4 ciphertext
keyed with `s_nonce` (`micloud.py:348-351`). The signed GET additionally accepts a plain
`#EXTM3U` playlist (`micloud.py:444-446`). Both branches are implemented in
`signing::decode_post_response` / `decode_get_response` and covered by golden vectors.

---

## 4. Regions

### 4.1 Table (`micloud.py:29-36`, `:449-458`)

| Region | API base | SmartCamera business host |
|---|---|---|
| `cn` | `https://api.io.mi.com/app` | `https://business.smartcamera.api.io.mi.com` |
| `de` | `https://de.api.io.mi.com/app` | `https://de.business.smartcamera.api.io.mi.com` |
| `i2` | `https://i2.api.io.mi.com/app` | `https://i2.business.smartcamera.api.io.mi.com` |
| `ru` | `https://ru.api.io.mi.com/app` | `https://ru.business.smartcamera.api.io.mi.com` |
| `sg` | `https://sg.api.io.mi.com/app` | `https://sg.business.smartcamera.api.io.mi.com` |
| `us` | `https://us.api.io.mi.com/app` | `https://us.business.smartcamera.api.io.mi.com` |
| `i3` | pattern above | pattern above (**not** proven by upstream source; task-pack region) |
| `tw` | pattern above | pattern above (**not** proven by upstream source; task-pack region) |

Normalization matches `micloud.py:449-453`: trim, lowercase, empty → `cn`, anything else is
`CloudError::InvalidRegion` (terminal). The signature is computed over the API path **without**
the `/app` prefix (`micloud.py:311-318`), so region selection never changes the signature,
only the host.

### 4.2 Host allowlist and URL policy

`region::is_allowed_cloud_host` is an exact-match allowlist (no suffix matching) built from
the table above plus `account.xiaomi.com` and `sts.api.io.mi.com`. `EndpointSet` has exactly
two modes:

- **production**: HTTPS, port 443, no userinfo, host in the allowlist
  (`region::is_allowed_sso_url`). TLS verification is always on (reqwest + rustls with the
  platform verifier); there is no switch to disable it and no custom root store.
- **loopback test**: every host is rewritten to `http://127.0.0.1:<port>`; server-provided
  URLs must still be loopback. A test client cannot be pointed at the internet.

QR image URLs use the upstream rule `https` + port 443 + `xiaomi.com`/`mi.com` subdomain
(`server.py:413-424`, `region::is_allowed_qr_image_url`).

---

## 5. Credential lifecycle

### 5.1 QR login state machine (`qr.rs`; upstream `micloud.py:104-240`)

```
Init ──start()──► Waiting ──poll_once()──► Waiting (transient code / "timeout" desc / transport error)
                     │                     └──► Success (credentials available once)
                     └─────────────────────► Expired (server rejected / cancelled / 240 s deadline)
```

- Session id and `deviceId` are CSPRNG values (`micloud.py:108-119`); the create request
  carries `Cookie: deviceId=<16 chars>; sdkVersion=3.9` (`micloud.py:146`).
- Transient codes `70016`, `70022`, `87001` keep polling (`micloud.py:208-211`); a `desc`
  containing "timeout" also keeps polling (`micloud.py:213-214`).
- Transport failures **and every HTTP error status** (4xx/5xx/429) keep polling, matching
  upstream: the long-poll loop catches `urllib.error.URLError`, and `HTTPError` is a
  subclass of it (`micloud.py:218-227`). Only a payload that cannot be decoded is terminal
  (`except Exception: status=error`); helper `qr::is_transient_qr_poll_error`. Proven by a
  unit test over a scripted response sequence
  (`long_poll_keeps_waiting_on_http_error_statuses`) and by an integration scenario that
  drives real HTTP 503/429 long-polls through the loopback mock
  (`tests/qr_login.rs::long_poll_survives_http_error_statuses`); `tests/qr_login.rs` is the
  general QR-flow suite (transient JSON codes, timeout description, success, expiry,
  cancel).
- Success reads `userId`, `passToken`, `ssecurity` and follows `location` to collect the
  `serviceToken` cookie (`micloud.py:181-205`); a failure on the location hop is tolerated
  exactly like upstream's `except HTTPError: pass` (`micloud.py:195-196`).
- **C16c — tolerant confirm-payload extraction.** The live Xiaomi confirm response does not
  guarantee that every credential field is a top-level body member (the first real scan in
  the try build ended in `not_configured` because `ssecurity` was empty at the top level,
  see `docs/integration/real-account-smoke.md` §5). `qr::LoginPayload::extract` therefore reads
  each field from the first non-empty source in this fixed order and records which source
  won (`PayloadSource`: `body`, `location_query`, `cookie`):

  | Field | Precedence |
  |---|---|
  | `ssecurity` | JSON body → `location` query parameter → cookie jar |
  | `passToken` | JSON body → cookie jar |
  | `userId` | body `userId` → cookie `userId` (never `cUserId`; see §8.5.3) |
  | `serviceToken` | cookie jar (after following `location`) → JSON body |

  Every value moves into `camdeck_security::Secret` immediately, so no token is ever copied
  into an unredacted `String`; only `userId` becomes an ordinary `String` inside
  `Credentials` (as `token.rs` already required). All four fields are required: a login
  missing any of them would install a session that can neither sign cloud requests nor drive
  the engine's `xiaomi:` source.
- **C16c — redacted confirm diagnostics.** A confirm failure writes exactly one bounded
  line to the shell's `login-diagnostics.log` (`crates/micloud/src/diagnostics.rs` builds
  it, the desktop sink writes it) and returns a short redacted `detail` on
  `account_qr_poll`. The line carries the UTC timestamp, the stage
  (`confirm_payload` / `confirm_status` / `session_lifecycle` / `credentials`), the typed
  `class`, the missing required field names, and a shape report built **only** from
  allowlisted names: `body_keys=[…] location_query=[…] cookies=[…]`. No value, token,
  cookie value or account id appears; unknown server field names are never echoed. The
  reason mapping keeps `not_configured` for genuinely unconfigured local components only: an
  incomplete payload is `protocol`, and a finished session (`unknown QR session`, `no QR
  session is pending`, `QR session was not started`) is `expired` + `timeout`.
- The UI projection (`QrSessionInfo`) exposes id/status/error/URLs/user id — never tokens
  (`micloud.py:232-240`).
- `wait_for_result(deadline)` is a cancellable loop; `cancel()` makes the next step return
  `QrExpired`. No thread is spawned (upstream used a daemon thread, `micloud.py:162`).

### 5.2 Refresh (`client.rs`; upstream `micloud.py:260-296`, `:343-346`, `:437-441`)

1. `GET pass/serviceLogin?sid=xiaomiio&_json=true&passive=true&hidden=false&userId=…` with
   `Cookie: userId=…; passToken=…`.
2. Require `code == 0` and a `location`; follow `location`, read the `serviceToken` cookie.
3. Keep the old `ssecurity` when the response omits it (`micloud.py:279`).
4. Persist through `SecretStore` **before** installing the new credential in memory: if
   persistence fails the refresh fails closed and the old credential stays in use.

Triggers:

| Trigger | Behaviour |
|---|---|
| Proactive horizon elapsed (`RefreshSchedule`, default 12 h) | refresh before signing; on failure a *usable* credential is kept and the 401 path decides |
| Missing `serviceToken`/`ssecurity` | refresh is mandatory; failure → `AuthExpired` |
| HTTP 401 on a signed call | refresh once, replay once; a second 401 → `AuthExpired`; no refresh token → `AuthExpired` immediately |
| Explicit `CloudClient::refresh()` | refresh now |
| Sign-out during a refresh (`sign_out()`) | sign-out **wins**: the refresh aborts without persisting or installing (see below) |

**Single flight**: a caller enters the refresh mutex with the generation it observed, so
concurrent callers wait for the winner instead of refreshing again. Proven by
`tests/refresh_concurrency.rs` (`eight_concurrent_calls_refresh_exactly_once`: 8 concurrent
device-list calls ⇒ exactly 1 `serviceLogin` and 1 `location` request at the server).

**A 401 after a successful refresh is terminal**: the replay is allowed once; if it also
returns 401 the caller sees `AuthExpired` with no further refresh or retry
(`second_401_after_refresh_is_auth_expired_and_does_not_loop`).

**Sign-out wins over an in-flight refresh** (C06-R01 fix): `sign_out()` publishes a
`signed_out` intent flag, then takes the refresh mutex. A refresh re-checks that flag **and**
the generation counter after its SSO round-trip, while still holding the mutex, and aborts
without writing to the store or installing the credential; sign-out then deletes the stored
entry. The race is covered by
`tests/signout_race.rs::sign_out_during_delayed_refresh_is_not_undone` (delayed mock
refresh, sign-out in flight, final `store_len == 0` and `has_service_token == false`).

Server-side TTL was never observable upstream and is listed as unconfirmed
(`docs/upstream/credential-flow.md` §8); the 12 h horizon is a client policy, not a protocol
constant.

### 5.3 Persistence (`token.rs`)

- The credential set (`userId`, `passToken`, `serviceToken`, `ssecurity`, `issuedAtMs`,
  `refreshAfterMs`) is serialized into one versioned JSON blob wrapped in
  `camdeck_security::SecretBytes` and written **only** through
  `SecretStore::store(AccountId, SecretBytes)`.
- `Debug` for `Credentials`/`TokenState` shows flags and timestamps only.
  `expose_service_token()`/`expose_pass_token()`/`expose_ssecurity_b64()` are the explicit,
  grep-able read paths (mirroring `SecretBytes::expose_secret`).
- **Transport and SSO types are redacted too** (C06-R03): `HttpRequest`, `HttpResponse` and
  `SsoJson` have hand-written `Debug` implementations that replace `Cookie`/`Set-Cookie`
  values with `<redacted>`, drop URL query strings and print bodies as a length. A derived
  `Debug` would otherwise print `passToken`/`serviceToken` from the refresh-cookie request,
  the SSO `Set-Cookie` response and the QR long-poll JSON. Covered by
  `tests/persistence.rs::secrets_never_appear_in_debug_output` and
  `refresh_request_debug_never_contains_the_pass_token`.
- Sign-out deletes the secret-store entry and wipes the in-memory credential; the
  Xiaomi-side session is **not** revoked and the UI must say so
  (`docs/upstream/credential-flow.md` §7 S8).

---

## 6. Device list and capability derivation (`device.rs`)

- Response shape: `{code, message, result:{list:[…], has_more, next_start_did}}`; consumed
  fields per device are `did`, `name`, `model`, `localip`, `isOnline`
  (`micloud.py:353-375`, `server.py:1301-1410`). `isOnline` accepts `true/false`,
  `1/0` and `"true"/"false"` because older payloads use numbers.
- Cloud records are filtered to models containing `camera` or `ipc`
  (`server.py:1371`, case-insensitive substring; the port applies it in
  `device::expand_dual_lens` via `CloudDevice::looks_like_camera`). There is no richer
  allowlist: a record whose model fails the test is not a camera and is not listed anywhere in
  the app — no device row, tile, layout slot or engine stream. The raw record still exists in
  the Mi Home account; the app only reports it in the plan diagnostic as `filtered`.
- A camera whose `localip` is empty is a **cloud-only** camera: `streams_for_device` builds the
  upstream `xiaomi://<uid>:<region>@?did=…&model=…` source with an empty host, the engine's
  `xiaomi://` handler resolves MISS/P2P credentials from the cloud, and the patched CS2
  producer uses WAN direct / relay (`cs2.DialOptions`). A non-empty `localip` must be an IP
  literal; anything else is skipped as `unsafe_lan_host`.
- Capability derivation (`DeviceProfileCatalog::derive_camera`):
  - `ptz` ← `device_profiles.json` `ptz_direction`, default `1`
    (`bool(profile.get("ptz_direction", 1))`, `server.py:1362`, `:1392`);
  - `h265` ← `video_encoding.codec == 1` (`0` → H.264, absent → "H.265/H.264",
    `server.py:1349-1350`);
  - `dual_lens`/`lens_count` ← the 26-model allowlist plus `"dual"` substring and an
    explicit per-device override, excluding `.cateye.`/`doorbell` models
    (`server.py:169-196`, `:213-222`);
  - every other capability stays `false` (the `camdeck_core` contract: only proven
    capabilities are set).
- The shipped `device_profiles.json` (35 entries, 34 distinct models — one model appears
  twice and both upstream and the port key by model, so the last wins) is parsed at
  runtime; the crate does not embed or fork the table.
- Online default: cloud-only records default to offline (`server.py:1389`); a caller that
  matched the record to a live engine source passes `true` (`server.py:1358`) through
  `devices_with_online_default`.

## 7. PTZ encoding and dual-lens channel selection

- Direction opcodes `up=0, down=1, left=2, right=3, stop=4` (`micloud.py:540`).
- Command: RPC `set_motor` with `params:[op]`; **only** a structured cloud/device rejection
  triggers the `motor_control` fallback, then the combined failure is reported
  (`micloud.py:544-553`). Transport errors propagate and are retried by the retry policy,
  never by switching methods.
- Dual-lens expansion (`device::expand_dual_lens`, `server.py:225-270`): the primary slot
  keeps `cam_<did>` with no channel; a dual-lens camera additionally yields
  `cam_<did>_ch2` with `channel=2`, `lens_role=fixed`, `ptz=false`. `ptz_slot()` refuses to
  address PTZ to a fixed lens or to a model whose profile has `ptz_direction: 0`.

---

## 8. Error classification (`error.rs`)

| Class | Meaning | Retryable | Source |
|---|---|---|---|
| `Network` | DNS/connect/reset, no HTTP response | yes | `micloud.py:218-227` (transient handling) |
| `Timeout` | connect or overall deadline elapsed | yes | `micloud.py:149`, `:218-224` |
| `Tls` | TLS handshake/certificate failure | no | fork rule: never disable TLS |
| `AuthExpired` | 401 and no successful refresh | no | `micloud.py:306-308`, `:343-346` |
| `InvalidCredentials` | SSO rejected user/credential/passToken | no | `micloud.py:152-155`, `:277-278` |
| `PermissionDenied` | HTTP 403 | no | new (fail closed) |
| `RateLimited` | HTTP 429 (+ `Retry-After`) | yes | observed cloud behaviour |
| `Server` | HTTP 5xx | yes | `micloud.py:342-346` (only 401 handled there) |
| `Client` | other 4xx | no | new |
| `Protocol` | malformed JSON/base64/shape | no | `micloud.py:350-351` |
| `Rejected` | cloud `code != 0` / device `result.code != 0` | no | `micloud.py:382-395` |
| `CaptchaRequired` | SSO wants a captcha answer | no (needs input) | `apiAuth` captcha field |
| `TwoFactorRequired` | SSO wants a verification code | no (needs input) | `apiAuth` verify field |
| `QrExpired` | QR session expired/cancelled | no | `micloud.py:229-230` |
| `NotConfigured` | missing token/region/secret store | no | `micloud.py:306-308`, `:451-452` |

Cancellation has no error class: a dropped future simply stops the request and the in-flight
gauge is decremented by a drop guard (`cancelled_request_leaves_no_inflight_state`); the
`Cancel`-shaped variant from an earlier draft was removed because nothing could construct it
(C06-R04).

Retry policy: `RetryPolicy { max_attempts (default 3), base_delay, max_delay, jitter }`;
exponential backoff, `Retry-After` honoured but capped by `max_delay`; CSPRNG jitter adds
0–25 % extra delay (never negative). Auth failures are never retried; a 401 gets one
refresh + one replay (`second_401_after_refresh_is_auth_expired_and_does_not_loop`).

Timeouts: `Timeouts { connect (default 10 s), request (default 15 s) }` — upstream used
`timeout=15` on every call (`micloud.py:149`, `:340`, `:435`). The client wraps each
transport call in `tokio::time::timeout`, so cancellation and deadline behaviour is uniform
across transports.

Cancellation: no per-request task is spawned; dropping the future aborts the request and an
`InflightGuard` decrements the in-flight gauge on drop (`cancelled_request_leaves_no_inflight_state`,
`a_hanging_server_times_out_and_leaves_no_inflight_request`).

### 8.1 Business rejections keep their code (C16d)

`CloudError::Rejected { code, message }` and `DeviceRejected { code, message }` carry the
Xiaomi business code. `CloudError::rejection()` returns it as a `CloudRejection { code,
message }` with the message **bounded, control-free and secret-redacted**
(`error::MAX_CLOUD_MESSAGE_CHARS = 200`, `SecretValues`, `sanitize_cloud_message_with_secrets`).

Why this exists: the owner's live run answered `device_list {refresh:true}` with
`{"code":"cloud","detail":{"reason":"rejected"}}` and the number was dropped in the desktop
mapping, so nobody could see why Xiaomi refused. The desktop layer now forwards it:

| Layer | Before | After |
|---|---|---|
| `services::account::ipc_from_cloud` | `IpcError::Cloud { reason }` (code discarded) | `IpcError::Cloud { reason, cloud_code, message }` for a rejection |
| IPC wire | `{"code":"cloud","detail":{"reason":"rejected"}}` | `…,{"cloudCode":70016,"message":"…"}` (additive; absent for non-business failures) |
| diagnostics | nothing | `device-diagnostics.log`: `stage=device_list class=rejected cloud_code=70016 message="…"` |
| renderer | generic "cloud rejected" | styled state with the code, retry and sign-out |

The sanitizer strips control characters (a hostile server message cannot forge a log line),
trims, bounds to 200 characters, and **redacts the secrets the failing request actually used**.

#### 8.1.1 Secret redaction (C16d repair R3, corrected in repair R2-01)

An earlier version of this section claimed no token or `ssecurity` could appear because "the
server cannot echo them (they are not in the body it answers)". **That premise was false:**
`ssecurity` is a form field of the signed request itself, so a server — or anything that
rewrote the response — can echo it back. The guarantee is now enforced instead of argued:

- **Session half.** `MiCloudClient::secret_values()` collects account id, `passToken`,
  `serviceToken` and `ssecurity`.
- **Request half, passed by value.** The `data` JSON is a request field too, so a caller that
  still holds it hands it to `redact_cloud_error(error, data_json)`. `device_list`, RPC and
  MIoT all do this at their `validate_envelope` boundary.
- `SecretValues::redact` replaces each occurrence with `[redacted]`, longest value first (so a
  shorter secret that is a prefix of a longer one cannot leave the longer value's tail);
- values shorter than `MIN_REDACTABLE_SECRET_LEN` (6) are ignored, so ordinary words are not
  mangled;
- redaction runs **before** the length bound, so a truncated message cannot leave a secret
  prefix behind.

**Correction — the round-1 claim was unreachable and is now honoured.** Round 1 kept the
in-flight payload in an `inflight_data_json` field on the client. `signed_call` cleared that
slot *before* returning, while every redaction site ran *after* return, so the payload half was
dead code: deleting the whole mechanism left the crate green. It was also the wrong shape —
`MiCloudClient` is an `Arc` shared across concurrent requests, so a shared slot consulted
later would be racy. The mechanism is therefore **per request**: the caller's own `data` JSON
is passed by value, never stored. Proof:
`crates/micloud/tests/c16d_refusal_mapping.rs::the_request_payload_of_this_call_is_redacted_from_its_own_error`
(the mock refuses while echoing the `data` field it received; the test fails with the raw
`getHuamiDevices`/`support_smart_home` payload when the redaction is removed, and
`concurrent_requests_do_not_share_a_redaction_slot` covers the shared-client case).

**What *is* enforced, precisely:**

| Value | Redacted | Why |
|---|---|---|
| `passToken`, `serviceToken`, `ssecurity`, account id | yes | in every signed request |
| that request's `data` JSON | yes, per call | a form field of that request |
| URL, nonce, `signature`, `rc4_hash__` | no | derived from the request, not a stored secret; the nonce is per-request and the signature is not reusable |
| a secret this crate never knows about | **no** | cannot be redacted by value |

Because of that last row the message is still treated as untrusted text: shown to the local
user only, never parsed, never interpreted. Session-secret proof:
`a_server_echoed_secret_is_redacted_from_the_refusal_message` and
`apps/desktop/src-tauri/src/services/account.rs::an_echoed_secret_never_reaches_the_ipc_detail_or_the_log_line`.

### 8.2 There is no recorded meaning for a device-list business code

Deliberately **not** mapped to a meaning: the repository's only proven codes,
`70016`/`70022`/`87001`, are the *QR-poll "still waiting"* codes (`micloud.py:208-211`,
§5). They belong to a different endpoint and must not be re-labelled as device-list verdicts.
Inventing a meaning for an unobserved code would send the owner down the wrong path — the
exact failure mode C16d removes. Consequences:

- the UI shows the number and the server message, and asks for the number to be reported;
- `crates/micloud/tests/c16d_refusal_mapping.rs` proves a refusal keeps its exact code and a
  bounded message, and that an **empty list is `Ok`**, never an error;
- when a real code is observed, it is recorded here with its capture **before** any UI copy
  claims a meaning.

#### 8.2.1 Observed on a real account (C16d, 2026-12-08)

The first real-account device-list failure was captured on the rebuilt release binary:

```
device_list {refresh:true}
  -> {"code":"cloud","detail":{"reason":"rejected",
                               "cloudClass":"invalid_credentials","cloudCode":70016}}
device-diagnostics.log
  -> stage=device_list class=invalid_credentials cloud_code=70016 message=""
```

Reading: **`70016` here is an SSO `passToken`/service-token refusal, not a device-list business
refusal.** The class (`invalid_credentials`) is what identifies it; the number alone is
ambiguous (see §5, where the same code means "still waiting" during QR polling). The session
restored from the OS secret store reported `authState: valid` because the local record was
intact, but the cloud no longer accepted the token, so the correct user action is a fresh
sign-in — which is what the C16d home screen now leads with.

This is recorded as an *observation*, not a general code-meaning table: a different account
can return a different code, and the UI must keep showing whatever number arrives.

### 8.4 The login path refreshes the token, and a rejection gets one bounded replay (C16e)

> **Corrected in repair R2.** Earlier revisions of this section claimed the port's defect was
> that "the 401 branch never ran because Xiaomi answers the intermediate token with
> `{"code":70016}` at HTTP 200". **That mechanism claim was wrong and is withdrawn.** The
> owner's evidence (`class=invalid_credentials`) proves the 401 branch *did* run and that SSO
> refused the refresh; and the install-time refresh is a **deliberate fork deviation**, not
> upstream behaviour. What follows is the corrected account.

#### 8.4.1 Why the port failed, and why the fix deviates from upstream

**What upstream does.** The QR flow stores the confirm payload's service token set and signs
business requests with it (`server.py:2091-2100`). It only runs the
`GET pass/serviceLogin?…&passive=true…` + follow-`location` exchange when that pair is *missing*
(`server.py:1468-1479`, `micloud.py:306-308`) or when a request is answered with **401**
(`micloud.py:343-346`).

**What the port did.** It reproduced that faithfully: the login installed the confirm payload's
pair, and the 401 branch was the only refresh call site — exactly upstream's shape.

**Why that failed anyway.** The live cloud does not accept the confirm payload's token for
business requests. The owner's `device-diagnostics.log` proves the *shape* of the failure rather
than the absence of a refresh: `class=invalid_credentials` can only be produced by
`CloudError::InvalidCredentials`, which has exactly two production constructors —
`perform_refresh` when the `serviceLogin` response carries a non-zero code, and
`classify_sso_failure`, which only runs during the login flow and never at `stage=device_list`.
A `device_list` that received `{"code":70016}` in an HTTP 200 body would be class `rejected`,
not `invalid_credentials`. So those lines mean: **the request got a 401, the client refreshed,
and SSO refused the refresh with `70016`** — the one call site was firing, and failing.

**The fork deviation.** Because the cloud refuses the pair the confirm payload hands over, this
fork runs the exchange **at install time**, before the login is reported successful, so the
session starts with a token the business API accepts. Upstream does not do this. The deviation is
deliberate, minimal (one extra SSO request per login, the same one upstream makes on the first
401) and is validated on a real account: see §8.4.5.

#### 8.4.2 Install-time refresh (the fix)

`MiCloudClient::install_login_credentials` runs the `passToken` → `pass/serviceLogin`
exchange **before** the login is reported successful:

- success → the fresh `serviceToken` (and `ssecurity`, when the response carries one) is
  persisted and recorded as `TokenSource::Refreshed`; the first signed call already uses it;
- failure → the confirm payload's pair is installed as the fallback and recorded as
  `TokenSource::ConfirmPayload`. *This* part matches upstream, which falls back to what it has
  and only raises when the pair is missing entirely. The login still succeeds, because the pair
  is *usable*; it is the business API that may refuse it;
- a secret-store failure still fails the whole login (fail closed).

`login-diagnostics.log` gains one line per login, names only:

```text
2026-01-01T00:00:00.000Z stage=install_refresh identity=body-userId token_source=refreshed refresh=succeeded sso_code=-
```

That line is the direct answer to "which token did this session sign with, and with which
identity", which is what `cloud_code=70016` cannot express.

#### 8.4.3 Bounded replay on a business rejection — a second, independent deviation

Handling only the install path would leave a stale-but-present pair stuck, because upstream's
guard is `if not service_token`: it covers a **missing** pair, never a pair that exists and is
refused. So the port *also* adds a single-shot recovery — a second deliberate deviation:

- trigger: `ErrorClass::Rejected` with a code in `error::AUTHENTICATION_BUSINESS_CODES`
  (currently `70016` only) **and** a `passToken` on the session;
- action: one `refresh_single_flight`, then replay the same request **once**;
- bound: structurally impossible to loop. `post_envelope_with_recovery` is the only caller of
  the recovery, and the replay goes through `post_envelope`, which never recovers. One call can
  therefore produce at most *attempt → refresh → attempt*. The 401 path keeps its own
  independent once-per-request flag, so the two mechanisms cannot multiply;
- a genuine refusal is never replayed: a 403, a device-level rejection, an `AuthExpired` and
  any business code outside the list are returned unchanged;
- **single-flight across callers**: the generation is observed *before* the first attempt, so
  two in-flight calls that both meet the rejection share one `pass/serviceLogin` exchange
  (proved by `two_inflight_calls_share_one_refresh`);
- regression risk accepted: one extra signed request on a permanent authentication refusal.
  The alternative is the un-diagnosable refusal the owner hit, which is worse.

Evidence travels with the failure as `CloudError::AuthenticationRejected { source, evidence }`,
a **transparent** wrapper: `class()`, `rejection()`, `business_code()` and `Display` all
delegate to the inner error, so IPC reasons and log lines are unchanged. The evidence is
names-and-codes only:

```text
class=rejected code=70016 refresh=succeeded refresh_class=- token_source=confirm-payload replay=unchanged
```

and it reaches both the diagnostics line and the IPC detail (`detail.authRecovery`, additive;
absent whenever no recovery ran). Redaction covers **both** attempts' secrets: the replay's
error is scrubbed with the pre-refresh values as well, because a server may echo the previous
request's credentials.

#### 8.4.4 What the evidence does *not* establish

`70016` is proven only as (a) the SSO invalid-credentials code (`sso.rs`) and (b) a QR-poll
"still waiting" code (`micloud.py:208-211`). **This work does not establish a device-list
meaning for it**, and §8.2 still applies: the UI shows the number and asks for it to be
reported. What the new fields add is the ability to tell the two failure shapes apart on the
next live run:

| `token_source` / `refresh` | Reading |
|---|---|
| `refreshed` / `succeeded` | the freshly issued token was refused too — the account or the client identity is the problem, not staleness |
| `confirm-payload` / `failed` | the exchange itself failed, so the session is signing with the pair the confirm payload supplied |
| `any` / `not-attempted` | no `passToken` was available, so no recovery was possible from this session |

### 8.5 Confirm-payload scalars are coerced with `str()` (C16e repair R1)

#### 8.5.1 The porting gap

Upstream reads the QR confirm payload with Python's `str()`:

```python
user_id    = str(data.get("userId", ""))
pass_token = str(data.get("passToken", ""))
ssecurity  = str(data.get("ssecurity", ""))
```

`str()` coerces a **JSON number** to its decimal text. The port's equivalent,
`SsoJson::str_field`, was `Value::as_str()` only, so a numeric `userId` was invisible. C16c
then relaxed the extraction precedence to include `cUserId` as a fallback — and a silently
dropped `userId` therefore became a **different identifier**: that value was stored as the
account id and sent as `serviceLogin?...&userId=<cUserId>`, which SSO refuses with `70016`.

That chain is the leading explanation for the owner's *fresh*-scan bounce, and it explains why
the previous diagnosis ("stale token") was wrong: the refresh **was** running and was being
**refused**.

**Status: hypothesis, not proven.** The confirm payload was never captured, so whether the live
payload carries `userId` as a JSON number is unknown. What is now proven is that the code
handles it either way and reports which branch it took.

#### 8.5.2 Coercion rule

`SsoJson::scalar_field` is the accessor used for every confirm-payload field:

| JSON value | Result | Note |
|---|---|---|
| string | itself | unchanged |
| integer | decimal text | **never** routed through `f64`, so values above 2^53 survive exactly |
| float | `1.5`, `1.0` | matches Python's `str()` |
| bool | `True` / `False` | matches `str(True)` |
| `null`, array, object | absent | Python would render a repr, which is never a usable id or token |

Empty text is absent, as before. The refresh **response** (`location`, `ssecurity`) uses the
same accessor, because upstream applies `str()` there too (`micloud.py:277-290`).
Location-query values need no coercion: a URL query parameter is always text.

#### 8.5.3 `cUserId` is not an authentication identity

Upstream never reads `cUserId` for the identity; it is a different identifier. C16c's fallback
chain had it, which turned a missing `userId` into a wrong-identity refresh.

Decision: **`cUserId` is never sent to SSO.** A payload carrying only `cUserId` now fails at
confirm time with `protocol` and a redacted detail that names the missing field and the keys
that *were* present:

```text
stage=confirm_payload class=protocol missing=userId body_keys=[code,cUserId,location] … cookies=[serviceToken,passToken]
```

Why fail rather than fall back: a login that installs a wrong identity costs the user a scan and
produces the un-diagnosable `70016` bounce; a login that fails with `missing=userId` tells the
owner (and us) exactly what the payload lacked. Upstream behaves the same way — an empty
`userId` makes `serviceLogin?...&userId=` fail too — so this is fidelity, not a new restriction.

#### 8.5.4 The self-diagnosing line

`login-diagnostics.log`, one line per login:

```text
2026-01-01T00:00:00.000Z stage=install_refresh identity=body-userId token_source=refreshed refresh=succeeded sso_code=-
```

* `identity` — which field supplied the `userId` the exchange sent (`body-userId`,
  `cookie-userId`; `-` when none).
* `token_source` — `refreshed` or `confirm-payload`.
* `refresh` — `succeeded` / `failed` / `not-attempted`.
* `sso_code` — the number SSO answered when the exchange was refused (`-` otherwise).

And the failure side gained the same identity name. The live shape — `device_list` gets a 401,
the refresh is refused with `70016` — previously carried **no** evidence at all; it now carries
`class=invalid_credentials code=70016 refresh=failed refresh_class=invalid_credentials
identity=… token_source=… replay=not-run`, because the 401 branch annotates its refresh failure
(diagnostic only: no replay, so no bound is introduced).

Read the next scan like this:

| `identity` | `refresh` / `sso_code` | Reading |
|---|---|---|
| `body-userId` / `cookie-userId` | `failed` + `70016` | the identity was found and SSO still refused the pass token → the account/session is genuinely rejected |
| `-` | `not-attempted` | the payload had no `userId`; the confirm-time line names what it had instead |
| `body-userId` | `succeeded` | the refresh worked; a later `70016` is about the business token, not the identity |

#### 8.4.5 Live validation, and a warning about isolating the profile

The install-time refresh is **validated on the owner's real account**: a fresh QR scan loaded
**21 devices**, and `login-diagnostics.log` recorded

```text
stage=install_refresh identity=body-userId token_source=refreshed refresh=succeeded sso_code=-
```

So the exchange runs, it takes the `userId` from the confirm-payload body, and the token it
installs is accepted by the business API. The contract analysis around `invalid_credentials`
was independently reproduced during review.

**Warning — do not try to isolate the app profile by redirecting `%APPDATA%`.** A review attempt
started the release binary with an isolated `%APPDATA%` and `-Verify` expecting a clean session.
It did **not** isolate: the shell resolves its data directory through the Windows known-folder
API rather than the environment variable, so the run picked up the real profile, restored the
stale Credential Manager session, and performed one read-only `device_list` plus one SSO refresh
attempt before it was stopped. That is exactly why live probing must stay out of automated
evidence collection: a "sandboxed" copy of the app can still spend the owner's session. It did,
however, independently corroborate the §8.5.4 annotation on a real refusal:
`refresh=failed … replay=not-run`.

### 8.3 The device-list request is byte-identical to upstream v0.4.4

The refusal was investigated for a wire difference first. Two independent checks say there is
none:

1. `tests/reference/c16d_device_list_diff.py` runs the **pinned** `micloud.py`
   (`request_rc4`, with `urlopen` intercepted and the nonce fixed) and compares the captured
   URL, all six headers and the complete form body with the contract `crates/micloud`
   implements. Result: identical.
2. `crates/micloud/tests/mock_scenarios.rs::device_list_wire_request_matches_upstream_field_by_field`
   pins the same things on the **production transport's** actual outgoing request, including
   the full cookie layout (`micloud.py:331-336`), the form field order
   (`data`, `rc4_hash__`, `signature`, `ssecurity`, `_nonce`) and the decrypted payload.

So the refusal is **not** a protocol/encoding defect in this client. Per §8.2 the number and
message are the actionable evidence; `docs/integration/real-account-smoke.md` records the
response to run when one appears.

---

## 9. Golden vectors

- Generator: `tests/reference/generate_golden_vectors.py` (test-only).
- It imports the **pinned upstream `micloud.py`** after checking its SHA-256, and calls the
  real functions (`rc4_drop1024`, `signed_nonce`, `generate_nonce`, `generate_enc_signature`,
  `encrypt_rc4`, `decrypt_rc4`). The signed-request assembly (`micloud.py:313-324`,
  `:411-420`) is repeated in the generator on top of those upstream primitives because the
  upstream method performs network I/O.
- Output: `tests/micloud/golden/*.json`. 43 vectors across 7 files, plus a `manifest.json`
  that records the upstream SHA-256/git blob, the baseline commit, per-file SHA-256 and the
  Python version.

| File | Vectors | What it pins |
|---|---|---|
| `rc4.json` | 7 | RC4-drop1024 keystream: empty, 1, 1023, 1024, 1025, 4096, 64 bytes; decrypt round-trip |
| `s_nonce.json` | 4 | `sha256(decoded ssecurity ‖ decoded nonce)` |
| `nonce.json` | 3 | 8 random bytes + big-endian minutes layout (real `generate_nonce`, patched CSPRNG) |
| `signature.json` | 12 | sorted-parameter SHA-1 string, POST vs GET, unicode, `+/=` characters |
| `signed_requests.json` | 7 | full POST/GET assembly, `>1024` payload, unicode payload, query ordering |
| `responses.json` | 3 | plain JSON, RC4 JSON, `#EXTM3U` playlist passthrough |
| `payloads.json` | 7 | compact JSON field order for every typed payload |

Regenerate with:

```
py -3 tests/reference/generate_golden_vectors.py
```

`crates/micloud/tests/golden_vectors.rs` consumes the files and asserts exact equality, and
also verifies the manifest hashes (so a hand-edited vector fails). The generator lives under
`tests/reference/` and is **never** part of an application bundle; CamDeck Fork ships no
Python (packaging must exclude `tests/`).

## 10. Mock cloud server

`crates/micloud/tests/support/mod.rs` is a test-only HTTP/1.1 server on `127.0.0.1:<random>`:

- implements S1-S6, A1-A3 and G1;
- **verifies the client's signature itself** from the received bytes: recomputes `s_nonce`,
  decrypts `data`/`rc4_hash__`, recomputes both signatures and rejects with 401 + a recorded
  violation on mismatch. It also checks the protocol headers, UA and `Accept-Encoding`;
- records every request and any violation; success tests call `assert_no_violations()`;
- scripted scenarios: success, expired token (401 → refresh → success), rate limit
  (429 + `Retry-After`), 5xx, timeout/hang, malformed body, wrong region host, paged device
  list, dual-lens device, PTZ structured rejection/fallback, tampered signature/payload,
  delayed refresh (for the sign-out race).

| Test file | Scenario coverage |
|---|---|
| `tests/golden_vectors.rs` | 8 tests over the 43 vectors |
| `tests/mock_scenarios.rs` | 15 tests: success, paging, dual-lens slots, refresh, 429, 5xx, hang/timeout, malformed body, wrong region, PTZ fallback, signed GET, tampering |
| `tests/refresh_concurrency.rs` | 8 concurrent calls ⇒ 1 refresh; no redundant refresh |
| `tests/signout_race.rs` | delayed refresh + sign-out in flight ⇒ store stays empty, no credential installed, no cloud traffic after sign-out; re-login clears the signed-out flag |
| `tests/qr_login.rs` | transient JSON codes, HTTP 5xx/429 long-polls (real HTTP through the mock), timeout description, success, expired, cancel, single poll |
| `tests/login_flow.rs` | credential success, captcha, two-factor, wrong credential; credential never sent |
| `tests/persistence.rs` | SecretStore round-trip, sign-out, fail-closed store, redacted Debug (credentials, requests, responses, SSO JSON), no filesystem writes |

## 11. What the mock proves, and what it does not

It proves: request shape, header/UA/cookie propagation, form/query encoding, RC4/signature
chain over real HTTP, retry/refresh/single-flight policy, classification, cancellation, and
secret handling.

It cannot prove: real server behaviour (TTL, rotation, region migration, captcha semantics,
whether `serviceLoginAuth2` fields are exactly right), TLS interoperability with
`account.xiaomi.com`, or real device behaviour. Those require the authorized live run
described in [ADR-0005](../adr/0005-micloud-port.md).

---

## 12. Evidence

Raw logs (gitignored) live in `.agent-local/evidence/C06/`:

| File | Command |
|---|---|
| `01-golden-generation.log` / `.exit.txt` | `py -3 tests/reference/generate_golden_vectors.py` → exit 0 |
| `02-cargo-test.log` / `.exit.txt` | `cargo test -p camdeck-micloud --all-features` → exit 0 |
| `03-clippy.log` / `.exit.txt` | `cargo clippy -p camdeck-micloud --no-deps --all-features --all-targets -- -D warnings` → exit 0 |
| `04-workspace-check.log` / `.exit.txt` | `cargo check --workspace --all-features` → exit 0 |
| `05-core-test.log` / `.exit.txt` | `cargo test -p camdeck-core` (after the additive `Camera.shared_from` field) → exit 0 |
| `06-no-default-features.log` / `.exit.txt` | `cargo check -p camdeck-micloud --no-default-features` → exit 0 |
| `08-doc-checker.log` / `.exit.txt` | `py -3 scripts/analysis/check_upstream_docs.py` → exit 0 |
| `09-cargo-doc.log` / `.exit.txt` | `RUSTDOCFLAGS="-D warnings" cargo doc -p camdeck-micloud --no-deps` → exit 0, zero warnings |

---

## 13. Open items / BLOCKED

1. **Live-account verification** — BLOCKED until the owner authorizes an isolated session
   with a dedicated account. Until then the region hosts, TLS behaviour and SSO responses
   are only proven against the mock.
2. **Username + captcha/2FA login** — the state machine and request shape are implemented
   and mock-tested, but the base Go source (`pkg/xiaomi/cloud.go`) is not in this repository,
   so the exact `serviceLoginAuth2` parameter set and the credential-hash function are not
   provable from source. The hash function is therefore **injected**
   (`sso_login::CredentialHasher`) and production wiring is BLOCKED. `i3`/`tw` region hosts
   are pattern-derived, not proven by upstream source.
3. **`passToken`/`serviceToken` server-side TTL and rotation** — unknown upstream and
   unobservable here (`docs/upstream/credential-flow.md` §8); the client treats a 401 as the
   authoritative expiry signal and refreshes proactively on a policy horizon.
4. **SmartCamera event list / thumbnails** — out of C06 scope; the signed-GET plumbing is
   implemented (`cloud_m3u8`, `signed_get_text`, `SignedGetHost::Processor`) so C08/C10 can
   add the typed models without touching the signing core.
5. **Shared / family accounts** — deferred; upstream has no implementation
   (`docs/upstream/inventory.md` §2.7, feature-matrix DEV-02). Only the model hook
   (`camdeck_core::Camera.shared_from`, `device::CloudDevice.shared_from`) exists, always
   `None`.