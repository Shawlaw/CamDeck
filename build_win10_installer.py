#!/usr/bin/env python3
"""
Build self-contained Windows 10/11 Native Desktop Installer (.exe)
and Portable (.zip) for CamDeck (64-bit x64 with Qt6 + 32-bit x86 with Qt5).

Usage:
  python3 build_win10_installer.py               # default: x64 (Qt6 + Python 3.12)
  python3 build_win10_installer.py --arch x86    # Win10/11 32-bit x86 (Qt5 PySide2 + Python 3.10)
  python3 build_win10_installer.py --arch all    # build both x64 and x86

Bundles:
  - Official Python embeddable runtime (3.12.10 amd64 for x64 / 3.10.11 win32 for x86)
  - Official Qt native runtime (PySide6 Qt6 for x64 / PySide2 Qt5.15.2 LGPL for x86)
  - Official libmpv-2.dll (FFmpeg + D3D11/DXVA2 GPU H.265/4K decoder)
  - Patched go2rtc stream engine (Xiaomi MISS/CS2/TUTK + WAN + SD 1x/4x/16x + Doorbell events)
  - Native desktop app (desktop_app.py + qt_compat.py + mpv_player.py + micloud.py + server.py)
"""

from __future__ import annotations

import argparse
import ast
import hashlib
import shutil
import struct
import subprocess
import sys
import urllib.request
import zipfile
from dataclasses import dataclass
from pathlib import Path
from typing import Set

APP_VERSION = "0.4.4"

ROOT = Path(__file__).resolve().parent
BUILD_DIR = ROOT / "build"
CACHE_DIR = BUILD_DIR / "cache"
DIST_DIR = ROOT / "dist"
INSTALLER_DIR = ROOT / "installer"

WIN_PY_BUILTINS = {
    "__future__", "_abc", "_ast", "_bisect", "_codecs", "_collections", "_csv",
    "_datetime", "_functools", "_heapq", "_imp", "_io", "_json", "_locale",
    "_md5", "_operator", "_pickle", "_random", "_sha1", "_sha2", "_sha3",
    "_sha256", "_sha512", "_signal", "_sre", "_stat", "_string", "_struct",
    "_thread", "_tokenize", "_tracemalloc", "_warnings", "_weakref", "_winapi",
    "array", "atexit", "binascii", "builtins", "cmath", "errno", "faulthandler",
    "gc", "itertools", "marshal", "math", "mmap", "msvcrt", "nt", "sys", "time",
    "winreg", "zlib",
}

# Minimal exact set of PySide6 (64-bit) files required for Qt6 Widgets desktop GUI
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

# Minimal exact set of PySide2 (32-bit x86) files required for Qt5.15 Widgets desktop GUI
PYSIDE2_KEEP_EXACT = {
    "PySide2/__init__.py",
    "PySide2/_config.py",
    "PySide2/_git_pyside_version.py",
    "PySide2/pyside2.abi3.dll",
    "PySide2/Qt5Core.dll",
    "PySide2/Qt5Gui.dll",
    "PySide2/Qt5Widgets.dll",
    "PySide2/Qt5Qml.dll",
    "PySide2/Qt5Network.dll",
    "PySide2/QtCore.pyd",
    "PySide2/QtGui.pyd",
    "PySide2/QtWidgets.pyd",
    "PySide2/concrt140.dll",
    "PySide2/msvcp140.dll",
    "PySide2/msvcp140_1.dll",
    "PySide2/msvcp140_2.dll",
    "PySide2/msvcp140_codecvt_ids.dll",
    "PySide2/vcruntime140.dll",
    "PySide2/plugins/platforms/qwindows.dll",
    "PySide2/plugins/styles/qwindowsvistastyle.dll",
    "PySide2/plugins/imageformats/qjpeg.dll",
    "PySide2/plugins/imageformats/qico.dll",
    "PySide2/plugins/imageformats/qgif.dll",
    "PySide2/plugins/imageformats/qwebp.dll",
}

PYSIDE2_KEEP_PREFIXES = (
    "PySide2/support/",
)

SHIBOKEN2_KEEP_EXACT = {
    "shiboken2/__init__.py",
    "shiboken2/_config.py",
    "shiboken2/_git_shiboken_module_version.py",
    "shiboken2/shiboken2.pyd",
    "shiboken2/shiboken2.abi3.dll",
    "shiboken2/concrt140.dll",
    "shiboken2/msvcp140.dll",
    "shiboken2/msvcp140_1.dll",
    "shiboken2/msvcp140_2.dll",
    "shiboken2/msvcp140_codecvt_ids.dll",
    "shiboken2/vcruntime140.dll",
}

SHIBOKEN2_KEEP_PREFIXES = (
    "shiboken2/files.dir/shibokensupport/",
)

WINDOWS_SYSTEM_DLL_PREFIXES = (
    "api-ms-", "ext-ms-", "kernel32", "user32", "gdi32", "shell32", "ole32",
    "oleaut32", "advapi32", "ucrtbase", "ws2_32", "dwmapi", "uxtheme", "imm32",
    "comdlg32", "winmm", "shlwapi", "netapi32", "userenv", "version", "mpr",
    "authz", "setupapi", "wtsapi32", "d3d", "dxgi", "dwrite", "d2d1", "shcore",
    "cfgmgr32", "powrprof", "crypt32", "bcrypt", "secur32", "ncrypt", "ntdll",
    "rpcrt4", "comctl32", "uiautomationcore", "icuuc", "mscms", "avrt",
    "opengl32", "wldap32", "avicap32", "iphlpapi", "normaliz",
    "dnsapi",
)

VULKAN_RT_URL = "https://sdk.lunarg.com/sdk/download/1.4.363.0/windows/VulkanRT-X64-1.4.363.0-Components.zip"
VULKAN_RT_ARCHIVE = CACHE_DIR / "VulkanRT-X64-1.4.363.0-Components.zip"


@dataclass(frozen=True)
class ArchSpec:
    arch: str                # "x64" | "x86"
    label: str               # "Win10-x64" | "Win10-x86"
    desc: str                # "64-bit" | "32-bit (x86)"
    python_ver: str          # "3.12.10" | "3.10.11"
    python_tag: str          # "312" | "310"
    python_embed_zip: str
    python_embed_url: str
    wheels_dir: Path
    mpv_cache_dir: Path
    mpv_archive: Path
    vulkan_cache_dir: Path
    go2rtc_name: str
    go2rtc_build_target: str
    stage_dir: Path
    pe_machine: int          # 0x8664 (AMD64) | 0x014C (I386)
    qt_pkg: str              # "PySide6" | "PySide2"
    shiboken_pkg: str        # "shiboken6" | "shiboken2"
    optional_qt_pkg: str     # "PySide2" | "PySide6"


ARCH_SPECS = {
    "x64": ArchSpec(
        arch="x64",
        label="Win10-x64",
        desc="64-bit",
        python_ver="3.12.10",
        python_tag="312",
        python_embed_zip="python-3.12.10-embed-amd64.zip",
        python_embed_url="https://www.python.org/ftp/python/3.12.10/python-3.12.10-embed-amd64.zip",
        wheels_dir=CACHE_DIR / "wheels",
        mpv_cache_dir=CACHE_DIR / "mpv",
        mpv_archive=CACHE_DIR / "mpv-dev-x86_64.7z",
        vulkan_cache_dir=CACHE_DIR / "vulkan_x64",
        go2rtc_name="go2rtc_sd4.exe",
        go2rtc_build_target="win",
        stage_dir=BUILD_DIR / "stage_win64",
        pe_machine=0x8664,
        qt_pkg="PySide6",
        shiboken_pkg="shiboken6",
        optional_qt_pkg="PySide2",
    ),
    "x86": ArchSpec(
        arch="x86",
        label="Win10-x86",
        desc="32-bit (x86)",
        python_ver="3.10.11",
        python_tag="310",
        python_embed_zip="python-3.10.11-embed-win32.zip",
        python_embed_url="https://www.python.org/ftp/python/3.10.11/python-3.10.11-embed-win32.zip",
        wheels_dir=CACHE_DIR / "wheels_win32",
        mpv_cache_dir=CACHE_DIR / "mpv_win32",
        mpv_archive=CACHE_DIR / "mpv-dev-i686.7z",
        vulkan_cache_dir=CACHE_DIR / "vulkan_x86",
        go2rtc_name="go2rtc_win32.exe",
        go2rtc_build_target="win32",
        stage_dir=BUILD_DIR / "stage_win32",
        pe_machine=0x014C,
        qt_pkg="PySide2",
        shiboken_pkg="shiboken2",
        optional_qt_pkg="PySide6",
    ),
}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def get_pe_machine(data: bytes) -> int:
    if len(data) < 0x40 or data[:2] != b"MZ":
        return 0
    pe_off = struct.unpack_from("<I", data, 0x3C)[0]
    if pe_off + 6 > len(data) or data[pe_off:pe_off + 4] != b"PE\0\0":
        return 0
    return struct.unpack_from("<H", data, pe_off + 4)[0]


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


def ensure_python_embed(spec: ArchSpec) -> Path:
    CACHE_DIR.mkdir(parents=True, exist_ok=True)
    cached = CACHE_DIR / spec.python_embed_zip
    if not cached.exists():
        print(f"[2/6] Downloading {spec.python_embed_url} ...")
        urllib.request.urlretrieve(spec.python_embed_url, cached)
    else:
        print(f"[2/6] Using cached Python embeddable runtime: {cached}")
    return cached


def ensure_libmpv(spec: ArchSpec) -> Path:
    dll = spec.mpv_cache_dir / "libmpv-2.dll"
    if dll.exists():
        print(f"[3/6] Using cached libmpv-2.dll ({spec.arch}): {dll}")
        return dll
    arc = spec.mpv_archive
    if not arc.exists():
        raise RuntimeError(f"Missing {arc}; download 64-bit/32-bit mpv-dev archive from shinchiro/mpv-winbuild-cmake first.")
    spec.mpv_cache_dir.mkdir(parents=True, exist_ok=True)
    subprocess.run(["tar", "-xf", str(arc), "-C", str(spec.mpv_cache_dir), "libmpv-2.dll"], check=True)
    if not dll.exists():
        raise RuntimeError(f"Failed to extract libmpv-2.dll from {arc}")
    return dll


def ensure_vulkan_fallback(spec: ArchSpec) -> Path:
    """Cache official Khronos/LunarG Vulkan ICD Loader (Apache-2.0) as fallback for older Windows GPUs/VMs."""
    dll = spec.vulkan_cache_dir / "vulkan-1.dll"
    if dll.exists() and get_pe_machine(dll.read_bytes()) == spec.pe_machine:
        print(f"[3b/6] Using cached vulkan-1.dll fallback ({spec.arch}): {dll}")
        return dll
    CACHE_DIR.mkdir(parents=True, exist_ok=True)
    if not VULKAN_RT_ARCHIVE.exists():
        print(f"[3b/6] Downloading {VULKAN_RT_URL} ...")
        urllib.request.urlretrieve(VULKAN_RT_URL, VULKAN_RT_ARCHIVE)
    spec.vulkan_cache_dir.mkdir(parents=True, exist_ok=True)
    want_subdir = f"/{spec.arch}/vulkan-1.dll"
    with zipfile.ZipFile(VULKAN_RT_ARCHIVE, "r") as zf:
        for info in zf.infolist():
            if info.filename.lower().endswith(want_subdir):
                data = zf.read(info)
                if get_pe_machine(data) != spec.pe_machine:
                    raise RuntimeError(
                        f"Unexpected PE arch in {info.filename}: {hex(get_pe_machine(data))} != {hex(spec.pe_machine)}"
                    )
                dll.write_bytes(data)
                print(f"[3b/6] Extracted {info.filename} -> {dll}")
                return dll
    raise RuntimeError(f"Could not find {want_subdir} inside {VULKAN_RT_ARCHIVE}")


def extract_trimmed_qt(spec: ArchSpec, site_packages: Path) -> None:
    site_packages.mkdir(parents=True, exist_ok=True)
    if spec.arch == "x64":
        pyside_whls = sorted(spec.wheels_dir.glob("pyside6_essentials-*win_amd64.whl"))
        shiboken_whls = sorted(spec.wheels_dir.glob("shiboken6-*win_amd64.whl"))
        if not pyside_whls or not shiboken_whls:
            raise RuntimeError(
                f"Missing PySide6-Essentials / shiboken6 Windows x64 wheels in {spec.wheels_dir}. "
                f"Run: pip download --dest {spec.wheels_dir} --platform win_amd64 --python-version 312 --only-binary=:all: PySide6-Essentials"
            )
        shib_exact, shib_prefixes = SHIBOKEN6_KEEP_EXACT, ()
        qt_exact, qt_prefixes = PYSIDE6_KEEP_EXACT, PYSIDE6_KEEP_PREFIXES
    else:
        pyside_whls = sorted(spec.wheels_dir.glob("PySide2-*win32.whl"))
        shiboken_whls = sorted(spec.wheels_dir.glob("shiboken2-*win32.whl"))
        if not pyside_whls or not shiboken_whls:
            raise RuntimeError(
                f"Missing PySide2 / shiboken2 Windows win32 wheels in {spec.wheels_dir}. "
                f"Run: pip download --dest {spec.wheels_dir} --platform win32 --python-version 310 --only-binary=:all: PySide2==5.15.2.1"
            )
        shib_exact, shib_prefixes = SHIBOKEN2_KEEP_EXACT, SHIBOKEN2_KEEP_PREFIXES
        qt_exact, qt_prefixes = PYSIDE2_KEEP_EXACT, PYSIDE2_KEEP_PREFIXES

    with zipfile.ZipFile(shiboken_whls[-1], "r") as zf:
        for name in zf.namelist():
            if name.endswith("/") or "__pycache__" in name:
                continue
            if name in shib_exact or name.startswith(shib_prefixes):
                target = site_packages / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(zf.read(name))

    with zipfile.ZipFile(pyside_whls[-1], "r") as zf:
        for name in zf.namelist():
            if name.endswith("/") or "__pycache__" in name:
                continue
            if name in qt_exact or name.startswith(qt_prefixes):
                target = site_packages / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(zf.read(name))

    # Write qt.conf so Qt resolves bundled plugins cleanly inside embedded Python
    qt_conf = site_packages / spec.qt_pkg / "qt.conf"
    qt_conf.write_text("[Paths]\r\nPrefix = .\r\nPlugins = plugins\r\n", encoding="utf-8")


def verify_staged_payload(spec: ArchSpec) -> None:
    stage_dir = spec.stage_dir
    py_dir = stage_dir / "runtime" / "python"
    site_packages = py_dir / "Lib" / "site-packages"
    stdlib_zip = py_dir / f"python{spec.python_tag}.zip"
    if not stdlib_zip.exists():
        raise RuntimeError(f"Missing {stdlib_zip}")

    # 1. Verify all Python imports across app files (with exact target Python syntax check)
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
    available = WIN_PY_BUILTINS | zip_mods | pyd_mods | sp_mods | local_mods

    py_minor = int(spec.python_ver.split(".")[1])
    missing = set()
    for py_file in (
        stage_dir / "desktop_app.py",
        stage_dir / "qt_compat.py",
        stage_dir / "mpv_player.py",
        stage_dir / "server.py",
        stage_dir / "micloud.py",
        stage_dir / "stop_service.py",
    ):
        tree = ast.parse(
            py_file.read_text(encoding="utf-8"),
            filename=str(py_file),
            feature_version=(3, py_minor),
        )
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                for alias in node.names:
                    top = alias.name.split(".")[0]
                    if top not in available:
                        missing.add((py_file.name, top))
            elif isinstance(node, ast.ImportFrom) and node.module:
                top = node.module.split(".")[0]
                if py_file.name == "qt_compat.py" and top == spec.optional_qt_pkg:
                    continue
                if top not in available:
                    missing.add((py_file.name, top))

    if missing:
        raise RuntimeError(f"Missing Python modules in staged {spec.arch} runtime: {sorted(missing)}")

    # 2. Verify EVERY staged native binary matches exact target PE architecture (PE32 x86 vs PE32+ x64)
    wrong_arch = []
    for native_file in sorted(stage_dir.rglob("*")):
        if not native_file.is_file() or native_file.suffix.lower() not in {".exe", ".dll", ".pyd"}:
            continue
        mach = get_pe_machine(native_file.read_bytes())
        if mach != spec.pe_machine:
            wrong_arch.append((native_file.relative_to(stage_dir).as_posix(), hex(mach)))
    if wrong_arch:
        raise RuntimeError(f"PE architecture mismatch (expected {hex(spec.pe_machine)}): {wrong_arch}")

    # 3. Verify all non-system PE DLL dependencies for Qt, shiboken, libmpv, and fallback DLLs
    vk_fallback = stage_dir / "bin" / "fallback" / "vulkan-1.dll"
    if not vk_fallback.exists():
        raise RuntimeError(f"Missing fallback Vulkan loader in staged {spec.arch} package: {vk_fallback}")
    staged_dlls = {p.name.lower() for p in stage_dir.rglob("*.dll")}
    missing_dlls = set()
    check_files = (
        list((site_packages / spec.qt_pkg).rglob("*.pyd"))
        + list((site_packages / spec.qt_pkg).rglob("*.dll"))
        + list((site_packages / spec.shiboken_pkg).rglob("*.pyd"))
        + list((site_packages / spec.shiboken_pkg).rglob("*.dll"))
        + [stage_dir / "bin" / "libmpv-2.dll", vk_fallback]
    )
    for check_file in check_files:
        for imp in get_pe_imports(check_file.read_bytes()):
            low = imp.lower()
            if low in staged_dlls:
                continue
            if any(low.startswith(p) for p in WINDOWS_SYSTEM_DLL_PREFIXES):
                continue
            missing_dlls.add((check_file.name, imp))

    if missing_dlls:
        raise RuntimeError(f"Missing DLL dependencies in staged {spec.arch} package: {sorted(missing_dlls)}")

    print(
        f"[verify] All Python 3.{py_minor} imports, PE arch ({hex(spec.pe_machine)}), "
        f"AND PE DLL dependencies verified 100% ({spec.arch})!"
    )


def stage_payload(spec: ArchSpec, py_zip: Path, libmpv_dll: Path, vulkan_dll: Path) -> None:
    print(f"[4/6] Staging native Windows {spec.desc} payload ({spec.qt_pkg} + libmpv + go2rtc) ...")
    go2rtc_exe = ROOT / "bin" / spec.go2rtc_name
    if not go2rtc_exe.exists():
        raise RuntimeError(
            f"Missing patched Windows {spec.arch} engine binary "
            f"(build via engine_patch/build_engine.py --target {spec.go2rtc_build_target}): {go2rtc_exe}"
        )

    stage_dir = spec.stage_dir
    if stage_dir.exists():
        shutil.rmtree(stage_dir)
    stage_dir.mkdir(parents=True, exist_ok=True)

    for fname in (
        "desktop_app.py",
        "qt_compat.py",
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
        shutil.copy2(ROOT / fname, stage_dir / fname)

    bat_path = stage_dir / "start_win.bat"
    bat_text = bat_path.read_text(encoding="utf-8").replace("\r\n", "\n").replace("\n", "\r\n")
    bat_path.write_text(bat_text, encoding="utf-8")

    shutil.copytree(ROOT / "static", stage_dir / "static")
    shutil.copytree(ROOT / "assets", stage_dir / "assets", ignore=shutil.ignore_patterns("logos"))
    camdeck_ui_dst = stage_dir / "camdeck_ui"
    if (ROOT / "camdeck_ui").is_dir():
        shutil.copytree(ROOT / "camdeck_ui", camdeck_ui_dst, ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
    else:
        camdeck_ui_dst.mkdir(parents=True, exist_ok=True)
    (stage_dir / "bin" / "fallback").mkdir(parents=True, exist_ok=True)
    shutil.copy2(go2rtc_exe, stage_dir / "bin" / go2rtc_exe.name)
    shutil.copy2(libmpv_dll, stage_dir / "bin" / "libmpv-2.dll")
    shutil.copy2(vulkan_dll, stage_dir / "bin" / "fallback" / "vulkan-1.dll")

    py_dir = stage_dir / "runtime" / "python"
    py_dir.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(py_zip, "r") as zf:
        zf.extractall(py_dir)

    # Extract trimmed Qt + shiboken into embedded site-packages
    site_packages = py_dir / "Lib" / "site-packages"
    extract_trimmed_qt(spec, site_packages)

    # Configure python3XX._pth to include stdlib, runtime, site-packages, and $INSTDIR
    pth_file = py_dir / f"python{spec.python_tag}._pth"
    pth_file.write_text(
        f"python{spec.python_tag}.zip\r\n.\r\nLib\\site-packages\r\n..\\..\r\nimport site\r\n",
        encoding="utf-8",
    )


    verify_staged_payload(spec)


def build_nsis_installer(spec: ArchSpec) -> Path:
    print(f"[5/6] Compiling Native Windows 10 {spec.arch} Setup (.exe) via NSIS ...")
    makensis = shutil.which("makensis")
    if not makensis:
        raise RuntimeError("makensis not found. Install via: brew install makensis")

    DIST_DIR.mkdir(parents=True, exist_ok=True)
    out_exe = DIST_DIR / f"CamDeck-{APP_VERSION}-{spec.label}-Setup.exe"
    if out_exe.exists():
        out_exe.unlink()

    nsi_script = INSTALLER_DIR / "imicamera_win10.nsi"
    nsi_text = nsi_script.read_text(encoding="utf-8")
    # Guard against NSI/stage drift: every top-level entry staged in STAGE_DIR must be referenced in NSI.
    missing_in_nsi = [
        entry.name
        for entry in sorted(spec.stage_dir.iterdir())
        if f"${{STAGE_DIR}}/{entry.name}" not in nsi_text
    ]
    if missing_in_nsi:
        raise RuntimeError(f"STAGE_DIR entries missing from NSIS installer script: {missing_in_nsi}")
    cmd = [
        makensis,
        "-V3",
        f"-DAPP_VERSION={APP_VERSION}",
        f"-DTARGET_ARCH={spec.arch}",
        f"-DSTAGE_DIR={spec.stage_dir}",
        f"-DOUTPUT_EXE={out_exe}",
        str(nsi_script),
    ]
    subprocess.run(cmd, check=True)
    if not out_exe.exists():
        raise RuntimeError(f"Expected output installer not created: {out_exe}")
    return out_exe


def build_portable_launcher_exe(spec: ArchSpec) -> Path:
    """Compile a tiny icon-bearing Windows GUI launcher CamDeck.exe via NSIS."""
    makensis = shutil.which("makensis")
    if not makensis:
        raise RuntimeError("makensis not found. Install via: brew install makensis")

    launcher_nsi = INSTALLER_DIR / "camdeck_launcher.nsi"
    out_exe = spec.stage_dir.parent / f"CamDeck_launcher_{spec.arch}.exe"
    if out_exe.exists():
        out_exe.unlink()

    cmd = [
        makensis,
        "-V2",
        f"-DAPP_VERSION={APP_VERSION}",
        f"-DTARGET_ARCH={spec.arch}",
        f"-DICON_PATH={spec.stage_dir / 'assets' / 'app.ico'}",
        f"-DOUTPUT_EXE={out_exe}",
        str(launcher_nsi),
    ]
    subprocess.run(cmd, check=True)
    if not out_exe.exists():
        raise RuntimeError(f"Expected portable launcher exe not created: {out_exe}")
    return out_exe


def build_portable_zip(spec: ArchSpec) -> Path:
    print(f"[6/6] Building Native Windows 10 {spec.arch} Portable (.zip) ...")
    out_zip = DIST_DIR / f"CamDeck-{APP_VERSION}-{spec.label}-Portable.zip"
    if out_zip.exists():
        out_zip.unlink()

    launcher_exe = build_portable_launcher_exe(spec)
    root_prefix = f"CamDeck-{APP_VERSION}-{spec.label}"
    silent_bat = (
        "@echo off\r\n"
        'start "" /D "%~dp0" "%~dp0runtime\\python\\pythonw.exe" "%~dp0desktop_app.py"\r\n'
    )

    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        zf.write(launcher_exe, f"{root_prefix}/CamDeck.exe")
        for path in sorted(spec.stage_dir.rglob("*")):
            if path.is_file():
                rel = path.relative_to(spec.stage_dir).as_posix()
                zf.write(path, f"{root_prefix}/{rel}")
        zf.writestr(f"{root_prefix}/Launch_CamDeck.bat", silent_bat.encode("ascii"))
    return out_zip


def build_arch(arch: str) -> list[Path]:
    spec = ARCH_SPECS[arch]
    py_zip = ensure_python_embed(spec)
    libmpv_dll = ensure_libmpv(spec)
    vulkan_dll = ensure_vulkan_fallback(spec)
    stage_payload(spec, py_zip, libmpv_dll, vulkan_dll)
    exe_path = build_nsis_installer(spec)
    zip_path = build_portable_zip(spec)

    print("\n" + "=" * 66)
    print(f"  Native Win10/11 {spec.desc} 安装包 v{APP_VERSION} 构建完成！")
    print("=" * 66)
    print(f"  安装程序 (.exe): {exe_path} ({exe_path.stat().st_size / (1024 * 1024):.2f} MB)")
    print(f"  绿色便携 (.zip): {zip_path} ({zip_path.stat().st_size / (1024 * 1024):.2f} MB)")
    return [exe_path, zip_path]


def main() -> None:
    ap = argparse.ArgumentParser(description="Build CamDeck Windows 10/11 Setup.exe and Portable.zip")
    ap.add_argument("--arch", choices=("x64", "x86", "all"), default="x64")
    args = ap.parse_args()

    ensure_icon()
    arches = ("x64", "x86") if args.arch == "all" else (args.arch,)
    outputs: list[Path] = []
    for arch in arches:
        outputs.extend(build_arch(arch))

    checksums = [f"{sha256_file(p)}  {p.name}" for p in outputs]
    (DIST_DIR / "SHA256SUMS.txt").write_text("\n".join(checksums) + "\n", encoding="utf-8")
    print(f"  校验文件:        {DIST_DIR / 'SHA256SUMS.txt'}")


if __name__ == "__main__":
    main()
