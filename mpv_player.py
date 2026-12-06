#!/usr/bin/env python3
"""
High-efficiency, zero-dependency ctypes wrapper for libmpv (API 2.x).
- Windows: Direct Win32 HWND embedding (vo=gpu, hwdec=d3d11va/dxva2/auto-safe)
- macOS:   Native OpenGL render_context for Qt6 QOpenGLWidget (vo=libmpv, hwdec=videotoolbox)
Supports instant GPU aspect-fit switching (fill / fit / stretch), native 4K screenshots,
and zero-CPU native stream-record (.mkv).
"""

from __future__ import annotations

import ctypes
import locale
import os
import platform
import re
import struct
import threading
import time
from ctypes import (
    CFUNCTYPE,
    POINTER,
    Structure,
    byref,
    c_char_p,
    c_double,
    c_int,
    c_int64,
    c_uint64,
    c_ulong,
    c_void_p,
)
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Tuple

# mpv_format enum (include/mpv/client.h API 2.6)
MPV_FORMAT_NONE = 0
MPV_FORMAT_STRING = 1
MPV_FORMAT_OSD_STRING = 2
MPV_FORMAT_FLAG = 3
MPV_FORMAT_INT64 = 4
MPV_FORMAT_DOUBLE = 5

# mpv_event_id enum
MPV_EVENT_NONE = 0
MPV_EVENT_SHUTDOWN = 1
MPV_EVENT_LOG_MESSAGE = 2
MPV_EVENT_START_FILE = 6
MPV_EVENT_END_FILE = 7
MPV_EVENT_FILE_LOADED = 8
MPV_EVENT_IDLE = 11
MPV_EVENT_VIDEO_RECONFIG = 17
MPV_EVENT_AUDIO_RECONFIG = 18
MPV_EVENT_PLAYBACK_RESTART = 21

# mpv_end_file_reason enum
MPV_END_FILE_REASON_EOF = 0
MPV_END_FILE_REASON_STOP = 2
MPV_END_FILE_REASON_QUIT = 3
MPV_END_FILE_REASON_ERROR = 4
MPV_END_FILE_REASON_REDIRECT = 5

# mpv_render_param_type enum (include/mpv/render.h)
MPV_RENDER_PARAM_INVALID = 0
MPV_RENDER_PARAM_API_TYPE = 1
MPV_RENDER_PARAM_OPENGL_INIT_PARAMS = 2
MPV_RENDER_PARAM_OPENGL_FBO = 3
MPV_RENDER_PARAM_FLIP_Y = 4
MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME = 12

# mpv_render_update_flag enum (include/mpv/render.h)
MPV_RENDER_UPDATE_FRAME = 1

MPV_RENDER_API_TYPE_OPENGL = b"opengl"


class MpvEvent(Structure):
    _fields_ = [
        ("event_id", c_int),
        ("error", c_int),
        ("reply_userdata", c_uint64),
        ("data", c_void_p),
    ]


class MpvEventLogMessage(Structure):
    _fields_ = [("prefix", c_char_p), ("level", c_char_p), ("text", c_char_p), ("log_level", c_int)]


class MpvEventEndFile(Structure):
    _fields_ = [
        ("reason", c_int),
        ("error", c_int),
        ("playlist_entry_id", c_int64),
        ("playlist_insert_id", c_int64),
        ("playlist_insert_num_entries", c_int),
    ]


GET_PROC_ADDR_CB = CFUNCTYPE(c_void_p, c_void_p, c_char_p)
RENDER_UPDATE_CB = CFUNCTYPE(None, c_void_p)


class MpvRenderParam(Structure):
    _fields_ = [
        ("type", c_int),
        ("data", c_void_p),
    ]


class MpvOpenGLInitParams(Structure):
    _fields_ = [
        ("get_proc_address", GET_PROC_ADDR_CB),
        ("get_proc_address_ctx", c_void_p),
    ]


class MpvOpenGLFbo(Structure):
    _fields_ = [
        ("fbo", c_int),
        ("w", c_int),
        ("h", c_int),
        ("internal_format", c_int),
    ]


_LIB_CACHE: Optional[ctypes.CDLL] = None
_LIB_ERROR: str = ""
_LIB_LOCK = threading.Lock()
_LIB_PREWARMED: bool = False
_DLL_DIR_HANDLES: List[Any] = []
_MAC_OPENGL_LIB: Optional[ctypes.CDLL] = None
_LIBC_DLSYM: Optional[Any] = None


def _resolve_macos_gl_proc(_ctx: Any, name: bytes) -> int:
    global _MAC_OPENGL_LIB, _LIBC_DLSYM
    if _LIBC_DLSYM is None:
        libc = ctypes.CDLL(None)
        libc.dlsym.argtypes = [c_void_p, c_char_p]
        libc.dlsym.restype = c_void_p
        _LIBC_DLSYM = libc.dlsym
    if _MAC_OPENGL_LIB is None:
        _MAC_OPENGL_LIB = ctypes.CDLL("/System/Library/Frameworks/OpenGL.framework/OpenGL")
    # RTLD_DEFAULT on macOS is (void*)-2
    ptr = _LIBC_DLSYM(c_void_p(-2), name)
    return int(ptr) if ptr else 0


def load_libmpv(bin_dir: Path) -> ctypes.CDLL:
    global _LIB_CACHE, _LIB_ERROR
    if _LIB_CACHE is not None:
        return _LIB_CACHE
    with _LIB_LOCK:
        if _LIB_CACHE is not None:
            return _LIB_CACHE
        return _load_libmpv_unlocked(bin_dir)


def preload_libmpv(bin_dir: Path) -> bool:
    """Warm up libmpv DLL/dylib mapping and one-time FFmpeg/mpv global init off the UI thread."""
    global _LIB_PREWARMED
    try:
        lib = load_libmpv(bin_dir)
        if not _LIB_PREWARMED:
            _LIB_PREWARMED = True
            ctx = lib.mpv_create()
            if ctx:
                try:
                    lib.mpv_set_option_string(ctx, b"vo", b"null")
                    lib.mpv_set_option_string(ctx, b"ao", b"null")
                    lib.mpv_set_option_string(ctx, b"config", b"no")
                    lib.mpv_set_option_string(ctx, b"load-scripts", b"no")
                    lib.mpv_initialize(ctx)
                finally:
                    lib.mpv_terminate_destroy(ctx)
        return True
    except Exception:
        return False


def _load_libmpv_unlocked(bin_dir: Path) -> ctypes.CDLL:
    global _LIB_CACHE, _LIB_ERROR

    # libmpv requires C numeric locale on POSIX/macOS
    if platform.system() != "Windows":
        try:
            locale.setlocale(locale.LC_NUMERIC, "C")
        except Exception:
            pass

    sys_name = platform.system()
    candidates: List[str] = []
    if sys_name == "Windows":
        if hasattr(os, "add_dll_directory") and bin_dir.exists():
            try:
                _DLL_DIR_HANDLES.append(os.add_dll_directory(str(bin_dir)))
            except Exception:
                pass
        os.environ["PATH"] = str(bin_dir) + os.pathsep + os.environ.get("PATH", "")
        candidates = [
            str(bin_dir / "libmpv-2.dll"),
            str(bin_dir / "mpv-2.dll"),
            "libmpv-2.dll",
            "mpv-2.dll",
        ]
    elif sys_name == "Darwin":
        env_mpv = os.environ.get("CAMDECK_LIBMPV_PATH", "").strip()
        candidates = []
        if env_mpv:
            candidates.append(env_mpv)
        # Support standalone CamDeck.app bundle (Contents/Frameworks/libmpv.2.dylib) before Homebrew
        candidates.extend([
            str(bin_dir / "libmpv.2.dylib"),
            str(bin_dir.parent.parent.parent / "Frameworks" / "libmpv.2.dylib"),
            str(bin_dir.parent.parent / "Frameworks" / "libmpv.2.dylib"),
            "/opt/homebrew/lib/libmpv.2.dylib",
            "/usr/local/lib/libmpv.2.dylib",
            "libmpv.2.dylib",
            "libmpv.dylib",
        ])
    else:
        candidates = [
            str(bin_dir / "libmpv.so.2"),
            "libmpv.so.2",
            "libmpv.so",
        ]

    last_err: Optional[Exception] = None
    lib: Optional[ctypes.CDLL] = None
    for path in candidates:
        if os.path.isabs(path) and not os.path.exists(path):
            continue
        try:
            lib = ctypes.CDLL(path)
            break
        except Exception as exc:
            last_err = exc

    # Windows fallback for older GPUs / VMs / 32-bit PCs lacking System32\vulkan-1.dll:
    # Keep system GPU driver's vulkan-1.dll preferred (first pass above), and only enable
    # bundled bin/fallback/vulkan-1.dll when initial load fails.
    if lib is None and sys_name == "Windows":
        fallback_dir = bin_dir / "fallback"
        if fallback_dir.is_dir():
            if hasattr(os, "add_dll_directory"):
                try:
                    _DLL_DIR_HANDLES.append(os.add_dll_directory(str(fallback_dir)))
                except Exception:
                    pass
            os.environ["PATH"] = os.environ.get("PATH", "") + os.pathsep + str(fallback_dir)
            for path in candidates:
                if os.path.isabs(path) and not os.path.exists(path):
                    continue
                try:
                    lib = ctypes.CDLL(path)
                    print(f"[mpv] Loaded {path} using bundled fallback DLLs from {fallback_dir}")
                    break
                except Exception as exc:
                    last_err = exc

    if lib is None:
        _LIB_ERROR = f"无法加载 libmpv 动态库 ({last_err})"
        raise RuntimeError(_LIB_ERROR)

    # Core client API signatures (64-bit pointer safe)
    lib.mpv_client_api_version.argtypes = []
    lib.mpv_client_api_version.restype = c_ulong

    lib.mpv_error_string.argtypes = [c_int]
    lib.mpv_error_string.restype = c_char_p

    lib.mpv_create.argtypes = []
    lib.mpv_create.restype = c_void_p

    lib.mpv_initialize.argtypes = [c_void_p]
    lib.mpv_initialize.restype = c_int

    lib.mpv_request_log_messages.argtypes = [c_void_p, c_char_p]
    lib.mpv_request_log_messages.restype = c_int

    lib.mpv_terminate_destroy.argtypes = [c_void_p]
    lib.mpv_terminate_destroy.restype = None

    lib.mpv_set_option.argtypes = [c_void_p, c_char_p, c_int, c_void_p]
    lib.mpv_set_option.restype = c_int

    lib.mpv_set_option_string.argtypes = [c_void_p, c_char_p, c_char_p]
    lib.mpv_set_option_string.restype = c_int

    lib.mpv_set_property_string.argtypes = [c_void_p, c_char_p, c_char_p]
    lib.mpv_set_property_string.restype = c_int

    lib.mpv_get_property_string.argtypes = [c_void_p, c_char_p]
    lib.mpv_get_property_string.restype = c_void_p

    lib.mpv_get_property.argtypes = [c_void_p, c_char_p, c_int, c_void_p]
    lib.mpv_get_property.restype = c_int

    lib.mpv_command.argtypes = [c_void_p, POINTER(c_char_p)]
    lib.mpv_command.restype = c_int

    lib.mpv_wait_event.argtypes = [c_void_p, c_double]
    lib.mpv_wait_event.restype = POINTER(MpvEvent)

    lib.mpv_free.argtypes = [c_void_p]
    lib.mpv_free.restype = None

    # Render API signatures (for macOS QOpenGLWidget + VideoToolbox zero-copy)
    lib.mpv_render_context_create.argtypes = [POINTER(c_void_p), c_void_p, POINTER(MpvRenderParam)]
    lib.mpv_render_context_create.restype = c_int

    lib.mpv_render_context_set_update_callback.argtypes = [c_void_p, RENDER_UPDATE_CB, c_void_p]
    lib.mpv_render_context_set_update_callback.restype = None

    lib.mpv_render_context_update.argtypes = [c_void_p]
    lib.mpv_render_context_update.restype = c_uint64

    lib.mpv_render_context_render.argtypes = [c_void_p, POINTER(MpvRenderParam)]
    lib.mpv_render_context_render.restype = c_int

    lib.mpv_render_context_free.argtypes = [c_void_p]
    lib.mpv_render_context_free.restype = None

    _LIB_CACHE = lib
    try:
        api_ver = int(lib.mpv_client_api_version())
        print(f"[mpv] Loaded {path} (API {(api_ver >> 16) & 0xFFFF}.{api_ver & 0xFFFF})")
    except Exception:
        pass
    return lib


def _resolve_shader_cache_dir(bin_dir: Optional[Path] = None) -> Optional[Path]:
    """Return a writable GPU shader cache directory to avoid per-tile shader recompilation."""
    sys_name = platform.system()
    candidates: List[Path] = []
    if sys_name == "Windows":
        local_app = os.environ.get("LOCALAPPDATA", "").strip()
        if local_app:
            candidates.append(Path(local_app) / "CamDeck" / "mpv_shader_cache")
        if bin_dir is not None:
            candidates.append(bin_dir.parent / "mpv_shader_cache")
    elif sys_name == "Darwin":
        candidates.append(Path.home() / "Library" / "Caches" / "CamDeck" / "mpv_shader_cache")
    else:
        return None
    for cand in candidates:
        try:
            cand.mkdir(parents=True, exist_ok=True)
            return cand
        except Exception:
            continue
    return None


def _common_high_efficiency_options(
    fit_mode: str = "fill",
    shader_cache_dir: Optional[Path] = None,
    sharp_scaling: bool = False,
) -> Dict[str, str]:
    sys_name = platform.system()
    is_macos = sys_name == "Darwin"
    hwdec = "videotoolbox" if is_macos else ("d3d11va,dxva2,auto-safe" if sys_name == "Windows" else "auto-safe")
    keepaspect = "no" if fit_mode == "stretch" else "yes"
    panscan = "1.0" if fit_mode == "fill" else "0.0"
    opts: Dict[str, str] = {
        "hwdec": hwdec,
        "hwdec-extra-frames": "3",
        "profile": "low-latency",
        "rtsp-transport": "tcp",
        "cache": "no",
        "demuxer-lavf-o": "rtsp_transport=tcp,fflags=nobuffer",
        "demuxer-lavf-analyzeduration": "0.1",
        "demuxer-lavf-probesize": "32768",
        "demuxer-readahead-secs": "0.2",
        "demuxer-max-bytes": "2MiB",
        "demuxer-max-back-bytes": "512KiB",
        "network-timeout": "12",
        # Single-pass hardware bilinear sampling cuts Windows GPU load by ~50-70% and avoids
        # multi-pass HLSL shader compilation stalls on first frame; users who prefer sharper
        # multi-tap scaling can opt into sharp_scaling in Settings.
        "scale": "spline36" if sharp_scaling else "bilinear",
        "dscale": "catmull_rom" if sharp_scaling else "bilinear",
        "cscale": "spline36" if sharp_scaling else "bilinear",
        "deband": "no",
        "dither": "fruit" if sharp_scaling else "no",
        "dither-depth": "no",
        "correct-downscaling": "yes" if sharp_scaling else "no",
        "linear-downscaling": "no",
        "sigmoid-upscaling": "no",
        "hdr-compute-peak": "no",
        "video-sync": "desync",
        "framedrop": "vo",
        "audio-pitch-correction": "no",
        # GPU ASIC hwdec (D3D11VA / VideoToolbox) does not benefit from frame-threading,
        # and threads=1 removes ~2 frames of reorder latency + extra GPU decode surfaces.
        "vd-lavc-threads": "1",
        # Aspect / utilization control
        "keepaspect": keepaspect,
        "panscan": panscan,
        # Clean embedded player state — disable all built-in Lua scripts to avoid
        # spawning 7 idle LuaJIT threads per tile (28+ threads across a 4-camera grid).
        "config": "no",
        "load-scripts": "no",
        "ytdl": "no",
        "load-stats-overlay": "no",
        "load-console": "no",
        "load-auto-profiles": "no",
        "load-select": "no",
        "load-positioning": "no",
        "load-commands": "no",
        "load-context-menu": "no",
        "autoload-files": "no",
        "idle": "yes",
        "keep-open": "no",
        "osc": "no",
        "osd-level": "0",
        "input-default-bindings": "no",
        "input-vo-keyboard": "no",
        "mute": "yes",
        "aid": "no",
        "volume": "100",
        "audio-display": "no",
        "screenshot-format": "jpg",
        "screenshot-jpeg-quality": "92",
    }
    if is_macos and not sharp_scaling:
        opts["gpu-dumb-mode"] = "yes"
    if sys_name in ("Windows", "Darwin") and shader_cache_dir is not None:
        opts["gpu-shader-cache"] = "yes"
        opts["gpu-shader-cache-dir"] = str(shader_cache_dir)
    return opts


class MpvPlayer:
    """Embedded libmpv player supporting both Win32 HWND (wid) and macOS OpenGL FBO (libmpv)."""

    def __init__(
        self,
        bin_dir: Path,
        wid: Optional[int] = None,
        use_opengl_render: bool = False,
        fit_mode: str = "fill",
        sharp_scaling: bool = False,
    ) -> None:
        self.lib = load_libmpv(bin_dir)
        self.bin_dir = bin_dir
        self._shader_cache_dir = _resolve_shader_cache_dir(bin_dir)
        self.wid: int = int(wid) if wid is not None else 0
        self.use_opengl_render: bool = use_opengl_render
        self.fit_mode: str = fit_mode
        self.sharp_scaling: bool = bool(sharp_scaling)
        self.ctx: Optional[int] = None
        self.render_ctx: Optional[int] = None
        self._gl_proc_cb: Optional[Any] = None
        self._update_cb: Optional[Any] = None
        self.current_url: str = ""
        self._init_context()
        self.last_error = ""
        self._last_log_sig = ""
        self._last_log_ts = 0.0
        self.lib.mpv_request_log_messages(self.ctx, b"warn")

    def _apply_options(self, ctx: int, opts: Dict[str, str], required_keys: Tuple[str, ...] = ("vo",)) -> Tuple[bool, int]:
        for k, v in opts.items():
            rc = int(self.lib.mpv_set_option_string(ctx, k.encode("utf-8"), v.encode("utf-8")))
            if rc < 0:
                if k in required_keys:
                    print(f"[mpv] Required option {k}={v} failed: {self.error_string(rc)} ({rc})")
                    return False, rc
                print(f"[mpv] Optional option {k}={v} skipped: {self.error_string(rc)} ({rc})")
        return True, 0

    def _init_context(self) -> None:
        if self.use_opengl_render:
            ctx = self.lib.mpv_create()
            if not ctx:
                raise RuntimeError("mpv_create() 返回空指针")
            opts = _common_high_efficiency_options(self.fit_mode, self._shader_cache_dir, self.sharp_scaling)
            opts["vo"] = "libmpv"
            ok, rc = self._apply_options(ctx, opts, required_keys=("vo",))
            if not ok:
                self.lib.mpv_terminate_destroy(ctx)
                raise RuntimeError(f"libmpv (OpenGL) 选项失败: {self.error_string(rc)} ({rc})")
            rc = self.lib.mpv_initialize(ctx)
            if rc < 0:
                self.lib.mpv_terminate_destroy(ctx)
                raise RuntimeError(f"libmpv (OpenGL) 初始化失败: {self.error_string(rc)} ({rc})")
            self.ctx = ctx
            return

        if not self.wid:
            raise RuntimeError("无效的嵌套窗口句柄 (wid=0)")

        # On Windows, vo=gpu (D3D11) is rock-solid with embedded Win32 HWNDs and never detaches
        # into a floating desktop window during resizes (unlike vo=gpu-next / libplacebo).
        vo_candidates = ["gpu", "direct3d", "gpu-next"] if platform.system() == "Windows" else ["gpu", "libmpv"]
        last_err = -1
        for vo in vo_candidates:
            ctx = self.lib.mpv_create()
            if not ctx:
                raise RuntimeError("mpv_create() 返回空指针")

            wid_val = c_int64(self.wid)
            w_rc = int(self.lib.mpv_set_option(ctx, b"wid", MPV_FORMAT_INT64, byref(wid_val)))
            if w_rc < 0:
                last_err = w_rc
                print(f"[mpv] set wid={self.wid} failed: {self.error_string(w_rc)} ({w_rc})")
                self.lib.mpv_terminate_destroy(ctx)
                continue

            opts = _common_high_efficiency_options(self.fit_mode, self._shader_cache_dir, self.sharp_scaling)
            opts["vo"] = vo
            if platform.system() == "Windows" and vo == "gpu":
                opts["gpu-api"] = "d3d11"
            ok, opt_rc = self._apply_options(ctx, opts, required_keys=("vo",))
            if not ok:
                last_err = opt_rc
                self.lib.mpv_terminate_destroy(ctx)
                continue

            rc = self.lib.mpv_initialize(ctx)
            if rc >= 0:
                self.ctx = ctx
                return
            last_err = rc
            self.lib.mpv_terminate_destroy(ctx)

        raise RuntimeError(f"libmpv 初始化失败: {self.error_string(last_err)} ({last_err})")

    def init_opengl_render(self, on_update: Callable[[], None]) -> None:
        """Must be called from QOpenGLWidget.initializeGL() with active GL context."""
        if not self.ctx or self.render_ctx:
            return
        self._gl_proc_cb = GET_PROC_ADDR_CB(_resolve_macos_gl_proc)
        gl_init = MpvOpenGLInitParams(self._gl_proc_cb, None)
        api_type = ctypes.create_string_buffer(MPV_RENDER_API_TYPE_OPENGL)
        params = (MpvRenderParam * 3)(
            MpvRenderParam(MPV_RENDER_PARAM_API_TYPE, ctypes.cast(api_type, c_void_p)),
            MpvRenderParam(MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, ctypes.cast(byref(gl_init), c_void_p)),
            MpvRenderParam(MPV_RENDER_PARAM_INVALID, None),
        )
        rctx = c_void_p()
        rc = self.lib.mpv_render_context_create(byref(rctx), self.ctx, params)
        if rc < 0:
            raise RuntimeError(f"mpv_render_context_create 失败: {self.error_string(rc)} ({rc})")
        self.render_ctx = rctx.value

        def _cb(_ctx: Any) -> None:
            on_update()

        self._update_cb = RENDER_UPDATE_CB(_cb)
        self.lib.mpv_render_context_set_update_callback(self.render_ctx, self._update_cb, None)

    def update_opengl_render(self) -> int:
        """Advance mpv render state; returns bitmask (MPV_RENDER_UPDATE_FRAME when a new frame is ready)."""
        if not self.render_ctx:
            return 0
        try:
            return int(self.lib.mpv_render_context_update(self.render_ctx))
        except Exception:
            return MPV_RENDER_UPDATE_FRAME

    def render_opengl(self, fbo_id: int, width: int, height: int) -> None:
        """Must be called from QOpenGLWidget.paintGL() with active GL context."""
        if not self.render_ctx or width <= 0 or height <= 0:
            return
        fbo = MpvOpenGLFbo(int(fbo_id), int(width), int(height), 0)
        flip_y = c_int(1)
        block_for_target = c_int(0)
        params = (MpvRenderParam * 4)(
            MpvRenderParam(MPV_RENDER_PARAM_OPENGL_FBO, ctypes.cast(byref(fbo), c_void_p)),
            MpvRenderParam(MPV_RENDER_PARAM_FLIP_Y, ctypes.cast(byref(flip_y), c_void_p)),
            MpvRenderParam(MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME, ctypes.cast(byref(block_for_target), c_void_p)),
            MpvRenderParam(MPV_RENDER_PARAM_INVALID, None),
        )
        self.lib.mpv_render_context_render(self.render_ctx, params)

    def free_opengl_render(self) -> None:
        rctx = self.render_ctx
        self.render_ctx = None
        if rctx:
            try:
                self.lib.mpv_render_context_set_update_callback(rctx, RENDER_UPDATE_CB(0), None)
            except Exception:
                pass
            try:
                self.lib.mpv_render_context_free(rctx)
            except Exception:
                pass
        self._update_cb = None
        self._gl_proc_cb = None

    def error_string(self, code: int) -> str:
        raw = self.lib.mpv_error_string(int(code))
        return raw.decode("utf-8", errors="replace") if raw else str(code)

    def command(self, *args: str) -> int:
        if not self.ctx:
            return -3
        encoded = [a.encode("utf-8") for a in args]
        arr = (c_char_p * (len(encoded) + 1))(*encoded, None)
        return int(self.lib.mpv_command(self.ctx, arr))

    def set_property(self, name: str, value: str) -> int:
        if not self.ctx:
            return -3
        return int(self.lib.mpv_set_property_string(self.ctx, name.encode("utf-8"), value.encode("utf-8")))

    def get_property(self, name: str) -> str:
        if not self.ctx:
            return ""
        ptr = self.lib.mpv_get_property_string(self.ctx, name.encode("utf-8"))
        if not ptr:
            return ""
        try:
            return ctypes.string_at(ptr).decode("utf-8", errors="replace")
        finally:
            self.lib.mpv_free(ptr)

    def get_int_property(self, name: str) -> Optional[int]:
        """Zero-allocation integer property read via mpv_get_property (avoids malloc/free + UTF-8 decode)."""
        if not self.ctx:
            return None
        val = c_int64(0)
        rc = int(self.lib.mpv_get_property(self.ctx, name.encode("utf-8"), MPV_FORMAT_INT64, byref(val)))
        return int(val.value) if rc >= 0 else None

    def get_heartbeat_frame(self) -> Optional[int]:
        """Single lock + int64 read used by steady-state stall watchdog (85% less IPC than get_stats)."""
        return self.get_int_property("estimated-frame-number")

    def set_sharp_scaling(self, enabled: bool) -> None:
        """Toggle high-quality multi-tap GPU shaders live without reconnecting the stream."""
        self.sharp_scaling = bool(enabled)
        if not self.ctx:
            return
        if self.sharp_scaling:
            if platform.system() == "Darwin":
                self.set_property("gpu-dumb-mode", "no")
            self.set_property("scale", "spline36")
            self.set_property("dscale", "catmull_rom")
            self.set_property("cscale", "spline36")
            self.set_property("dither", "fruit")
            self.set_property("correct-downscaling", "yes")
        else:
            self.set_property("scale", "bilinear")
            self.set_property("dscale", "bilinear")
            self.set_property("cscale", "bilinear")
            self.set_property("dither", "no")
            self.set_property("correct-downscaling", "no")
            if platform.system() == "Darwin":
                self.set_property("gpu-dumb-mode", "yes")

    def set_fit_mode(self, mode: str) -> None:
        """Instantly switch GPU aspect rendering: 'fill' (no black bars), 'fit' (16:9 full), 'stretch'."""
        self.fit_mode = mode
        if not self.ctx:
            return
        if mode == "fill":
            self.set_property("keepaspect", "yes")
            self.set_property("panscan", "1.0")
        elif mode == "stretch":
            self.set_property("keepaspect", "no")
            self.set_property("panscan", "0.0")
        else:
            self.set_property("keepaspect", "yes")
            self.set_property("panscan", "0.0")

    def set_zoom(self, zoom: float) -> None:
        """GPU digital zoom: zoom is log2(scale), 0.0 = 1.0x, 1.0 = 2.0x, 3.0 = 8.0x."""
        if not self.ctx:
            return
        z = max(0.0, min(3.0, float(zoom)))
        self.set_property("video-zoom", f"{z:.4f}")

    def set_pan(self, pan_x: float, pan_y: float) -> None:
        """GPU digital pan in normalized video units."""
        if not self.ctx:
            return
        px = max(-0.5, min(0.5, float(pan_x)))
        py = max(-0.5, min(0.5, float(pan_y)))
        self.set_property("video-pan-x", f"{px:.4f}")
        self.set_property("video-pan-y", f"{py:.4f}")

    def reset_zoom(self) -> None:
        if not self.ctx:
            return
        self.set_property("video-zoom", "0")
        self.set_property("video-pan-x", "0")
        self.set_property("video-pan-y", "0")

    def play(self, url: str) -> int:
        self.last_error = ""
        self.current_url = url
        return self.command("loadfile", url, "replace")

    def stop(self) -> None:
        self.current_url = ""
        if self.ctx:
            self.command("stop")

    def set_mute(self, muted: bool) -> None:
        if muted:
            self.set_property("mute", "yes")
            self.set_property("aid", "no")
        else:
            self.set_property("aid", "auto")
            self.set_property("mute", "no")

    def set_volume(self, volume: int) -> None:
        vol = max(0, min(100, int(volume)))
        self.set_property("volume", str(vol))

    def screenshot(self, file_path: Path) -> bool:
        if not self.ctx:
            return False
        rc = self.command("screenshot-to-file", str(file_path), "video")
        return rc >= 0

    def start_record(self, file_path: Path) -> bool:
        if not self.ctx:
            return False
        rc = self.set_property("stream-record", str(file_path))
        return rc >= 0

    def stop_record(self) -> bool:
        if not self.ctx:
            return False
        rc = self.set_property("stream-record", "")
        return rc >= 0

    def poll_events(self) -> List[Tuple[int, int, int]]:
        out: List[Tuple[int, int, int]] = []
        if not self.ctx:
            return out
        deadline = time.monotonic() + 0.010  # 10ms budget so bursty warn logs never starve END_FILE
        for _ in range(256):
            ev_ptr = self.lib.mpv_wait_event(self.ctx, 0.0)
            if not ev_ptr:
                break
            ev = ev_ptr.contents
            if ev.event_id == MPV_EVENT_NONE:
                break
            reason = 0
            err = ev.error
            if ev.event_id == MPV_EVENT_LOG_MESSAGE and ev.data:
                message = ctypes.cast(ev.data, POINTER(MpvEventLogMessage)).contents
                text = (message.text or b"").decode("utf-8", errors="replace").strip()
                text = re.sub(r"(?:https?|rtsp)://\S+", "[media URL]", text)
                prefix = (message.prefix or b"mpv").decode("utf-8", errors="replace")
                if (message.level or b"") in (b"error", b"fatal"):
                    self.last_error = text[:300]
                now_mono = time.monotonic()
                sig = f"{prefix}:{text}"
                if sig != self._last_log_sig or (now_mono - self._last_log_ts) >= 1.0:
                    self._last_log_sig = sig
                    self._last_log_ts = now_mono
                    print(f"[mpv:{prefix}] {text}", flush=True)
            if ev.event_id == MPV_EVENT_END_FILE and ev.data:
                ef = ctypes.cast(ev.data, POINTER(MpvEventEndFile)).contents
                reason = ef.reason
                err = ef.error
            out.append((ev.event_id, err, reason))
            if time.monotonic() >= deadline:
                break
        return out

    def get_readiness_stats(self) -> Dict[str, str]:
        """Lightweight property probe used during 100ms initial frame polling."""
        if not self.ctx:
            return {}
        w = self.get_property("width")
        if not w or w == "0":
            return {"width": w, "height": "", "frames": "", "time_pos": ""}
        return {
            "width": w,
            "height": self.get_property("height"),
            "frames": self.get_property("estimated-frame-number"),
            "time_pos": self.get_property("time-pos"),
        }

    def get_stats(self) -> Dict[str, str]:
        if not self.ctx:
            return {}
        return {
            "codec": (self.get_property("video-format") or self.get_property("video-codec-name") or "").upper(),
            "width": self.get_property("width"),
            "height": self.get_property("height"),
            "hwdec": self.get_property("hwdec-current"),
            "fps": self.get_property("estimated-vf-fps"),
            "time_pos": self.get_property("time-pos"),
            "frames": self.get_property("estimated-frame-number"),
        }

    def destroy(self) -> None:
        self.free_opengl_render()
        ctx = self.ctx
        self.ctx = None
        if ctx:
            try:
                self.lib.mpv_set_property_string(ctx, b"stream-record", b"")
            except Exception:
                pass
            try:
                self.lib.mpv_terminate_destroy(ctx)
            except Exception:
                pass
