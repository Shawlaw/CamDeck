#!/usr/bin/env python3
"""
Build a 100% self-contained macOS ARM64 application bundle & DMG:
  - dist/CamDeck.app
  - dist/CamDeck-0.4.4-macOS-arm64.dmg

Bundles inside CamDeck.app (zero external Homebrew / repo / venv dependency):
  - Compiled ARM64 Mach-O launcher (Contents/MacOS/CamDeck)
  - Relocatable Python 3.11 ARM64 runtime + trimmed stdlib
  - Trimmed ARM64 PySide6 (Qt6Core/DBus/Gui/Widgets/OpenGL/OpenGLWidgets + Cocoa plugins)
  - Relocated libmpv.2.dylib + all transitive Homebrew dylibs (VideoToolbox HW HEVC/4K)
  - Custom ARM64 go2rtc stream engine (MISS/CS2/TUTK + SD 1x/4x/16x playback)
  - CamDeck desktop sources & assets
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Dict, Iterable, List, Optional, Set, Tuple

ROOT = Path(__file__).resolve().parent
DIST = ROOT / "dist"
BUILD = ROOT / "build"
APP_VERSION = "0.4.4"
MIN_MACOS_VERSION = "14.0"
APP_NAME = "CamDeck.app"
APP_BUNDLE = DIST / APP_NAME
DMG_PATH = DIST / f"CamDeck-{APP_VERSION}-macOS-arm64.dmg"

KEEP_QT_MODULES = (
    "QtCore",
    "QtGui",
    "QtWidgets",
    "QtOpenGL",
    "QtOpenGLWidgets",
)
KEEP_QT_FRAMEWORKS = (
    "QtCore.framework",
    "QtDBus.framework",
    "QtGui.framework",
    "QtWidgets.framework",
    "QtOpenGL.framework",
    "QtOpenGLWidgets.framework",
)
KEEP_QT_PLUGINS = (
    "platforms/libqcocoa.dylib",
    "styles/libqmacstyle.dylib",
    "imageformats/libqjpeg.dylib",
    "imageformats/libqico.dylib",
    "imageformats/libqgif.dylib",
    "imageformats/libqwebp.dylib",
)

STDLIB_SKIP_DIRS = {
    "test",
    "tests",
    "idlelib",
    "tkinter",
    "turtledemo",
    "ensurepip",
    "venv",
    "pydoc_data",
    "lib2to3",
    "distutils",
    "site-packages",
    "__pycache__",
}

LAUNCHER_C = r"""
#include <dlfcn.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef int (*PyBytesMainFn)(int, char **);

static void join_path(char *out, size_t cap, const char *a, const char *b) {
    snprintf(out, cap, "%s/%s", a, b);
}

int main(int argc, char **argv) {
    char raw_exe[PATH_MAX];
    uint32_t sz = sizeof(raw_exe);
    if (_NSGetExecutablePath(raw_exe, &sz) != 0) {
        fprintf(stderr, "CamDeck: failed to resolve executable path\n");
        return 1;
    }
    char exe[PATH_MAX];
    if (!realpath(raw_exe, exe)) {
        strncpy(exe, raw_exe, sizeof(exe) - 1);
        exe[sizeof(exe) - 1] = '\0';
    }

    // exe = <bundle>/Contents/MacOS/CamDeck -> strip "/MacOS/CamDeck" -> <bundle>/Contents
    char contents[PATH_MAX];
    strncpy(contents, exe, sizeof(contents) - 1);
    contents[sizeof(contents) - 1] = '\0';
    char *slash = strrchr(contents, '/');
    if (slash) *slash = '\0';
    slash = strrchr(contents, '/');
    if (slash) *slash = '\0';

    char frameworks[PATH_MAX];
    char libpython[PATH_MAX];
    char pyhome[PATH_MAX];
    char pybin[PATH_MAX];
    char appdir[PATH_MAX];
    char appentry[PATH_MAX];
    char libmpv[PATH_MAX];
    char qtplugins[PATH_MAX];
    char cacert[PATH_MAX];
    char datadir[PATH_MAX];

    join_path(frameworks, sizeof(frameworks), contents, "Frameworks");
    join_path(libpython, sizeof(libpython), frameworks, "Python");
    join_path(pyhome, sizeof(pyhome), contents, "Resources/python");
    join_path(pybin, sizeof(pybin), pyhome, "bin/python3.11");
    join_path(appdir, sizeof(appdir), contents, "Resources/app");
    join_path(appentry, sizeof(appentry), appdir, "desktop_app.py");
    join_path(libmpv, sizeof(libmpv), frameworks, "libmpv.2.dylib");
    join_path(qtplugins, sizeof(qtplugins), pyhome, "lib/python3.11/site-packages/PySide6/Qt/plugins");
    join_path(cacert, sizeof(cacert), contents, "Resources/certs/cacert.pem");

    const char *home = getenv("HOME");
    if (home && home[0] != '\0') {
        snprintf(datadir, sizeof(datadir), "%s/Library/Application Support/CamDeck", home);
        setenv("IMICAMERA_DATA_DIR", datadir, 0);
    }

    unsetenv("PYTHONPATH");
    setenv("PYTHONHOME", pyhome, 1);
    setenv("PYTHONNOUSERSITE", "1", 1);
    setenv("PYTHONDONTWRITEBYTECODE", "1", 1);
    setenv("SSL_CERT_FILE", cacert, 1);
    setenv("CAMDECK_LIBMPV_PATH", libmpv, 1);
    setenv("CAMDECK_APP_EXECUTABLE", exe, 1);
    setenv("QT_PLUGIN_PATH", qtplugins, 1);
    setenv("DYLD_FALLBACK_LIBRARY_PATH", frameworks, 1);
    setenv("LC_ALL", "en_US.UTF-8", 0);
    setenv("LANG", "en_US.UTF-8", 0);

    (void)chdir(appdir);

    char **new_argv = (char **)calloc((size_t)argc + 5, sizeof(char *));
    if (!new_argv) return 1;
    int idx = 0;
    new_argv[idx++] = pybin;
    new_argv[idx++] = "-s";
    new_argv[idx++] = "-B";
    new_argv[idx++] = appentry;
    for (int i = 1; i < argc; i++) {
        // Ignore macOS LaunchServices -psn_* argument
        if (strncmp(argv[i], "-psn_", 5) == 0) continue;
        new_argv[idx++] = argv[i];
    }
    new_argv[idx] = NULL;

    // Run embedded CPython inside Contents/MacOS/CamDeck so macOS keeps CamDeck.app's
    // native bundle identity, Dock icon, menu bar name, and Local Network permission.
    void *pylib = dlopen(libpython, RTLD_NOW | RTLD_GLOBAL);
    if (!pylib) {
        fprintf(stderr, "CamDeck: failed to load %s: %s\n", libpython, dlerror());
        free(new_argv);
        return 127;
    }
    PyBytesMainFn py_bytes_main = (PyBytesMainFn)dlsym(pylib, "Py_BytesMain");
    if (!py_bytes_main) {
        fprintf(stderr, "CamDeck: Py_BytesMain not found: %s\n", dlerror());
        free(new_argv);
        return 127;
    }
    int rc = py_bytes_main(idx, new_argv);
    free(new_argv);
    return rc;
}
"""


def run_quiet(cmd: List[str], check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, check=check, capture_output=True, text=True)


def is_macho(path: Path) -> bool:
    if path.is_symlink() or not path.is_file():
        return False
    try:
        with path.open("rb") as f:
            magic = f.read(4)
        return magic in (
            b"\xcf\xfa\xed\xfe",  # MH_MAGIC_64
            b"\xfe\xed\xfa\xcf",  # MH_CIGAM_64
            b"\xca\xfe\xba\xbe",  # FAT_MAGIC
            b"\xbe\xba\xfe\xca",  # FAT_CIGAM
        )
    except Exception:
        return False


def thin_arm64(path: Path) -> None:
    """Thin universal (x86_64+arm64) Mach-O binaries to arm64 in place to halve bundle size."""
    if not is_macho(path):
        return
    try:
        info = run_quiet(["lipo", "-archs", str(path)], check=False).stdout.strip().split()
    except Exception:
        return
    if "arm64" in info and len(info) > 1:
        tmp = path.with_name(path.name + ".arm64_tmp")
        os.chmod(path, 0o755)
        run_quiet(["lipo", "-thin", "arm64", str(path), "-output", str(tmp)])
        os.replace(tmp, path)
        os.chmod(path, 0o755)


def otool_deps(path: Path) -> Tuple[Optional[str], List[str], List[str]]:
    """Return (install_id, load_dylibs, rpaths) for a Mach-O binary."""
    out = run_quiet(["otool", "-l", str(path)]).stdout
    install_id: Optional[str] = None
    deps: List[str] = []
    rpaths: List[str] = []
    cur_cmd = ""
    for line in out.splitlines():
        s = line.strip()
        if s.startswith("cmd "):
            cur_cmd = s.split()[1]
        elif s.startswith("name ") and cur_cmd in ("LC_ID_DYLIB", "LC_LOAD_DYLIB", "LC_LOAD_WEAK_DYLIB", "LC_REEXPORT_DYLIB"):
            val = s[5:].split(" (offset", 1)[0].strip()
            if cur_cmd == "LC_ID_DYLIB":
                install_id = val
            else:
                deps.append(val)
        elif s.startswith("path ") and cur_cmd == "LC_RPATH":
            val = s[5:].split(" (offset", 1)[0].strip()
            rpaths.append(val)
    return install_id, deps, rpaths


def is_system_dep(dep: str) -> bool:
    return dep.startswith(("/System/Library/", "/usr/lib/"))


def resolve_dep_source(dep: str, referrer: Path, rpaths: List[str]) -> Optional[Path]:
    if dep.startswith("/"):
        p = Path(dep)
        return p.resolve() if p.exists() else None
    if dep.startswith("@loader_path/"):
        rel = dep[len("@loader_path/"):]
        cand = (referrer.parent / rel)
        return cand.resolve() if cand.exists() else None
    if dep.startswith("@rpath/"):
        rel = dep[len("@rpath/"):]
        for rp in rpaths:
            base = referrer.parent / rp[len("@loader_path/"):] if rp.startswith("@loader_path/") else Path(rp)
            cand = base / rel
            if cand.exists():
                return cand.resolve()
        for fallback in (Path("/opt/homebrew/lib"), Path("/opt/homebrew/opt/ffmpeg/lib")):
            cand = fallback / Path(rel).name
            if cand.exists():
                return cand.resolve()
    return None


def build_icns(png_src: Path, out_icns: Path) -> None:
    from PIL import Image

    out_icns.parent.mkdir(parents=True, exist_ok=True)
    img = Image.open(png_src).convert("RGBA")
    img_1024 = img.resize((1024, 1024), Image.Resampling.LANCZOS)
    img_1024.save(
        out_icns,
        format="ICNS",
        sizes=[(16, 16), (32, 32), (64, 64), (128, 128), (256, 256), (512, 512), (1024, 1024)],
    )


def copy_python_runtime(py_dest: Path, frameworks_dir: Path, venv_site: Path) -> None:
    venv_py = ROOT / ".venv-mac" / "bin" / "python"
    if not venv_py.exists():
        raise RuntimeError(f"Missing macOS venv: {venv_py}")

    py_base = Path(
        run_quiet([str(venv_py), "-c", "import sys; print(sys.base_prefix)"]).stdout.strip()
    ).resolve()
    py_ver = run_quiet([str(venv_py), "-c", "import sys; print(f'{sys.version_info.major}.{sys.version_info.minor}')"]).stdout.strip()
    # macOS Framework Python's bin/python3.11 is a posix_spawn wrapper stub;
    # the real interpreter binary lives inside Resources/Python.app/Contents/MacOS/Python.
    src_real_bin = py_base / "Resources" / "Python.app" / "Contents" / "MacOS" / "Python"
    src_bin = src_real_bin if src_real_bin.exists() else (py_base / "bin" / f"python{py_ver}")
    src_libpython = py_base / "Python"
    src_stdlib = py_base / "lib" / f"python{py_ver}"

    if not src_bin.exists() or not src_libpython.exists():
        raise RuntimeError(f"Unexpected Homebrew Python layout under {py_base}")

    print(f"[1/6] Staging Python {py_ver} ARM64 runtime from {py_base} ...")
    (py_dest / "bin").mkdir(parents=True, exist_ok=True)
    dst_bin = py_dest / "bin" / f"python{py_ver}"
    shutil.copy2(src_bin.resolve(), dst_bin)
    os.chmod(dst_bin, 0o755)
    thin_arm64(dst_bin)

    dst_libpython = frameworks_dir / "Python"
    shutil.copy2(src_libpython.resolve(), dst_libpython)
    os.chmod(dst_libpython, 0o755)
    thin_arm64(dst_libpython)

    # Relocate python3.11 -> Contents/Frameworks/Python
    _, bin_deps, _ = otool_deps(dst_bin)
    for dep in bin_deps:
        if dep.endswith("/Python"):
            run_quiet(["install_name_tool", "-change", dep, "@executable_path/../../../Frameworks/Python", str(dst_bin)])
    run_quiet(["install_name_tool", "-id", "@rpath/Python", str(dst_libpython)])

    # Copy trimmed stdlib
    dst_stdlib = py_dest / "lib" / f"python{py_ver}"
    def _ignore_stdlib(directory: str, names: List[str]) -> Set[str]:
        skip: Set[str] = set()
        for n in names:
            if n in STDLIB_SKIP_DIRS or n.endswith((".pyc", ".pyo", ".a")):
                skip.add(n)
            elif n.startswith("_tkinter"):
                skip.add(n)
        return skip

    shutil.copytree(src_stdlib, dst_stdlib, symlinks=False, ignore=_ignore_stdlib)

    # Copy trimmed PySide6 + shiboken6
    dst_site = dst_stdlib / "site-packages"
    dst_site.mkdir(parents=True, exist_ok=True)
    copy_trimmed_pyside6(venv_site, dst_site)


def copy_trimmed_pyside6(venv_site: Path, dst_site: Path) -> None:
    print("[2/6] Staging trimmed ARM64 PySide6 + Qt6 frameworks ...")
    # 1. shiboken6 (small, copy whole package minus __pycache__ & .pyi)
    src_shib = venv_site / "shiboken6"
    dst_shib = dst_site / "shiboken6"
    shutil.copytree(
        src_shib,
        dst_shib,
        symlinks=True,
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc", "*.pyi", "docs"),
    )

    # 2. PySide6 (strictly minimal modules + frameworks + Cocoa/image plugins)
    src_ps = venv_site / "PySide6"
    dst_ps = dst_site / "PySide6"
    dst_ps.mkdir(parents=True, exist_ok=True)

    for fname in ("__init__.py", "_config.py", "_git_pyside_version.py"):
        fp = src_ps / fname
        if fp.exists():
            shutil.copy2(fp, dst_ps / fname)
    for dylib in src_ps.glob("libpyside6*.dylib"):
        shutil.copy2(dylib, dst_ps / dylib.name)
    if (src_ps / "support").is_dir():
        shutil.copytree(src_ps / "support", dst_ps / "support", ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))

    for mod in KEEP_QT_MODULES:
        for so in src_ps.glob(f"{mod}*.so"):
            shutil.copy2(so, dst_ps / so.name)

    # Frameworks (preserve framework symlink structure!)
    dst_qt_lib = dst_ps / "Qt" / "lib"
    dst_qt_lib.mkdir(parents=True, exist_ok=True)
    for fw in KEEP_QT_FRAMEWORKS:
        src_fw = src_ps / "Qt" / "lib" / fw
        if src_fw.exists():
            shutil.copytree(
                src_fw,
                dst_qt_lib / fw,
                symlinks=True,
                ignore=shutil.ignore_patterns("Headers", "*.prl", "*.dSYM"),
            )

    # Plugins
    dst_qt_plugins = dst_ps / "Qt" / "plugins"
    for rel in KEEP_QT_PLUGINS:
        src_p = src_ps / "Qt" / "plugins" / rel
        if src_p.exists():
            dst_p = dst_qt_plugins / rel
            dst_p.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src_p, dst_p)

    # Thin all universal PySide6 / shiboken6 / Qt6 Mach-O files to arm64
    thinned = 0
    for root_dir in (dst_shib, dst_ps):
        for p in root_dir.rglob("*"):
            if not p.is_symlink() and p.is_file() and is_macho(p):
                thin_arm64(p)
                thinned += 1
    print(f"      Thinned/checked {thinned} Qt6/PySide6 Mach-O binaries to arm64")


def collect_and_relocate_homebrew_dylibs(frameworks_dir: Path, py_dest: Path) -> None:
    print("[3/6] Collecting & relocating libmpv.2.dylib + Homebrew runtime dylibs ...")
    libmpv_src = Path("/opt/homebrew/lib/libmpv.2.dylib")
    if not libmpv_src.exists():
        raise RuntimeError(f"Missing {libmpv_src} (install via: brew install mpv)")

    # Map normalized basename -> copied Path in Contents/Frameworks
    bundled: Dict[str, Path] = {}
    queue: List[Tuple[Path, Path]] = []  # (dst_path_in_frameworks, original_src_path)

    def _enqueue_dylib(src_real: Path, desired_name: Optional[str] = None) -> str:
        name = desired_name or src_real.name
        if name not in bundled:
            dst = frameworks_dir / name
            shutil.copy2(src_real, dst)
            os.chmod(dst, 0o755)
            thin_arm64(dst)
            bundled[name] = dst
            queue.append((dst, src_real))
        return name

    # 1. Seed libmpv.2.dylib
    _enqueue_dylib(libmpv_src.resolve(), "libmpv.2.dylib")

    # 2. Seed any Homebrew dylibs referenced by Python stdlib C extensions (lib-dynload/*.so)
    optional_fallback_exts = ("_decimal.", "_gdbm.", "_dbm.", "readline.", "_curses.", "_curses_panel.", "_tkinter.")
    dynload_dir = py_dest / "lib" / "python3.11" / "lib-dynload"
    for so in sorted(dynload_dir.glob("*.so")):
        if not is_macho(so):
            continue
        os.chmod(so, 0o755)
        thin_arm64(so)
        _, deps, rpaths = otool_deps(so)
        drop_so = False
        pending_rewrites: List[Tuple[str, Path, str]] = []
        for dep in deps:
            if is_system_dep(dep) or dep.startswith("@executable_path/"):
                continue
            src_real = resolve_dep_source(dep, so, rpaths)
            if src_real is None:
                if so.name.startswith(optional_fallback_exts):
                    print(f"      Skipping optional broken stdlib extension {so.name} (missing {dep}; pure-Python fallback used)")
                    drop_so = True
                    break
                raise RuntimeError(f"Unresolved dylib dependency {dep!r} in critical stdlib extension {so.name}")
            pending_rewrites.append((dep, src_real, Path(dep).name))
        if drop_so:
            so.unlink()
            continue
        for dep, src_real, bname in pending_rewrites:
            _enqueue_dylib(src_real, bname)
            run_quiet(["install_name_tool", "-change", dep, f"@loader_path/../../../../../Frameworks/{bname}", str(so)])

    # 3. Recursively process all dylibs in Contents/Frameworks
    processed: Set[str] = set()
    while queue:
        dst, orig_src = queue.pop(0)
        if dst.name in processed:
            continue
        processed.add(dst.name)

        run_quiet(["install_name_tool", "-id", f"@loader_path/{dst.name}", str(dst)])
        _, deps, rpaths = otool_deps(dst)
        for dep in deps:
            if is_system_dep(dep):
                continue
            src_real = resolve_dep_source(dep, orig_src, rpaths)
            if src_real is None:
                raise RuntimeError(f"Unresolved dylib dependency {dep!r} in {orig_src}")
            dep_name = Path(dep).name
            _enqueue_dylib(src_real, dep_name)
            if dep != f"@loader_path/{dep_name}":
                run_quiet(["install_name_tool", "-change", dep, f"@loader_path/{dep_name}", str(dst)])
        for rp in rpaths:
            if rp.startswith(("/opt/homebrew", "/usr/local", "/Users/")):
                subprocess.run(["install_name_tool", "-delete_rpath", rp, str(dst)], capture_output=True)

    print(f"      Bundled & relocated {len(bundled)} dylibs into Contents/Frameworks")


def stage_app_payload(app_dir: Path) -> None:
    print("[4/6] Staging CamDeck app sources, assets & go2rtc engine ...")
    app_dir.mkdir(parents=True, exist_ok=True)
    for fname in (
        "desktop_app.py",
        "qt_compat.py",
        "mpv_player.py",
        "server.py",
        "micloud.py",
        "stop_service.py",
        "device_profiles.json",
        "LICENSE",
        "THIRD_PARTY_NOTICES.txt",
    ):
        shutil.copy2(ROOT / fname, app_dir / fname)
    for notice in ("LICENSE", "THIRD_PARTY_NOTICES.txt"):
        shutil.copy2(ROOT / notice, app_dir.parent / notice)

    if (ROOT / "camdeck_ui").is_dir():
        shutil.copytree(ROOT / "camdeck_ui", app_dir / "camdeck_ui", ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))

    shutil.copytree(ROOT / "static", app_dir / "static")
    shutil.copytree(ROOT / "assets", app_dir / "assets", ignore=shutil.ignore_patterns("logos"))

    go2rtc_bin = ROOT / "bin" / "go2rtc"
    if not go2rtc_bin.exists():
        raise RuntimeError(f"Missing macOS go2rtc binary: {go2rtc_bin}")
    (app_dir / "bin").mkdir(parents=True, exist_ok=True)
    shutil.copy2(go2rtc_bin, app_dir / "bin" / "go2rtc")
    os.chmod(app_dir / "bin" / "go2rtc", 0o755)

    # Bundle CA certificates so OpenSSL HTTPS requests work on Macs without Homebrew
    certs_dir = app_dir.parent / "certs"
    certs_dir.mkdir(parents=True, exist_ok=True)
    cert_candidates = [
        Path("/opt/homebrew/etc/ca-certificates/cert.pem"),
        Path("/etc/ssl/cert.pem"),
    ]
    cert_src = next((c for c in cert_candidates if c.exists()), None)
    if cert_src is None:
        raise RuntimeError("No CA certificate bundle found for SSL_CERT_FILE")
    shutil.copy2(cert_src.resolve(), certs_dir / "cacert.pem")


def compile_launcher(out_exe: Path) -> None:
    out_exe.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile("w", suffix=".c", delete=False, encoding="utf-8") as tf:
        tf.write(LAUNCHER_C)
        c_path = Path(tf.name)
    try:
        run_quiet([
            "clang",
            "-O2",
            "-arch",
            "arm64",
            f"-mmacosx-version-min={MIN_MACOS_VERSION}",
            "-Wall",
            str(c_path),
            "-o",
            str(out_exe),
        ])
        os.chmod(out_exe, 0o755)
    finally:
        c_path.unlink(missing_ok=True)


def _ver_tuple(raw: str) -> Tuple[int, ...]:
    nums = [int(x) for x in re.findall(r"\d+", str(raw or ""))[:3]]
    return tuple(nums) if nums else (0,)


def _macho_minos(path: Path) -> Optional[str]:
    res = subprocess.run(["xcrun", "vtool", "-show-build", str(path)], capture_output=True, text=True)
    if res.returncode != 0:
        return None
    m = re.search(r"^\s*minos\s+([0-9]+(?:\.[0-9]+)*)", res.stdout, re.MULTILINE)
    return m.group(1) if m else None


def verify_zero_external_deps(bundle: Path, declared_min_os: str = MIN_MACOS_VERSION, strict_minos: bool = True) -> str:
    print("[5/6] Auditing all Mach-O binaries for external path/rpath leaks & minOS compatibility ...")
    leaks: List[str] = []
    minos_violations: List[Tuple[Tuple[int, ...], str, str]] = []
    max_minos_t: Tuple[int, ...] = (0,)
    max_minos_s = declared_min_os
    declared_t = _ver_tuple(declared_min_os)
    count = 0
    for p in bundle.rglob("*"):
        if p.is_symlink() or not p.is_file() or not is_macho(p):
            continue
        count += 1
        rel = str(p.relative_to(bundle))
        _, deps, rpaths = otool_deps(p)
        for dep in deps:
            if dep.startswith(("/opt/homebrew", "/usr/local", "/Users/")):
                leaks.append(f"{rel} -> dylib {dep}")
        for rp in rpaths:
            if rp.startswith(("/opt/homebrew", "/usr/local", "/Users/")):
                # Strip lingering external rpaths from copied stdlib/Qt binaries if writable; re-check after.
                subprocess.run(["install_name_tool", "-delete_rpath", rp, str(p)], capture_output=True)
        _, _, rpaths_after = otool_deps(p)
        for rp in rpaths_after:
            if rp.startswith(("/opt/homebrew", "/usr/local", "/Users/")):
                leaks.append(f"{rel} -> LC_RPATH {rp}")
        minos = _macho_minos(p)
        if minos:
            mt = _ver_tuple(minos)
            if mt > max_minos_t:
                max_minos_t = mt
                max_minos_s = minos
            if mt > declared_t:
                minos_violations.append((mt, minos, rel))
    if leaks:
        sample = "\n  ".join(leaks[:20])
        raise RuntimeError(f"Found {len(leaks)} external dylib/rpath references:\n  {sample}")
    print(f"      Verified {count} Mach-O binaries: 0 external dylib/LC_RPATH leaks (max minos={max_minos_s})")
    if minos_violations:
        minos_violations.sort(reverse=True)
        sample = "\n  ".join(f"{rel}: minos={ms}" for _, ms, rel in minos_violations[:15])
        msg = (
            f"Found {len(minos_violations)} Mach-O binaries exceeding LSMinimumSystemVersion={declared_min_os} "
            f"(actual max minos={max_minos_s}):\n  {sample}\n"
            "Rebuild dependencies on the target minimum macOS version or pass --allow-host-minos for local-host builds."
        )
        if strict_minos:
            raise RuntimeError(msg)
        print(f"      WARNING: {msg}")
    return max_minos_s


def adhoc_sign_bundle(bundle: Path) -> None:
    print("[6/6] Ad-hoc signing all ARM64 Mach-O binaries & bundle ...")
    # Sign inner binaries first (deepest first), then .framework bundles, then outer .app
    machos: List[Path] = []
    for p in bundle.rglob("*"):
        if not p.is_symlink() and p.is_file() and is_macho(p):
            machos.append(p)
    machos.sort(key=lambda x: len(x.parts), reverse=True)
    for m in machos:
        run_quiet(["codesign", "--force", "--sign", "-", str(m)])
    frameworks = sorted(
        (p for p in bundle.rglob("*.framework") if p.is_dir() and not p.is_symlink()),
        key=lambda x: len(x.parts),
        reverse=True,
    )
    for fw in frameworks:
        run_quiet(["codesign", "--force", "--sign", "-", str(fw)])
    run_quiet(["codesign", "--force", "--sign", "-", str(bundle)])


def build_dmg(bundle: Path, out_dmg: Path) -> None:
    print(f"[DMG] Creating compressed installer image: {out_dmg.name} ...")
    with tempfile.TemporaryDirectory(prefix="camdeck_dmg_") as td:
        stage = Path(td)
        shutil.copytree(bundle, stage / bundle.name, symlinks=True)
        os.symlink("/Applications", stage / "Applications")
        guide_txt = (
            f"CamDeck v{APP_VERSION} macOS 安装说明\n"
            "====================================\n\n"
            "1. 将 CamDeck.app 拖到旁边的 Applications（应用程序）文件夹。\n\n"
            "2. 因为免费开源版未购买 Apple 公证签名，首次打开如果提示\n"
            "   「已损坏，无法打开」或「无法验证开发者」，只需打开「终端」\n"
            "   粘贴执行下面这一行命令即可正常打开：\n\n"
            "   xattr -cr /Applications/CamDeck.app\n\n"
            "开源主页与最新版下载：\n"
            "https://github.com/lovemelong1/CamDeck\n"
        )
        (stage / "首次打开打不开看这里.txt").write_text(guide_txt, encoding="utf-8")
        if out_dmg.exists():
            out_dmg.unlink()
        run_quiet([
            "hdiutil", "create",
            "-volname", f"CamDeck {APP_VERSION}",
            "-srcfolder", str(stage),
            "-ov",
            "-format", "UDZO",
            str(out_dmg),
        ])


def main() -> None:
    venv_py = ROOT / ".venv-mac" / "bin" / "python"
    venv_site = Path(
        run_quiet([str(venv_py), "-c", "import site; print(site.getsitepackages()[0])"]).stdout.strip()
    )

    png_src = ROOT / "assets" / "app_icon.png"
    if not png_src.exists():
        raise RuntimeError(f"Missing icon: {png_src}")

    DIST.mkdir(parents=True, exist_ok=True)
    if APP_BUNDLE.exists():
        shutil.rmtree(APP_BUNDLE)

    contents = APP_BUNDLE / "Contents"
    macos_dir = contents / "MacOS"
    frameworks_dir = contents / "Frameworks"
    res_dir = contents / "Resources"
    py_dest = res_dir / "python"
    app_dir = res_dir / "app"

    for d in (macos_dir, frameworks_dir, res_dir):
        d.mkdir(parents=True, exist_ok=True)

    build_icns(png_src, res_dir / "AppIcon.icns")
    compile_launcher(macos_dir / "CamDeck")

    info_plist = f"""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>CamDeck</string>
    <key>CFBundleDisplayName</key>
    <string>CamDeck</string>
    <key>CFBundleIdentifier</key>
    <string>com.camdeck.desktop</string>
    <key>CFBundleVersion</key>
    <string>{APP_VERSION}</string>
    <key>CFBundleShortVersionString</key>
    <string>{APP_VERSION}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleExecutable</key>
    <string>CamDeck</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSLocalNetworkUsageDescription</key>
    <string>CamDeck 需要访问本地局域网以直连您的小米/创米摄像机实时视频流。</string>
    <key>LSMinimumSystemVersion</key>
    <string>{MIN_MACOS_VERSION}</string>
</dict>
</plist>
"""
    plist_path = contents / "Info.plist"
    plist_path.write_text(info_plist, encoding="utf-8")

    strict_minos = "--strict-minos" in sys.argv[1:]
    copy_python_runtime(py_dest, frameworks_dir, venv_site)
    collect_and_relocate_homebrew_dylibs(frameworks_dir, py_dest)
    stage_app_payload(app_dir)
    actual_max_minos = verify_zero_external_deps(APP_BUNDLE, declared_min_os=MIN_MACOS_VERSION, strict_minos=strict_minos)
    if _ver_tuple(actual_max_minos) > _ver_tuple(MIN_MACOS_VERSION):
        plist_path.write_text(
            info_plist.replace(
                f"<string>{MIN_MACOS_VERSION}</string>",
                f"<string>{actual_max_minos}</string>",
            ),
            encoding="utf-8",
        )
        print(f"      Updated Info.plist LSMinimumSystemVersion -> {actual_max_minos} (accurate host-built minOS)")
    adhoc_sign_bundle(APP_BUNDLE)
    build_dmg(APP_BUNDLE, DMG_PATH)

    app_mb = sum(p.stat().st_size for p in APP_BUNDLE.rglob("*") if p.is_file() and not p.is_symlink()) / (1024 * 1024)
    dmg_mb = DMG_PATH.stat().st_size / (1024 * 1024)
    print(f"DONE! Standalone macOS app: {APP_BUNDLE} ({app_mb:.1f} MB)")
    print(f"DONE! macOS DMG installer:  {DMG_PATH} ({dmg_mb:.1f} MB)")


if __name__ == "__main__":
    main()
