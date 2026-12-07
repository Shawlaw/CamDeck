#!/usr/bin/env python3
"""
CamDeck 64-bit (Windows & macOS)
Local backend server combining:
  - Customized go2rtc 64-bit (Xiaomi MISS / CS2 / TUTK P2P streaming -> WebRTC / MSE / RTSP)
  - Mi Cloud CoreApi/MiotApi (QR login, RC4-drop1024 RPC, PTZ, power)
  - Multi-screen Web Monitoring Dashboard
  - Auto-disk snapshots, ffmpeg lossless MP4 + browser MediaRecorder fallback, Media Library & folder opener

Zero third-party Python packages required (Python 3.9+ stdlib only).
"""

from __future__ import annotations

import argparse
import atexit
import base64
import hashlib
import hmac
import ipaddress
import json
import mimetypes
import os
import platform
import re
import secrets
import select
import shutil
import signal
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import webbrowser
import zipfile
import http.client
from http import HTTPStatus
from http.cookies import SimpleCookie
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import queue
from typing import Any, Dict, List, Optional, Tuple

BASE_DIR = Path(__file__).resolve().parent
if str(BASE_DIR) not in sys.path:
    sys.path.insert(0, str(BASE_DIR))

from micloud import MiCloudClient, QRLoginSession


def _resolve_data_dir() -> Path:
    env_dir = (os.environ.get("CAMDECK_DATA_DIR") or os.environ.get("IMICAMERA_DATA_DIR") or "").strip()
    if env_dir:
        p = Path(os.path.expanduser(env_dir)).resolve()
        p.mkdir(parents=True, exist_ok=True)
        return p
    # Never write mutable config/logs/media inside a signed macOS .app bundle
    if platform.system() == "Darwin" and ".app/Contents/" in str(BASE_DIR):
        p = Path.home() / "Library" / "Application Support" / "CamDeck"
        p.mkdir(parents=True, exist_ok=True)
        return p
    probe = BASE_DIR / ".write_probe"
    try:
        probe.write_text("ok", encoding="utf-8")
        probe.unlink(missing_ok=True)
        return BASE_DIR
    except Exception:
        if platform.system() == "Windows":
            base = Path(os.environ.get("LOCALAPPDATA", Path.home() / "AppData" / "Local"))
            p = base / "CamDeck" / "data"
        elif platform.system() == "Darwin":
            p = Path.home() / "Library" / "Application Support" / "CamDeck"
        else:
            p = Path.home() / ".local" / "share" / "camdeck"
        p.mkdir(parents=True, exist_ok=True)
        return p


BIN_DIR = BASE_DIR / "bin"
STATIC_DIR = BASE_DIR / "static"
PROFILES_PATH = BASE_DIR / "device_profiles.json"

DATA_DIR = _resolve_data_dir()
DEFAULT_SNAPSHOT_DIR = DATA_DIR / "snapshots"
DEFAULT_RECORDING_DIR = DATA_DIR / "recordings"
CONFIG_PATH = DATA_DIR / "config.json"
GO2RTC_YAML = DATA_DIR / "go2rtc.yaml"
APP_PROFILE_DIR = DATA_DIR / "app_profile"
LOG_DIR = DATA_DIR / "logs"

HTTPD_SERVER: Optional[ThreadingHTTPServer] = None

SERVER_VERSION = "0.4.4"
GO2RTC_PORT = 1984
GO2RTC_RTSP_PORT = 8554
GO2RTC_WEBRTC_PORT = 8555
APP_PORT = 8787


def _is_docker_mode() -> bool:
    return os.environ.get("CAMDECK_DOCKER", "").strip().lower() in ("1", "true", "yes")


def _env_port(name: str, default: int) -> int:
    raw = os.environ.get(name, "").strip()
    if not raw:
        return default
    try:
        val = int(raw)
        if 1 <= val <= 65535:
            return val
    except ValueError:
        pass
    return default


def _rtsp_credentials() -> Tuple[str, str]:
    user = os.environ.get("CAMDECK_RTSP_USER", "").strip()
    pw = os.environ.get("CAMDECK_RTSP_PASSWORD", "").strip()
    if user and pw:
        return user, pw
    return "", ""


def _webrtc_candidates() -> List[str]:
    raw = os.environ.get("CAMDECK_WEBRTC_CANDIDATES", "").strip()
    if not raw:
        return []
    return [c.strip() for c in raw.split(",") if c.strip()]


def _allowed_hosts_from_env() -> List[str]:
    raw = os.environ.get("CAMDECK_ALLOWED_HOSTS", "").strip()
    if not raw:
        return []
    return [h.strip().lower().rstrip(".") for h in raw.split(",") if h.strip()]

GO2RTC_DOWNLOADS = {
    ("Darwin", "arm64"): ("go2rtc", "https://github.com/AlexxIT/go2rtc/releases/latest/download/go2rtc_mac_arm64.zip"),
    ("Darwin", "x86_64"): ("go2rtc", "https://github.com/AlexxIT/go2rtc/releases/latest/download/go2rtc_mac_amd64.zip"),
    ("Windows", "AMD64"): ("go2rtc.exe", "https://github.com/AlexxIT/go2rtc/releases/latest/download/go2rtc_win64.zip"),
    ("Windows", "x86_64"): ("go2rtc.exe", "https://github.com/AlexxIT/go2rtc/releases/latest/download/go2rtc_win64.zip"),
    ("Windows", "x86"): ("go2rtc.exe", "https://github.com/AlexxIT/go2rtc/releases/latest/download/go2rtc_win32.zip"),
    ("Windows", "i386"): ("go2rtc.exe", "https://github.com/AlexxIT/go2rtc/releases/latest/download/go2rtc_win32.zip"),
    ("Windows", "i686"): ("go2rtc.exe", "https://github.com/AlexxIT/go2rtc/releases/latest/download/go2rtc_win32.zip"),
    ("Linux", "x86_64"): ("go2rtc", "https://github.com/AlexxIT/go2rtc/releases/latest/download/go2rtc_linux_amd64"),
    ("Linux", "aarch64"): ("go2rtc", "https://github.com/AlexxIT/go2rtc/releases/latest/download/go2rtc_linux_arm64"),
}


def load_device_profiles() -> Dict[str, Dict[str, Any]]:
    if not PROFILES_PATH.exists():
        return {}
    try:
        raw = json.loads(PROFILES_PATH.read_text(encoding="utf-8"))
        return {d["model"]: d for d in raw.get("devices", []) if d.get("model")}
    except Exception:
        return {}


DEVICE_PROFILES = load_device_profiles()
_CONFIG_LOCK = threading.RLock()

KNOWN_DUAL_LENS_MODELS = frozenset({
    "isa.camera.hlmax",        # 小米室外摄像机 CW500 双摄版 / C500 双摄版
    "isa.camera.500dh",        # 小米室外摄像机 CW500 双摄版
    "isa.camera.cw300d",       # 小米室外摄像机 CW300 双摄版
    "isa.camera.cw501d",       # 小米室外摄像机 CW500 双摄升级版
    "xiaomi.camera.cw501d",    # 小米室外摄像机 CW500 双摄版
    "xiaomi.camera.cw5014",    # 小米室外摄像机 CW500 4G 双摄版
    "xiaomi.camera.cw701",     # 小米室外摄像机 CW700S / 双摄版
    "xiaomi.camera.hl4g",      # 小米室外摄像机 4 4G 双摄版
    "xiaomi.camera.501dh",     # 小米室外双摄版
    "xiaomi.camera.72ac1",     # 小米智能摄像机 C300 双摄版
    "xiaomi.camera.082ac1",    # 小米智能摄像机 4 双摄版
    "xiaomi.camera.082ae2",    # 小米智能摄像机 4 双摄版
    "xiaomi.camera.odc302",    # 小米室外摄像机双摄版
    "xiaomi.camera.odg301",    # 小米室外摄像机 4G 双摄版
    "xiaomi.camera.bw701a",    # 小米太阳能摄像机 4 Pro 4G 双摄版
    "xiaomi.camera.qp2c",      # 小米智能摄像机双摄版
    "xiaomi.camera.4dc304",    # 小米智能摄像机双摄版
    "chuangmi.camera.72ac1",   # 小米智能摄像机 C300 双摄版
    "chuangmi.camera.072ae2",  # 小米智能摄像机 C300 双摄版
    "chuangmi.camera.068ac1",  # 小米智能摄像机 C500 双摄版
    "chuangmi.camera.111ae1",  # 小白智能摄像机双摄版
    "chuangmi.camera.111ac1",  # 小白智能摄像机 A2 双摄版
    "chuangmi.camera.075ae1",  # 创米双摄摄像机
    "mxiang.camera.c500ch",    # 小米智能摄像机 C500 双摄版
    "mxiang.camera.c500os",    # 小米智能摄像机 C500 双摄版（海外）
    "xiaovv.camera.xvvc10",    # 小白 / xiaovv 双摄摄像机
})


def append_query_params(url: str, extra: Dict[str, str]) -> str:
    """Return URL with extra query parameters cleanly set (idempotent, no duplicates)."""
    if not url or not extra:
        return url
    u = urllib.parse.urlparse(url)
    q = urllib.parse.parse_qs(u.query, keep_blank_values=True)
    for k, v in extra.items():
        if v == "":
            q.pop(k, None)
        else:
            q[k] = [str(v)]
    return urllib.parse.urlunparse((u.scheme, u.netloc, u.path, u.params, urllib.parse.urlencode(q, doseq=True), u.fragment))


def is_dual_lens_camera(model: str, did: str = "", camera_meta: Optional[Dict[str, Any]] = None) -> bool:
    """Determine whether a Xiaomi camera exposes a second lens via go2rtc channel=2."""
    if did and isinstance(camera_meta, dict):
        meta = camera_meta.get(did)
        if isinstance(meta, dict) and "dual_lens" in meta and meta["dual_lens"] is not None:
            return bool(meta["dual_lens"])
    m = (model or "").strip().lower()
    if not m or ".cateye." in m or "doorbell" in m:
        return False
    return (m in KNOWN_DUAL_LENS_MODELS) or ("dual" in m)


def expand_dual_lens_cameras(
    cams: List[Dict[str, Any]],
    camera_meta: Optional[Dict[str, Any]] = None,
) -> List[Dict[str, Any]]:
    """Idempotently expand dual-lens cameras into primary (PTZ) + secondary (channel=2 fixed) entries."""
    out: List[Dict[str, Any]] = []
    for raw in cams:
        if not isinstance(raw, dict):
            continue
        sid = str(raw.get("stream_id") or "")
        ch = str(raw.get("channel") or "").strip()
        if ch == "2" or sid.endswith("_ch2"):
            continue
        did = str(raw.get("did") or "")
        model = str(raw.get("model") or "")
        raw_name = str(raw.get("base_name") or raw.get("name") or sid)
        if raw_name.endswith(" · 云台") and (raw.get("dual_lens") or raw.get("lens_role") == "ptz"):
            raw_name = raw_name[:-5]
        dual = bool(did and is_dual_lens_camera(model, did, camera_meta))

        primary = dict(raw)
        primary["base_name"] = raw_name
        primary["channel"] = ""
        primary["dual_lens"] = dual
        if dual:
            primary["name"] = f"{raw_name} · 云台" if raw_name else "云台"
            primary["lens_role"] = "ptz"
        else:
            primary["name"] = raw_name
            primary["lens_role"] = ""
        out.append(primary)

        if dual:
            ch2_sid = f"cam_{did}_ch2"
            fixed = dict(primary)
            fixed["stream_id"] = ch2_sid
            fixed["name"] = f"{raw_name} · 固定" if raw_name else "固定"
            fixed["channel"] = "2"
            fixed["lens_role"] = "fixed"
            fixed["ptz"] = False
            if fixed.get("base_url"):
                fixed["base_url"] = append_query_params(str(fixed["base_url"]), {"channel": "2"})
            if fixed.get("current_url"):
                fixed["current_url"] = append_query_params(str(fixed["current_url"]), {"channel": "2"})
            fixed["rtsp_url"] = f"rtsp://127.0.0.1:{GO2RTC_RTSP_PORT}/{ch2_sid}"
            out.append(fixed)
    return out


def _write_private_atomic(path: Path, text: str) -> None:
    """Atomically write sensitive UTF-8 text with 0600 permissions from creation and fsync."""
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(
        f".{path.name}.{os.getpid()}.{threading.get_ident()}.{secrets.token_hex(4)}.tmp"
    )
    data = text.encode("utf-8")
    try:
        if platform.system() != "Windows":
            fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        else:
            fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_EXCL)
        try:
            with os.fdopen(fd, "wb") as fp:
                fp.write(data)
                fp.flush()
                os.fsync(fp.fileno())
        except Exception:
            raise
        os.replace(tmp, path)
    except Exception:
        try:
            if tmp.exists():
                tmp.unlink()
        except Exception:
            pass
        raise


def load_config() -> Dict[str, Any]:
    with _CONFIG_LOCK:
        if CONFIG_PATH.exists():
            try:
                data = json.loads(CONFIG_PATH.read_text(encoding="utf-8"))
                if isinstance(data, dict):
                    return data
            except Exception as exc:
                print(f"[config] Failed to parse {CONFIG_PATH}: {exc}", file=sys.stderr)
                try:
                    backup = CONFIG_PATH.with_name(f"{CONFIG_PATH.name}.corrupt-{int(time.time())}")
                    if not backup.exists():
                        os.replace(CONFIG_PATH, backup)
                except Exception:
                    pass
        return {"accounts": {}, "region": "cn", "camera_meta": {}, "media_dir": ""}


def save_config(cfg: Dict[str, Any]) -> None:
    with _CONFIG_LOCK:
        _write_private_atomic(CONFIG_PATH, json.dumps(cfg, ensure_ascii=False, indent=2))


def get_media_dirs() -> Tuple[Path, Path, str]:
    """Return (snapshot_dir, recording_dir, custom_media_dir_str)."""
    cfg = load_config()
    custom = str(cfg.get("media_dir", "") or "").strip()
    custom_snap = str(cfg.get("snapshot_dir", "") or "").strip()
    custom_rec = str(cfg.get("recording_dir", "") or "").strip()

    if custom_snap:
        s_dir = Path(os.path.expanduser(custom_snap)).resolve()
    elif custom:
        s_dir = Path(os.path.expanduser(custom)).resolve() / "snapshots"
    else:
        s_dir = DEFAULT_SNAPSHOT_DIR

    if custom_rec:
        r_dir = Path(os.path.expanduser(custom_rec)).resolve()
    elif custom:
        r_dir = Path(os.path.expanduser(custom)).resolve() / "recordings"
    else:
        r_dir = DEFAULT_RECORDING_DIR

    try:
        s_dir.mkdir(parents=True, exist_ok=True)
    except Exception:
        s_dir = DEFAULT_SNAPSHOT_DIR
        s_dir.mkdir(parents=True, exist_ok=True)
    try:
        r_dir.mkdir(parents=True, exist_ok=True)
    except Exception:
        r_dir = DEFAULT_RECORDING_DIR
        r_dir.mkdir(parents=True, exist_ok=True)
    return s_dir, r_dir, custom


def set_media_dirs(
    snapshot_dir: Optional[str] = None,
    recording_dir: Optional[str] = None,
    reset_default: bool = False,
) -> Tuple[Path, Path]:
    """Persist custom snapshot / recording directories cleanly in config.json."""
    cfg = load_config()
    if reset_default:
        cfg["media_dir"] = ""
        cfg["snapshot_dir"] = ""
        cfg["recording_dir"] = ""
    else:
        if snapshot_dir is not None:
            cfg["snapshot_dir"] = str(snapshot_dir).strip()
        if recording_dir is not None:
            cfg["recording_dir"] = str(recording_dir).strip()
    save_config(cfg)
    s_dir, r_dir, _ = get_media_dirs()
    return s_dir, r_dir


def open_in_file_manager(target_dir: Path) -> None:
    target_dir.mkdir(parents=True, exist_ok=True)
    sys_name = platform.system()
    if sys_name == "Darwin":
        subprocess.Popen(["open", str(target_dir)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    elif sys_name == "Windows":
        subprocess.Popen(["explorer", str(target_dir)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    else:
        subprocess.Popen(["xdg-open", str(target_dir)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def sanitize_stream_name(name: str, fallback: str) -> str:
    clean = re.sub(r"[^a-zA-Z0-9_\u4e00-\u9fff-]+", "_", (name or "").strip()).strip("_")
    return clean[:60] or fallback


def unique_media_path(directory: Path, stem: str, ext: str) -> Path:
    """Return a non-colliding file path inside directory (appends _1, _2, ... on same-second collisions)."""
    ext_norm = ext if ext.startswith(".") else f".{ext}"
    cand = directory / f"{stem}{ext_norm}"
    idx = 1
    while cand.exists():
        cand = directory / f"{stem}_{idx}{ext_norm}"
        idx += 1
    return cand


def _yaml_quote(value: Any) -> str:
    """Safely encode a string as a double-quoted YAML scalar (escapes backslashes, quotes, and newlines)."""
    return json.dumps(str(value), ensure_ascii=False)


def _is_allowed_qr_url(raw_url: str) -> bool:
    """Allow proxying QR images only from official Xiaomi HTTPS domains."""
    try:
        u = urllib.parse.urlparse(raw_url)
    except Exception:
        return False
    if u.scheme != "https" or u.username or u.password:
        return False
    if u.port not in (None, 443):
        return False
    host = (u.hostname or "").lower().rstrip(".")
    return host in ("xiaomi.com", "mi.com") or host.endswith((".xiaomi.com", ".mi.com"))


def _yaml_unquote(raw: str) -> str:
    s = raw.strip()
    if len(s) >= 2 and s[0] == '"' and s[-1] == '"':
        try:
            decoded = json.loads(s)
            if isinstance(decoded, str):
                return decoded
        except Exception:
            pass
        return s[1:-1]
    if len(s) >= 2 and s[0] == "'" and s[-1] == "'":
        return s[1:-1].replace("''", "'")
    return s


def parse_go2rtc_xiaomi_yaml() -> Dict[str, str]:
    if not GO2RTC_YAML.exists():
        return {}
    accounts: Dict[str, str] = {}
    in_xiaomi = False
    for line in GO2RTC_YAML.read_text(encoding="utf-8", errors="ignore").splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if not line.startswith((" ", "\t")):
            in_xiaomi = stripped.startswith("xiaomi:")
            continue
        if in_xiaomi and ":" in stripped:
            k, v = stripped.split(":", 1)
            uid = _yaml_unquote(k)
            tok = _yaml_unquote(v)
            if uid and tok:
                accounts[uid] = tok
    return accounts


def write_go2rtc_yaml(accounts: Dict[str, str], bind_host: str = "127.0.0.1") -> None:
    # Always keep go2rtc HTTP API on loopback with no wildcard CORS so account passTokens
    # and engine control endpoints are never exposed to LAN peers or cross-origin browsers.
    webrtc_listen = f"{bind_host}:{GO2RTC_WEBRTC_PORT}" if bind_host and bind_host != "0.0.0.0" else f":{GO2RTC_WEBRTC_PORT}"
    rtsp_user, rtsp_pass = _rtsp_credentials()
    candidates = _webrtc_candidates()
    lines = [
        "api:",
        f'  listen: "127.0.0.1:{GO2RTC_PORT}"',
        "rtsp:",
        f'  listen: "{bind_host}:{GO2RTC_RTSP_PORT}"',
    ]
    if rtsp_user and rtsp_pass:
        lines.append(f"  username: {_yaml_quote(rtsp_user)}")
        lines.append(f"  password: {_yaml_quote(rtsp_pass)}")
    lines.extend([
        "webrtc:",
        f'  listen: "{webrtc_listen}"',
    ])
    if candidates:
        lines.append("  candidates:")
        for cand in candidates:
            lines.append(f"    - {_yaml_quote(cand)}")
    lines.extend([
        "log:",
        "  level: info",
    ])
    if accounts:
        lines.append("xiaomi:")
        for uid, token in accounts.items():
            lines.append(f"  {_yaml_quote(uid)}: {_yaml_quote(token)}")
    with _CONFIG_LOCK:
        _write_private_atomic(GO2RTC_YAML, "\n".join(lines) + "\n")


_LOG_SECRET_RE = re.compile(
    r"(passToken|serviceToken|ssecurity)\s*[:=]\s*[^\s,;\"']+|V1:[A-Za-z0-9+/=_-]{12,}",
    re.IGNORECASE,
)


def _redact_log_line(line: str) -> str:
    return _LOG_SECRET_RE.sub(lambda m: f"{m.group(1)}=[REDACTED]" if m.group(1) else "V1:[REDACTED]", line)


def _is_packaged_distribution() -> bool:
    if os.environ.get("CAMDECK_NO_ENGINE_DOWNLOAD") == "1":
        return True
    if (BASE_DIR / "runtime").is_dir():
        return True
    if ".app/Contents/" in str(BASE_DIR).replace("\\", "/"):
        return True
    return False


class Go2RTCManager:
    def __init__(self, bind_host: str = "127.0.0.1") -> None:
        self.bind_host = bind_host
        self.proc: Optional[subprocess.Popen] = None
        self.lock = threading.Lock()
        self.binary_path = self._resolve_binary_path()
        self._http_pool: "queue.LifoQueue[Tuple[int, http.client.HTTPConnection]]" = queue.LifoQueue(maxsize=8)

    def _clear_http_pool(self) -> None:
        while True:
            try:
                _p, conn = self._http_pool.get_nowait()
            except queue.Empty:
                break
            try:
                conn.close()
            except Exception:
                pass

    def _resolve_binary_path(self) -> Path:
        if platform.system() == "Windows":
            # Strictly require CamDeck's patched engine binary; never silently fall back
            # to legacy/unpatched go2rtc.exe lacking Host/Origin checks and SD timeline API.
            if struct.calcsize("P") == 4:
                return BIN_DIR / "go2rtc_win32.exe"
            return BIN_DIR / "go2rtc_sd4.exe"
        return BIN_DIR / "go2rtc"

    def ensure_binary(self) -> Path:
        if self.binary_path.exists():
            return self.binary_path

        if _is_packaged_distribution() or os.environ.get("CAMDECK_ALLOW_UPSTREAM_GO2RTC") != "1":
            raise RuntimeError(
                f"后台服务文件缺失或被安全软件隔离：{self.binary_path}。"
                "请重新安装 CamDeck 或将安装目录加入安全软件白名单。"
            )

        sys_name = platform.system()
        arch = platform.machine()
        info = GO2RTC_DOWNLOADS.get((sys_name, arch))
        if not info:
            raise RuntimeError(
                f"Unsupported platform ({sys_name}/{arch}). Please build go2rtc via engine_patch/build_engine.py"
            )
        exe_name, url = info
        BIN_DIR.mkdir(parents=True, exist_ok=True)
        print(f"[go2rtc] Binary not found. Downloading from {url} ...")
        tmp_path = BIN_DIR / ("go2rtc_dl.zip" if url.endswith(".zip") else exe_name)
        urllib.request.urlretrieve(url, tmp_path)
        if url.endswith(".zip"):
            with zipfile.ZipFile(tmp_path, "r") as zf:
                zf.extractall(BIN_DIR)
            tmp_path.unlink(missing_ok=True)
        target = BIN_DIR / exe_name
        if sys_name != "Windows":
            target.chmod(0o755)
        self.binary_path = target
        print(f"[go2rtc] Installed at {target}")
        return target

    def is_ready(self) -> bool:
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{GO2RTC_PORT}/api", timeout=0.25) as r:
                return r.status == 200
        except Exception:
            return False

    def _is_own_go2rtc_on_port(self, port: int) -> bool:
        """Return True only if the go2rtc instance on `port` belongs to this CamDeck data dir."""
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/api", timeout=0.35) as r:
                if r.status != 200:
                    return False
                info = json.loads(r.read().decode("utf-8", errors="ignore"))
            cfg_path = str(info.get("config_path") or "").strip()
            if not cfg_path:
                return False
            try:
                if GO2RTC_YAML.exists() and Path(cfg_path).exists():
                    return os.path.samefile(cfg_path, str(GO2RTC_YAML))
            except Exception:
                pass
            return os.path.normcase(os.path.realpath(cfg_path)) == os.path.normcase(
                os.path.realpath(str(GO2RTC_YAML))
            )
        except Exception:
            return False

    @staticmethod
    def _is_local_port_free(port: int, *, host: str = "127.0.0.1", check_udp: bool = False) -> bool:
        """Check whether a local TCP (and optionally UDP) port can be bound without conflict."""
        # Probe active TCP listeners on both 127.0.0.1 and wildcard 0.0.0.0 first.
        probe_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        try:
            probe_sock.settimeout(0.05)
            if probe_sock.connect_ex(("127.0.0.1", port)) == 0:
                return False
        except Exception:
            pass
        finally:
            probe_sock.close()

        bind_host = "127.0.0.1" if not host or host == "0.0.0.0" else host
        tcp_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        try:
            if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
                try:
                    tcp_sock.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
                except Exception:
                    pass
            tcp_sock.bind((bind_host, port))
        except OSError:
            return False
        finally:
            tcp_sock.close()

        if check_udp:
            udp_sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            try:
                udp_sock.bind((bind_host, port))
            except OSError:
                return False
            finally:
                udp_sock.close()
        return True

    @classmethod
    def _pick_free_port(
        cls,
        preferred: int,
        *,
        host: str = "127.0.0.1",
        check_udp: bool = False,
        exclude: Optional[set[int]] = None,
    ) -> int:
        blocked = exclude or set()
        for cand in range(preferred, preferred + 65):
            if cand in blocked:
                continue
            if cls._is_local_port_free(cand, host=host, check_udp=check_udp):
                return cand
        # Last resort: ask OS for an ephemeral port
        for _ in range(16):
            s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            try:
                s.bind(("127.0.0.1", 0))
                cand = int(s.getsockname()[1])
            finally:
                s.close()
            if cand not in blocked and cls._is_local_port_free(cand, host=host, check_udp=check_udp):
                return cand
        return preferred

    def _select_available_ports(self) -> Tuple[int, int, int]:
        global GO2RTC_PORT, GO2RTC_RTSP_PORT, GO2RTC_WEBRTC_PORT
        orig = (GO2RTC_PORT, GO2RTC_RTSP_PORT, GO2RTC_WEBRTC_PORT)
        used: set[int] = set()
        api_p = self._pick_free_port(GO2RTC_PORT, host="127.0.0.1", check_udp=False, exclude=used)
        used.add(api_p)
        rtsp_p = self._pick_free_port(GO2RTC_RTSP_PORT, host=self.bind_host, check_udp=False, exclude=used)
        used.add(rtsp_p)
        webrtc_p = self._pick_free_port(GO2RTC_WEBRTC_PORT, host=self.bind_host, check_udp=True, exclude=used)
        GO2RTC_PORT, GO2RTC_RTSP_PORT, GO2RTC_WEBRTC_PORT = api_p, rtsp_p, webrtc_p
        if (api_p, rtsp_p, webrtc_p) != orig:
            print(
                f"[go2rtc] Port conflict detected on {orig}; "
                f"using free local ports api={api_p} rtsp={rtsp_p} webrtc={webrtc_p}"
            )
        return api_p, rtsp_p, webrtc_p

    def supports_sd_playback(self) -> bool:
        try:
            with urllib.request.urlopen(
                f"http://127.0.0.1:{GO2RTC_PORT}/api/xiaomi/playback?did=__probe__",
                timeout=0.5,
            ) as r:
                return r.status == 200
        except Exception:
            return False

    def _is_expected_win_binary_running(self) -> bool:
        if platform.system() != "Windows":
            return True
        want_name = self._resolve_binary_path().name.lower()
        try:
            cf = getattr(subprocess, "CREATE_NO_WINDOW", 0)
            out = subprocess.check_output(
                ["tasklist", "/FI", f"IMAGENAME eq {want_name}", "/NH"],
                stderr=subprocess.DEVNULL,
                creationflags=cf,
                timeout=2,
            ).decode("mbcs", errors="replace").lower()
            return want_name in out
        except Exception:
            return True

    def _kill_all_go2rtc_unlocked(self) -> None:
        self.stop_unlocked()
        try:
            if platform.system() == "Windows":
                cf = getattr(subprocess, "CREATE_NO_WINDOW", 0)
                bin_prefix = str(BIN_DIR.resolve()).replace("'", "''")
                ps_cmd = (
                    f"$p = '{bin_prefix}'; "
                    "Get-CimInstance Win32_Process -Filter \"Name LIKE 'go2rtc%.exe'\" | "
                    "Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($p, [System.StringComparison]::OrdinalIgnoreCase) } | "
                    "ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }"
                )
                subprocess.run(
                    ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", ps_cmd],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    creationflags=cf,
                    timeout=5,
                )
            else:
                subprocess.run(
                    ["pkill", "-f", str(BIN_DIR / "go2rtc")],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    timeout=3,
                )
        except Exception:
            pass
        for _ in range(40):
            if not self.is_ready():
                break
            time.sleep(0.05)

    def stop_all_existing(self) -> None:
        with self.lock:
            self._kill_all_go2rtc_unlocked()

    def start(self) -> None:
        with self.lock:
            self.binary_path = self._resolve_binary_path()
            if self.is_ready():
                if self._is_own_go2rtc_on_port(GO2RTC_PORT):
                    if self.supports_sd_playback() and self._is_expected_win_binary_running():
                        return
                    # Older CamDeck go2rtc binary is holding our port — upgrade it cleanly!
                    self._kill_all_go2rtc_unlocked()
                else:
                    # Another app (e.g. Home Assistant / Frigate) holds GO2RTC_PORT — never kill it;
                    # fall back cleanly to free local ports below.
                    print(f"[go2rtc] Port {GO2RTC_PORT} is used by another application; selecting fallback ports.")
            self.stop_unlocked()
            self._select_available_ports()
            exe = self.ensure_binary()
            cfg = load_config()
            yaml_accounts = parse_go2rtc_xiaomi_yaml()
            merged: Dict[str, str] = dict(yaml_accounts)
            for uid, info in cfg.get("accounts", {}).items():
                if info.get("passToken"):
                    merged[str(uid)] = info["passToken"]
            write_go2rtc_yaml(merged, self.bind_host)

            creationflags = 0
            if platform.system() == "Windows":
                creationflags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
            self.proc = subprocess.Popen(
                [str(exe), "-config", str(GO2RTC_YAML)],
                cwd=str(BASE_DIR),
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                creationflags=creationflags,
            )
            threading.Thread(target=self._drain_logs, args=(self.proc,), daemon=True).start()

            for _ in range(200):
                if self.proc.poll() is not None:
                    raise RuntimeError("go2rtc exited unexpectedly during startup.")
                if self.is_ready():
                    print(f"[go2rtc] Ready on http://127.0.0.1:{GO2RTC_PORT}")
                    return
                time.sleep(0.03)
            raise RuntimeError("Timed out waiting for go2rtc HTTP API.")

    def _drain_logs(self, proc: subprocess.Popen) -> None:
        if not proc.stdout:
            return
        for raw in proc.stdout:
            line = raw.decode("utf-8", errors="replace").rstrip()
            if line:
                print(f"[go2rtc] {_redact_log_line(line)}")

    def stop_unlocked(self) -> None:
        if self.proc and self.proc.poll() is None:
            try:
                if platform.system() == "Windows":
                    self.proc.kill()
                else:
                    self.proc.terminate()
                self.proc.wait(timeout=0.6)
            except Exception:
                try:
                    self.proc.kill()
                except Exception:
                    pass
        self.proc = None
        self._clear_http_pool()

    def stop(self) -> None:
        with self.lock:
            self.stop_unlocked()

    def restart(self) -> None:
        self.stop()
        self.start()

    def api_request(
        self,
        path: str,
        method: str = "GET",
        body: Optional[bytes] = None,
        content_type: Optional[str] = None,
        timeout: float = 20.0,
    ) -> Tuple[int, bytes, str]:
        port = GO2RTC_PORT
        headers: Dict[str, str] = {"Connection": "keep-alive"}
        if content_type:
            headers["Content-Type"] = content_type
        if body is not None:
            headers["Content-Length"] = str(len(body))

        for attempt in range(2):
            conn: Optional[http.client.HTTPConnection] = None
            reused = False
            if attempt == 0:
                while True:
                    try:
                        p_cached, c_cached = self._http_pool.get_nowait()
                    except queue.Empty:
                        break
                    if p_cached == port:
                        conn = c_cached
                        reused = True
                        break
                    try:
                        c_cached.close()
                    except Exception:
                        pass
            if conn is None:
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
            else:
                conn.timeout = timeout
                if conn.sock is not None:
                    try:
                        conn.sock.settimeout(timeout)
                    except Exception:
                        pass
            try:
                conn.request(method, path, body=body, headers=headers)
                resp = conn.getresponse()
                data = resp.read()
                ctype = resp.getheader("Content-Type") or (
                    "application/json" if 200 <= resp.status < 300 else "text/plain"
                )
                status = int(resp.status)
                should_keep = (
                    (resp.getheader("Connection") or "").lower() != "close"
                    and not getattr(resp, "will_close", False)
                )
                if should_keep:
                    try:
                        self._http_pool.put_nowait((port, conn))
                    except queue.Full:
                        try:
                            conn.close()
                        except Exception:
                            pass
                else:
                    try:
                        conn.close()
                    except Exception:
                        pass
                return status, data, ctype
            except (http.client.RemoteDisconnected, http.client.BadStatusLine, ConnectionError, BrokenPipeError, OSError):
                try:
                    conn.close()
                except Exception:
                    pass
                if reused and attempt == 0:
                    continue
                raise
        raise RuntimeError("go2rtc HTTP request failed")


class RecordingManager:
    def __init__(self) -> None:
        self.active: Dict[str, Dict[str, Any]] = {}
        self.lock = threading.Lock()
        self.ffmpeg = self._find_ffmpeg()

    def _find_ffmpeg(self) -> Optional[str]:
        local_name = "ffmpeg.exe" if platform.system() == "Windows" else "ffmpeg"
        local_bin = BIN_DIR / local_name
        if local_bin.exists():
            return str(local_bin)
        return shutil.which("ffmpeg")

    def start(self, stream_name: str, camera_name: str = "") -> Dict[str, Any]:
        if not self.ffmpeg:
            raise RuntimeError("NO_FFMPEG")
        with self.lock:
            if stream_name in self.active:
                return self.active[stream_name]["meta"]
            _, rec_dir, _ = get_media_dirs()
            ts = time.strftime("%Y%m%d_%H%M%S")
            prefix = sanitize_stream_name(camera_name or stream_name, "cam")
            out_file = unique_media_path(rec_dir, f"{prefix}_{ts}", ".mp4")
            rtsp_user, rtsp_pass = _rtsp_credentials()
            if rtsp_user and rtsp_pass:
                auth_part = f"{urllib.parse.quote(rtsp_user, safe='')}:{urllib.parse.quote(rtsp_pass, safe='')}@"
            else:
                auth_part = ""
            rtsp_url = f"rtsp://{auth_part}127.0.0.1:{GO2RTC_RTSP_PORT}/{urllib.parse.quote(stream_name)}"
            cmd = [
                self.ffmpeg,
                "-y",
                "-rtsp_transport",
                "tcp",
                "-i",
                rtsp_url,
                "-c",
                "copy",
                "-movflags",
                "+faststart",
                str(out_file),
            ]
            creationflags = getattr(subprocess, "CREATE_NO_WINDOW", 0) if platform.system() == "Windows" else 0
            proc = subprocess.Popen(
                cmd,
                stdin=subprocess.PIPE,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                creationflags=creationflags,
            )
            meta = {"stream": stream_name, "file": out_file.name, "path": str(out_file), "started_at": time.time(), "mode": "ffmpeg"}
            self.active[stream_name] = {"proc": proc, "meta": meta}
            return meta

    def stop(self, stream_name: str) -> Dict[str, Any]:
        with self.lock:
            entry = self.active.pop(stream_name, None)
            if not entry:
                return {"stopped": False}
            proc: subprocess.Popen = entry["proc"]
            if proc.poll() is None:
                try:
                    if proc.stdin:
                        proc.stdin.write(b"q\n")
                        proc.stdin.flush()
                    proc.wait(timeout=5)
                except Exception:
                    proc.terminate()
            return {"stopped": True, **entry["meta"]}

    def stop_all(self) -> None:
        for name in list(self.active.keys()):
            self.stop(name)

    def list_active(self) -> List[str]:
        with self.lock:
            for k in list(self.active.keys()):
                if self.active[k]["proc"].poll() is not None:
                    self.active.pop(k, None)
            return list(self.active.keys())


class Go2RTCStreamRecorder:
    """Zero-dependency, zero-CPU box-aligned fMP4 recorder using go2rtc's built-in /api/stream.mp4 muxer.

    Owns an exclusive temporary file in the worker thread and publishes atomically to out_path only
    when the worker finishes with at least one complete media fragment (moof + mdat), so stopping
    mid-connect can never race with the writer or leave behind a 0-byte corrupt file.
    """

    def __init__(self, stream_name: str, out_path: Path, port: Optional[int] = None) -> None:
        self.stream_name = stream_name
        self.out_path = Path(out_path)
        self.port = int(GO2RTC_PORT if port is None else port)
        self._stop_ev = threading.Event()
        self.done_ev = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._resp: Optional[Any] = None
        self._resp_lock = threading.Lock()
        self.bytes_written: int = 0
        self.mdat_count: int = 0
        self.published: bool = False
        self.error: str = ""

    @property
    def is_running(self) -> bool:
        th = self._thread
        return th is not None and th.is_alive()

    def start(self) -> bool:
        if self.is_running:
            return True
        self.out_path.parent.mkdir(parents=True, exist_ok=True)
        self._stop_ev.clear()
        self.done_ev.clear()
        self.bytes_written = 0
        self.mdat_count = 0
        self.published = False
        self.error = ""
        self._thread = threading.Thread(target=self._run, name=f"rec-{self.stream_name}", daemon=True)
        self._thread.start()
        return True

    @staticmethod
    def _read_exact(resp: Any, n: int) -> Optional[bytes]:
        buf = bytearray()
        while len(buf) < n:
            chunk = resp.read(n - len(buf))
            if not chunk:
                return None
            buf.extend(chunk)
        return bytes(buf)

    def _run(self) -> None:
        qs = urllib.parse.urlencode({"src": self.stream_name, "mp4": "flac"})
        url = f"http://127.0.0.1:{self.port}/api/stream.mp4?{qs}"
        tmp_path = self.out_path.with_name(f".{self.out_path.name}.{os.getpid()}.{threading.get_ident()}.rec_tmp")
        pending_moof: Optional[bytes] = None
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "CamDeck/3.0"})
            resp = urllib.request.urlopen(req, timeout=10.0)
            with self._resp_lock:
                self._resp = resp
            if self._stop_ev.is_set():
                return
            with tmp_path.open("wb") as fp:
                while not self._stop_ev.is_set():
                    hdr = self._read_exact(resp, 8)
                    if hdr is None:
                        break
                    size, btype = struct.unpack(">I4s", hdr)
                    extra_hdr = b""
                    if size == 1:
                        ext = self._read_exact(resp, 8)
                        if ext is None:
                            break
                        extra_hdr = ext
                        size = struct.unpack(">Q", ext)[0]
                        header_len = 16
                    else:
                        header_len = 8
                    if size < header_len or size > 128 * 1024 * 1024:
                        break
                    body = self._read_exact(resp, size - header_len)
                    if body is None:
                        break
                    box = hdr + extra_hdr + body
                    if btype == b"moof":
                        pending_moof = box
                        continue
                    if btype == b"mdat":
                        if pending_moof is not None:
                            fp.write(pending_moof)
                            self.bytes_written += len(pending_moof)
                            pending_moof = None
                        fp.write(box)
                        self.bytes_written += len(box)
                        self.mdat_count += 1
                        fp.flush()
                    else:
                        pending_moof = None
                        fp.write(box)
                        self.bytes_written += len(box)
                        fp.flush()
        except Exception as exc:
            if not self._stop_ev.is_set():
                self.error = str(exc)
        finally:
            with self._resp_lock:
                resp = self._resp
                self._resp = None
            if resp is not None:
                try:
                    resp.close()
                except Exception:
                    pass
            # Single-owner finalization: publish or delete temp file only after file handle is closed.
            if self.mdat_count > 0 and self.bytes_written > 0 and tmp_path.exists() and tmp_path.stat().st_size > 0:
                try:
                    os.replace(tmp_path, self.out_path)
                    self.published = True
                except Exception as exc:
                    self.error = self.error or str(exc)
                    try:
                        tmp_path.unlink(missing_ok=True)
                    except Exception:
                        pass
            else:
                try:
                    tmp_path.unlink(missing_ok=True)
                except Exception:
                    pass
            self.done_ev.set()

    def request_stop(self) -> None:
        """Non-blocking signal to interrupt the recording stream so multiple recorders can stop in parallel."""
        self._stop_ev.set()
        with self._resp_lock:
            resp = self._resp
        if resp is not None:
            try:
                raw_io = getattr(getattr(resp, "fp", None), "raw", None)
                raw_sock = getattr(raw_io, "_sock", None)
                if raw_sock is not None:
                    raw_sock.shutdown(socket.SHUT_RDWR)
            except Exception:
                pass
            try:
                resp.close()
            except Exception:
                pass

    def stop(self, timeout: float = 2.5) -> bool:
        self._stop_ev.set()
        th = self._thread
        if th is not None and th.is_alive():
            th.join(timeout=min(0.5, timeout))
        if th is not None and th.is_alive():
            with self._resp_lock:
                resp = self._resp
            if resp is not None:
                # Explicitly shutdown underlying TCP socket so a stalled recv() wakes immediately on Windows/macOS.
                try:
                    raw_io = getattr(getattr(resp, "fp", None), "raw", None)
                    raw_sock = getattr(raw_io, "_sock", None)
                    if raw_sock is not None:
                        raw_sock.shutdown(socket.SHUT_RDWR)
                except Exception:
                    pass
                try:
                    resp.close()
                except Exception:
                    pass
            th.join(timeout=max(0.2, timeout - 0.5))
        return bool(self.published and self.out_path.exists() and self.out_path.stat().st_size > 0)


GO2RTC = Go2RTCManager()
RECORDER = RecordingManager()
QR_SESSIONS: Dict[str, QRLoginSession] = {}


class WebAuthManager:
    """Optional HMAC-SHA256 cookie & Basic auth guard enabled whenever CAMDECK_PASSWORD is set."""

    COOKIE_NAME = "camdeck_session"
    SESSION_TTL_SEC = 30 * 24 * 3600
    MAX_FAILURES = 10
    WINDOW_SEC = 60.0

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._secret: Optional[bytes] = None
        self._failures: Dict[str, List[float]] = {}

    @property
    def enabled(self) -> bool:
        return bool(os.environ.get("CAMDECK_PASSWORD", ""))

    @property
    def username(self) -> str:
        return (os.environ.get("CAMDECK_USER") or "admin").strip() or "admin"

    @property
    def password(self) -> str:
        return os.environ.get("CAMDECK_PASSWORD", "")

    def _get_secret(self) -> bytes:
        with self._lock:
            if self._secret is not None:
                return self._secret
            sec_path = DATA_DIR / ".session_secret"
            try:
                if sec_path.exists():
                    raw = sec_path.read_text(encoding="utf-8").strip()
                    if len(raw) >= 32:
                        self._secret = raw.encode("utf-8")
                        return self._secret
            except Exception:
                pass
            tok = secrets.token_hex(32)
            try:
                _write_private_atomic(sec_path, tok + "\n")
            except Exception:
                pass
            self._secret = tok.encode("utf-8")
            return self._secret

    def _pw_digest(self) -> str:
        return hashlib.sha256(f"{self.username}:{self.password}".encode("utf-8")).hexdigest()[:16]

    def _sign(self, exp: int) -> str:
        msg = f"v1:{self.username}:{exp}:{self._pw_digest()}".encode("utf-8")
        return hmac.new(self._get_secret(), msg, hashlib.sha256).hexdigest()

    def issue_token(self) -> str:
        exp = int(time.time()) + self.SESSION_TTL_SEC
        return f"v1.{exp}.{self._sign(exp)}"

    def verify_token(self, token: str) -> bool:
        if not self.enabled:
            return True
        if not token or token.count(".") != 2:
            return False
        ver, exp_s, sig = token.split(".", 2)
        if ver != "v1":
            return False
        try:
            exp = int(exp_s)
        except ValueError:
            return False
        if exp < int(time.time()):
            return False
        expected = self._sign(exp)
        return hmac.compare_digest(sig, expected)

    def verify_credentials(self, user: str, pw: str) -> bool:
        if not self.enabled:
            return True
        u_ok = hmac.compare_digest((user or "").strip(), self.username)
        p_ok = hmac.compare_digest(pw or "", self.password)
        return u_ok and p_ok

    def is_rate_limited(self, client_ip: str) -> bool:
        now = time.time()
        with self._lock:
            arr = [t for t in self._failures.get(client_ip, []) if now - t < self.WINDOW_SEC]
            self._failures[client_ip] = arr
            return len(arr) >= self.MAX_FAILURES

    def record_failure(self, client_ip: str) -> None:
        now = time.time()
        with self._lock:
            arr = [t for t in self._failures.get(client_ip, []) if now - t < self.WINDOW_SEC]
            arr.append(now)
            self._failures[client_ip] = arr

    def clear_failures(self, client_ip: str) -> None:
        with self._lock:
            self._failures.pop(client_ip, None)

    def check_headers(self, headers: Any) -> bool:
        if not self.enabled:
            return True
        cookie_hdr = headers.get("Cookie") or ""
        if cookie_hdr:
            try:
                ck = SimpleCookie()
                ck.load(cookie_hdr)
                m = ck.get(self.COOKIE_NAME)
                if m is not None and self.verify_token(m.value):
                    return True
            except Exception:
                pass
        auth_hdr = (headers.get("Authorization") or "").strip()
        if auth_hdr.lower().startswith("basic "):
            try:
                dec = base64.b64decode(auth_hdr[6:].strip()).decode("utf-8", errors="strict")
                if ":" in dec:
                    u, p = dec.split(":", 1)
                    if self.verify_credentials(u, p):
                        return True
            except Exception:
                pass
        return False


WEB_AUTH = WebAuthManager()
_CAMERA_REGISTRY_LOCK = threading.Lock()
_CAMERA_REGISTRY: Dict[str, Dict[str, Any]] = {}
_SD_ACTIVE_STREAMS: Dict[str, str] = {}
_SD_SEEK_GEN: Dict[str, int] = {}


def _discover_and_register_cameras(uid: str, region: str) -> Tuple[List[Dict[str, Any]], str]:
    """Fetch camera list from go2rtc + MiCloud, expand dual-lens channels, and register streams."""
    cfg = sync_yaml_tokens_to_config()
    g_qs = urllib.parse.urlencode({"id": uid, "region": region})
    code, body, _ = GO2RTC.api_request(f"/api/xiaomi?{g_qs}", timeout=25)
    sources: List[Dict[str, Any]] = []
    go2rtc_err = ""
    if code == 200:
        try:
            parsed_go = json.loads(body.decode("utf-8"))
            sources = parsed_go.get("sources") or []
        except Exception as e:
            go2rtc_err = str(e)
    else:
        go2rtc_err = body.decode("utf-8", errors="replace")

    cloud_by_did: Dict[str, Dict[str, Any]] = {}
    cloud_client = get_micloud_client(uid)
    if cloud_client:
        try:
            for dev in cloud_client.get_devices(region):
                did = str(dev.get("did", ""))
                if did:
                    cloud_by_did[did] = dev
        except Exception:
            pass

    cameras: List[Dict[str, Any]] = []
    seen_dids = set()

    for idx, src in enumerate(sources):
        url = src.get("url", "")
        name = src.get("name") or f"Camera {idx + 1}"
        u_parsed = urllib.parse.urlparse(url)
        u_qs = urllib.parse.parse_qs(u_parsed.query)
        did = (u_qs.get("did") or [""])[0]
        model = (u_qs.get("model") or [""])[0]
        local_ip = u_parsed.hostname or ""
        if did:
            seen_dids.add(did)

        cdev = cloud_by_did.get(did, {})
        profile = DEVICE_PROFILES.get(model, {})
        stream_id = f"cam_{did}" if did else f"cam_{idx + 1}"

        hd_url = url if "subtype=" in url else (url + ("&" if "?" in url else "?") + "subtype=hd")
        register_go2rtc_stream(stream_id, hd_url, replace=True)

        prof_codec = profile.get("video_encoding", {}).get("codec")
        codec_label = "H.265" if prof_codec == 1 else ("H.264" if prof_codec == 0 else "H.265/H.264")
        cameras.append({
            "stream_id": stream_id,
            "name": cdev.get("name") or name,
            "did": did,
            "model": model or cdev.get("model", ""),
            "local_ip": local_ip or cdev.get("localip", ""),
            "online": cdev.get("isOnline", True),
            "base_url": url,
            "current_url": hd_url,
            "subtype": "hd",
            "codec": codec_label,
            "ptz": bool(profile.get("ptz_direction", 1)),
            "has_cloud_control": bool(cloud_client and cloud_client.service_token and cloud_client.ssecurity),
            "rtsp_url": f"rtsp://127.0.0.1:{GO2RTC_RTSP_PORT}/{stream_id}",
        })

    for did, cdev in cloud_by_did.items():
        if did in seen_dids:
            continue
        model = str(cdev.get("model", ""))
        if "camera" not in model.lower() and "ipc" not in model.lower():
            continue
        local_ip = cdev.get("localip", "")
        url = f"xiaomi://{uid}:{region}@{local_ip}?did={did}&model={model}"
        stream_id = f"cam_{did}"
        hd_url = url + "&subtype=hd"
        register_go2rtc_stream(stream_id, hd_url, replace=True)
        profile = DEVICE_PROFILES.get(model, {})
        prof_codec = profile.get("video_encoding", {}).get("codec")
        codec_label = "H.265" if prof_codec == 1 else ("H.264" if prof_codec == 0 else "H.265/H.264")
        cameras.append({
            "stream_id": stream_id,
            "name": cdev.get("name") or model,
            "did": did,
            "model": model,
            "local_ip": local_ip,
            "online": cdev.get("isOnline", False),
            "base_url": url,
            "current_url": hd_url,
            "subtype": "hd",
            "codec": codec_label,
            "ptz": bool(profile.get("ptz_direction", 1)),
            "has_cloud_control": True,
            "rtsp_url": f"rtsp://127.0.0.1:{GO2RTC_RTSP_PORT}/{stream_id}",
        })

    cam_meta = cfg.get("camera_meta") if isinstance(cfg.get("camera_meta"), dict) else {}
    cameras = expand_dual_lens_cameras(cameras, cam_meta)
    for cam in cameras:
        if cam.get("channel") == "2" and cam.get("current_url"):
            register_go2rtc_stream(cam["stream_id"], cam["current_url"], replace=True)

    with _CAMERA_REGISTRY_LOCK:
        for cam in cameras:
            sid = str(cam.get("stream_id") or "")
            if sid:
                _CAMERA_REGISTRY[sid] = dict(cam)

    return cameras, go2rtc_err


def _bootstrap_registered_streams() -> None:
    """Auto-register saved accounts' cameras in go2rtc on NAS boot so HA/Frigate/NVR RTSP works headless."""
    try:
        cfg = sync_yaml_tokens_to_config()
        region = cfg.get("region", "cn")
        try:
            region = MiCloudClient._normalize_region(region)
        except Exception:
            region = "cn"
        uids = sorted(set(cfg.get("accounts", {}).keys()) | set(parse_go2rtc_xiaomi_yaml().keys()))
        if not uids:
            return
        total = 0
        for uid in uids:
            try:
                cams, _ = _discover_and_register_cameras(uid, region)
                total += len(cams)
            except Exception as exc:
                print(f"[nas] Auto-register failed for account {uid}: {exc}")
        if total > 0:
            print(f"[nas] Auto-registered {total} RTSP stream(s) on boot (port {GO2RTC_RTSP_PORT}).")
    except Exception as exc:
        print(f"[nas] Stream bootstrap skipped: {exc}")


def sync_yaml_tokens_to_config() -> Dict[str, Any]:
    with _CONFIG_LOCK:
        cfg = load_config()
        accounts = cfg.setdefault("accounts", {})
        changed = False
        for uid, tok in parse_go2rtc_xiaomi_yaml().items():
            acc = accounts.setdefault(uid, {})
            if acc.get("passToken") != tok or acc.get("userId") != uid:
                acc["passToken"] = tok
                acc["userId"] = uid
                changed = True
        if changed:
            save_config(cfg)
        return cfg


def get_micloud_client(uid: str) -> Optional[MiCloudClient]:
    cfg = sync_yaml_tokens_to_config()
    acc = cfg.get("accounts", {}).get(str(uid))
    if not acc:
        return None

    def _persist_refreshed(u: str, stoken: str, ssec: str) -> None:
        with _CONFIG_LOCK:
            c = load_config()
            a = c.setdefault("accounts", {}).setdefault(str(u), {"userId": str(u)})
            a["serviceToken"] = stoken
            a["ssecurity"] = ssec
            a["updated_at"] = time.time()
            save_config(c)

    client = MiCloudClient(
        user_id=str(uid),
        service_token=acc.get("serviceToken", ""),
        ssecurity=acc.get("ssecurity", ""),
        pass_token=acc.get("passToken", ""),
        on_token_refreshed=_persist_refreshed,
    )
    if not (client.service_token and client.ssecurity) and client.pass_token:
        try:
            client.refresh_service_token()
        except Exception:
            pass
    return client


def register_go2rtc_stream(stream_name: str, src_url: str, replace: bool = False) -> bool:
    if replace:
        del_qs = urllib.parse.urlencode({"src": stream_name})
        GO2RTC.api_request(f"/api/streams?{del_qs}", method="DELETE")
    qs = urllib.parse.urlencode({"name": stream_name, "src": src_url})
    code, _, _ = GO2RTC.api_request(f"/api/streams?{qs}", method="PATCH")
    return 200 <= code < 300


def list_media_entries() -> Dict[str, Any]:
    snap_dir, rec_dir, custom = get_media_dirs()
    snaps: List[Dict[str, Any]] = []
    recs: List[Dict[str, Any]] = []

    for p in sorted(snap_dir.iterdir(), key=lambda x: x.stat().st_mtime, reverse=True):
        if p.is_file() and p.suffix.lower() in (".png", ".jpg", ".jpeg", ".webp"):
            st = p.stat()
            snaps.append({
                "name": p.name,
                "kind": "snapshot",
                "size": st.st_size,
                "mtime": st.st_mtime,
                "url": f"/media/snapshots/{urllib.parse.quote(p.name)}",
                "download_url": f"/media/snapshots/{urllib.parse.quote(p.name)}?download=1",
            })

    for p in sorted(rec_dir.iterdir(), key=lambda x: x.stat().st_mtime, reverse=True):
        if p.is_file() and p.suffix.lower() in (".mp4", ".webm", ".mkv"):
            st = p.stat()
            recs.append({
                "name": p.name,
                "kind": "recording",
                "size": st.st_size,
                "mtime": st.st_mtime,
                "url": f"/media/recordings/{urllib.parse.quote(p.name)}",
                "download_url": f"/media/recordings/{urllib.parse.quote(p.name)}?download=1",
            })

    return {
        "snapshots": snaps[:100],
        "recordings": recs[:100],
        "snapshot_dir": str(snap_dir),
        "recording_dir": str(rec_dir),
        "media_dir": custom,
    }


class _SafeQRRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Validate every HTTP redirect hop against the official Xiaomi QR URL allowlist."""

    def redirect_request(self, req: Any, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> Any:
        resolved = urllib.parse.urljoin(req.full_url, newurl)
        if not _is_allowed_qr_url(resolved):
            raise urllib.error.URLError("blocked disallowed QR redirect")
        return super().redirect_request(req, fp, code, msg, headers, resolved)


_ALLOWED_QR_IMAGE_TYPES = frozenset({"image/png", "image/jpeg", "image/gif", "image/webp"})
_MAX_QR_IMAGE_BYTES = 2 * 1024 * 1024


class AppHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = 30

    def log_message(self, format: str, *args: Any) -> None:
        pass

    def _send_json(self, obj: Any, status: int = 200, extra_headers: Optional[Dict[str, str]] = None) -> None:
        data = json.dumps(obj, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        if extra_headers:
            for k, v in extra_headers.items():
                self.send_header(k, v)
        self.end_headers()
        self.wfile.write(data)

    def _send_bytes(self, data: bytes, content_type: str, status: int = 200, extra_headers: Optional[Dict[str, str]] = None) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        if extra_headers:
            for k, v in extra_headers.items():
                self.send_header(k, v)
        self.end_headers()
        self.wfile.write(data)

    def _serve_file_with_range(self, file_path: Path, download: bool = False) -> None:
        if not file_path.exists() or not file_path.is_file():
            self.send_error(HTTPStatus.NOT_FOUND)
            return
        total = file_path.stat().st_size
        ctype, _ = mimetypes.guess_type(str(file_path))
        if not ctype:
            ctype = "video/mp4" if file_path.suffix.lower() == ".mp4" else "application/octet-stream"

        range_hdr = self.headers.get("Range")
        if total == 0:
            if range_hdr and range_hdr.startswith("bytes="):
                self.send_error(HTTPStatus.REQUESTED_RANGE_NOT_SATISFIABLE)
                return
            self.send_response(200)
            self.send_header("Content-Type", ctype)
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Length", "0")
            if download:
                encoded = urllib.parse.quote(file_path.name)
                self.send_header("Content-Disposition", f"attachment; filename*=UTF-8''{encoded}")
            self.end_headers()
            return

        start, end = 0, total - 1
        status = 200
        if range_hdr and range_hdr.startswith("bytes="):
            spec = range_hdr[6:].split(",")[0].strip()
            parts = spec.split("-", 1)
            try:
                if len(parts) != 2:
                    raise ValueError("invalid range")
                if not parts[0] and parts[1]:
                    suffix = int(parts[1])
                    if suffix <= 0:
                        raise ValueError("invalid suffix")
                    start = max(0, total - suffix)
                    end = total - 1
                else:
                    if parts[0]:
                        start = int(parts[0])
                    if parts[1]:
                        end = min(total - 1, int(parts[1]))
            except ValueError:
                self.send_error(HTTPStatus.REQUESTED_RANGE_NOT_SATISFIABLE)
                return
            if 0 <= start <= end < total:
                status = 206
            else:
                self.send_error(HTTPStatus.REQUESTED_RANGE_NOT_SATISFIABLE)
                return

        length = max(0, end - start + 1)
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Content-Length", str(length))
        if status == 206:
            self.send_header("Content-Range", f"bytes {start}-{end}/{total}")
        if download:
            encoded = urllib.parse.quote(file_path.name)
            self.send_header("Content-Disposition", f"attachment; filename*=UTF-8''{encoded}")
        self.end_headers()

        with file_path.open("rb") as f:
            f.seek(start)
            remaining = length
            while remaining > 0:
                chunk = f.read(min(65536, remaining))
                if not chunk:
                    break
                try:
                    self.wfile.write(chunk)
                except (BrokenPipeError, ConnectionResetError):
                    break
                remaining -= len(chunk)

    _MAX_JSON_BODY_BYTES = 16 * 1024 * 1024  # 16 MiB (enough for base64 4K JPEG snapshots, blocks OOM)
    _STREAM_ID_RE = re.compile(r"^[a-zA-Z0-9_-]{1,80}$")
    _HLS_FILE_RE = re.compile(r"^[a-zA-Z0-9_.-]{1,128}$")
    _PUBLIC_GET_PATHS = frozenset({"/", "/index.html", "/api/health", "/api/auth/status"})
    _PUBLIC_POST_PATHS = frozenset({"/api/auth/login", "/api/auth/logout"})

    class _BadJSONError(ValueError):
        pass

    def _read_json(self) -> Dict[str, Any]:
        try:
            length = int(self.headers.get("Content-Length", "0") or "0")
        except ValueError as exc:
            raise self._BadJSONError("invalid Content-Length") from exc
        if length < 0 or length > self._MAX_JSON_BODY_BYTES:
            raise self._BadJSONError("request body too large or invalid")
        if length == 0:
            return {}
        raw = self.rfile.read(length)
        try:
            obj = json.loads(raw.decode("utf-8"))
        except Exception as exc:
            raise self._BadJSONError("invalid JSON body") from exc
        if not isinstance(obj, dict):
            raise self._BadJSONError("JSON body must be an object")
        return obj

    def _bind_address(self) -> Tuple[str, Optional[int]]:
        srv = getattr(self, "server", None)
        if srv is not None and hasattr(srv, "server_address"):
            addr = srv.server_address
            if isinstance(addr, tuple) and len(addr) >= 1:
                host = str(addr[0] or "").strip().lower()
                port: Optional[int] = None
                if len(addr) >= 2:
                    try:
                        port = int(addr[1])
                    except Exception:
                        port = None
                return host, port
        return "", None

    def _is_wildcard_bind(self) -> bool:
        host, _ = self._bind_address()
        return host in ("0.0.0.0", "::")

    def _is_allowed_hostname(self, hostname: str) -> bool:
        h = (hostname or "").strip().lower().rstrip(".")
        if not h:
            return False
        if h in ("127.0.0.1", "localhost", "::1"):
            return True
        bind_host, _ = self._bind_address()
        if bind_host and bind_host not in ("127.0.0.1", "localhost", "::1", "0.0.0.0", "::"):
            if h == bind_host.strip("[]").lower():
                return True
        if not self._is_wildcard_bind():
            return False
        env_allowed = _allowed_hosts_from_env()
        if "*" in env_allowed or h in env_allowed:
            return True
        try:
            ipaddress.ip_address(h)
            return True
        except ValueError:
            pass
        if h.endswith(".local"):
            return True
        try:
            local_name = socket.gethostname().strip().lower().rstrip(".")
            if local_name and h == local_name:
                return True
        except Exception:
            pass
        cfg = load_config()
        allowed_extra = cfg.get("allowed_hosts")
        if isinstance(allowed_extra, list):
            for item in allowed_extra:
                if isinstance(item, str) and item.strip().lower().rstrip(".") == h:
                    return True
        return False

    def _is_trusted_host(self) -> bool:
        """Prevent DNS Rebinding attacks against local and wildcard-bound endpoints."""
        _, srv_port = self._bind_address()
        host_hdr = (self.headers.get("Host") or "").strip()
        if not host_hdr:
            return True
        try:
            parsed = urllib.parse.urlparse(f"http://{host_hdr}")
        except Exception:
            return False
        hostname = (parsed.hostname or "").lower()
        if not self._is_allowed_hostname(hostname):
            return False
        req_port = parsed.port
        # On wildcard NAS/Docker binds (0.0.0.0 / ::), allow Docker port remapping (-p 18787:8787)
        # and HTTPS reverse proxies (443/80), while keeping strict loopback port checks for desktop.
        if not self._is_wildcard_bind():
            if req_port is not None and srv_port is not None and req_port != srv_port:
                return False
        return True

    def _normalized_host_pair(self, raw_netloc: str, default_scheme: str = "http") -> Tuple[str, int]:
        parsed = urllib.parse.urlparse(f"{default_scheme}://{raw_netloc}")
        host = (parsed.hostname or "").lower().rstrip(".")
        port = parsed.port if parsed.port is not None else (443 if default_scheme == "https" else 80)
        return host, port

    def _client_ip(self) -> str:
        if self.client_address and len(self.client_address) >= 1:
            return str(self.client_address[0] or "")
        return ""

    def _is_https_request(self) -> bool:
        xfp = (self.headers.get("X-Forwarded-Proto") or "").strip().lower()
        return xfp == "https"

    def _require_auth(self) -> bool:
        if WEB_AUTH.check_headers(self.headers):
            return True
        self._send_json({"error": "authentication required", "auth_required": True}, 401)
        return False

    def _handle_go2rtc_proxy(self, path: str, qs: Dict[str, List[str]]) -> None:
        """Same-origin reverse proxy exposing ONLY safe media playback endpoints of loopback go2rtc."""
        sub = path[len("/go2rtc"):]
        if sub in ("/video-stream.js", "/video-rtc.js"):
            self._proxy_go2rtc_http(sub, stream_mode=False)
            return

        if sub == "/api/ws":
            if not self._is_trusted_post_origin():
                self._send_json({"error": "forbidden websocket origin"}, 403)
                return
            src = (qs.get("src") or [""])[0].strip()
            if not src or not self._STREAM_ID_RE.fullmatch(src):
                self._send_json({"error": "invalid stream src"}, 400)
                return
            up_qs = urllib.parse.urlencode({"src": src})
            self._proxy_go2rtc_ws(f"/api/ws?{up_qs}")
            return

        if sub in ("/api/stream.mp4", "/api/stream.m3u8", "/api/stream.mjpeg", "/api/frame.jpeg"):
            src = (qs.get("src") or [""])[0].strip()
            if not src or not self._STREAM_ID_RE.fullmatch(src):
                self._send_json({"error": "invalid stream src"}, 400)
                return
            fwd_params: Dict[str, str] = {"src": src}
            for k in ("mp4", "video", "audio"):
                if k in qs and qs[k]:
                    fwd_params[k] = qs[k][0]
            up_path = f"{sub}?{urllib.parse.urlencode(fwd_params)}"
            self._proxy_go2rtc_http(up_path, stream_mode=(sub in ("/api/stream.mp4", "/api/stream.mjpeg")))
            return

        if sub.startswith("/api/hls/"):
            fname = sub[len("/api/hls/"):]
            if not fname or "/" in fname or not self._HLS_FILE_RE.fullmatch(fname):
                self._send_json({"error": "invalid hls path"}, 400)
                return
            fwd_params = {}
            if "src" in qs and qs["src"]:
                src = qs["src"][0].strip()
                if not self._STREAM_ID_RE.fullmatch(src):
                    self._send_json({"error": "invalid stream src"}, 400)
                    return
                fwd_params["src"] = src
            for k in ("id", "n", "mp4"):
                if k in qs and qs[k] and self._HLS_FILE_RE.fullmatch(qs[k][0]):
                    fwd_params[k] = qs[k][0]
            up_path = f"/api/hls/{fname}" + (f"?{urllib.parse.urlencode(fwd_params)}" if fwd_params else "")
            self._proxy_go2rtc_http(up_path, stream_mode=False)
            return

        self._send_json({"error": "forbidden go2rtc endpoint"}, 403)

    def _proxy_go2rtc_http(self, upstream_path: str, stream_mode: bool = False) -> None:
        conn: Optional[http.client.HTTPConnection] = None
        try:
            conn = http.client.HTTPConnection("127.0.0.1", GO2RTC_PORT, timeout=20.0)
            req_headers = {
                "Host": f"127.0.0.1:{GO2RTC_PORT}",
                "Connection": "close",
            }
            conn.request("GET", upstream_path, headers=req_headers)
            resp = conn.getresponse()
            ctype = resp.getheader("Content-Type") or "application/octet-stream"
            if not stream_mode:
                data = resp.read()
                extra = {"Cache-Control": "no-store"}
                if upstream_path.endswith(".js"):
                    extra = {"Cache-Control": "public, max-age=300"}
                self._send_bytes(data, ctype, status=int(resp.status), extra_headers=extra)
                return
            self.close_connection = True
            self.send_response(int(resp.status))
            self.send_header("Content-Type", ctype)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Connection", "close")
            self.end_headers()
            while True:
                chunk = resp.read(65536)
                if not chunk:
                    break
                try:
                    self.wfile.write(chunk)
                    self.wfile.flush()
                except (BrokenPipeError, ConnectionResetError, OSError):
                    break
        except Exception as exc:
            try:
                self._send_json({"error": f"go2rtc proxy error: {exc}"}, 502)
            except Exception:
                pass
        finally:
            if conn is not None:
                try:
                    conn.close()
                except Exception:
                    pass

    def _proxy_go2rtc_ws(self, upstream_path: str) -> None:
        """Transparent RFC 6455 WebSocket TCP tunnel to loopback go2rtc."""
        up_sock: Optional[socket.socket] = None
        try:
            up_sock = socket.create_connection(("127.0.0.1", GO2RTC_PORT), timeout=10.0)
            hdr_lines = [
                f"GET {upstream_path} HTTP/1.1",
                f"Host: 127.0.0.1:{GO2RTC_PORT}",
                "Connection: Upgrade",
                "Upgrade: websocket",
            ]
            for hk in (
                "Sec-WebSocket-Key",
                "Sec-WebSocket-Version",
                "Sec-WebSocket-Protocol",
                "Sec-WebSocket-Extensions",
            ):
                hv = self.headers.get(hk)
                if hv:
                    hdr_lines.append(f"{hk}: {hv}")
            hdr_lines.append("")
            hdr_lines.append("")
            up_sock.sendall("\r\n".join(hdr_lines).encode("latin-1"))

            resp_buf = bytearray()
            while b"\r\n\r\n" not in resp_buf:
                chunk = up_sock.recv(8192)
                if not chunk:
                    break
                resp_buf.extend(chunk)
                if len(resp_buf) > 32768:
                    break

            sep = resp_buf.find(b"\r\n\r\n")
            if sep < 0:
                self._send_json({"error": "upstream websocket handshake failed"}, 502)
                return

            head_bytes = bytes(resp_buf[: sep + 4])
            tail_bytes = bytes(resp_buf[sep + 4 :])
            self.close_connection = True
            self.connection.sendall(head_bytes)
            if tail_bytes:
                self.connection.sendall(tail_bytes)

            status_line = head_bytes.split(b"\r\n", 1)[0].decode("latin-1", errors="ignore")
            if " 101 " not in status_line:
                return

            # Forward any bytes already buffered in self.rfile before pumping raw sockets.
            if hasattr(self.rfile, "peek"):
                try:
                    pre = self.rfile.peek(1)
                    if pre:
                        raw_pre = self.rfile.read1(65536) if hasattr(self.rfile, "read1") else b""
                        if raw_pre:
                            up_sock.sendall(raw_pre)
                except Exception:
                    pass

            client_sock = self.connection
            client_sock.setblocking(False)
            up_sock.setblocking(False)
            socks = [client_sock, up_sock]
            while True:
                readable, _, exceptional = select.select(socks, [], socks, 300.0)
                if exceptional or not readable:
                    break
                closed = False
                for s in readable:
                    dst = up_sock if s is client_sock else client_sock
                    try:
                        data = s.recv(65536)
                    except BlockingIOError:
                        continue
                    except OSError:
                        closed = True
                        break
                    if not data:
                        closed = True
                        break
                    view = memoryview(data)
                    sent_total = 0
                    while sent_total < len(data):
                        try:
                            n = dst.send(view[sent_total:])
                            if n <= 0:
                                closed = True
                                break
                            sent_total += n
                        except BlockingIOError:
                            _, writable, exc2 = select.select([], [dst], [dst], 10.0)
                            if exc2 or not writable:
                                closed = True
                                break
                        except OSError:
                            closed = True
                            break
                    if closed:
                        break
                if closed:
                    break
        except Exception:
            try:
                if not self.close_connection:
                    self._send_json({"error": "go2rtc websocket proxy unavailable"}, 502)
            except Exception:
                pass
        finally:
            if up_sock is not None:
                try:
                    up_sock.close()
                except Exception:
                    pass

    def do_GET(self) -> None:
        if not self._is_trusted_host():
            self._send_json({"error": "forbidden host"}, 403)
            return
        parsed = urllib.parse.urlparse(self.path)
        path = parsed.path
        qs = urllib.parse.parse_qs(parsed.query)

        if path == "/api/health":
            ready = GO2RTC.is_ready()
            self._send_json(
                {"ok": ready, "go2rtc_ready": ready, "version": SERVER_VERSION},
                status=200 if ready else 503,
            )
            return

        if path == "/api/auth/status":
            self._send_json({
                "ok": True,
                "auth_enabled": WEB_AUTH.enabled,
                "authenticated": WEB_AUTH.check_headers(self.headers),
                "username": WEB_AUTH.username if WEB_AUTH.enabled else "",
                "docker_mode": _is_docker_mode(),
                "version": SERVER_VERSION,
            })
            return

        if path == "/" or path == "/index.html":
            html = (STATIC_DIR / "index.html").read_bytes()
            self._send_bytes(html, "text/html; charset=utf-8")
            return

        if path not in self._PUBLIC_GET_PATHS:
            if not self._require_auth():
                return

        if path.startswith("/go2rtc/"):
            self._handle_go2rtc_proxy(path, qs)
            return

        if path == "/api/status":
            cfg = sync_yaml_tokens_to_config()
            go_code, go_body, _ = GO2RTC.api_request("/api/xiaomi")
            go_uids: List[str] = []
            if go_code == 200:
                try:
                    go_uids = [str(x) for x in json.loads(go_body.decode("utf-8"))]
                except Exception:
                    pass
            all_uids = sorted(set(go_uids) | set(cfg.get("accounts", {}).keys()))
            snap_dir, rec_dir, custom = get_media_dirs()
            rtsp_user, rtsp_pass = _rtsp_credentials()
            self._send_json({
                "ok": True,
                "version": SERVER_VERSION,
                "docker_mode": _is_docker_mode(),
                "auth_enabled": WEB_AUTH.enabled,
                "platform": platform.system(),
                "arch": platform.machine(),
                "go2rtc_ready": GO2RTC.is_ready(),
                "go2rtc_url": f"http://127.0.0.1:{GO2RTC_PORT}",
                "go2rtc_proxy_url": "/go2rtc",
                "rtsp_port": GO2RTC_RTSP_PORT,
                "rtsp_auth_required": bool(rtsp_user and rtsp_pass),
                "rtsp_base": f"rtsp://127.0.0.1:{GO2RTC_RTSP_PORT}",
                "accounts": all_uids,
                "region": cfg.get("region", "cn"),
                "ffmpeg_available": bool(RECORDER.ffmpeg),
                "recordings": RECORDER.list_active(),
                "media_dir": custom,
                "snapshot_dir": str(snap_dir),
                "recording_dir": str(rec_dir),
            })
            return

        if path == "/api/media":
            self._send_json(list_media_entries())
            return

        if path.startswith("/media/snapshots/"):
            fname = Path(urllib.parse.unquote(path[len("/media/snapshots/"):])).name
            snap_dir, _, _ = get_media_dirs()
            self._serve_file_with_range(snap_dir / fname, download=(qs.get("download") == ["1"]))
            return

        if path.startswith("/media/recordings/"):
            fname = Path(urllib.parse.unquote(path[len("/media/recordings/"):])).name
            _, rec_dir, _ = get_media_dirs()
            self._serve_file_with_range(rec_dir / fname, download=(qs.get("download") == ["1"]))
            return

        if path == "/api/login/qr/poll":
            sid = (qs.get("id") or [""])[0]
            sess = QR_SESSIONS.get(sid)
            if not sess:
                self._send_json({"error": "invalid session id"}, 404)
                return
            info = sess.to_dict()
            if sess.status == "success" and sess.result.get("userId"):
                # Atomically claim this completed session so overlapping poll ticks cannot
                # double-write config.json or trigger concurrent GO2RTC.restart() races.
                claimed = QR_SESSIONS.pop(sid, None)
                if claimed is not None:
                    uid = claimed.result["userId"]
                    with _CONFIG_LOCK:
                        cfg = load_config()
                        cfg.setdefault("accounts", {})[uid] = {
                            "userId": uid,
                            "passToken": claimed.result.get("passToken", ""),
                            "ssecurity": claimed.result.get("ssecurity", ""),
                            "serviceToken": claimed.result.get("serviceToken", ""),
                            "updated_at": time.time(),
                        }
                        save_config(cfg)
                    try:
                        GO2RTC.restart()
                    except Exception as e:
                        info["warning"] = f"go2rtc reload failed: {e}"
            self._send_json(info)
            return

        if path == "/api/qr_image":
            target = (qs.get("url") or [""])[0]
            if not _is_allowed_qr_url(target):
                self._send_json({"error": "invalid qr url"}, 400)
                return
            try:
                opener = urllib.request.build_opener(_SafeQRRedirectHandler())
                req = urllib.request.Request(target, headers={"User-Agent": "Mozilla/5.0"})
                with opener.open(req, timeout=10) as resp:
                    final_url = getattr(resp, "geturl", lambda: target)()
                    if final_url and not _is_allowed_qr_url(final_url):
                        self._send_json({"error": "disallowed qr redirect"}, 502)
                        return
                    raw_ct = (resp.headers.get("Content-Type") or "").split(";", 1)[0].strip().lower()
                    if raw_ct not in _ALLOWED_QR_IMAGE_TYPES:
                        self._send_json({"error": "invalid qr image content type"}, 502)
                        return
                    img = resp.read(_MAX_QR_IMAGE_BYTES + 1)
                    if len(img) > _MAX_QR_IMAGE_BYTES:
                        self._send_json({"error": "qr image too large"}, 502)
                        return
                self._send_bytes(
                    img,
                    raw_ct,
                    extra_headers={
                        "X-Content-Type-Options": "nosniff",
                        "Content-Security-Policy": "default-src 'none'",
                    },
                )
            except Exception:
                self._send_json({"error": "failed to fetch qr image"}, 502)
            return

        if path == "/api/cameras":
            uid = (qs.get("uid") or [""])[0]
            try:
                region = MiCloudClient._normalize_region((qs.get("region") or ["cn"])[0])
            except ValueError as e:
                self._send_json({"error": str(e)}, 400)
                return
            if not uid:
                self._send_json({"error": "missing uid"}, 400)
                return
            cfg = sync_yaml_tokens_to_config()
            cfg["region"] = region
            save_config(cfg)
            cameras, go2rtc_err = _discover_and_register_cameras(uid, region)
            self._send_json({
                "ok": True,
                "uid": uid,
                "region": region,
                "cameras": cameras,
                "warning": go2rtc_err if not cameras and go2rtc_err else "",
            })
            return

        if path == "/api/sd/timeline":
            sid = (qs.get("stream_id") or [""])[0].strip()
            if not sid or not self._STREAM_ID_RE.fullmatch(sid):
                self._send_json({"error": "invalid stream_id"}, 400)
                return
            with _CAMERA_REGISTRY_LOCK:
                cam = _CAMERA_REGISTRY.get(sid)
            if not cam or not cam.get("base_url"):
                self._send_json({"error": "camera not registered; refresh cameras first"}, 404)
                return
            base_url = str(cam["base_url"])
            t_qs = urllib.parse.urlencode({"src": base_url})
            code, body, _ = GO2RTC.api_request(f"/api/xiaomi/timeline?{t_qs}", timeout=28)
            if code == 200:
                try:
                    data = json.loads(body.decode("utf-8"))
                    segs = data.get("segments") if isinstance(data, dict) else []
                    self._send_json({"ok": True, "stream_id": sid, "segments": segs or []})
                except Exception as exc:
                    self._send_json({"ok": False, "error": f"timeline parse failed: {exc}"}, 502)
            else:
                self._send_json({"ok": False, "error": body.decode("utf-8", errors="replace") or f"HTTP {code}"}, code)
            return

        if path == "/api/sd/status":
            sid = (qs.get("stream_id") or [""])[0].strip()
            if not sid or not self._STREAM_ID_RE.fullmatch(sid):
                self._send_json({"error": "invalid stream_id"}, 400)
                return
            with _CAMERA_REGISTRY_LOCK:
                cam = _CAMERA_REGISTRY.get(sid)
            if not cam or not cam.get("did"):
                self._send_json({"ok": True, "active": False})
                return
            params: Dict[str, str] = {"did": str(cam["did"])}
            if cam.get("channel"):
                params["channel"] = str(cam["channel"])
            code, body, _ = GO2RTC.api_request(f"/api/xiaomi/playback?{urllib.parse.urlencode(params)}", timeout=5)
            if code == 200:
                try:
                    st = json.loads(body.decode("utf-8"))
                    self._send_json({"ok": True, **(st if isinstance(st, dict) else {})})
                except Exception:
                    self._send_json({"ok": True, "active": False})
            else:
                self._send_json({"ok": True, "active": False})
            return

        if path == "/api/stream/info":
            src = (qs.get("src") or [""])[0]
            if not src:
                self._send_json({"error": "missing src"}, 400)
                return
            code, body, _ = GO2RTC.api_request(f"/api/streams?{urllib.parse.urlencode({'src': src})}", timeout=10)
            if code == 200:
                try:
                    self._send_json({"ok": True, "info": json.loads(body.decode("utf-8"))})
                except Exception:
                    self._send_json({"ok": False, "raw": body.decode("utf-8", errors="replace")}, 502)
            else:
                self._send_json({"ok": False, "error": body.decode("utf-8", errors="replace")}, code)
            return

        self.send_error(HTTPStatus.NOT_FOUND)

    def _is_trusted_post_origin(self) -> bool:
        """Block cross-site browser CSRF, cross-port loopback POST, and DNS Rebinding attacks."""
        if not self._is_trusted_host():
            return False
        sec_fetch = (self.headers.get("Sec-Fetch-Site") or "").strip().lower()
        if sec_fetch == "cross-site":
            return False
        origin = (self.headers.get("Origin") or "").strip()
        if origin:
            try:
                ou = urllib.parse.urlparse(origin)
                if ou.scheme not in ("http", "https"):
                    return False
                ohost = (ou.hostname or "").lower()
                if not self._is_allowed_hostname(ohost):
                    return False
                _, srv_port = self._bind_address()
                oport = ou.port if ou.port is not None else (443 if ou.scheme == "https" else 80)
                host_hdr = (self.headers.get("Host") or "").strip().lower()
                if self._is_wildcard_bind():
                    if not host_hdr:
                        return False
                    h_host, h_port = self._normalized_host_pair(host_hdr, default_scheme=ou.scheme)
                    if ohost.rstrip(".") != h_host or oport != h_port:
                        return False
                else:
                    if srv_port is not None and oport != srv_port:
                        return False
                    if ohost not in ("127.0.0.1", "localhost", "::1"):
                        if not host_hdr or (ou.netloc or "").lower() != host_hdr:
                            return False
            except Exception:
                return False
        return True

    def do_POST(self) -> None:
        if not self._is_trusted_post_origin():
            self._send_json({"error": "forbidden cross-origin request"}, 403)
            return
        parsed = urllib.parse.urlparse(self.path)
        if parsed.path not in self._PUBLIC_POST_PATHS:
            if not self._require_auth():
                return
        try:
            self._handle_post()
        except self._BadJSONError as exc:
            self._send_json({"error": str(exc)}, 400)

    def _handle_post(self) -> None:
        parsed = urllib.parse.urlparse(self.path)
        path = parsed.path
        qs = urllib.parse.parse_qs(parsed.query)

        if path == "/api/auth/login":
            if not WEB_AUTH.enabled:
                self._send_json({"ok": True, "auth_enabled": False, "authenticated": True})
                return
            ip = self._client_ip()
            if WEB_AUTH.is_rate_limited(ip):
                self._send_json({"ok": False, "error": "尝试次数过多，请 1 分钟后再试"}, 429)
                return
            payload = self._read_json()
            user = str(payload.get("username") or WEB_AUTH.username)
            pw = str(payload.get("password") or "")
            if not WEB_AUTH.verify_credentials(user, pw):
                WEB_AUTH.record_failure(ip)
                self._send_json({"ok": False, "error": "用户名或密码错误"}, 401)
                return
            WEB_AUTH.clear_failures(ip)
            tok = WEB_AUTH.issue_token()
            cookie_parts = [
                f"{WEB_AUTH.COOKIE_NAME}={tok}",
                "Path=/",
                "HttpOnly",
                "SameSite=Lax",
                f"Max-Age={WEB_AUTH.SESSION_TTL_SEC}",
            ]
            if self._is_https_request():
                cookie_parts.append("Secure")
            self._send_json(
                {"ok": True, "authenticated": True, "username": WEB_AUTH.username},
                extra_headers={"Set-Cookie": "; ".join(cookie_parts)},
            )
            return

        if path == "/api/auth/logout":
            cookie_parts = [
                f"{WEB_AUTH.COOKIE_NAME}=",
                "Path=/",
                "HttpOnly",
                "SameSite=Lax",
                "Max-Age=0",
            ]
            if self._is_https_request():
                cookie_parts.append("Secure")
            self._send_json(
                {"ok": True, "authenticated": not WEB_AUTH.enabled},
                extra_headers={"Set-Cookie": "; ".join(cookie_parts)},
            )
            return

        if path == "/api/sd/play":
            payload = self._read_json()
            sid = str(payload.get("stream_id") or "").strip()
            if not sid or not self._STREAM_ID_RE.fullmatch(sid):
                self._send_json({"error": "invalid stream_id"}, 400)
                return
            try:
                ts = int(payload.get("timestamp") or 0)
                spd = int(payload.get("speed") or 1)
            except (TypeError, ValueError):
                self._send_json({"error": "invalid timestamp or speed"}, 400)
                return
            if ts <= 1_000_000_000:
                self._send_json({"error": "invalid playback timestamp"}, 400)
                return
            if spd not in (1, 4, 16):
                self._send_json({"error": "speed must be 1, 4, or 16"}, 400)
                return
            with _CAMERA_REGISTRY_LOCK:
                cam = _CAMERA_REGISTRY.get(sid)
                prev_sd = _SD_ACTIVE_STREAMS.pop(sid, "")
                gen = _SD_SEEK_GEN.get(sid, 0) + 1
                _SD_SEEK_GEN[sid] = gen
            if not cam or not cam.get("base_url"):
                self._send_json({"error": "camera not registered"}, 404)
                return
            if prev_sd:
                GO2RTC.api_request(f"/api/streams?{urllib.parse.urlencode({'src': prev_sd})}", method="DELETE", timeout=5)
                time.sleep(0.14)
            sd_name = f"sd_{sid}_{gen}"
            extra_q: Dict[str, str] = {"playback": str(ts), "speed": str(spd)}
            if spd > 1:
                extra_q["audio"] = "0"
            sd_src = append_query_params(str(cam["base_url"]), extra_q)
            ok = register_go2rtc_stream(sd_name, sd_src, replace=True)
            if not ok:
                self._send_json({"ok": False, "error": "无法创建 SD 回放流"}, 502)
                return
            with _CAMERA_REGISTRY_LOCK:
                _SD_ACTIVE_STREAMS[sid] = sd_name
            self._send_json({"ok": True, "stream_id": sid, "playback_stream": sd_name, "timestamp": ts, "speed": spd})
            return

        if path == "/api/sd/stop":
            payload = self._read_json()
            sid = str(payload.get("stream_id") or "").strip()
            with _CAMERA_REGISTRY_LOCK:
                prev_sd = _SD_ACTIVE_STREAMS.pop(sid, "") if sid else ""
            if prev_sd:
                GO2RTC.api_request(f"/api/streams?{urllib.parse.urlencode({'src': prev_sd})}", method="DELETE", timeout=5)
            self._send_json({"ok": True, "stopped": bool(prev_sd)})
            return

        if path == "/api/login/qr/start":
            for s in list(QR_SESSIONS.values()):
                s.stop()
            QR_SESSIONS.clear()
            sess = QRLoginSession()
            try:
                info = sess.start()
                QR_SESSIONS[sess.id] = sess
                self._send_json(info)
            except Exception as e:
                self._send_json({"status": "error", "error": str(e)}, 500)
            return

        if path == "/api/login/password":
            payload = self._read_json()
            form = urllib.parse.urlencode({k: v for k, v in payload.items() if v is not None and v != ""}).encode("utf-8")
            code, body, _ = GO2RTC.api_request(
                "/api/xiaomi",
                method="POST",
                body=form,
                content_type="application/x-www-form-urlencoded",
                timeout=30,
            )
            if code == 401:
                try:
                    self._send_json(json.loads(body.decode("utf-8")), 401)
                except Exception:
                    self._send_json({"error": body.decode("utf-8", errors="replace")}, 401)
                return
            if 200 <= code < 300:
                sync_yaml_tokens_to_config()
                self._send_json({"ok": True})
                return
            self._send_json({"error": body.decode("utf-8", errors="replace") or f"HTTP {code}"}, code)
            return

        if path == "/api/login/token":
            payload = self._read_json()
            uid = str(payload.get("userId", "")).strip()
            pass_token = str(payload.get("passToken", "")).strip()
            try:
                region = MiCloudClient._normalize_region(str(payload.get("region", "cn")).strip() or "cn")
            except ValueError as e:
                self._send_json({"error": str(e)}, 400)
                return
            if not uid or not pass_token:
                self._send_json({"error": "请填写 userId 和 passToken"}, 400)
                return
            cfg = load_config()
            cfg["region"] = region
            cfg.setdefault("accounts", {})[uid] = {
                "userId": uid,
                "passToken": pass_token,
                "updated_at": time.time(),
            }
            save_config(cfg)
            GO2RTC.restart()
            self._send_json({"ok": True, "userId": uid})
            return

        if path == "/api/stream/quality":
            payload = self._read_json()
            stream_id = str(payload.get("stream_id", "") or "").strip()
            base_url = str(payload.get("base_url", "") or "").strip()
            subtype = str(payload.get("subtype", "hd") or "hd").strip().lower()
            if not stream_id or not base_url:
                self._send_json({"error": "missing stream_id/base_url"}, 400)
                return
            if not self._STREAM_ID_RE.fullmatch(stream_id):
                self._send_json({"error": "invalid stream_id"}, 400)
                return
            if subtype not in ("auto", "hd", "sd", "1", "2"):
                self._send_json({"error": "invalid subtype"}, 400)
                return
            u = urllib.parse.urlparse(base_url)
            if u.scheme.lower() != "xiaomi":
                self._send_json({"error": "only xiaomi:// stream sources are allowed"}, 400)
                return
            q = urllib.parse.parse_qs(u.query, keep_blank_values=True)
            if subtype == "auto":
                q.pop("subtype", None)
            else:
                q["subtype"] = [subtype]
            new_query = urllib.parse.urlencode(q, doseq=True)
            new_url = urllib.parse.urlunparse((u.scheme, u.netloc, u.path, u.params, new_query, u.fragment))
            ok = register_go2rtc_stream(stream_id, new_url, replace=True)
            self._send_json({"ok": ok, "stream_id": stream_id, "subtype": subtype, "url": new_url})
            return

        if path == "/api/stream/h264":
            payload = self._read_json()
            stream_id = str(payload.get("stream_id", "") or "").strip()
            if not stream_id:
                self._send_json({"error": "missing stream_id"}, 400)
                return
            if not self._STREAM_ID_RE.fullmatch(stream_id):
                self._send_json({"error": "invalid stream_id"}, 400)
                return
            if not RECORDER.ffmpeg:
                self._send_json({"ok": False, "error": "本机未安装 ffmpeg，无法启用 H.264 软件转码。请使用 Edge MSE 硬件解码或安装 Windows HEVC 扩展。"}, 400)
                return
            h264_id = f"{stream_id}_h264"
            src = f"ffmpeg:{stream_id}#video=h264#audio=opus"
            ok = register_go2rtc_stream(h264_id, src, replace=True)
            self._send_json({"ok": ok, "stream_id": h264_id})
            return

        if path == "/api/snapshot":
            payload = self._read_json()
            stream_id = payload.get("stream_id", "")
            camera_name = payload.get("camera_name", "")
            if not stream_id:
                self._send_json({"error": "missing stream_id"}, 400)
                return
            code, img, _ = GO2RTC.api_request(f"/api/frame.jpeg?src={urllib.parse.quote(stream_id)}", timeout=15)
            if code != 200 or not img:
                self._send_json({"error": f"截图失败（画面未就绪，HTTP {code}）"}, 502)
                return
            snap_dir, _, _ = get_media_dirs()
            ts = time.strftime("%Y%m%d_%H%M%S")
            prefix = sanitize_stream_name(camera_name or stream_id, "cam")
            out = unique_media_path(snap_dir, f"{prefix}_{ts}", ".jpg")
            fname = out.name
            out.write_bytes(img)
            self._send_json({"ok": True, "file": fname, "path": str(out), "url": f"/media/snapshots/{urllib.parse.quote(fname)}"})
            return

        if path == "/api/snapshot/upload":
            payload = self._read_json()
            stream_id = payload.get("stream_id", "cam")
            camera_name = payload.get("camera_name", "")
            data_url = payload.get("data_url", "")
            if "," not in data_url:
                self._send_json({"error": "invalid data_url"}, 400)
                return
            header, b64_part = data_url.split(",", 1)
            ext = ".jpg" if "jpeg" in header.lower() else ".png"
            try:
                raw_bytes = base64.b64decode(b64_part)
            except Exception as e:
                self._send_json({"error": f"base64 decode error: {e}"}, 400)
                return
            snap_dir, _, _ = get_media_dirs()
            ts = time.strftime("%Y%m%d_%H%M%S")
            prefix = sanitize_stream_name(camera_name or stream_id, "cam")
            out = unique_media_path(snap_dir, f"{prefix}_{ts}", ext)
            fname = out.name
            out.write_bytes(raw_bytes)
            self._send_json({"ok": True, "file": fname, "path": str(out), "url": f"/media/snapshots/{urllib.parse.quote(fname)}", "size": len(raw_bytes)})
            return

        if path == "/api/record/start":
            payload = self._read_json()
            stream_id = payload.get("stream_id", "")
            camera_name = payload.get("camera_name", "")
            try:
                meta = RECORDER.start(stream_id, camera_name)
                self._send_json({"ok": True, **meta})
            except RuntimeError as e:
                if str(e) == "NO_FFMPEG":
                    self._send_json({"ok": False, "fallback": "browser", "error": "本机未安装 ffmpeg，自动切换浏览器原生录像模式"}, 200)
                else:
                    self._send_json({"error": str(e)}, 500)
            except Exception as e:
                self._send_json({"error": str(e)}, 500)
            return

        if path == "/api/record/stop":
            payload = self._read_json()
            stream_id = payload.get("stream_id", "")
            res = RECORDER.stop(stream_id)
            self._send_json({"ok": True, **res})
            return

        if path == "/api/record/upload":
            try:
                length = int(self.headers.get("Content-Length", "0") or "0")
            except ValueError:
                self._send_json({"error": "invalid Content-Length"}, 400)
                return
            if length <= 0 or length > 2 * 1024 * 1024 * 1024:
                self._send_json({"error": "invalid recording body size"}, 400)
                return
            stream_id = (qs.get("stream_id") or ["cam"])[0]
            camera_name = (qs.get("camera_name") or [""])[0]
            ext = (qs.get("ext") or ["webm"])[0].lower().lstrip(".")
            if ext not in ("mp4", "webm", "mkv"):
                ext = "webm"
            _, rec_dir, _ = get_media_dirs()
            ts = time.strftime("%Y%m%d_%H%M%S")
            prefix = sanitize_stream_name(camera_name or stream_id, "cam")
            out = unique_media_path(rec_dir, f"{prefix}_{ts}", f".{ext}")
            fname = out.name
            remaining = length
            with out.open("wb") as f:
                while remaining > 0:
                    chunk = self.rfile.read(min(131072, remaining))
                    if not chunk:
                        break
                    f.write(chunk)
                    remaining -= len(chunk)
            self._send_json({
                "ok": True,
                "file": fname,
                "path": str(out),
                "url": f"/media/recordings/{urllib.parse.quote(fname)}",
                "size": out.stat().st_size,
            })
            return

        if path == "/api/settings/media":
            payload = self._read_json()
            new_dir = str(payload.get("media_dir", "") or "").strip()
            if new_dir:
                try:
                    p = Path(os.path.expanduser(new_dir)).resolve()
                    (p / "snapshots").mkdir(parents=True, exist_ok=True)
                    (p / "recordings").mkdir(parents=True, exist_ok=True)
                except Exception as e:
                    self._send_json({"error": f"目录无法创建或无写入权限: {e}"}, 400)
                    return
            cfg = load_config()
            cfg["media_dir"] = new_dir
            save_config(cfg)
            snap_dir, rec_dir, custom = get_media_dirs()
            self._send_json({"ok": True, "media_dir": custom, "snapshot_dir": str(snap_dir), "recording_dir": str(rec_dir)})
            return

        if path == "/api/media/open-folder":
            if _is_docker_mode():
                self._send_json({"error": "NAS/Docker 容器模式不支持打开本机文件夹，请直接挂载 /data 目录或点击下载"}, 400)
                return
            payload = self._read_json()
            kind = payload.get("kind", "recordings")
            snap_dir, rec_dir, _ = get_media_dirs()
            target = snap_dir if kind == "snapshots" else rec_dir
            try:
                open_in_file_manager(target)
                self._send_json({"ok": True, "path": str(target)})
            except Exception as e:
                self._send_json({"error": str(e)}, 500)
            return

        if path == "/api/media/delete":
            payload = self._read_json()
            kind = payload.get("kind", "")
            name = Path(str(payload.get("name", ""))).name
            if not name or kind not in ("snapshot", "recording"):
                self._send_json({"error": "invalid parameters"}, 400)
                return
            snap_dir, rec_dir, _ = get_media_dirs()
            target = (snap_dir if kind == "snapshot" else rec_dir) / name
            if target.exists() and target.is_file():
                target.unlink()
            self._send_json({"ok": True})
            return

        if path == "/api/camera/power":
            payload = self._read_json()
            uid = str(payload.get("uid", ""))
            try:
                region = MiCloudClient._normalize_region(str(payload.get("region", "cn")))
            except ValueError as e:
                self._send_json({"error": str(e)}, 400)
                return
            did = str(payload.get("did", ""))
            on = bool(payload.get("on", True))
            client = get_micloud_client(uid)
            if not client:
                self._send_json({"error": "请先通过扫码登录获取云端控制权限"}, 400)
                return
            try:
                res = client.set_power(region, did, on)
                self._send_json({"ok": True, "result": res})
            except Exception as e:
                self._send_json({"error": str(e)}, 500)
            return

        if path == "/api/camera/ptz":
            payload = self._read_json()
            uid = str(payload.get("uid", ""))
            try:
                region = MiCloudClient._normalize_region(str(payload.get("region", "cn")))
            except ValueError as e:
                self._send_json({"error": str(e)}, 400)
                return
            did = str(payload.get("did", ""))
            direction = str(payload.get("direction", "stop"))
            client = get_micloud_client(uid)
            if not client:
                self._send_json({"error": "请先通过扫码登录获取云端控制权限"}, 400)
                return
            try:
                res = client.ptz_move(region, did, direction)
                self._send_json({"ok": True, "result": res})
            except Exception as e:
                self._send_json({"error": str(e)}, 500)
            return

        if path == "/api/shutdown":
            client_ip = self.client_address[0] if self.client_address else ""
            if _is_docker_mode() or client_ip not in ("127.0.0.1", "::1"):
                self._send_json({"error": "forbidden"}, 403)
                return
            self._send_json({"ok": True, "message": "shutting down"})

            def _do_shutdown() -> None:
                time.sleep(0.15)
                RECORDER.stop_all()
                GO2RTC.stop()
                if HTTPD_SERVER is not None:
                    HTTPD_SERVER.shutdown()

            threading.Thread(target=_do_shutdown, daemon=True).start()
            return

        self.send_error(HTTPStatus.NOT_FOUND)


_HEADLESS_LOG_FP: Optional[Any] = None


def _setup_headless_logging() -> bool:
    """Redirect stdout/stderr to a size-rotated log file when launched via pythonw.exe (no console)."""
    global _HEADLESS_LOG_FP
    is_headless = sys.stdout is None or sys.stderr is None
    if is_headless:
        try:
            LOG_DIR.mkdir(parents=True, exist_ok=True)
            log_path = LOG_DIR / "viewer.log"
            try:
                if log_path.exists() and log_path.stat().st_size > 5 * 1024 * 1024:
                    bak = LOG_DIR / "viewer.log.1"
                    if bak.exists():
                        bak.unlink()
                    log_path.replace(bak)
            except Exception:
                pass
            log_file = log_path.open("a", encoding="utf-8", buffering=1)
            _HEADLESS_LOG_FP = log_file
            atexit.register(lambda: log_file.close() if not log_file.closed else None)
            if sys.stdout is None:
                sys.stdout = log_file
            if sys.stderr is None:
                sys.stderr = log_file
        except Exception:
            pass
    return is_headless


def _show_windows_error(title: str, message: str) -> None:
    if platform.system() != "Windows":
        return
    try:
        import ctypes
        ctypes.windll.user32.MessageBoxW(0, message, title, 0x10)
    except Exception:
        pass


def _is_viewer_already_running(host: str, port: int) -> bool:
    probe_host = "127.0.0.1" if host in ("0.0.0.0", "") else host
    try:
        with urllib.request.urlopen(f"http://{probe_host}:{port}/api/status", timeout=0.8) as r:
            if r.status == 200:
                data = json.loads(r.read().decode("utf-8", errors="ignore"))
                return bool(data.get("ok"))
    except Exception:
        return False
    return False


def open_desktop_window(url: str, app_mode: bool = True) -> None:
    """Open viewer as a standalone 64-bit hardware-accelerated desktop app window when possible."""
    if app_mode:
        APP_PROFILE_DIR.mkdir(parents=True, exist_ok=True)
        sys_name = platform.system()
        candidates: List[str] = []
        if sys_name == "Windows":
            pf = os.environ.get("ProgramFiles", r"C:\Program Files")
            pfx86 = os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)")
            local = os.environ.get("LOCALAPPDATA", "")
            candidates = [
                os.path.join(pf, "Microsoft", "Edge", "Application", "msedge.exe"),
                os.path.join(pfx86, "Microsoft", "Edge", "Application", "msedge.exe"),
                os.path.join(pf, "Google", "Chrome", "Application", "chrome.exe"),
                os.path.join(pfx86, "Google", "Chrome", "Application", "chrome.exe"),
                os.path.join(local, "Google", "Chrome", "Application", "chrome.exe"),
            ]
        elif sys_name == "Darwin":
            candidates = [
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            ]
        for exe in candidates:
            if exe and os.path.exists(exe):
                try:
                    subprocess.Popen(
                        [
                            exe,
                            f"--app={url}",
                            f"--user-data-dir={APP_PROFILE_DIR}",
                            "--start-maximized",
                            "--autoplay-policy=no-user-gesture-required",
                        ],
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                    )
                    return
                except Exception:
                    pass
    webbrowser.open(url)


def main() -> None:
    global HTTPD_SERVER, GO2RTC_PORT, GO2RTC_RTSP_PORT, GO2RTC_WEBRTC_PORT, APP_PORT
    is_headless = _setup_headless_logging()

    GO2RTC_PORT = _env_port("CAMDECK_GO2RTC_PORT", GO2RTC_PORT)
    GO2RTC_RTSP_PORT = _env_port("CAMDECK_RTSP_PORT", GO2RTC_RTSP_PORT)
    GO2RTC_WEBRTC_PORT = _env_port("CAMDECK_WEBRTC_PORT", GO2RTC_WEBRTC_PORT)
    default_port = _env_port("CAMDECK_PORT", APP_PORT)
    default_host = (os.environ.get("CAMDECK_HOST") or ("0.0.0.0" if _is_docker_mode() else "127.0.0.1")).strip()

    parser = argparse.ArgumentParser(description="CamDeck Web & NAS Backend (Windows / macOS / Linux Docker)")
    parser.add_argument("--host", default=default_host, help=f"Bind host (default: {default_host})")
    parser.add_argument("--port", type=int, default=default_port, help=f"Web UI port (default: {default_port})")
    parser.add_argument("--no-browser", action="store_true", help="Do not auto-open browser/window")
    parser.add_argument("--browser-tab", action="store_true", help="Open in normal browser tab instead of standalone app window")
    args = parser.parse_args()

    if _is_docker_mode():
        args.no_browser = True

    url = f"http://{args.host}:{args.port}"
    if not _is_docker_mode() and _is_viewer_already_running(args.host, args.port):
        print(f"[viewer] 检测到后台监控服务已在运行，直接打开窗口: {url}")
        if not args.no_browser:
            open_desktop_window(url, app_mode=not args.browser_tab)
        return

    GO2RTC.bind_host = args.host
    atexit.register(RECORDER.stop_all)
    atexit.register(GO2RTC.stop)

    def _sig_handler(_signum: int, _frame: Any) -> None:
        RECORDER.stop_all()
        GO2RTC.stop()
        if HTTPD_SERVER is not None:
            threading.Thread(target=HTTPD_SERVER.shutdown, daemon=True).start()
        sys.exit(0)

    signal.signal(signal.SIGINT, _sig_handler)
    if hasattr(signal, "SIGTERM"):
        signal.signal(signal.SIGTERM, _sig_handler)

    mode_tag = "NAS / Docker" if _is_docker_mode() else f"{platform.system()} {platform.machine()}"
    print("=" * 60)
    print(f"  CamDeck v{SERVER_VERSION} 监控台 ({mode_tag})")
    print(f"  数据目录: {DATA_DIR}")
    print(f"  Web 鉴权: {'已开启 (' + WEB_AUTH.username + ')' if WEB_AUTH.enabled else '未开启 (可设置 CAMDECK_PASSWORD)'}")
    print("=" * 60)

    try:
        GO2RTC.start()
        httpd = ThreadingHTTPServer((args.host, args.port), AppHandler)
        HTTPD_SERVER = httpd
    except Exception as exc:
        err_msg = f"CamDeck 监控台启动失败：\n{exc}\n\n日志文件：{LOG_DIR / 'viewer.log'}"
        print(f"[viewer] ERROR: {exc}")
        if is_headless:
            _show_windows_error("CamDeck 监控台启动失败", err_msg)
        RECORDER.stop_all()
        GO2RTC.stop()
        sys.exit(1)

    print(f"[viewer] Web 监控台已启动: {url}")
    print(f"[viewer] RTSP 转发端口: rtsp://{args.host}:{GO2RTC_RTSP_PORT}/<stream_id>")
    print(f"[viewer] go2rtc 内部引擎: http://127.0.0.1:{GO2RTC_PORT} (同源代理 /go2rtc)")
    print("[viewer] 按 Ctrl+C 退出。")

    if _is_docker_mode() or args.host in ("0.0.0.0", "::") or os.environ.get("CAMDECK_AUTO_REGISTER") == "1":
        threading.Thread(target=_bootstrap_registered_streams, name="nas-bootstrap", daemon=True).start()

    if not args.no_browser:
        threading.Timer(0.6, lambda: open_desktop_window(url, app_mode=not args.browser_tab)).start()

    try:
        httpd.serve_forever()
    finally:
        HTTPD_SERVER = None
        httpd.server_close()
        RECORDER.stop_all()
        GO2RTC.stop()


if __name__ == "__main__":
    main()
