#!/usr/bin/env python3
"""
Build self-contained Windows 10/11 (64-bit) Native Desktop Installer (.exe)
and Portable (.zip) for ImiCamera Viewer 64-bit (Qt6 + libmpv + go2rtc).

Bundles:
  - Official Python 3.12.10 64-bit Windows embeddable runtime
  - Official PySide6 (Qt6Core/Gui/Widgets) + shiboken6 Win64 native runtime
  - Official libmpv-2.dll (64-bit FFmpeg + D3D11/DXVA2 GPU H.265/4K decoder)
  - Official go2rtc.exe (64-bit Xiaomi MISS/CS2/TUTK P2P stream engine)
  - Native desktop app (desktop_app.py + mpv_player.py + micloud.py + server.py)
"""

from __future__ import annotations

import ast
import hashlib
import shutil
import struct
import subprocess
import sys
import urllib.request
import zipfile
from pathlib import Path
from typing import Set

APP_VERSION = "0.3.0"
PYTHON_VER = "3.12.10"
PYTHON_EMBED_ZIP = f"python-{PYTHON_VER}-embed-amd64.zip"
PYTHON_EMBED_URL = f"https://www.python.org/ftp/python/{PYTHON_VER}/{PYTHON_EMBED_ZIP}"

ROOT = Path(__file__).resolve().parent
BUILD_DIR = ROOT / "build"
CACHE_DIR = BUILD_DIR / "cache"
WHEELS_DIR = CACHE_DIR / "wheels"
MPV_CACHE_DIR = CACHE_DIR / "mpv"
STAGE_DIR = BUILD_DIR / "stage_win64"
DIST_DIR = ROOT / "dist"
INSTALLER_DIR = ROOT / "installer"

WIN_PY312_BUILTINS = {
    "__future__", "_abc", "_ast", "_bisect", "_codecs", "_collections", "_csv",
    "_datetime", "_functools", "_heapq", "_imp", "_io", "_json", "_locale",
    "_md5", "_operator", "_pickle", "_random", "_sha1", "_sha2", "_sha3",
    "_signal", "_sre", "_stat", "_string", "_struct", "_thread", "_tokenize",
    "_tracemalloc", "_warnings", "_weakref", "_winapi", "array", "atexit",
    "binascii", "builtins", "cmath", "errno", "faulthandler", "gc", "itertools",
    "marshal", "math", "mmap", "msvcrt", "nt", "sys", "time", "winreg", "zlib",
}

# Minimal exact set of PySide6 files required for Qt6 Widgets desktop GUI
PYSIDE6_KEEP_EXACT = {
    "PySide6/__init__.py",
    "PySide6/_config.py",
    "PySide6/_git_pyside_version.py",
    "PySide6/pyside6.abi3.dll",
    "PySide6/Qt6Core.dll",
    "PySide6/Qt6Gui.dll",
    "PySide6/Qt6Widgets.dll",
    "PySide6/QtCore.pyd",
    "PySide6/QtGui.pyd",
    "PySide6/QtWidgets.pyd",
    "PySide6/msvcp140.dll",
    "PySide6/msvcp140_1.dll",
    "PySide6/msvcp140_2.dll",
    "PySide6/msvcp140_codecvt_ids.dll",
    "PySide6/vcruntime140.dll",
    "PySide6/vcruntime140_1.dll",
    "PySide6/plugins/platforms/qwindows.dll",
    "PySide6/plugins/styles/qmodernwindowsstyle.dll",
    "PySide6/plugins/imageformats/qjpeg.dll",
    "PySide6/plugins/imageformats/qico.dll",
    "PySide6/plugins/imageformats/qgif.dll",
    "PySide6/plugins/imageformats/qwebp.dll",
}

PYSIDE6_KEEP_PREFIXES = (
    "PySide6/support/",
)

SHIBOKEN6_KEEP_EXACT = {
    "shiboken6/__init__.py",
    "shiboken6/_config.py",
    "shiboken6/_git_shiboken_module_version.py",
    "shiboken6/Shiboken.pyd",
    "shiboken6/shiboken6.abi3.dll",
    "shiboken6/msvcp140.dll",
    "shiboken6/msvcp140_1.dll",
    "shiboken6/msvcp140_2.dll",
    "shiboken6/msvcp140_codecvt_ids.dll",
    "shiboken6/vcruntime140.dll",
    "shiboken6/vcruntime140_1.dll",
    "shiboken6/concrt140.dll",
}

WINDOWS_SYSTEM_DLL_PREFIXES = (
    "api-ms-", "ext-ms-", "kernel32", "user32", "gdi32", "shell32", "ole32",
    "oleaut32", "advapi32", "ucrtbase", "ws2_32", "dwmapi", "uxtheme", "imm32",
    "comdlg32", "winmm", "shlwapi", "netapi32", "userenv", "version", "mpr",
    "authz", "setupapi", "wtsapi32", "d3d", "dxgi", "dwrite", "d2d1", "shcore",
    "cfgmgr32", "powrprof", "crypt32", "bcrypt", "secur32", "ncrypt", "ntdll",
    "rpcrt4", "comctl32", "uiautomationcore", "icuuc", "mscms", "avrt",
    "opengl32", "wldap32", "avicap32", "iphlpapi", "normaliz", "vulkan-1",
)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def get_pe_imports(data: bytes) -> list[str]:
    if data[:2] != b"MZ":
        return []
    pe_off = struct.unpack_from("<I", data, 0x3C)[0]
    if data[pe_off:pe_off + 4] != b"PE\0\0":
        return []
    num_sec = struct.unpack_from("<H", data, pe_off + 6)[0]
    opt_size = struct.unpack_from("<H", data, pe_off + 20)[0]
    opt_off = pe_off + 24
    magic = struct.unpack_from("<H", data, opt_off)[0]
    imp_rva = struct.unpack_from("<I", data, opt_off + (120 if magic == 0x20B else 104))[0]
    if imp_rva == 0:
        return []
    sec_off = opt_off + opt_size
    secs = []
    for i in range(num_sec):
        s = sec_off + i * 40
        vsize, va, rsize, roff = struct.unpack_from("<IIII", data, s + 8)
        secs.append((va, max(vsize, rsize), roff))

    def rva_to_off(rva: int):
        for va, sz, roff in secs:
            if va <= rva < va + sz:
                return roff + (rva - va)
        return None

    off = rva_to_off(imp_rva)
    dlls = []
    while off is not None:
        _, _, _, name_rva, _ = struct.unpack_from("<IIIII", data, off)
        if name_rva == 0:
            break
        noff = rva_to_off(name_rva)
        end = data.find(b"\0", noff)
        dlls.append(data[noff:end].decode("ascii", errors="ignore"))
        off += 20
    return dlls


def ensure_icon() -> None:
    ico = ROOT / "assets" / "app.ico"
    if not ico.exists():
        print("[1/6] Generating multi-resolution Windows app icon ...")
        subprocess.run([sys.executable, str(INSTALLER_DIR / "generate_icon.py")], check=True)
    else:
        print(f"[1/6] Using existing icon: {ico}")


def ensure_python_embed() -> Path:
    CACHE_DIR.mkdir(parents=True, exist_ok=True)
    cached = CACHE_DIR / PYTHON_EMBED_ZIP
    if not cached.exists():
        print(f"[2/6] Downloading {PYTHON_EMBED_URL} ...")
        urllib.request.urlretrieve(PYTHON_EMBED_URL, cached)
    else:
        print(f"[2/6] Using cached Python embeddable runtime: {cached}")
    return cached


def ensure_libmpv() -> Path:
    dll = MPV_CACHE_DIR / "libmpv-2.dll"
    if dll.exists():
        print(f"[3/6] Using cached libmpv-2.dll: {dll}")
        return dll
    arc = CACHE_DIR / "mpv-dev-x86_64.7z"
    if not arc.exists():
        raise RuntimeError(f"Missing {arc}; download mpv-dev-x86_64.7z first.")
    MPV_CACHE_DIR.mkdir(parents=True, exist_ok=True)
    subprocess.run(["tar", "-xf", str(arc), "-C", str(MPV_CACHE_DIR), "libmpv-2.dll"], check=True)
    if not dll.exists():
        raise RuntimeError("Failed to extract libmpv-2.dll")
    return dll


def extract_trimmed_qt(site_packages: Path) -> None:
    pyside_whls = sorted(WHEELS_DIR.glob("pyside6_essentials-*win_amd64.whl"))
    shiboken_whls = sorted(WHEELS_DIR.glob("shiboken6-*win_amd64.whl"))
    if not pyside_whls or not shiboken_whls:
        raise RuntimeError(
            "Missing PySide6-Essentials / shiboken6 Windows wheels in build/cache/wheels/. "
            "Run: pip download --dest build/cache/wheels --platform win_amd64 --python-version 312 --only-binary=:all: PySide6-Essentials"
        )

    site_packages.mkdir(parents=True, exist_ok=True)

    with zipfile.ZipFile(shiboken_whls[-1], "r") as zf:
        for name in zf.namelist():
            if name in SHIBOKEN6_KEEP_EXACT:
                target = site_packages / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(zf.read(name))

    with zipfile.ZipFile(pyside_whls[-1], "r") as zf:
        for name in zf.namelist():
            if name.endswith("/") or "__pycache__" in name:
                continue
            if name in PYSIDE6_KEEP_EXACT or name.startswith(PYSIDE6_KEEP_PREFIXES):
                target = site_packages / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(zf.read(name))

    # Write qt.conf so Qt6 always resolves plugins cleanly inside embedded Python
    qt_conf = site_packages / "PySide6" / "qt.conf"
    qt_conf.write_text("[Paths]\r\nPrefix = .\r\nPlugins = plugins\r\n", encoding="utf-8")


def verify_staged_payload(stage_dir: Path) -> None:
    py_dir = stage_dir / "runtime" / "python"
    site_packages = py_dir / "Lib" / "site-packages"
    stdlib_zip = py_dir / "python312.zip"
    if not stdlib_zip.exists():
        raise RuntimeError(f"Missing {stdlib_zip}")

    # 1. Verify all Python imports across app files
    zip_mods: Set[str] = set()
    with zipfile.ZipFile(stdlib_zip, "r") as zf:
        for name in zf.namelist():
            top = name.split("/")[0]
            if top.endswith(".pyc"):
                zip_mods.add(top[:-4])
            elif top.endswith(".py"):
                zip_mods.add(top[:-3])
            else:
                zip_mods.add(top)

    pyd_mods = {p.stem for p in py_dir.glob("*.pyd")}
    sp_mods = {p.name for p in site_packages.iterdir() if p.is_dir()}
    local_mods = {p.stem for p in stage_dir.glob("*.py")}
    available = WIN_PY312_BUILTINS | zip_mods | pyd_mods | sp_mods | local_mods

    missing = set()
    for py_file in (
        stage_dir / "desktop_app.py",
        stage_dir / "mpv_player.py",
        stage_dir / "server.py",
        stage_dir / "micloud.py",
        stage_dir / "stop_service.py",
    ):
        tree = ast.parse(py_file.read_text(encoding="utf-8"), filename=str(py_file))
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                for alias in node.names:
                    top = alias.name.split(".")[0]
                    if top not in available:
                        missing.add((py_file.name, top))
            elif isinstance(node, ast.ImportFrom) and node.module:
                top = node.module.split(".")[0]
                if top not in available:
                    missing.add((py_file.name, top))

    if missing:
        raise RuntimeError(f"Missing Python modules in staged runtime: {sorted(missing)}")

    # 2. Verify all non-system PE DLL dependencies for Qt6 & libmpv
    staged_dlls = {p.name.lower() for p in stage_dir.rglob("*.dll")}
    missing_dlls = set()
    for check_file in list((site_packages / "PySide6").rglob("*.pyd")) + list((site_packages / "PySide6").rglob("*.dll")) + [stage_dir / "bin" / "libmpv-2.dll"]:
        for imp in get_pe_imports(check_file.read_bytes()):
            low = imp.lower()
            if low in staged_dlls:
                continue
            if any(low.startswith(p) for p in WINDOWS_SYSTEM_DLL_PREFIXES):
                continue
            missing_dlls.add((check_file.name, imp))

    if missing_dlls:
        raise RuntimeError(f"Missing DLL dependencies in staged package: {sorted(missing_dlls)}")

    print("[verify] All Python imports AND PE DLL dependencies verified 100%!")


def stage_payload(py_zip: Path, libmpv_dll: Path) -> None:
    print("[4/6] Staging native Windows 64-bit payload (Qt6 + libmpv + go2rtc) ...")
    go2rtc_exe = ROOT / "bin" / "go2rtc_sd4.exe"
    if not go2rtc_exe.exists():
        raise RuntimeError(
            f"Missing patched Windows engine binary (build via engine_patch/build_engine.py --target win): {go2rtc_exe}"
        )

    if STAGE_DIR.exists():
        shutil.rmtree(STAGE_DIR)
    STAGE_DIR.mkdir(parents=True, exist_ok=True)

    for fname in (
        "desktop_app.py",
        "mpv_player.py",
        "server.py",
        "micloud.py",
        "stop_service.py",
        "device_profiles.json",
        "start_win.bat",
        "README.md",
        "LICENSE",
        "THIRD_PARTY_NOTICES.txt",
    ):
        shutil.copy2(ROOT / fname, STAGE_DIR / fname)

    bat_path = STAGE_DIR / "start_win.bat"
    bat_text = bat_path.read_text(encoding="utf-8").replace("\r\n", "\n").replace("\n", "\r\n")
    bat_path.write_text(bat_text, encoding="utf-8")

    shutil.copytree(ROOT / "static", STAGE_DIR / "static")
    shutil.copytree(ROOT / "assets", STAGE_DIR / "assets", ignore=shutil.ignore_patterns("logos"))
    camdeck_ui_dst = STAGE_DIR / "camdeck_ui"
    if (ROOT / "camdeck_ui").is_dir():
        shutil.copytree(ROOT / "camdeck_ui", camdeck_ui_dst, ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
    else:
        camdeck_ui_dst.mkdir(parents=True, exist_ok=True)
    (STAGE_DIR / "bin").mkdir(parents=True, exist_ok=True)
    shutil.copy2(go2rtc_exe, STAGE_DIR / "bin" / go2rtc_exe.name)
    shutil.copy2(libmpv_dll, STAGE_DIR / "bin" / "libmpv-2.dll")

    py_dir = STAGE_DIR / "runtime" / "python"
    py_dir.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(py_zip, "r") as zf:
        zf.extractall(py_dir)

    # Extract trimmed PySide6 + shiboken6 into embedded site-packages
    site_packages = py_dir / "Lib" / "site-packages"
    extract_trimmed_qt(site_packages)

    # Configure python312._pth to include stdlib, runtime, site-packages, and $INSTDIR
    pth_file = py_dir / "python312._pth"
    pth_file.write_text("python312.zip\r\n.\r\nLib\\site-packages\r\n..\\..\r\nimport site\r\n", encoding="utf-8")

    verify_staged_payload(STAGE_DIR)


def build_nsis_installer() -> Path:
    print("[5/6] Compiling Native Windows 10 x64 Setup (.exe) via NSIS ...")
    makensis = shutil.which("makensis")
    if not makensis:
        raise RuntimeError("makensis not found. Install via: brew install makensis")

    DIST_DIR.mkdir(parents=True, exist_ok=True)
    out_exe = DIST_DIR / f"CamDeck-{APP_VERSION}-Win10-x64-Setup.exe"
    if out_exe.exists():
        out_exe.unlink()

    nsi_script = INSTALLER_DIR / "imicamera_win10.nsi"
    nsi_text = nsi_script.read_text(encoding="utf-8")
    # Guard against NSI/stage drift: every top-level entry staged in STAGE_DIR must be referenced in NSI.
    missing_in_nsi = [
        entry.name
        for entry in sorted(STAGE_DIR.iterdir())
        if f"${{STAGE_DIR}}/{entry.name}" not in nsi_text
    ]
    if missing_in_nsi:
        raise RuntimeError(f"STAGE_DIR entries missing from NSIS installer script: {missing_in_nsi}")
    cmd = [
        makensis,
        "-V3",
        f"-DAPP_VERSION={APP_VERSION}",
        f"-DSTAGE_DIR={STAGE_DIR}",
        f"-DOUTPUT_EXE={out_exe}",
        str(nsi_script),
    ]
    subprocess.run(cmd, check=True)
    if not out_exe.exists():
        raise RuntimeError(f"Expected output installer not created: {out_exe}")
    return out_exe


def build_portable_zip() -> Path:
    print("[6/6] Building Native Windows 10 x64 Portable (.zip) ...")
    out_zip = DIST_DIR / f"CamDeck-{APP_VERSION}-Win10-x64-Portable.zip"
    if out_zip.exists():
        out_zip.unlink()

    root_prefix = f"CamDeck-{APP_VERSION}-Win10-x64"
    silent_bat = (
        "@echo off\r\n"
        'start "" /D "%~dp0" "%~dp0runtime\\python\\pythonw.exe" "%~dp0desktop_app.py"\r\n'
    )

    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for path in sorted(STAGE_DIR.rglob("*")):
            if path.is_file():
                rel = path.relative_to(STAGE_DIR).as_posix()
                zf.write(path, f"{root_prefix}/{rel}")
        zf.writestr(f"{root_prefix}/Launch_CamDeck.bat", silent_bat.encode("ascii"))
    return out_zip


def main() -> None:
    ensure_icon()
    py_zip = ensure_python_embed()
    libmpv_dll = ensure_libmpv()
    stage_payload(py_zip, libmpv_dll)
    exe_path = build_nsis_installer()
    zip_path = build_portable_zip()

    checksums = [
        f"{sha256_file(exe_path)}  {exe_path.name}",
        f"{sha256_file(zip_path)}  {zip_path.name}",
    ]
    (DIST_DIR / "SHA256SUMS.txt").write_text("\n".join(checksums) + "\n", encoding="utf-8")

    print("\n" + "=" * 66)
    print(f"  Native Win10/11 64-bit 安装包 v{APP_VERSION} 构建完成！")
    print("=" * 66)
    print(f"  安装程序 (.exe): {exe_path} ({exe_path.stat().st_size / (1024 * 1024):.2f} MB)")
    print(f"  绿色便携 (.zip): {zip_path} ({zip_path.stat().st_size / (1024 * 1024):.2f} MB)")
    print(f"  校验文件:        {DIST_DIR / 'SHA256SUMS.txt'}")


if __name__ == "__main__":
    main()
