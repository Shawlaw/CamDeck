# Upstream release artifacts — `v0.4.4` (Windows Portable + Setup)

Evidence for the porting baseline. Binaries were **downloaded, hashed and unpacked
statically only**. Nothing from the archives was executed: no `CamDeck.exe`, no
`go2rtc_sd4.exe`, no `python.exe`, no installer, no `libmpv-2.dll` load.

- Baseline tag `v0.4.4` → commit `8c5312809f805c6e5caa08323ac07c88eaab0b14`.
- Downloaded to `.agent-local/evidence/C01/assets/` (gitignored).
- Local working copies: `.agent-local/evidence/C01/unpack/`.
- Full 97-entry file listing is reproduced in §5.

---

## 1. Release inventory (GitHub API, `gh api repos/lovemelong1/CamDeck/releases`)

10 published releases, none draft, none prerelease. At the time of this analysis the newest
was **`v0.4.6`** (published `2026-12-07T05:25:06Z`); `v0.4.5` (`2026-12-07T05:08:32Z`) and
`v0.4.4` (`2026-12-06T17:27:53Z`) appeared within hours of each other. The fork baseline
stays **`v0.4.4`** (`docs/fork/BASELINE.md`, `tools.lock.toml`) — the later releases are not
part of the baseline and are out of scope for C01 (see [unconfirmed.md](unconfirmed.md) U19).

| Release | Published (UTC) | Assets |
|---|---|---|
| `v0.4.6` | 2026-12-07T05:25:06Z | macOS-arm64.dmg, Win10-x64 Portable/Setup, Win10-x86 Portable/Setup, SHA256SUMS.txt |
| `v0.4.5` | 2026-12-07T05:08:32Z | same 6 |
| `v0.4.4` | 2026-12-06T17:27:53Z | same 6 (**baseline**) |
| `v0.4.3` | 2026-12-06T14:01:38Z | same 6 |
| `v0.4.2` | 2026-12-06T10:54:39Z | same 6 |
| `v0.4.1` | 2026-12-06T06:21:49Z | same 6 |
| `v0.4.0` | 2026-12-06T05:20:19Z | same 6 |
| `v0.3.0` | 2026-12-04T16:29:41Z | macOS-arm64.dmg, Win10-x64 Portable/Setup, SHA256SUMS.txt |
| `v0.2.0` | 2026-12-04T07:35:25Z | same 4 |
| `v0.1.0` | 2026-12-03T04:25:18Z | same 4 |

No iOS artifact exists in any release. No source tarball is attached; GitHub's generated
source archives are the only source distribution. Note the churn: upstream shipped 10
releases in 5 days, so "latest" is a moving target — always resolve by tag/SHA.

## 2. `v0.4.4` assets: names, sizes, SHA-256

GitHub now reports a server-side `digest` per asset; the values below are from the API and
were re-verified locally where noted.

| Asset | Size (B) | GitHub `digest` (sha256) | Downloads | Local verification |
|---|---:|---|---:|---|
| `CamDeck-0.4.4-Win10-x64-Portable.zip` | 85444988 | `2a2c5881f0437438a7be7bedd51f9c77efb8543966ebddb03b8ab6915a5d1880` | 25 | **downloaded + hashed: identical** |
| `CamDeck-0.4.4-Win10-x64-Setup.exe` | 63632015 | `3a2956c3ca54c34409f89f4d1367bd2b11ee815eeca9107388c5780bc15074e3` | 39 | **downloaded + hashed: identical**; Authenticode = `NotSigned` (§3) |
| `CamDeck-0.4.4-Win10-x86-Portable.zip` | 73149587 | `8b6c641a10bd206e3fe89762c63ed57440bf556566e0e417cac1678d0246e9f9` | 3 | not downloaded |
| `CamDeck-0.4.4-Win10-x86-Setup.exe` | 55248769 | `a3112b8664eb25bff91ae7d998e980fe76cd3733b1c729cd55e241283478d50e` | 3 | not downloaded |
| `CamDeck-0.4.4-macOS-arm64.dmg` | 79748461 | `5bfa8ef7bc8f1ee9b0eeb9605dc7309585194c6aee25cb046abda2da050833da` | 18 | not downloaded |
| `SHA256SUMS.txt` | 502 | `672dd7f72b2dc2d1c8c0fff114587c6dcacdcec6438ece22936a1de7550f275a` | 15 | downloaded |

`SHA256SUMS.txt` (v0.4.4) content is exactly the five artifact hashes above, in that
order:

```
3a2956c3…  CamDeck-0.4.4-Win10-x64-Setup.exe
2a2c5881…  CamDeck-0.4.4-Win10-x64-Portable.zip
a3112b86…  CamDeck-0.4.4-Win10-x86-Setup.exe
8b6c641a…  CamDeck-0.4.4-Win10-x86-Portable.zip
5bfa8ef7…  CamDeck-0.4.4-macOS-arm64.dmg
```

## 3. Local download + hash verification (commands, exit codes)

```powershell
# Portable (85.4 MB) — gh release download stalled at 0 B, curl worked:
curl.exe -L --fail --retry 3 --connect-timeout 20 --max-time 900 `
  -o .agent-local\evidence\C01\assets\CamDeck-0.4.4-Win10-x64-Portable.zip `
  https://github.com/lovemelong1/CamDeck/releases/download/v0.4.4/CamDeck-0.4.4-Win10-x64-Portable.zip
# -> http=200 size=85444988 time=304.19s, exit 0

(Get-FileHash .agent-local\evidence\C01\assets\CamDeck-0.4.4-Win10-x64-Portable.zip -Algorithm SHA256).Hash
# -> 2a2c5881f0437438a7be7bedd51f9c77efb8543966ebddb03b8ab6915a5d1880
# -> equals the GitHub API digest AND the line in SHA256SUMS.txt  (match = True)
```

The `gh release download` attempt is recorded honestly: it created a 0-byte file and hung
for >4 minutes (no output, still "running" when cancelled). `curl` with `--retry` was used
instead; both point at the same release asset URL.

Static unpack (no execution):

```powershell
Add-Type -AssemblyName System.IO.Compression.FileSystem
$a = [System.IO.Compression.ZipFile]::OpenRead($zip)   # entries=97
Expand-Archive -LiteralPath $zip -DestinationPath .agent-local\evidence\C01\unpack -Force
Get-AuthenticodeSignature .agent-local\evidence\C01\assets\CamDeck-0.4.4-Win10-x64-Setup.exe
```

Inspection of the downloaded binaries used only file-format readers
(`System.IO.Compression`, `Get-AuthenticodeSignature`, PE header reads). No `Start-Process`,
no `&`, no `python`, no DLL load.

### Authenticode (static read of the PE security directory, nothing executed)

| Binary | Source | `Get-AuthenticodeSignature` |
|---|---|---|
| `CamDeck-0.4.4-Win10-x64-Setup.exe` | released asset | `NotSigned` (no signer certificate) |
| `CamDeck.exe` (portable launcher) | inside Portable.zip | `NotSigned` |
| `bin/go2rtc_sd4.exe` (patched engine) | inside Portable.zip | `NotSigned` |

Conclusion: **upstream Windows artifacts are unsigned.** SmartScreen/AV reputation for a
fork build cannot be inherited; the fork needs its own signing story (C11) before any public
release. (This is a read of the file, not an execution.)

`Setup.exe` local hash verification:

```powershell
curl.exe -sS -L --fail --retry 3 -o .agent-local\evidence\C01\assets\CamDeck-0.4.4-Win10-x64-Setup.exe `
  https://github.com/lovemelong1/CamDeck/releases/download/v0.4.4/CamDeck-0.4.4-Win10-x64-Setup.exe
# -> http=200 size=63632015, exit 0

$h = (Get-FileHash ...\CamDeck-0.4.4-Win10-x64-Setup.exe -Algorithm SHA256).Hash.ToLower()
# 3a2956c3ca54c34409f89f4d1367bd2b11ee815eeca9107388c5780bc15074e3  (size 63 632 015)
# == GitHub API digest == SHA256SUMS.txt line 1  -> match = True
```

## 4. Payload breakdown (x64 Portable, 97 files, 213 510 880 B uncompressed)

| Section | Files | Uncompressed B | Share | Contents |
|---|---:|---:|---:|---|
| `bin/` | 3 | 144921528 | 67.9 % | `libmpv-2.dll` 121 789 952 B; `go2rtc_sd4.exe` 21 402 112 B; `fallback/vulkan-1.dll` 1 729 464 B |
| `runtime/` | 75 | 67160759 | 31.5 % | CPython 3.12 embeddable (`python312.dll` 6.9 MB, `python312.zip` 3.8 MB, stdlib DLLs) + trimmed PySide6/shiboken (`Qt6Core` 10.5 MB, `Qt6Gui` 9.7 MB, `Qt6Widgets` 6.5 MB, pyds, plugins) |
| root | 13 | 699597 | 0.3 % | `CamDeck.exe` (93 787 B launcher), **6** Python sources, `device_profiles.json`, README/LICENSE/NOTICES, 2 `.bat` |
| `assets/` | 5 | 647624 | 0.3 % | icons/logo (zero runtime dependency — the UI draws vector icons) |
| `static/` | 1 | 81372 | 0.0 % | `index.html` (Web UI, unused by the Qt desktop app) |

Payload vs CamDeck's own code: **the six CamDeck root `.py` files total 577 616 B = 0.27 %
of the unpacked payload**; including the 11 bundled PySide6/shiboken helper `.py` files
(47 315 B) the archive's 17 `.py` files total 624 931 B = 0.29 %. CamDeck's own Python is
therefore 0.27 % of what ships, while third-party binaries are 212.0 MB (99.3 %).
Compressed archive: 85 444 988 B (2.5× compression, dominated by `libmpv-2.dll` at
47 250 483 B compressed).

Summed file list for the 577 616 B figure (root `.py` only, from the archive's central
directory):

| Root `.py` file | Uncompressed B |
|---|---:|
| `desktop_app.py` | 419576 |
| `server.py` | 88971 |
| `mpv_player.py` | 30093 |
| `micloud.py` | 26892 |
| `qt_compat.py` | 11192 |
| `stop_service.py` | 892 |
| **sum (6 files)** | **577616** |

Candidate size-budget facts for C04: the smallest plausible Rust/Tauri package cannot
include `libmpv-2.dll` (121.8 MB) unless it keeps mpv; a WebView2 + sidecar build would
start around the engine binary size (`go2rtc_sd4.exe` 21.4 MB, `-trimpath -ldflags=-s -w`,
`CGO_ENABLED=0`) plus the Tauri runtime.

### Root files in the archive

| File | Uncompressed B | Note |
|---|---:|---|
| `desktop_app.py` | 419576 | byte-identical to git blob `v0.4.4:desktop_app.py` |
| `server.py` | 88971 | byte-identical to git blob (LF; note: HEAD `server.py` is 116 975 B because of the later NAS commit) |
| `micloud.py` | 26892 | byte-identical to git blob |
| `mpv_player.py` | 30093 | byte-identical to git blob |
| `qt_compat.py` | 11192 | byte-identical to git blob |
| `CamDeck.exe` | 93787 | NSIS-compiled portable launcher (`installer/camdeck_launcher.nsi`) |
| `device_profiles.json` | 10894 | byte-identical to git blob |
| `README.md` | 12267 | byte-identical to git blob |
| `THIRD_PARTY_NOTICES.txt` | 3384 | byte-identical to git blob |
| `LICENSE` | 1077 | byte-identical to git blob |
| `stop_service.py`, `start_win.bat`, `Launch_CamDeck.bat` | 892 / 484 / 88 | launch helpers |

**Provenance check (important):** for 10 shipped source/config/notice files the archive
content hashes to the same *git blob* SHA-1 as tag `v0.4.4`, i.e. the shipped Python is
exactly the tagged source, and the size difference vs the checked-out worktree is only
CRLF↔LF. Verified with:

```powershell
# git blob sha of the file as shipped:
#   "blob <len>\0" + bytes -> SHA1   compared with: git rev-parse v0.4.4:<file>
# all 10 -> same = True
```

## 5. Per-file listing (static unpack, 97 entries)

Columns: index, path relative to `CamDeck-0.4.4-Win10-x64/`, uncompressed bytes, compressed
bytes (from the central directory). Source data:
`.agent-local/evidence/C01/portable-x64-v0.4.4-files.tsv`.

| # | Path (relative to `CamDeck-0.4.4-Win10-x64/`) | Uncompressed B | Compressed B |
|---:|---|---:|---:|
| 1 | `assets/app_icon_ios.png` | 167550 | 162520 |
| 2 | `assets/app_icon.png` | 328790 | 324430 |
| 3 | `assets/app.ico` | 54686 | 54546 |
| 4 | `assets/logo.png` | 94028 | 93440 |
| 5 | `assets/logo.svg` | 2570 | 664 |
| 6 | `bin/fallback/vulkan-1.dll` | 1729464 | 471626 |
| 7 | `bin/go2rtc_sd4.exe` | 21402112 | 8364858 |
| 8 | `bin/libmpv-2.dll` | 121789952 | 47250483 |
| 9 | `CamDeck.exe` | 93787 | 78749 |
| 10 | `desktop_app.py` | 419576 | 88628 |
| 11 | `device_profiles.json` | 10894 | 608 |
| 12 | `Launch_CamDeck.bat` | 88 | 73 |
| 13 | `LICENSE` | 1077 | 635 |
| 14 | `micloud.py` | 26892 | 7335 |
| 15 | `mpv_player.py` | 30093 | 7908 |
| 16 | `qt_compat.py` | 11192 | 3180 |
| 17 | `README.md` | 12267 | 6012 |
| 18 | `runtime/python/_asyncio.pyd` | 74096 | 34003 |
| 19 | `runtime/python/_bz2.pyd` | 86896 | 46630 |
| 20 | `runtime/python/_ctypes.pyd` | 127480 | 59527 |
| 21 | `runtime/python/_decimal.pyd` | 262000 | 125532 |
| 22 | `runtime/python/_elementtree.pyd` | 135160 | 61872 |
| 23 | `runtime/python/_hashlib.pyd` | 68976 | 31473 |
| 24 | `runtime/python/_lzma.pyd` | 161136 | 89887 |
| 25 | `runtime/python/_msi.pyd` | 46584 | 23295 |
| 26 | `runtime/python/_multiprocessing.pyd` | 37368 | 20484 |
| 27 | `runtime/python/_overlapped.pyd` | 57336 | 28553 |
| 28 | `runtime/python/_queue.pyd` | 33784 | 18898 |
| 29 | `runtime/python/_socket.pyd` | 85496 | 40946 |
| 30 | `runtime/python/_sqlite3.pyd` | 126184 | 59073 |
| 31 | `runtime/python/_ssl.pyd` | 179432 | 71850 |
| 32 | `runtime/python/_uuid.pyd` | 27128 | 15665 |
| 33 | `runtime/python/_wmi.pyd` | 40304 | 22105 |
| 34 | `runtime/python/_zoneinfo.pyd` | 49656 | 26999 |
| 35 | `runtime/python/Lib/site-packages/PySide6/__init__.py` | 6418 | 2513 |
| 36 | `runtime/python/Lib/site-packages/PySide6/_config.py` | 879 | 527 |
| 37 | `runtime/python/Lib/site-packages/PySide6/_git_pyside_version.py` | 739 | 403 |
| 38 | `runtime/python/Lib/site-packages/PySide6/msvcp140_1.dll` | 27448 | 14878 |
| 39 | `runtime/python/Lib/site-packages/PySide6/msvcp140_2.dll` | 271672 | 107259 |
| 40 | `runtime/python/Lib/site-packages/PySide6/msvcp140_codecvt_ids.dll` | 23352 | 13478 |
| 41 | `runtime/python/Lib/site-packages/PySide6/msvcp140.dll` | 549176 | 180602 |
| 42 | `runtime/python/Lib/site-packages/PySide6/plugins/imageformats/qgif.dll` | 48440 | 25918 |
| 43 | `runtime/python/Lib/site-packages/PySide6/plugins/imageformats/qico.dll` | 47416 | 24712 |
| 44 | `runtime/python/Lib/site-packages/PySide6/plugins/imageformats/qjpeg.dll` | 592696 | 200277 |
| 45 | `runtime/python/Lib/site-packages/PySide6/plugins/imageformats/qwebp.dll` | 566072 | 276462 |
| 46 | `runtime/python/Lib/site-packages/PySide6/plugins/platforms/qwindows.dll` | 1001784 | 432060 |
| 47 | `runtime/python/Lib/site-packages/PySide6/plugins/styles/qmodernwindowsstyle.dll` | 241464 | 111389 |
| 48 | `runtime/python/Lib/site-packages/PySide6/pyside6.abi3.dll` | 262968 | 119231 |
| 49 | `runtime/python/Lib/site-packages/PySide6/qt.conf` | 40 | 35 |
| 50 | `runtime/python/Lib/site-packages/PySide6/Qt6Core.dll` | 10472760 | 3700732 |
| 51 | `runtime/python/Lib/site-packages/PySide6/Qt6Gui.dll` | 9683256 | 4283481 |
| 52 | `runtime/python/Lib/site-packages/PySide6/Qt6Widgets.dll` | 6520120 | 2931476 |
| 53 | `runtime/python/Lib/site-packages/PySide6/QtCore.pyd` | 3521336 | 1220089 |
| 54 | `runtime/python/Lib/site-packages/PySide6/QtGui.pyd` | 3936056 | 1367258 |
| 55 | `runtime/python/Lib/site-packages/PySide6/QtWidgets.pyd` | 4911416 | 1523205 |
| 56 | `runtime/python/Lib/site-packages/PySide6/support/__init__.py` | 230 | 168 |
| 57 | `runtime/python/Lib/site-packages/PySide6/support/auto_property_helper.py` | 24324 | 6623 |
| 58 | `runtime/python/Lib/site-packages/PySide6/support/deprecated.py` | 624 | 388 |
| 59 | `runtime/python/Lib/site-packages/PySide6/support/generate_pyi.py` | 3889 | 1570 |
| 60 | `runtime/python/Lib/site-packages/PySide6/support/qml_component_helper.py` | 8609 | 2695 |
| 61 | `runtime/python/Lib/site-packages/PySide6/vcruntime140_1.dll` | 41272 | 23259 |
| 62 | `runtime/python/Lib/site-packages/PySide6/vcruntime140.dll` | 116024 | 57210 |
| 63 | `runtime/python/Lib/site-packages/shiboken6/__init__.py` | 697 | 372 |
| 64 | `runtime/python/Lib/site-packages/shiboken6/_config.py` | 193 | 143 |
| 65 | `runtime/python/Lib/site-packages/shiboken6/_git_shiboken_module_version.py` | 713 | 393 |
| 66 | `runtime/python/Lib/site-packages/shiboken6/concrt140.dll` | 315704 | 140490 |
| 67 | `runtime/python/Lib/site-packages/shiboken6/msvcp140_1.dll` | 27448 | 14878 |
| 68 | `runtime/python/Lib/site-packages/shiboken6/msvcp140_2.dll` | 271672 | 107255 |
| 69 | `runtime/python/Lib/site-packages/shiboken6/msvcp140_codecvt_ids.dll` | 23352 | 13477 |
| 70 | `runtime/python/Lib/site-packages/shiboken6/msvcp140.dll` | 549176 | 180604 |
| 71 | `runtime/python/Lib/site-packages/shiboken6/Shiboken.pyd` | 33080 | 18083 |
| 72 | `runtime/python/Lib/site-packages/shiboken6/shiboken6.abi3.dll` | 399672 | 193183 |
| 73 | `runtime/python/Lib/site-packages/shiboken6/vcruntime140_1.dll` | 41272 | 23255 |
| 74 | `runtime/python/Lib/site-packages/shiboken6/vcruntime140.dll` | 116024 | 57209 |
| 75 | `runtime/python/libcrypto-3.dll` | 5231472 | 1856003 |
| 76 | `runtime/python/libffi-8.dll` | 39696 | 23189 |
| 77 | `runtime/python/libssl-3.dll` | 794992 | 283336 |
| 78 | `runtime/python/LICENSE.txt` | 36874 | 10236 |
| 79 | `runtime/python/pyexpat.pyd` | 205304 | 99615 |
| 80 | `runtime/python/python.cat` | 574231 | 185178 |
| 81 | `runtime/python/python.exe` | 104952 | 54648 |
| 82 | `runtime/python/python3.dll` | 70376 | 24159 |
| 83 | `runtime/python/python312._pth` | 57 | 54 |
| 84 | `runtime/python/python312.dll` | 6945272 | 2548444 |
| 85 | `runtime/python/python312.zip` | 3835482 | 3786341 |
| 86 | `runtime/python/pythonw.exe` | 104304 | 53243 |
| 87 | `runtime/python/select.pyd` | 33136 | 18843 |
| 88 | `runtime/python/sqlite3.dll` | 1583608 | 845617 |
| 89 | `runtime/python/unicodedata.pyd` | 1140592 | 419256 |
| 90 | `runtime/python/vcruntime140_1.dll` | 49776 | 26373 |
| 91 | `runtime/python/vcruntime140.dll` | 120400 | 59644 |
| 92 | `runtime/python/winsound.pyd` | 31736 | 17723 |
| 93 | `server.py` | 88971 | 21356 |
| 94 | `start_win.bat` | 484 | 317 |
| 95 | `static/index.html` | 81372 | 20291 |
| 96 | `stop_service.py` | 892 | 527 |
| 97 | `THIRD_PARTY_NOTICES.txt` | 3384 | 1460 |

## 6. What is *not* verified

| Item | Status | Evidence needed |
|---|---|---|
| x64 `Setup.exe` NSIS payload file list | downloaded, hashed and Authenticode-checked, but the **inner payload is LZMA-compressed by NSIS**, so a per-file table would need an NSIS/LZMA extractor (7-Zip `7z l`). Not done here — `7z` is not part of the pinned toolchain. | `7z l` / `nsisunz` output |
| Win32 x86 Portable/Setup | not downloaded (55–73 MB each) | hash + listing as in §2–§5 |
| macOS DMG internal layout | not downloaded (79.7 MB) | `hdiutil attach` on macOS or `7z l` |
| macOS code signature / notarisation | not verified | `codesign -dv --verbose=4`, `spctl -a -vv`, `xcrun stapler validate` |
| Windows Authenticode on `Setup.exe`/`CamDeck.exe`/`go2rtc_sd4.exe` | recorded from `Get-AuthenticodeSignature` (see §7) | — |
| GHCR `ghcr.io/lovemelong1/camdeck` image digest / SBOM | not pulled | `docker buildx imagetools inspect`, `docker sbom` |
| Reproducibility of `go2rtc_sd4.exe` | **not** proven: upstream ships the binary, the patch is public but the exact Go toolchain/`-buildvcs` state is not recorded in the release | rebuild with `engine_patch/build_engine.py --target win` on a pinned Go and compare SHA-256 (C02) |

## 7. Observations relevant to the fork

1. **No signing pipeline is visible upstream.** Nothing in `.github/workflows/` signs
   Windows binaries or notarises the DMG; `build_mac_app.py` has minOS/codesign *checks*
   (`build_mac_app.py:564-600`) but no Developer ID signing step, and the Windows build
   only compiles NSIS. The fork must not inherit an "it's signed" assumption. (See
   [unconfirmed.md](unconfirmed.md) U6.)
2. **The release is not reproducible from the repo alone**: the engine binary
   (`go2rtc_sd4.exe`) and `libmpv-2.dll` are build inputs fetched from third parties
   (`build_win10_installer.py:305-316` for mpv; `engine_patch/build_engine.py` for go2rtc),
   and neither is hash-pinned in the repo. `tools.lock.toml` pins only the *patch* assets.
3. **Version string drift already exists upstream**: `installer/imicamera_win10.nsi:13`
   defaults `APP_VERSION` to `"0.4.3"` while the python builders pass `0.4.4`
   (`build_win10_installer.py:34`), so the NSIS default is stale. Cosmetic, but it means
   "the version written by the installer" is only correct because the caller overrides it.
4. The Portable archive ships `static/index.html` and the full Python server although the
   desktop app never uses the web server — dead weight for the desktop artifact and a
   second code path that must not be ported into the Tauri app.
