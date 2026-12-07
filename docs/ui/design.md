# CamDeck Fork desktop UI — design and interaction decisions (C07)

Status: **implementation notes for C07, not a release claim.** This document records the
layout/interaction model, the typed IPC contract, the shipping origin strategy, the
renderer→core channel decision and what is explicitly deferred to C08. It follows
`docs/adr/0004-player-decision.md` (PROVISIONAL, architecture approved / release not
approved) and reacts to the C04 gate review finding on Tauri remote IPC.

---

## 1. What C07 ships (and does not)

Ships:

* `apps/web/` — the real Vue 3 + TypeScript + Vite UI: device rail, 1/4/9 grid plus the flagged experimental 16-grid, per-tile state machine, capability-gated controls, settings, about, keyboard/zoom,
  failure & recovery interactions, zh-CN (default) + en-US, local-only assets.
* `apps/desktop/src-tauri/` — the Tauri 2 shell: in-process loopback HTTP server that
  serves the built UI **and** the same-origin typed control API, window/navigation
  lockdown, shutdown path, `mock-backend` feature for synthetic data.
* A Rust ↔ TypeScript IPC contract (16 commands, including the C08 player bridge
  `issue_capability` / `report_player_stats` and `shutdown`) with a fixture-based drift
  test.
* Component/behaviour tests (vitest), `vue-tsc`, production build, and a reproducible
  headless-Edge screenshot/assertion harness.

Does **not** ship: a player. There is no video decoding in C07 and the UI never pretends
there is: a ready tile says “player interface ready · C08 attaches the renderer”. The
`PlayerBackend` interface is defined in Rust (`apps/desktop/src-tauri/src/player.rs`) and
TypeScript (`apps/web/src/player/types.ts`) only.

---

## 2. Renderer→core channel — decision and C04 finding

### 2.1 The finding

C04’s gate review established (and the C03 PoC had already hit) that a page served from
`http://127.0.0.1:<port>` is **`Origin::Remote`** to Tauri 2. `invoke` therefore always
runs the ACL check, and a custom app command is rejected unless a capability lists that
page origin in `remote.urls` (tauri-utils capability model; `tauri 2.13`
`webview/mod.rs` only treats the bundled custom protocol / `frontendDist` as local).

A random runtime port cannot be pinned in a build-time capability. Widening the pattern
to “any loopback port” would be a standing grant to every loopback page in the user’s
browser profile, which is exactly the kind of ambient authority the security model is
trying to avoid.

### 2.2 Decision (option b): same-origin loopback control API

The renderer does **not** call Tauri IPC. It calls:

```
POST http://127.0.0.1:<ui_port>/api/ipc
Content-Type: application/json
{ "command": "<one of 13>", "payload": { ... } }

200 { "ok": true,  "data": <typed result> }
200 { "ok": false, "error": { "code": "...", "detail": { ... } } }
```

The same loopback server that serves the UI assets dispatches the command through the
same pure command bodies (`src/ipc/mod.rs` → `dispatch`). Consequences:

* **Tauri capability set is empty** (`"capabilities": []`). There is no app-command ACL,
  no `remote.urls`, no `core:*` permission granted to any page. `invoke` from the
  loopback page is denied by Tauri itself; the UI never calls it.
* The transport is same-origin, so there is no CORS surface for control, and the CSP
  (`connect-src 'self'`) is owned by the same server that serves the assets.
* The typed contract is testable without a WebView: dispatch is a pure function over
  `AppState` + a `WindowControl` seam, covered by Rust tests; the HTTP layer is tested
  with raw TCP requests; the TS side validates the same fixture.
* The exact-origin story for C08 is unchanged and simpler: the renderer talks to
  `${origin}/api/ipc`, and the engine gets `api.origin = ${origin}` (not `*`) from
  `app_origin`. If C08 later prefers the ADR-0004 §3.8(5) same-app reverse proxy for
  media, the control layer already lives on that proxy origin.

### 2.3 Security boundary of the control API

The server is loopback-only, but it is still treated as a boundary:

| Control | Rule |
|---|---|
| Binding | `TcpListener::bind(127.0.0.1, port)` only; never `0.0.0.0`/`::` |
| `Host` | must equal exactly `127.0.0.1:<port>` (DNS-rebinding protection) |
| `Origin` | if present, must equal the server origin; anything else is 403 |
| `Sec-Fetch-Site` | `cross-site` is 403 (mirrors the engine middleware) |
| Method/path | `POST /api/ipc` only; unknown paths are 404, other methods 405 |
| Content type | `application/json` required (415 otherwise) |
| Body | ≤ 64 KiB (413 otherwise); strict JSON envelope |
| Commands | closed allowlist of 16; unknown command → typed `invalid_argument` |
| Assets | GET/HEAD, strict allowlist (`/`, `/index.html`, `/favicon.svg`, `/assets/*`), no traversal, no SPA catch-all, MIME must match the requested extension |
| Headers | no CORS headers at all; CSP/nosniff/COOP/CORP/referrer/frame-deny on every response |

Residual risk (stated, not hidden): any **same-user** local process can connect to the
loopback port, but it still has to pass `Host` + `Origin`/`Sec-Fetch-Site` checks and can
only invoke UI-scoped commands (list synthetic/live devices, read settings, pick a folder
through a native dialog the user sees). It cannot read credentials, spawn processes, open
arbitrary files or reach the engine control API — those are C05/C06 boundaries. This is
the same residual same-user risk already recorded in ADR-0002 §8.

### 2.4 Why not option (a) (remote capability)

A capability with `remote.urls: ["http://127.0.0.1:*"]` would work mechanically (verified
by reading `tauri-utils`/`tauri` ACL resolution), but: (1) it grants every loopback origin
in the WebView profile, including a future dev server or another local app that happens to
bind a port; (2) the port pattern would not even match a browser using a different scheme
(`localhost` vs `127.0.0.1`); (3) it would leave two command surfaces (Tauri commands and
whatever C08's engine proxy needs) instead of one. The capability file is therefore
removed and not needed for the shipping path.

### 2.5 C04 round-2 corrections (what this shell implements)

* **Permission identifiers.** Tauri's generated app permissions are hyphenated
  (`issue_capability` → `allow-issue-capability`); a remote capability would have to list
  every command that way. Because this shell takes the same-origin control-API route, the
  capability set is empty and no generated permission is referenced; the point is recorded
  here so C08 does not accidentally hand-write underscored permission ids if it reopens a
  Tauri-command path.
* **Window creation order.** `tauri.conf.json` keeps `app.windows: []`. The main window is
  created programmatically in `setup` **after** the loopback port is bound, `AppState` is
  constructed and the control server is serving. This avoids a config-created window
  navigating before the origin/ACL/CSP story is in place (the C04 review raised this for a
  remote-capability variant; the same rule applies here).
* **CSP and the Tauri IPC transport.** Tauri on Windows first tries
  `http://ipc.localhost/<cmd>` and silently falls back to `window.ipc.postMessage` when CSP
  blocks it. The loopback CSP therefore **explicitly allows `http://ipc.localhost` in
  `connect-src`**, and `scripts/ui/c07_shell_check.mjs` records DevTools log/CSP violations
  during UI operation and a deliberate `invoke` probe; the run asserts zero violations.
  The renderer itself never calls `invoke` (the control API is same-origin), and the empty
  capability set makes the probe reject at the ACL layer.
* **No Tauri plugins.** No fs/shell/http/process/dialog plugin is installed and the
  capability set is empty. The native folder picker runs in the Rust process (`rfd`); the
  renderer can only request a picker and receives the user's selection, which is then
  added to the session allowlist. The only window operation exposed is the boolean
  `window_set_fullscreen`.

---

## 3. Shipping origin strategy (ADR-0004 §3.8)

* The shell starts an in-process static server **before** the window is created and
  before any engine supervision (C08):
  1. `BoundUiServer::bind(preferred)` binds `127.0.0.1:0` (or `CAMDECK_UI_PORT` in
     development) and returns the frozen origin `http://127.0.0.1:<port>`;
  2. `AppState` is created with that origin;
  3. the control handler is built around `AppState`;
  4. the server starts serving assets + `/api/ipc`;
  5. the main window is created programmatically (never declared in `app.windows`) and
     navigates to the origin.
* **Port allocation:** ephemeral by default, random per launch. The origin is stable for
  the lifetime of the process and is exposed to the renderer via `app_origin`; it is not
  promised constant across launches. C08 must configure the engine’s exact CORS origin
  from this value at supervisor start — never after the engine is already running.
  `CAMDECK_UI_PORT` (dev/test only) gives a deterministic origin for a pinned run; an
  unavailable fixed port fails startup instead of silently changing the origin.
* **Assets** come from Tauri’s `AssetResolver` (the bundled `frontendDist`), not from
  arbitrary disk paths. The server cannot serve files outside the app bundle.
* **Navigation lock:** `on_navigation` allows exactly `http://127.0.0.1:<port>` (scheme +
  host + port + prefix); remote http(s), `file:`, `data:`, custom protocols and the
  bundled `tauri://` origin are blocked and logged.
* **CSP** is set by the server, not by `tauri.conf.json`’s Tauri-protocol injection (that
  injection does not apply to an external HTTP origin):
  `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src
  'self' data:; media-src 'self' blob: http://127.0.0.1:*; connect-src 'self'
  http://127.0.0.1:*; object-src 'none'; base-uri 'none'; frame-src 'none';
  form-action 'none'`.
  C08 must narrow `media-src`/`connect-src` to the engine’s exact loopback origin when it
  wires playback (today the port is not known to the UI at build time).
* **No white flash:** the window gets a dark background colour before creation, and
  `index.html` paints `#0b0f14` before any stylesheet loads.
* **Window close / exit:** `CloseRequested` calls `shutdown()` (engine seam + server
  stop); `ExitRequested`/`Exit` run the same idempotent shutdown. The engine seam is a
  stub in C07; C08 replaces it with the supervisor’s job-object kill + verified no
  orphans. Minimize is intentionally not special-cased in C07 (no player to pause); C08
  decides whether minimized tiles release decoders.

---

## 4. UI layout and state model

```
┌ top bar: brand · demo badge · Live/Settings/About · engine pill · immersive · ? ┐
├──────────────┬──────────────────────────────────────────────────────────────────┤
│ device rail  │ banners (engine / auth / device-list error)                      │
│ account card │ toolbar (grid 1/4/9/16 · auto · occupancy · zoom · fullscreen)   │
│ device rows  │ camera grid (1/4/9/16 tiles)                                     │
│              │ tile: header state chip · placeholder media · capability footer  │
├──────────────┴──────────────────────────────────────────────────────────────────┤
│ status bar: engine · data source · loopback origin · layout · zoom · shortcut hint │
└─────────────────────────────────────────────────────────────────────────────────┘
```

### 4.1 Grid rules

* **1/4/9** are upstream layouts (VID-04). **16** is a CamDeck Fork addition and is
  presented as **experimental / deferred, not an approved available layout**: the picker
  badge says `实验性` / `Experimental`, selecting it shows a persistent notice
  (`grid16-deferred-notice`) quoting ADR-0004 §3.6 (16-up deferred to an owner decision +
  C14 evidence), the About page repeats “not approved (deferred to owner/C14)”, and no
  parity or capacity claim is made. The tile placeholders are still rendered for the
  layout so C14 can evaluate feasibility later; the 9-up decoder-cap finding is not hidden.
* **Auto layout** (settings, default on) picks the smallest grid that fits the visible
  camera count (`gridForCount`): 0–1 → 1, 2–4 → 4, 5–9 → 9, 10–16 → 16. Adding/removing a
  camera re-sizes the grid while auto layout is on; choosing a manual size turns auto off.
* **First run** fills the layout with all devices from the account (up to 16) so the grid
  reflects the real list. A persisted layout is hydrated when `remember_layout` is on.
* **Persistence:** layout changes call `layout_set` only when `remember_layout` is on;
  settings always persist. Manual grid choice persists the exact slot list (capacity
  checked server-side).
* **Empty slots** are dashed “从左侧设备列表加入摄像头” tiles. Clicking a device row adds it
  to the first free slot (growing the grid when needed, or reporting “布局已满” on a full
  16-grid); clicking it again removes it. Tiles also have a remove control.

### 4.2 Tile state machine (UI only)

```
idle (empty) → connecting → ready
                    ↘ error (device offline / device error) → retry(reconnect) → connecting → ready
      ready → stopped --resume--> connecting
      H.265 device → unsupported (terminal; explicit, no spinner/retry storm)
```

* `ready` = “player interface ready”; the tile shows the C08 hand-off text, never fake
  video.
* `unsupported` is the ADR-0004 H.265 conditional state: explicit, terminal, with an
  explanation. C08/C14 decide whether the runtime probe can upgrade it.
* Per-tile actions: mute (default muted), stop/resume, retry, single-tile fullscreen,
  remove. Capability-gated entries: PTZ, dual-lens switch, SD playback, snapshot,
  recording — rendered only when `capabilities.*` is true; clicking them raises an honest
  “lands with C08” toast (the interface exists, the implementation is C08/C09).
* Single-tile fullscreen is an in-app overlay; Esc exits. App fullscreen uses the Tauri
  window through `window_set_fullscreen` (browser dev falls back to the typed mock).

### 4.3 Failure / recovery interactions

| Failure | UI | Recovery |
|---|---|---|
| Engine error | red banner (`banner-engine`) with “重试引擎” | `engine_status` refresh; banner disappears when ready |
| Engine supervisor not integrated | neutral info banner, dismissible | C08 hand-off note |
| Expired account session | warning banner with “重新登录” | `account_switch` (C06 login flow later) → banner clears |
| Device list failure | rail error + grid banner with retry | `device_list(refresh)` |
| Device offline / error | tile error + reason + retry | `device_reconnect` then reconnect the tile |
| Transient action failure | toast with dismiss (never the only signal) | retry the action |
| Capability action deferred | info toast | C08 |

Toasts auto-dismiss after 4.5 s and are dismissible; banners are persistent (they are the
record of a failure) except the dismissible engine-integration note.

---

## 5. Keyboard map

| Key | Action |
|---|---|
| `F11` | toggle app fullscreen via `window_set_fullscreen` |
| `Esc` | close dialog → exit tile fullscreen → exit immersive → exit app fullscreen → back to Live (in that order) |
| `Ctrl/Cmd + 1..4` | grid 1 / 4 / 9 / 16 |
| `1..9` | focus tile slot 1..9 (16-up: first nine by number, the rest via Tab) |
| `Ctrl/Cmd + =` / `+` | zoom in, clamped at 140 % |
| `Ctrl/Cmd + -` | zoom out, clamped at 80 % |
| `Ctrl/Cmd + 0` | reset zoom to 100 % |
| `Ctrl/Cmd + ,` | Settings |
| `H` | immersive mode (chrome hidden) |
| `?` | shortcut dialog |

Text inputs are not hijacked (only `Esc` is handled there). No keyboard trap: dialogs have
a close button and Esc; tiles keep `tabindex=0` and every control stays in the tab order;
a focused tile is a normal element (no focus containment).

---

## 6. Accessibility

* Landmarks/labels: device rail `aria-label="设备列表"`, grid `aria-label="摄像头网格"`,
  each tile `aria-label="画面 N：名称"`, banners and toasts are `role=status` +
  `aria-live=polite`.
* Icon-only controls always carry `aria-label`; toggles are `role=switch`/`aria-pressed`.
* Focus-visible outlines use the accent colour with offsets; tiles are focus stops so
  number-key navigation lands somewhere visible.
* `prefers-reduced-motion: reduce` disables shimmer/spinner animation and transitions.
* Contrast: dark theme text `#e8eef5` on `#0b0f14`/`#121a24`, muted `#8ea3b8`; light theme
  is provided for the upstream dark/light parity (UI-04) with the same tokens.

---

## 7. Localisation

One locale file (`src/i18n/locales.ts`) holds `zh_cn` (default, upstream is a Chinese UI)
and `en_us`. `enUS` is typed `Record<MessageKey, string>`, so key parity is a compile
error; a test also asserts parity, non-empty values and identical `{placeholder}` sets.
No remote fonts: the font stack is system fonts (`Segoe UI`, `Microsoft YaHei`, …).

---

## 8. Typed IPC contract

16 commands, one argument shape (`payload` object), camelCase fields, snake_case enum
values, typed error envelope.

| Command | Payload | Result | Validation |
|---|---|---|---|
| `app_origin` | — | `AppOrigin` | no args |
| `about_info` | — | `AboutInfo` | no args; SHAs from build pins |
| `device_list` | `{refresh?: bool}` | `DeviceList` | bool shape |
| `device_reconnect` | `{deviceId: string}` | `Device` | id charset/length |
| `account_switch` | `{accountId: string}` | `Account` | id charset/length |
| `account_logout` | — | `Account` | no args |
| `engine_status` | — | `EngineStatus` | no args; ready needs a port |
| `layout_get` | — | `Layout` | stored layout re-validated |
| `layout_set` | `{layout: Layout}` | `Layout` | closed shape, capacity = slots len, slot ids, fullscreen slot occupied |
| `settings_get` | — | `Settings` | stored settings re-validated |
| `settings_set` | `{settings: Settings}` | `Settings` | closed shape, zoom 80..140, dirs absolute/existing/allowlisted |
| `snapshot_dir_pick` | `{kind: "snapshot"\|"recording"}` | `PickedDir` | enum; native dialog only; result allowlisted |
| `window_set_fullscreen` | `{enabled: bool}` | `WindowState` | bool shape |
| `shutdown` | — | `ShutdownState` | no args; idempotent engine/player resource release |
| `issue_capability` | `{streamId: string, scope: "playback"\|"audio"}` | `CapabilityGrant` | id charset/length, scope enum; C07 answers through the player bridge seam, C08 mints real tokens |
| `report_player_stats` | `{stats: PlayerStatsDto}` | `StatsAccepted` | closed shape, bounded frames/dimensions, audio energy 0..1, fallback count ≤ 1 |

Error enum: `invalid_argument{field,reason}`, `not_picked{kind}`, `cancelled{kind}`,
`unavailable{component,reason}`, `persistence{operation}`, `internal{reason}`. Reasons are
fixed codes, never raw serde strings, file paths, tokens or request bytes.

**Directory picks are special:** the WebView cannot supply a path. Only a directory
returned by the native picker in this process is added to the session allowlist, and
`settings_set` rejects any other path (`not_picked`). Persisted directories are accepted
only if they still exist and are directories.

**Drift test:** `apps/desktop/src-tauri/tests/ipc_contract.rs` builds a canonical fixture
from the Rust types and compares it with the committed
`apps/web/tests/fixtures/ipc_contract.json`; `tests/ipc-contract.spec.ts` validates that
fixture with the TS schemas and checks that the mock backend’s About pins equal the Rust
build pins. Regenerate after an intentional wire change:
`UPDATE_IPC_FIXTURES=1 cargo test --test ipc_contract`.

**C08 hand-off:** the player bridge commands are present with validation and typed errors,
but C07's release build answers `unavailable{engine_supervisor, not_integrated}`; the
`mock-backend` build returns a clearly synthetic token so the contract is exercisable.
C08 implements real minting and stats intake behind the same module and **never** puts a
capability token in the UI store, a URL, a log or a toast. The TS `StreamToken` type exists
so the renderer contract is frozen before implementation; C08 mints tokens in the Rust
core, hands them to
the player module for a request header, and the engine CORS allowlist is pinned to
`app_origin`.

---

## 9. Synthetic data, tests and evidence

* `mock-backend` (Rust feature) / `apps/web/mock/ipc-server.mjs` (Node) provide seven
  synthetic devices covering online/offline/error/shared/H.265 states. Release builds do
  not enable the feature; the UI shows a “演示数据 · mock IPC” badge whenever the data
  source is `mock`, and About repeats it. No account, token, camera image or external
  request exists in the synthetic path.
* Tests: `vitest` component/behaviour tests (device rail states, grid/auto/persistence,
  keyboard/zoom, capability gating, tile lifecycle, failure/recovery, settings, about,
  i18n, IPC client validation, contract) + Rust tests (validation matrix, dispatch
  envelope, server security, server control endpoint, state/persistence, player token
  redaction, build pins) + the contract fixture test.
* `scripts/ui/c07_screenshots.mjs` drives the built UI in headless Edge over CDP against
  the mock backend, asserts behaviour per scenario, audits every network request as
  loopback-only and writes PNG + `summary.json` to the evidence root (gitignored).
  Screenshots and `summary.json` are **not** committed.
* `scripts/ui/c07_shell_check.mjs` runs the **real Tauri binary** in this Windows session
  with a WebView2 DevTools endpoint, asserts the loopback origin/CSP/control API, proves
  that the loopback page cannot invoke Tauri app commands (C04 finding, option b), checks
  the navigation lock, captures a real-shell screenshot, then closes the window and
  verifies the shutdown log, process exit and released loopback port. Evidence goes to
  `<evidence>/C07/shell/` (gitignored).

## 10. Deferred to C08 (and beyond)

* `PlayerBackend` implementation (MSE fMP4 fetch → MediaSource, one WebRTC fallback,
  WebRTC audio consumer), capability token minting/refresh and header-based media auth.
* Engine supervisor: job-object containment, loopback listeners, `ice_servers: []`,
  engine restart → reopen tiles, verified no orphans on shutdown (the C07 shutdown hook is
  in place).
* Exact-origin engine CORS (`api.origin = app_origin.origin`), narrowing CSP
  `media-src`/`connect-src`, replaying the C03 loopback measurement on the production
  integration route (C04 B9).
* Reconnect/backoff policy, per-tile decoder teardown, 9-up/16-up concurrency decisions
  and real-device evidence (C14).
* Account/device service (C06) behind `DeviceService`; snapshot/recording directories are
  already modelled but the file-capture commands land with C08/C09.
* Cloud-event/HLS playback (VID-18) remains an open decision (ADR-0004) and is not claimed
  anywhere in this UI.

## 11. ADR conflicts / caveats

* **No conflict with ADR-0004.** C07 renders no video, does not add a second player path,
  keeps mute-by-default, keeps 1/4/9 as the upstream-backed layouts and marks 16 as
  fork-only. H.265 is an explicit conditional/unsupported state, not a silent fallback.
* **C04 review feedback incorporated:** the renderer→core channel is option (b) (section
  2), the capability file is empty, the CSP is owned by the loopback asset server, the
  runtime port is pinned in the navigation lock and exposed for C08’s exact-origin CORS.
  The revised ADR should record this channel; C08 should not re-introduce remote
  capabilities without a new decision.
* **16-grid is not parity and not approved** (upstream VID-04 has none; ADR-0004 §3.6
  defers 16-up to an owner decision + C14). It is shown only as a flagged experimental
  layout, and 9-up/16-up are not claimed operational: C07 renders placeholders only.
* **Mock port in About** is synthetic (`39201`) and labelled as demo data; the real
  engine port arrives with C08.
