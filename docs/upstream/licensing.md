# Licence inventory and redistribution obligations

Baseline: upstream CamDeck `v0.4.4` (`8c5312809f805c6e5caa08323ac07c88eaab0b14`) plus the
NAS commit `1c49596`. Facts below are read from the repo and from the static unpack of the
released x64 Portable archive (`.agent-local/evidence/C01/`), not from memory.

---

## 1. CamDeck itself

| Item | Value |
|---|---|
| Licence | **MIT** — `LICENSE` (21 lines), `SPDX` from GitHub API: `MIT` |
| Copyright line | `Copyright (c) 2026 CamDeck Contributors` (`LICENSE:3`) |
| Upstream repo | `lovemelong1/CamDeck`, 10 releases, `v0.4.4` baseline |
| Fork status | This repository preserves upstream history and the MIT licence (`FORK.md`, `AGENTS.md`) |
| Pinned hash | `LICENSE` = `0e71a598f6b55630f061bc6a06323afe5d76978a02c4afd16456c267f67578ce` (`tools.lock.toml [licenses]`) — **verified locally, match** |

Obligation for the fork: keep the MIT text and copyright notice in every redistribution;
state that the fork is independent and not the official product (`FORK.md` already does).
MIT is compatible with the fork's own licensing choice as long as the notice is retained.

## 2. Bundled third-party components — what the notice says

`THIRD_PARTY_NOTICES.txt` (67 lines, 7 numbered items, `THIRD_PARTY_NOTICES.txt:11-63`):

| # | Component | Licence as stated | How bundled | Source references given |
|---|---|---|---|---|
| 1 | **go2rtc** (AlexxIT) | MIT | embedded engine binary, built from `engine_patch/BASE_COMMIT` + patch | upstream repo + `engine_patch/` |
| 2 | **Qt / PySide6 / PySide2** | LGPLv3 | dynamically linked DLLs/frameworks | qt.io, code.qt.io |
| 3 | **mpv / libmpv** | GPLv2+ / LGPLv2.1+ | `libmpv-2.dll` (Win), `libmpv.2.dylib` (mac), runtime-loaded | mpv.io; Windows binaries from `shinchiro/mpv-winbuild-cmake`; macOS via Homebrew `mpv` formula |
| 4 | **FFmpeg + codec libs** (x264, x265, rubberband named) | GPLv2+/GPLv3/LGPLv2.1+ | statically inside the libmpv build | ffmpeg.org; Homebrew `brew fetch --build-from-source mpv ffmpeg` |
| 5 | **CPython** | PSF-2.0 | embedded `runtime/python/` | python.org, cpython repo |
| 6 | **OpenSSL** | Apache-2.0 / OpenSSL licence | `libcrypto-3.dll`, `libssl-3.dll` in `runtime/python/` | openssl.org |
| 7 | **Khronos Vulkan Loader** | Apache-2.0 / MIT | `bin/fallback/vulkan-1.dll` only, as GPU-driver fallback | khronos.org, Vulkan-Loader repo |
| — | Trademarks | — | "Xiaomi, Mi Home, Imilab, Apple, macOS, Windows belong to their respective owners; no official affiliation" (`THIRD_PARTY_NOTICES.txt:65-66`) | — |

Pinned hash: `THIRD_PARTY_NOTICES.txt` =
`41087e93c6ea65301f28760501d16009bb5220eb951791eb5516bf982279a8d3` (`tools.lock.toml`) —
**verified locally, match**. The released archive ships the **same content** as the `v0.4.4`
git blob: `8c53128:THIRD_PARTY_NOTICES.txt` is 3 384 B with git-blob SHA-1
`0da8234dd44b9f40981d55a0f119e421ec19f3ca`, and the copy inside
`CamDeck-0.4.4-Win10-x64-Portable.zip` hashes to the same blob SHA-1 (see
[release-artifacts.md](release-artifacts.md) §4). The 3 451 B size seen in this worktree is
only the **CRLF checkout** of the same 67 lines; the `41087…` SHA-256 in `tools.lock.toml` is
the hash of that CRLF byte sequence (recomputed locally over the worktree file), not of the
LF blob. Nothing is "different" or "earlier" — the repo content is the shipped content.

## 3. What the archive actually ships — licence evidence audit

Static listing of the 97 files in `CamDeck-0.4.4-Win10-x64-Portable.zip`:

| Licence text present? | File | Licence covered |
|---|---|---|
| yes | `LICENSE` (1 077 B) | CamDeck MIT |
| yes | `runtime/python/LICENSE.txt` (36 874 B) | CPython PSF |
| yes | `THIRD_PARTY_NOTICES.txt` (3 384 B) | notice list only, **no licence texts** |
| **no** | — | Qt LGPLv3 text |
| **no** | — | mpv / FFmpeg GPLv2+/GPLv3 text |
| **no** | — | OpenSSL licence text |
| **no** | — | Vulkan Loader Apache-2.0 text |
| **no** | — | go2rtc MIT text (only referenced by URL) |

That is a **compliance gap to fix in the fork** (and worth flagging upstream): the notices
point at URLs and describe the obligations but the actual licence texts and the
corresponding-source offer are not in the distribution. LGPLv3 §4 and GPLv2 §3 require the
texts (and GPL requires a source offer) to accompany the binary.

## 4. Component-by-component obligations for the Rust rewrite

| Component | Obligation | Impact on the fork |
|---|---|---|
| **CamDeck MIT** | notice + licence text | keep `LICENSE`, add upstream attribution in `THIRD_PARTY_NOTICES.txt`/README; already partly present |
| **go2rtc MIT** | notices when redistributing a modified engine | keep a `THIRD_PARTY_NOTICES.txt` entry naming `AlexxIT/go2rtc` + commit `e220416…` + that it is patched; ship the MIT text |
| **Qt/PySide LGPLv3** | dynamic linking + replaceable libraries + licence text + written offer for source of the LGPL parts | **the Tauri rewrite drops Qt entirely** — this obligation disappears. It remains relevant only if any Qt-based upstream artifact is ever redistributed by the fork (don't) |
| **libmpv/FFmpeg GPL** | if a GPL-enabled libmpv build is shipped, the whole distribution is effectively GPL; source offer + full text required. LGPL-only mpv/FFmpeg builds avoid that but change codec coverage | direct decision input for **C04**: shipping mpv (as upstream does, 121.8 MB DLL) inherits GPL/notarisation/compliance burden; a WebView2/MSE-only player avoids libmpv entirely. If mpv is kept, the fork must publish corresponding source + licence texts, or ship an LGPL-only build with documented codec gaps |
| **CPython PSF-2.0** | keep `LICENSE.txt` | disappears in the Rust rewrite |
| **OpenSSL** | Apache-2.0 NOTICE | only if a TLS stack based on OpenSSL is linked; Rust `rustls`/`ring` avoids it |
| **Vulkan Loader Apache-2.0** | NOTICE | only if the Vulkan fallback DLL is kept (upstream ships it for mpv's `gpu` renderer); drop it in the rewrite |
| **Xiaomi/Imilab/Mi Home trademarks** | no affiliation claim; nominative use only | the fork must not call itself the official client or use Xiaomi logos as its own branding — `assets/` are CamDeck's own vector/PNG logos, which is fine, but the fork needs its own name/icon (`CamDeck Fork` + own app id per `AGENTS.md`) |

### Assets / fonts / web UI

- `assets/`: `app_icon.png` (328 790 B), `app.ico` (54 686 B), `app_icon_ios.png`
  (167 550 B), `logo.png` (94 028 B), `logo.svg` (2 617 B) — all CamDeck-generated artwork
  (vector gradients, no third-party photo or icon-font dependency).
- `static/index.html` (2 432 lines): **no CDN, no external JS/CSS, no web fonts** — the only
  absolute URL in the file is `http://127.0.0.1:1984` (`static/index.html:559`, `:792`,
  `:927`) and the UI uses system font stacks (`static/index.html:26`, `:507`, `:746`). So the
  web UI adds no third-party licence surface.
- `desktop_app.py` draws its own icons from vector path data (`desktop_app.py:340-600`);
  fonts are platform system fonts (`_platform_font_stack`, `desktop_app.py:780`). No
  bundled fonts.
- `docs/screenshots/*.png` — **these are upstream's demo screenshots, inherited from the
  fork baseline commit `8c53128` (v0.4.4); this project did not author them.** They are
  *not* empty placeholders: `camdeck_dark_grid.png` and `camdeck_light_playback.png` show
  three populated camera tiles with residential interiors — a staged-looking living room, a
  home office with a cat asleep in a basket, and a balcony with a city skyline — plus a
  standby tile, on-screen device labels (`055a02` on the primary tile, `hlc8`, `v5`,
  `ipc022`), "2.5K" stream badges and, in the playback shot, a `SD 卡` timeline for `12/03`
  (`1 天 · 512 分钟`, 1×/4×/16×, axis 11:00–12:30 with event markers). Whether those labels
  are intentional demo data or real device short-ids is not recorded anywhere in the repo. No
  people are visible, but the scenes, the labels and the recording timeline are **demo data
  whose provenance and consent/licence basis are unknown**. Treat this as an
  unresolved privacy/asset issue: replace them with staged or synthetic captures (or remove
  them) before any public fork release or public CI artifact, and record the provenance of
  whatever replaces them. Do not assume a privacy/model-release review can be skipped.
- `ios_native/Vendor/libgo2rtc.h` is cgo-generated from the MIT engine
  (`ios_native/Vendor/libgo2rtc.h:1-3`) — no extra licence.
- `Packages/CamDeckCore`, `ios_native/`, `macos_native/` are original CamDeck Swift code (MIT).

## 5. Dependency-lock status (licence-relevant)

| File | Status |
|---|---|
| Python | no third-party runtime deps (`server.py:10`: "Zero third-party Python packages required"); `requirements` files: none |
| Rust (fork) | `Cargo.lock` present (163 lines) — fork's own deps, audited separately |
| Go (engine) | upstream `go.mod`/`go.sum` are **not vendored** in this repo; the build clones the pinned commit (`engine_patch/build_engine.py:31-38`, `Dockerfile:20-27`). The engine brings in Go module dependencies whose licences are **not inventoried by upstream** (e.g. `github.com/rs/zerolog`, which is MIT, plus the MISS/crypto transitive set). This is a gap for C02/C10: generate the engine's SBOM from the pinned commit and record it in `THIRD_PARTY_NOTICES.txt` |
| GitHub Actions | `.github/workflows/build-macos.yml` uses `actions/checkout@v4`, `actions/setup-go@v5`, `actions/upload-artifact@v4`, `actions/download-artifact` etc. — **tags, not full commit SHAs**, which violates the fork's own rule (`AGENTS.md`: "Third-party GitHub Actions are pinned by full commit SHA"). The fork must not copy these workflows as-is (C11) |

## 6. Licence risks ranked for the fork

1. **GPL contamination via libmpv/FFmpeg** (highest). Upstream's Windows libmpv comes from
   `shinchiro/mpv-winbuild-cmake`, which is GPL-enabled; the notice even says the
   distribution "as a whole is provided in compliance with the applicable GPL license
   terms". A Rust/Tauri product that ships that DLL inherits the obligation to provide
   corresponding source and full GPL text, and cannot be published under a more restrictive
   EULA. Decide in C04; if mpv is kept, budget for a documented source-offer process, not
   just a notice file.
2. **Missing licence texts / source offer** in the current artifacts (LGPLv3/GPL/Apache/
   OpenSSL). Fix before any fork release: ship `THIRD_PARTY_NOTICES.txt` **plus** a
   `licenses/` directory with the full texts, and a `SOURCE_OFFER.md` if GPL binaries ship.
3. **Engine dependency licences unknown** (Go modules of `AlexxIT/go2rtc@e220416`).
   Generate an SBOM for the exact build; record direct + transitive licences.
4. **Upstream attribution after a rewrite**: MIT requires the notice in "all copies or
   substantial portions". A clean-room Rust rewrite of *behaviour* still keeps the repo's
   upstream history and should keep an `UPSTREAM.md`/notice crediting `lovemelong1/CamDeck`
   and its MIT licence. Do not remove `LICENSE`/`THIRD_PARTY_NOTICES.txt`.
5. **Trademark/branding**: upstream's name is "CamDeck"; the fork must keep the distinct
   product identity (`CamDeck Fork`, own app id) and must not imply Xiaomi/Imilab
   affiliation — already stated in `FORK.md`/`AGENTS.md`.
6. **CI action pinning**: the upstream workflows use major-version tags; copying them would
   violate the fork's pinning invariant (no licence impact, but a supply-chain risk that
   belongs in the same review).
7. **Inherited demo screenshots with unknown provenance** (privacy/asset risk, not a licence
   issue): `docs/screenshots/camdeck_dark_grid.png` and `camdeck_light_playback.png` come
   from upstream `8c53128` and depict furnished residential interiors, a pet, device labels
   and an SD-card playback timeline. Nothing in the repo records where those frames came
   from or that the depicted parties consented to publication. Before any public fork
   release, replace them with staged/synthetic captures (or remove them), record the
   provenance of the new files, and have the privacy review confirm the result. Do not treat
   the screenshots as imagery-free, and do not skip that review on that basis.

## 7. Minimum deliverable for a fork release (checklist)

- [ ] `LICENSE` (MIT, upstream copyright retained) — present.
- [ ] `THIRD_PARTY_NOTICES.txt` regenerated from the **actual** shipped dependency set
      (not copied from upstream).
- [ ] `licenses/` with full texts for every bundled component.
- [ ] `SOURCE_OFFER.md` + tarball location if any GPL/LGPL binary ships.
- [ ] Engine SBOM (Go modules) + Rust SBOM (`cargo metadata`/`cargo-about`).
- [ ] No Qt/PySide/CPython in the fork artifact (removes LGPL/PSF obligations).
- [ ] Own icon/branding; upstream attribution kept.
- [ ] `docs/screenshots/*.png` replaced with staged/synthetic captures or removed; provenance
      recorded and privacy review signed off (upstream inheritance is not consent).

Verification commands used for this document (all exit 0):

```powershell
Get-FileHash LICENSE,THIRD_PARTY_NOTICES.txt -Algorithm SHA256   # == tools.lock.toml (CRLF bytes)
Select-String -Path .agent-local\evidence\C01\portable-x64-v0.4.4-files.tsv -Pattern 'LICENSE|NOTICE'
Select-String -Path static\index.html -Pattern 'https?://' -AllMatches   # only 127.0.0.1:1984 (lines 559/792/927)
Select-String -Path .github\workflows\*.yml -Pattern 'uses:'             # tag refs, not SHAs
git cat-file -s 8c53128:THIRD_PARTY_NOTICES.txt                          # 3384 (LF blob); worktree 3451 (CRLF)
```
