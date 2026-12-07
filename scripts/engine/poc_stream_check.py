#!/usr/bin/env python3
"""Synthetic RTSP -> WebRTC/MSE verification for the CamDeck engine.

The check is fully local (loopback only) and needs no camera:

    ffmpeg --RTSP publish--> camera instance (go2rtc, synthetic RTSP server)
        --RTSP pull--> engine under test --WebRTC/MSE--> HTTP client (this script)

Two instances of the *engine binary under test* are used on purpose:

* ``camera`` -- a synthetic RTSP camera.  It exposes three pre-defined, source-less
  streams and accepts RTSP ANNOUNCE from ffmpeg (real RTSP over TCP, RTP interleaved).
* ``engine`` -- the instance under test.  It registers the three streams as
  ``rtsp://127.0.0.1:<camera-port>/<name>`` sources, so the engine's RTSP *client*
  path (the production path for real cameras) is exercised against a real RTSP
  server; consumers are then served over WebRTC signalling and MSE/fMP4.

Why not ``ffmpeg ... -f rtsp -rtsp_flags listen`` (as originally sketched)?  The
RTSP muxer has no ``listen`` option (``ffmpeg -h muxer=rtsp``), and the RTSP *demuxer*
``listen`` flag waits for a *publisher* (it rejects DESCRIBE).  Both facts are
captured as evidence by this script; see ``docs/engine/poc-report.md``.

Every HTTP response, ffprobe result, socket listing and metric is written to the
evidence directory.  Exit code 0 means every required check passed; 1 means at
least one required check failed; 2 means the run could not even start.

Standard library only.
"""

from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import os
import platform
import re
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

IS_WINDOWS = os.name == "nt"
CREATE_NEW_PROCESS_GROUP = 0x00000200
USER_AGENT = "camdeck-c02-poc/1.0"

# Required (PASS) matrix cells.  G.711 x MSE is expected to be unsupported by this
# build: the fMP4/MSE consumer only accepts AAC audio and go2rtc does not transcode
# without an explicit ffmpeg source.
SOURCES = ("h264", "h265", "g711")
SOURCE_CODECS = {
    "h264": {"rtsp": "H264", "ffprobe": "h264", "kind": "video"},
    "h265": {"rtsp": "H265", "ffprobe": "hevc", "kind": "video"},
    "g711": {"rtsp": "PCMA", "ffprobe": "pcm_alaw", "kind": "audio"},
}

RESULTS: list[dict] = []
EVIDENCE: "Evidence | None" = None
FFPROBE = "ffprobe"


# ------------------------------------------------------------------------- helpers


def log(msg: str) -> None:
    print("[poc] " + msg, flush=True)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def free_port(host: str = "127.0.0.1") -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind((host, 0))
        return int(sock.getsockname()[1])


def free_webrtc_port(host: str = "127.0.0.1") -> int:
    """A port free for both UDP (ICE mux) and TCP (ICE TCP mux)."""
    for _ in range(20):
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
            udp.bind((host, 0))
            port = int(udp.getsockname()[1])
            with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as tcp:
                try:
                    tcp.bind((host, port))
                    return port
                except OSError:
                    continue
    raise RuntimeError("could not find a free TCP+UDP WebRTC port")


class Evidence:
    """Tiny evidence writer that also builds a manifest."""

    def __init__(self, root: Path) -> None:
        self.root = root
        root.mkdir(parents=True, exist_ok=True)
        self.files: list[dict] = []

    def write(self, name: str, data: str | bytes, description: str = "") -> Path:
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(data, bytes):
            path.write_bytes(data)
        else:
            path.write_text(data, encoding="utf-8")
        self.files.append(
            {"file": name, "bytes": path.stat().st_size, "sha256": sha256_file(path),
             "description": description}
        )
        return path

    def write_json(self, name: str, obj: object, description: str = "") -> Path:
        return self.write(name, json.dumps(obj, indent=2, sort_keys=False) + "\n",
                          description)

    def manifest(self) -> dict:
        return {"evidence_dir": str(self.root), "files": self.files}

    def write_manifest(self, name: str = "99_evidence_manifest.json") -> Path:
        """(Re)write the sha256 manifest over every file in the evidence directory.

        Called from the cleanup path so the final manifest also covers files written
        by ``finally`` (92_cleanup.json, 90_*.log) - the manifest written during the
        main run is only an interim snapshot.
        """
        files = []
        for path in sorted(self.root.iterdir()):
            if path.name == name or not path.is_file():
                continue
            files.append({"file": path.name, "bytes": path.stat().st_size,
                          "sha256": sha256_file(path)})
        return self.write_json(name, {
            "evidence_dir": str(self.root),
            "phase": "final (written after process cleanup)",
            "file_count": len(files),
            "files": files,
        }, "final sha256 manifest, refreshed after cleanup")


def run(cmd: list[str], *, cwd: Path | None = None, env: dict[str, str] | None = None,
        timeout: float = 120.0) -> dict:
    started = time.time()
    proc = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
    )
    return {
        "command": cmd,
        "exit_code": proc.returncode,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
        "elapsed_seconds": round(time.time() - started, 3),
    }


def http(url: str, *, method: str = "GET", body: bytes | str | None = None,
         headers: dict[str, str] | None = None, timeout: float = 20.0) -> dict:
    data = body.encode() if isinstance(body, str) else body
    hdrs = {"User-Agent": USER_AGENT}
    if headers:
        hdrs.update(headers)
    request = urllib.request.Request(url, data=data, method=method, headers=hdrs)
    started = time.time()
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            payload = response.read()
            return {
                "url": url,
                "method": method,
                "status": response.status,
                "headers": {k.lower(): v for k, v in response.headers.items()},
                "body": payload,
                "elapsed_seconds": round(time.time() - started, 3),
                "error": None,
            }
    except urllib.error.HTTPError as exc:
        payload = exc.read()
        return {
            "url": url,
            "method": method,
            "status": exc.code,
            "headers": {k.lower(): v for k, v in (exc.headers or {}).items()},
            "body": payload,
            "elapsed_seconds": round(time.time() - started, 3),
            "error": None,
        }
    except Exception as exc:  # URLError, timeout, ...
        return {
            "url": url,
            "method": method,
            "status": None,
            "headers": {},
            "body": b"",
            "elapsed_seconds": round(time.time() - started, 3),
            "error": f"{type(exc).__name__}: {exc}",
        }


def wait_health(base_url: str, timeout: float = 20.0) -> dict:
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        last = http(base_url + "/api")
        if last["status"] == 200:
            return last
        time.sleep(0.25)
    raise RuntimeError(f"engine did not become healthy at {base_url}: {last}")


def get_streams(api_base: str) -> dict:
    response = http(api_base + "/api/streams")
    if response["status"] != 200:
        raise RuntimeError(f"/api/streams failed: {response['status']} {response['error']}")
    return json.loads(response["body"].decode("utf-8"))


def active_producers(stream_info: dict | None) -> list[dict]:
    """Producers that are really running (config placeholders only carry `url`)."""
    if not stream_info:
        return []
    return [p for p in (stream_info.get("producers") or [])
            if p.get("medias") or p.get("format_name")]


# ------------------------------------------------------------------------ metrics


def process_rss_bytes(pid: int) -> int | None:
    try:
        if IS_WINDOWS:
            class PROCESS_MEMORY_COUNTERS(ctypes.Structure):
                _fields_ = [
                    ("cb", ctypes.c_ulong),
                    ("PageFaultCount", ctypes.c_ulong),
                    ("PeakWorkingSetSize", ctypes.c_size_t),
                    ("WorkingSetSize", ctypes.c_size_t),
                    ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                    ("PagefileUsage", ctypes.c_size_t),
                    ("PeakPagefileUsage", ctypes.c_size_t),
                ]

            PROCESS_QUERY_INFORMATION = 0x0400
            PROCESS_VM_READ = 0x0010
            handle = ctypes.windll.kernel32.OpenProcess(  # type: ignore[attr-defined]
                PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, False, pid)
            if not handle:
                return None
            try:
                counters = PROCESS_MEMORY_COUNTERS()
                counters.cb = ctypes.sizeof(counters)
                ok = ctypes.windll.psapi.GetProcessMemoryInfo(  # type: ignore[attr-defined]
                    handle, ctypes.byref(counters), counters.cb)
                if not ok:
                    return None
                return int(counters.WorkingSetSize)
            finally:
                ctypes.windll.kernel32.CloseHandle(handle)  # type: ignore[attr-defined]
        if sys.platform == "linux":
            status = Path(f"/proc/{pid}/status").read_text(encoding="utf-8")
            match = re.search(r"VmRSS:\s+(\d+)\s+kB", status)
            return int(match.group(1)) * 1024 if match else None
        if sys.platform == "darwin":
            out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)],
                                 capture_output=True, text=True).stdout.strip()
            return int(out) * 1024 if out else None
    except Exception:
        return None
    return None


class RSSSampler(threading.Thread):
    def __init__(self, pid: int, interval: float = 0.5) -> None:
        super().__init__(daemon=True)
        self.pid = pid
        self.interval = interval
        self.samples: list[dict] = []
        self.stop_event = threading.Event()

    def run(self) -> None:
        while not self.stop_event.is_set():
            rss = process_rss_bytes(self.pid)
            if rss is not None:
                self.samples.append({"t": round(time.time(), 3), "rss_bytes": rss})
            self.stop_event.wait(self.interval)

    def stop(self) -> dict:
        self.stop_event.set()
        self.join(timeout=3)
        values = [s["rss_bytes"] for s in self.samples]
        return {
            "samples": len(values),
            "max_rss_bytes": max(values) if values else None,
            "min_rss_bytes": min(values) if values else None,
            "mean_rss_bytes": int(sum(values) / len(values)) if values else None,
        }


TCP_STATE_NAMES = {
    1: "Closed", 2: "Listen", 3: "SynSent", 4: "SynReceived", 5: "Established",
    6: "FinWait1", 7: "FinWait2", 8: "CloseWait", 9: "Closing", 10: "LastAck",
    11: "TimeWait", 12: "DeleteTCB",
}


def _powershell_json(script: str) -> list[dict]:
    proc = subprocess.run(["powershell", "-NoProfile", "-NonInteractive",
                           "-Command", script], capture_output=True, text=True,
                          timeout=120)
    if not proc.stdout.strip():
        return []
    try:
        parsed = json.loads(proc.stdout)
    except Exception:
        return []
    if isinstance(parsed, dict):
        return [parsed]
    return [item for item in parsed if isinstance(item, dict)]


def process_children(pid: int) -> list[dict]:
    """Child processes of `pid` (used for the no-orphan check)."""
    if IS_WINDOWS:
        return _powershell_json(
            "Get-CimInstance Win32_Process -Filter "
            f"\"ParentProcessId = {pid}\" | Select-Object ProcessId,Name | "
            "ConvertTo-Json -Depth 3 -Compress")
    proc = subprocess.run(["ps", "-o", "pid=,comm=", "--ppid", str(pid)],
                          capture_output=True, text=True)
    rows = []
    for line in proc.stdout.splitlines():
        parts = line.split(None, 1)
        if parts:
            rows.append({"ProcessId": int(parts[0]),
                         "Name": parts[1] if len(parts) > 1 else ""})
    return rows


def process_is_alive(pid: int) -> bool:
    if IS_WINDOWS:
        return bool(_powershell_json(
            f"Get-Process -Id {pid} -ErrorAction SilentlyContinue | "
            "Select-Object Id | ConvertTo-Json -Compress"))
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False


def terminate_process(pid: int) -> bool:
    """Force-terminate a process (tree on Windows); return True once it is gone."""
    try:
        if IS_WINDOWS:
            subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"],
                           capture_output=True, text=True, timeout=30)
        else:
            os.kill(pid, 9)
    except Exception:  # noqa: BLE001 - best effort, verified via process_is_alive
        pass
    time.sleep(0.2)
    return not process_is_alive(pid)


def socket_listing(pids: dict[str, int]) -> dict:
    """Snapshot TCP listeners, TCP connections and UDP endpoints per process.

    On Windows this uses the CIM cmdlets (Get-NetTCPConnection / Get-NetUDPEndpoint)
    because ``netstat -ano`` on this host did not reliably report TCP listener
    rows owned by the process.
    """
    listing: dict[str, dict] = {}
    if IS_WINDOWS:
        for role, pid in pids.items():
            tcp_rows = _powershell_json(
                f"Get-NetTCPConnection -OwningProcess {pid} -ErrorAction "
                "SilentlyContinue | Select-Object LocalAddress,LocalPort,"
                "RemoteAddress,RemotePort,State | ConvertTo-Json -Depth 3 "
                "-Compress")
            udp_rows = _powershell_json(
                f"Get-NetUDPEndpoint -OwningProcess {pid} -ErrorAction "
                "SilentlyContinue | Select-Object LocalAddress,LocalPort | "
                "ConvertTo-Json -Depth 3 -Compress")
            tcp_listen, tcp_conn = [], []
            for item in tcp_rows:
                state_raw = item.get("State")
                address = str(item.get("LocalAddress") or "")
                port = item.get("LocalPort")
                local = f"[{address}]:{port}" if ":" in address else f"{address}:{port}"
                remote_addr = str(item.get("RemoteAddress") or "")
                remote_port = item.get("RemotePort")
                remote = (f"[{remote_addr}]:{remote_port}" if ":" in remote_addr
                          else f"{remote_addr}:{remote_port}")
                if state_raw in (None, "", "None", 0):
                    # Get-NetTCPConnection reports State=null for listener rows in
                    # this non-interactive invocation; listeners have no peer.
                    state = "Listen" if remote_addr in ("0.0.0.0", "::", "") \
                        and remote_port in (0, None) else "Unknown"
                else:
                    state = TCP_STATE_NAMES.get(state_raw, str(state_raw))
                row = {"proto": "TCP", "local": local, "remote": remote,
                       "state": state}
                (tcp_listen if state == "Listen" else tcp_conn).append(row)
            udp = []
            for item in udp_rows:
                address = str(item.get("LocalAddress") or "")
                port = item.get("LocalPort")
                local = f"[{address}]:{port}" if ":" in address else f"{address}:{port}"
                udp.append({"proto": "UDP", "local": local, "remote": "*:*",
                            "state": "-"})
            listing[role] = {
                "pid": pid,
                "tcp_listeners": tcp_listen,
                "tcp_connections": tcp_conn,
                "udp_endpoints": udp,
                "source": "Get-NetTCPConnection/Get-NetUDPEndpoint",
            }
    else:
        for role, pid in pids.items():
            proc = subprocess.run(["ss", "-tulpn"], capture_output=True, text=True)
            rows = [line for line in proc.stdout.splitlines() if f"pid={pid}," in line]
            listing[role] = {"pid": pid, "endpoints": rows, "source": "ss -tulpn"}
    return listing


def endpoint_is_loopback(local: str) -> bool:
    host = local
    if host.startswith("["):  # [::1]:port
        return host.startswith("[::1]")
    host = local.rsplit(":", 1)[0]
    return host in ("127.0.0.1", "localhost", "::1")


# ------------------------------------------------------------------- media / SDP


def generate_media(workdir: Path, ffmpeg: str) -> dict:
    media = workdir / "media"
    media.mkdir(parents=True, exist_ok=True)
    jobs = {
        "h264.mp4": [
            ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30", "-t", "10",
            "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
            "-pix_fmt", "yuv420p", "-g", "30", "-f", "mp4", str(media / "h264.mp4"),
        ],
        "h265.mp4": [
            ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=30", "-t", "10",
            "-c:v", "libx265", "-preset", "ultrafast", "-x265-params",
            "log-level=error", "-pix_fmt", "yuv420p", "-g", "30",
            "-f", "mp4", str(media / "h265.mp4"),
        ],
        "g711_alaw.wav": [
            ffmpeg, "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=8000:duration=10",
            "-c:a", "pcm_alaw", "-ac", "1", "-f", "wav",
            str(media / "g711_alaw.wav"),
        ],
    }
    report = {"ffmpeg": ffmpeg, "jobs": {}}
    for name, cmd in jobs.items():
        result = run(cmd)
        result["output"] = str(media / name)
        result["output_size_bytes"] = (media / name).stat().st_size if (
            media / name).exists() else None
        report["jobs"][name] = result
        if result["exit_code"] != 0:
            raise RuntimeError(f"ffmpeg media generation failed for {name}: "
                               f"{result['stderr']}")
    report["probe"] = {}
    for name in jobs:
        probe = run(["ffprobe", "-hide_banner", "-v", "error",
                     "-show_entries", "stream=codec_type,codec_name",
                     "-of", "json", str(media / name)])
        report["probe"][name] = probe
    return report


def build_webrtc_offer() -> str:
    fingerprint = ":".join("%02X" % ((i * 37) % 256) for i in range(32))
    lines = [
        "v=0",
        "o=- 1234567890 2 IN IP4 127.0.0.1",
        "s=-",
        "t=0 0",
        "a=group:BUNDLE 0 1",
        "a=msid-semantic: WMS",
        "m=video 9 UDP/TLS/RTP/SAVPF 96 99",
        "c=IN IP4 0.0.0.0",
        "a=rtcp:9 IN IP4 0.0.0.0",
        "a=ice-ufrag:abcd",
        "a=ice-pwd:abcdefghijklmnopqrstuvwx",
        "a=ice-options:trickle",
        "a=fingerprint:sha-256 " + fingerprint,
        "a=setup:actpass",
        "a=mid:0",
        "a=recvonly",
        "a=rtcp-mux",
        "a=rtpmap:96 H264/90000",
        "a=rtcp-fb:96 nack",
        "a=rtcp-fb:96 nack pli",
        "a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f",
        "a=rtpmap:99 H265/90000",
        "m=audio 9 UDP/TLS/RTP/SAVPF 8 0",
        "c=IN IP4 0.0.0.0",
        "a=rtcp:9 IN IP4 0.0.0.0",
        "a=ice-ufrag:abcd",
        "a=ice-pwd:abcdefghijklmnopqrstuvwx",
        "a=ice-options:trickle",
        "a=fingerprint:sha-256 " + fingerprint,
        "a=setup:actpass",
        "a=mid:1",
        "a=recvonly",
        "a=rtcp-mux",
        "a=rtpmap:8 PCMA/8000",
        "a=rtpmap:0 PCMU/8000",
    ]
    # SDP lines are CRLF terminated; pion's parser rejects a bare-LF body (EOF).
    return "\r\n".join(lines) + "\r\n"


def parse_sdp(text: str) -> dict:
    medias: list[dict] = []
    candidates: list[dict] = []
    current: dict | None = None
    for line in text.splitlines():
        if line.startswith("m="):
            parts = line[2:].split()
            current = {
                "kind": parts[0],
                "port": parts[1],
                "protocol": parts[2],
                "payloads": parts[3:],
                "rtpmap": {},
                "direction": None,
                "mid": None,
            }
            medias.append(current)
        elif line.startswith("a=rtpmap:") and current is not None:
            value = line[len("a=rtpmap:"):]
            pt, _, rest = value.partition(" ")
            current["rtpmap"][pt] = rest.split("/")[0]
        elif line.startswith("a=mid:") and current is not None:
            current["mid"] = line[len("a=mid:"):]
        elif line.startswith("a=") and current is not None and line[2:] in (
                "sendonly", "recvonly", "inactive", "sendrecv"):
            current["direction"] = line[2:]
        elif line.startswith("a=candidate:"):
            payload = line[len("a=candidate:"):]
            parts = payload.split()
            candidate = {
                "raw": line,
                "foundation": parts[0] if parts else "",
                "component": parts[1] if len(parts) > 1 else "",
                "transport": parts[2] if len(parts) > 2 else "",
                "priority": parts[3] if len(parts) > 3 else "",
                "address": parts[4] if len(parts) > 4 else "",
                "port": parts[5] if len(parts) > 5 else "",
            }
            for i, part in enumerate(parts):
                if part == "typ" and i + 1 < len(parts):
                    candidate["type"] = parts[i + 1]
            candidates.append(candidate)
    return {"medias": medias, "candidates": candidates}


def local_candidates_ok(candidates: list[dict]) -> tuple[bool, str]:
    if not candidates:
        return False, "no ICE candidates in SDP answer"
    for candidate in candidates:
        if candidate.get("type") != "host":
            return False, f"non-host candidate: {candidate['raw']}"
        if candidate["address"] not in ("127.0.0.1", "::1"):
            return False, f"non-loopback candidate: {candidate['raw']}"
        if any(flag in candidate["raw"] for flag in ("srflx", "relay", "prflx")):
            return False, f"STUN/TURN-derived candidate: {candidate['raw']}"
    return True, f"{len(candidates)} loopback host candidate(s)"


# ---------------------------------------------------------------- engine control


class Engine:
    def __init__(self, binary: Path, config: Path, log_path: Path) -> None:
        self.binary = binary
        self.config = config
        self.log_path = log_path
        self.proc: subprocess.Popen | None = None

    def start(self) -> None:
        flags = CREATE_NEW_PROCESS_GROUP if IS_WINDOWS else 0
        log_file = self.log_path.open("wb")
        self._log_file = log_file
        self.proc = subprocess.Popen(
            [str(self.binary), "-c", str(self.config)],
            stdout=log_file,
            stderr=subprocess.STDOUT,
            creationflags=flags,
        )

    @property
    def pid(self) -> int:
        assert self.proc is not None
        return self.proc.pid

    def wait_exit(self, timeout: float = 15.0) -> int | None:
        assert self.proc is not None
        try:
            return self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            return None

    def stop_terminate(self) -> None:
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()

    def close(self) -> None:
        try:
            self._log_file.close()
        except Exception:
            pass


def make_configs(workdir: Path, ports: dict[str, int]) -> dict[str, Path]:
    configs = workdir / "configs"
    configs.mkdir(parents=True, exist_ok=True)
    cam = configs / "camera.yaml"
    cam.write_text(
        "log:\n"
        "  level: info\n"
        "api:\n"
        f"  listen: 127.0.0.1:{ports['cam_api']}\n"
        "rtsp:\n"
        f"  listen: 127.0.0.1:{ports['cam_rtsp']}\n"
        "webrtc:\n"
        '  listen: ""\n'
        "srtp:\n"
        '  listen: ""\n'
        "streams:\n"
        "  h264:\n"
        "  h265:\n"
        "  g711:\n",
        encoding="utf-8",
    )
    eng = configs / "engine.yaml"
    eng.write_text(
        "log:\n"
        "  level: info\n"
        "api:\n"
        f"  listen: 127.0.0.1:{ports['eng_api']}\n"
        "rtsp:\n"
        f"  listen: 127.0.0.1:{ports['eng_rtsp']}\n"
        "webrtc:\n"
        f"  listen: 127.0.0.1:{ports['eng_webrtc']}\n"
        "  ice_servers: []\n"
        "  filters:\n"
        "    loopback: true\n"
        "    networks: [udp4]\n"
        "srtp:\n"
        '  listen: ""\n'
        "streams:\n"
        f'  h264: "rtsp://127.0.0.1:{ports["cam_rtsp"]}/h264#backchannel=0"\n'
        f'  h265: "rtsp://127.0.0.1:{ports["cam_rtsp"]}/h265#backchannel=0"\n'
        f'  g711: "rtsp://127.0.0.1:{ports["cam_rtsp"]}/g711#backchannel=0"\n',
        encoding="utf-8",
    )
    return {"camera": cam, "engine": eng}


def config_loopback_checks(text: str) -> dict:
    urls = re.findall(r"(?:rtsp|http|https|stun|turn)://[^\s\"']+", text)
    problems = []
    if re.search(r"stun:", text):
        problems.append("config contains a stun: server")
    if re.search(r"turn:", text):
        problems.append("config contains a turn: server")
    for url in urls:
        host = url.split("://", 1)[1].split("/", 1)[0].split("@")[-1]
        host = host.rsplit(":", 1)[0]
        if host not in ("127.0.0.1", "localhost", "::1"):
            problems.append(f"non-loopback URL: {url}")
    for line in text.splitlines():
        match = re.match(r"\s*listen:\s*(.*)$", line)
        if not match:
            continue
        value = match.group(1).strip().strip('"').strip("'")
        if value == "":
            continue  # explicitly disabled listener
        host = value.rsplit(":", 1)[0]
        if host not in ("127.0.0.1", "localhost", "::1", "[::1]"):
            problems.append(f"non-loopback listen: {line.strip()}")
    return {"ok": not problems, "problems": problems, "urls": urls}


def start_publishers(media: Path, ports: dict[str, int], workdir: Path,
                     ffmpeg: str) -> dict:
    inputs = {
        "h264": [ffmpeg, "-hide_banner", "-loglevel", "warning", "-nostdin",
                 "-re", "-stream_loop", "-1", "-i", str(media / "h264.mp4"),
                 "-c", "copy", "-f", "rtsp", "-rtsp_transport", "tcp",
                 f"rtsp://127.0.0.1:{ports['cam_rtsp']}/h264"],
        "h265": [ffmpeg, "-hide_banner", "-loglevel", "warning", "-nostdin",
                 "-re", "-stream_loop", "-1", "-i", str(media / "h265.mp4"),
                 "-c", "copy", "-f", "rtsp", "-rtsp_transport", "tcp",
                 f"rtsp://127.0.0.1:{ports['cam_rtsp']}/h265"],
        "g711": [ffmpeg, "-hide_banner", "-loglevel", "warning", "-nostdin",
                 "-re", "-stream_loop", "-1", "-i", str(media / "g711_alaw.wav"),
                 "-c", "copy", "-f", "rtsp", "-rtsp_transport", "tcp",
                 f"rtsp://127.0.0.1:{ports['cam_rtsp']}/g711"],
    }
    publishers: dict[str, dict] = {}
    for name, cmd in inputs.items():
        log_path = workdir / f"publisher_{name}.log"
        fh = log_path.open("wb")
        proc = subprocess.Popen(cmd, stdout=fh, stderr=subprocess.STDOUT,
                                creationflags=CREATE_NEW_PROCESS_GROUP if IS_WINDOWS else 0)
        publishers[name] = {"proc": proc, "log": str(log_path), "cmd": cmd,
                            "_fh": fh}
    return publishers


def stop_publishers(publishers: dict) -> None:
    for entry in publishers.values():
        proc = entry.get("proc")
        if proc and proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
        fh = entry.get("_fh")
        if fh:
            try:
                fh.close()
            except Exception:
                pass


def wait_producers(api_base: str, timeout: float = 20.0) -> dict:
    deadline = time.time() + timeout
    snapshot: dict = {}
    while time.time() < deadline:
        snapshot = get_streams(api_base)
        if all(active_producers(snapshot.get(name)) for name in SOURCES):
            return snapshot
        time.sleep(0.3)
    raise RuntimeError(f"synthetic RTSP producers did not become active: "
                       f"{json.dumps(snapshot)}")


def signal_stop(proc: subprocess.Popen, timeout: float = 10.0) -> dict:
    """Send CTRL_BREAK_EVENT (Windows) / SIGINT (POSIX) to the engine process."""
    result: dict = {"sent": False, "exit_code": None, "method": None}
    if IS_WINDOWS:
        result["method"] = "GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT)"
        try:
            ok = ctypes.windll.kernel32.GenerateConsoleCtrlEvent(  # type: ignore[attr-defined]
                1, proc.pid)
            result["sent"] = bool(ok)
            result["win_error"] = ctypes.get_last_error() if not ok else 0
        except Exception as exc:
            result["error"] = f"{type(exc).__name__}: {exc}"
    else:
        result["method"] = "SIGINT"
        try:
            proc.send_signal(2)
            result["sent"] = True
        except Exception as exc:
            result["error"] = f"{type(exc).__name__}: {exc}"
    try:
        result["exit_code"] = proc.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        result["exit_code"] = None
        proc.kill()
        proc.wait(timeout=5)
    return result


# ------------------------------------------------------------------------ phases


def check_source(engine: "Engine", ports: dict[str, int], source: str,
                 workdir: Path) -> dict:
    expectations = SOURCE_CODECS[source]
    api = f"http://127.0.0.1:{ports['eng_api']}"
    evidence = EVIDENCE
    assert evidence is not None

    # (b) WebRTC signalling ------------------------------------------------
    offer = build_webrtc_offer()
    evidence.write(f"20_webrtc_{source}_offer.sdp", offer,
                   f"minimal SDP offer for {source} (H264/H265/PCMA/PCMU)")
    response = http(f"{api}/api/webrtc?src={source}", method="POST", body=offer,
                    headers={"Content-Type": "application/sdp"}, timeout=25)
    answer_text = response["body"].decode("utf-8", errors="replace")
    evidence.write(f"21_webrtc_{source}_answer.sdp", answer_text,
                   f"raw SDP answer for {source}")
    webrtc = {
        "http_status": response["status"],
        "elapsed_seconds": response["elapsed_seconds"],
        "content_type": response["headers"].get("content-type"),
        "error": response["error"],
    }
    checks: list[dict] = []
    if response["status"] != 201:
        webrtc["ok"] = False
        webrtc["reason"] = f"unexpected HTTP status {response['status']}"
        checks.append({"check": "webrtc_http_status", "ok": False,
                       "detail": webrtc["reason"]})
        return {"webrtc": webrtc, "mse": {"status": "SKIPPED"}, "checks": checks}

    parsed = parse_sdp(answer_text)
    webrtc["medias"] = [
        {"kind": m["kind"], "direction": m["direction"], "rtpmap": m["rtpmap"]}
        for m in parsed["medias"]
    ]
    candidates_ok, candidates_detail = local_candidates_ok(parsed["candidates"])
    webrtc["candidates"] = [c["raw"] for c in parsed["candidates"]]
    checks.append({"check": "webrtc_local_ice_candidates_only",
                   "ok": candidates_ok, "detail": candidates_detail})

    media_by_kind = {m["kind"]: m for m in parsed["medias"]}
    if expectations["kind"] == "video":
        video = media_by_kind.get("video", {})
        expected = expectations["rtsp"]
        has_codec = expected in (video.get("rtpmap") or {}).values()
        ok = video.get("direction") == "sendonly" and has_codec
        checks.append({"check": f"webrtc_video_{expected}_sendonly", "ok": ok,
                       "detail": f"direction={video.get('direction')} "
                                 f"codecs={video.get('rtpmap')}"})
        audio = media_by_kind.get("audio", {})
        checks.append({"check": "webrtc_audio_inactive_for_video_source",
                       "ok": audio.get("direction") in ("inactive", None, "recvonly"),
                       "detail": f"direction={audio.get('direction')}"})
    else:
        audio = media_by_kind.get("audio", {})
        expected = expectations["rtsp"]
        has_codec = expected in (audio.get("rtpmap") or {}).values()
        ok = audio.get("direction") == "sendonly" and has_codec
        checks.append({"check": f"webrtc_audio_{expected}_sendonly", "ok": ok,
                       "detail": f"direction={audio.get('direction')} "
                                 f"codecs={audio.get('rtpmap')}"})
        video = media_by_kind.get("video", {})
        checks.append({"check": "webrtc_video_inactive_for_audio_source",
                       "ok": video.get("direction") in ("inactive", None),
                       "detail": f"direction={video.get('direction')}"})

    # (a) producer present + consumer attached with the expected codec ----
    time.sleep(1.5)  # let a few RTP packets reach the WebRTC sender
    streams = get_streams(api)
    evidence.write_json(f"22_webrtc_{source}_streams.json", streams,
                        f"/api/streams while WebRTC consumer is attached ({source})")
    producers = active_producers(streams.get(source))
    producer_ok = bool(producers)
    checks.append({"check": "api_streams_active_producer", "ok": producer_ok,
                   "detail": producers[0].get("medias") if producers else "none"})
    producer_protocol_ok = bool(producers) and "rtsp" in str(
        producers[0].get("protocol", "")).lower()
    checks.append({"check": "api_streams_producer_is_rtsp_client", "ok":
                   producer_protocol_ok,
                   "detail": {"format": producers[0].get("format_name") if producers
                              else None,
                              "protocol": producers[0].get("protocol") if producers
                              else None,
                              "remote_addr": producers[0].get("remote_addr")
                              if producers else None}})
    consumers = [c for c in (streams.get(source, {}) or {}).get("consumers") or []
                 if c.get("user_agent") == USER_AGENT]
    consumer = consumers[-1] if consumers else None
    consumers_ok = consumer is not None
    checks.append({"check": "api_streams_webrtc_consumer_attached", "ok": consumers_ok,
                   "detail": {"consumers": len(consumers),
                              "medias": consumer.get("medias") if consumer else None}})
    sender_codecs = []
    sender_packets = 0
    if consumer:
        for sender in consumer.get("senders") or []:
            codec = sender.get("codec") or {}
            sender_codecs.append((codec.get("codec_type"), codec.get("codec_name")))
            sender_packets += int(sender.get("packets") or 0)
    expected_ffprobe = expectations["ffprobe"]
    codec_ok = any(name == expected_ffprobe for _, name in sender_codecs)
    checks.append({"check": f"webrtc_sender_pushes_{expected_ffprobe}", "ok":
                   codec_ok and sender_packets > 0,
                   "detail": {"sender_codecs": sender_codecs,
                              "sender_packets": sender_packets}})
    webrtc["streams_snapshot"] = f"22_webrtc_{source}_streams.json"
    webrtc["ok"] = all(c["ok"] for c in checks)
    if not webrtc["ok"]:
        webrtc["reason"] = "; ".join(c["check"] for c in checks if not c["ok"])

    # (c) MSE / fMP4 delivery ---------------------------------------------
    mse = {"status": "SKIPPED"}
    if source == "g711":
        # Expected limitation: the fMP4 consumer only accepts AAC audio.  Record
        # the exact engine error instead of pretending it passed.
        response = http(f"{api}/api/stream.mp4?src={source}&duration=4", timeout=25)
        error_text = response["body"].decode("utf-8", errors="replace").strip()
        evidence.write_json(
            f"30_mse_{source}_response.json",
            {"status": response["status"], "headers": response["headers"],
             "body_text": error_text, "elapsed_seconds": response["elapsed_seconds"]},
            "MSE request for G.711 (expected codec mismatch)")
        mse = {
            "status": "UNSUPPORTED",
            "http_status": response["status"],
            "error_text": error_text,
            "reason": "fMP4/MSE consumer only accepts AAC audio; this build has no "
                      "transcoding path (go2rtc returns a codec-match error)",
        }
        checks.append({"check": "mse_g711_unsupported_recorded",
                       "ok": response["status"] is not None and error_text != "",
                       "detail": mse["reason"]})
    else:
        mp4_path = workdir / f"mse_{source}.mp4"
        response = http(f"{api}/api/stream.mp4?src={source}&duration=4", timeout=25)
        evidence.write_json(
            f"30_mse_{source}_response.json",
            {"status": response["status"], "headers": response["headers"],
             "body_bytes": len(response["body"]),
             "body_sha256": hashlib.sha256(response["body"]).hexdigest(),
             "elapsed_seconds": response["elapsed_seconds"], "error": response["error"]},
            f"MSE/fMP4 HTTP response for {source}")
        if response["status"] != 200 or not response["body"]:
            mse = {"status": "FAIL", "http_status": response["status"],
                   "reason": f"HTTP {response['status']} / empty body"}
            checks.append({"check": "mse_http_200", "ok": False,
                           "detail": mse["reason"]})
        else:
            mp4_path.write_bytes(response["body"])
            probe = run([FFPROBE, "-hide_banner", "-v", "error", "-count_frames",
                         "-show_entries",
                         "stream=codec_type,codec_name,nb_read_frames,width,height",
                         "-of", "json", str(mp4_path)])
            probe_json = None
            try:
                probe_json = json.loads(probe["stdout"])
            except Exception:
                pass
            evidence.write_json(f"31_mse_{source}_ffprobe.json",
                                {"ffprobe": probe, "parsed": probe_json},
                                f"ffprobe of the MSE/fMP4 bytes for {source}")
            streams_meta = (probe_json or {}).get("streams") or []
            video_streams = [s for s in streams_meta if s.get("codec_type") == "video"]
            frames = 0
            try:
                frames = max(int(s.get("nb_read_frames") or 0) for s in video_streams) \
                    if video_streams else 0
            except Exception:
                frames = 0
            codec_name = video_streams[0].get("codec_name") if video_streams else None
            ok = (probe["exit_code"] == 0 and codec_name == expectations["ffprobe"]
                  and frames > 0)
            checks.append({"check": f"mse_ffprobe_{expectations['ffprobe']}_frames",
                           "ok": ok,
                           "detail": {"codec_name": codec_name, "frames": frames,
                                      "bytes": len(response["body"])}})
            mse = {"status": "PASS" if ok else "FAIL", "http_status": 200,
                   "bytes": len(response["body"]), "codec_name": codec_name,
                   "frames": frames}

    # (d) audio track present for the G.711 source is covered by the WebRTC
    # sender check above (PCMA/8000 sendonly).
    return {"webrtc": webrtc, "mse": mse, "checks": checks}


def main(argv: list[str] | None = None) -> int:
    global EVIDENCE, FFPROBE
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--engine", type=Path, required=True,
                        help="engine binary built by scripts/engine/build_engine.py")
    parser.add_argument("--outdir", type=Path, required=True,
                        help="evidence directory (gitignored .agent-local/evidence/...)")
    parser.add_argument("--workdir", type=Path, required=True,
                        help="scratch directory for media, logs and fMP4 captures")
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--ffprobe", default="ffprobe")
    parser.add_argument("--no-clean", action="store_true",
                        help="keep an existing evidence directory")
    args = parser.parse_args(argv)
    FFPROBE = args.ffprobe

    engine_binary = args.engine.resolve()
    if not engine_binary.is_file():
        print(f"engine binary not found: {engine_binary}", file=sys.stderr)
        return 2
    workdir = args.workdir.resolve()
    workdir.mkdir(parents=True, exist_ok=True)
    outdir = args.outdir.resolve()
    if outdir.exists() and not args.no_clean:
        shutil.rmtree(outdir)
    EVIDENCE = Evidence(outdir)
    started_wall = time.time()
    started_clock = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())

    ports = {
        "cam_api": free_port(),
        "cam_rtsp": free_port(),
        "eng_api": free_port(),
        "eng_rtsp": free_port(),
        "eng_webrtc": free_webrtc_port(),
    }
    engines: dict[str, Engine] = {}
    # Every Engine ever started, in start order; the always-run finally block
    # iterates this list so no instance (camera, engine, signal) can leak.
    cleanup_engines: list[tuple[str, Engine]] = []
    publishers: dict = {}
    sampler: RSSSampler | None = None
    summary: dict = {
        "schema": "camdeck.engine.poc/v1",
        "started_at": started_clock,
        "engine_binary": {
            "path": str(engine_binary),
            "size_bytes": engine_binary.stat().st_size,
            "sha256": sha256_file(engine_binary),
        },
        "host": {"platform": platform.platform(), "machine": platform.machine(),
                 "python": platform.python_version(), "cwd": os.getcwd()},
        "ports": ports,
    }

    try:
        # ---- environment -------------------------------------------------
        ffmpeg_version = run([args.ffmpeg, "-version"])
        ffprobe_version = run([args.ffprobe, "-version"])
        engine_version = run([str(engine_binary), "-version"])
        summary["tools"] = {
            "ffmpeg": {"command": [args.ffmpeg, "-version"],
                       "exit_code": ffmpeg_version["exit_code"],
                       "first_line": (ffmpeg_version["stdout"] or "").splitlines()[0]
                       if ffmpeg_version["stdout"] else ""},
            "ffprobe": {"command": [args.ffprobe, "-version"],
                        "exit_code": ffprobe_version["exit_code"],
                        "first_line": (ffprobe_version["stdout"] or "").splitlines()[0]
                        if ffprobe_version["stdout"] else ""},
            "engine": {"command": [str(engine_binary), "-version"],
                       "exit_code": engine_version["exit_code"],
                       "stdout": engine_version["stdout"],
                       "stderr": engine_version["stderr"]},
        }
        EVIDENCE.write_json("00_environment.json", summary,
                            "engine binary identity, host and tool versions")

        # ---- media generation -------------------------------------------
        log("generating synthetic H.264 / H.265 / G.711 media with ffmpeg lavfi")
        media_report = generate_media(workdir, args.ffmpeg)
        EVIDENCE.write_json("01_media_generation.json", media_report,
                            "ffmpeg lavfi test clips and their ffprobe metadata")

        # ---- configs -----------------------------------------------------
        configs = make_configs(workdir, ports)
        config_texts = {name: path.read_text(encoding="utf-8")
                        for name, path in configs.items()}
        EVIDENCE.write("02_engine_configs.yaml",
                       "\n".join(f"# --- {name} ---\n{text}"
                                 for name, text in config_texts.items()),
                       "temporary loopback-only configs (camera + engine)")
        loopback = {name: config_loopback_checks(text)
                    for name, text in config_texts.items()}
        config_ok = all(v["ok"] for v in loopback.values())
        summary["config_loopback"] = loopback
        EVIDENCE.write_json("03_config_loopback_check.json", loopback,
                            "assertion: no STUN/TURN, no non-loopback listen/source")

        # ---- start engines ----------------------------------------------
        log("starting synthetic RTSP camera instance and engine under test")
        camera = Engine(engine_binary, configs["camera"], workdir / "camera.log")
        engine = Engine(engine_binary, configs["engine"], workdir / "engine.log")
        engines = {"camera": camera, "engine": engine}
        for role in ("camera", "engine"):
            cleanup_engines.append((role, engines[role]))
        camera.start()
        wait_health(f"http://127.0.0.1:{ports['cam_api']}")
        engine.start()
        wait_health(f"http://127.0.0.1:{ports['eng_api']}")
        sampler = RSSSampler(engine.pid)
        sampler.start()
        EVIDENCE.write_json("04_engine_start.json",
                            {"camera_pid": camera.pid, "engine_pid": engine.pid,
                             "camera_config": str(configs["camera"]),
                             "engine_config": str(configs["engine"])},
                            "process ids of the two engine instances")

        # ---- RTSP publishers --------------------------------------------
        log("starting ffmpeg RTSP publishers (ANNOUNCE/RECORD over TCP to camera)")
        media = workdir / "media"
        publishers = start_publishers(media, ports, workdir, args.ffmpeg)
        camera_streams = wait_producers(f"http://127.0.0.1:{ports['cam_api']}")
        EVIDENCE.write_json("10_rtsp_publishers.json",
                            {"publishers": {name: {"cmd": entry["cmd"],
                                                   "pid": entry["proc"].pid,
                                                   "log": entry["log"]}
                                            for name, entry in publishers.items()},
                             "camera_streams": camera_streams},
                            "ffmpeg RTSP publish commands and camera-side producers")
        rss_after_start = process_rss_bytes(engine.pid)

        # ---- per-source checks ------------------------------------------
        api = f"http://127.0.0.1:{ports['eng_api']}"
        for source in SOURCES:
            log(f"checking {source}: WebRTC signalling + MSE/fMP4")
            try:
                outcome = check_source(engine, ports, source, workdir)
            except Exception as exc:  # noqa: BLE001 - evidence over crash
                outcome = {"webrtc": {"ok": False, "reason": f"{type(exc).__name__}: {exc}"},
                           "mse": {"status": "FAIL"}, "checks": [
                               {"check": "check_source_exception", "ok": False,
                                "detail": f"{type(exc).__name__}: {exc}"}]}
            passed = all(c["ok"] for c in outcome["checks"])
            RESULTS.append({
                "source": source,
                "expected_codec": SOURCE_CODECS[source]["rtsp"],
                "webrtc": outcome["webrtc"],
                "mse": outcome["mse"],
                "checks": outcome["checks"],
                "status": "PASS" if passed else "FAIL",
            })

        # ---- network / loopback proof -----------------------------------
        log("collecting socket listing and loopback proof")
        sockets = socket_listing({"camera": camera.pid, "engine": engine.pid})
        EVIDENCE.write_json("40_network_sockets.json", sockets,
                            "netstat endpoints owned by camera/engine processes")
        loopback_endpoints = []
        wildcard_tcp_listeners = []
        wildcard_udp = []
        external_endpoints = []
        tcp_listener_artifacts = []
        configured_ports = {int(port) for port in ports.values()}
        seen_ports = set()
        configured_listener_loopback_ok = True
        groups: list[tuple[str, list]] = []
        for role, info in sockets.items():
            if "tcp_listeners" in info:
                groups.append((role, [("tcp_listener", info["tcp_listeners"]),
                                      ("tcp_connection", info["tcp_connections"]),
                                      ("udp", info["udp_endpoints"])]))
            else:
                groups.append((role, [("ss", info["endpoints"])]))
        # Ports that are genuinely bound to a loopback address for this process.
        loopback_ports: set[int] = set()
        for _, kinds in groups:
            for _, endpoints in kinds:
                for endpoint in endpoints:
                    if not isinstance(endpoint, dict):
                        continue
                    local = endpoint.get("local") or ""
                    if endpoint_is_loopback(local):
                        try:
                            loopback_ports.add(int(local.rsplit(":", 1)[1]))
                        except (IndexError, ValueError):
                            pass
        for role, kinds in groups:
            for kind, endpoints in kinds:
                for endpoint in endpoints:
                    if not isinstance(endpoint, dict):
                        continue
                    local = endpoint.get("local") or ""
                    remote = endpoint.get("remote") or ""
                    try:
                        port = int(local.rsplit(":", 1)[1])
                    except (IndexError, ValueError):
                        port = None
                    is_loopback = endpoint_is_loopback(local)
                    if is_loopback:
                        loopback_endpoints.append(f"{role}: {endpoint['proto']} {local}")
                    elif kind == "tcp_listener":
                        if port in loopback_ports:
                            # Get-NetTCPConnection reports a duplicate row with a
                            # wildcard address for an established outbound socket;
                            # it is not a real wildcard listener.
                            tcp_listener_artifacts.append(
                                f"{role}: TCP {local} (duplicate row for a loopback "
                                f"connection on the same port)")
                        else:
                            wildcard_tcp_listeners.append(f"{role}: TCP {local} "
                                                          f"(listener)")
                    elif kind == "udp":
                        wildcard_udp.append(f"{role}: UDP {local}")
                    # A TCP connection row may report local 0.0.0.0 in a closing
                    # state; only its remote address matters for egress checks.
                    if kind in ("tcp_listener", "udp") and port in configured_ports:
                        seen_ports.add(port)
                        if not is_loopback:
                            configured_listener_loopback_ok = False
                    if remote not in ("-", "*:*", "", "0.0.0.0:0") \
                            and not endpoint_is_loopback(remote):
                        external_endpoints.append(f"{role}: {endpoint['proto']} "
                                                  f"{local} -> {remote}")
        missing = configured_ports - seen_ports
        if missing:
            configured_listener_loopback_ok = False
        wildcard_sockets = wildcard_tcp_listeners + wildcard_udp
        sockets_all_loopback = (not wildcard_sockets) and (not external_endpoints)
        summary["network"] = {
            "sockets": sockets,
            "loopback_endpoints": loopback_endpoints,
            "wildcard_tcp_listeners": wildcard_tcp_listeners,
            "wildcard_udp_endpoints": wildcard_udp,
            "tcp_listener_artifacts": tcp_listener_artifacts,
            "external_endpoints": external_endpoints,
            "configured_ports": sorted(configured_ports),
            "configured_ports_seen": sorted(seen_ports),
            "configured_ports_missing": sorted(missing),
            "configured_listeners_loopback_only": configured_listener_loopback_ok,
            "all_engine_sockets_loopback_only": sockets_all_loopback,
            "finding": (
                "Configured listeners are loopback-only, but pion/ice opens "
                "wildcard UDP sockets (mDNS query sockets; default "
                "MulticastDNSModeQueryOnly) once WebRTC peer connections exist, and "
                "go2rtc does not disable mDNS. No STUN/TURN is configured and no "
                "non-loopback unicast peer was observed, but strict 'all sockets "
                "bound to 127.0.0.1' needs a code change: set "
                "SetICEMulticastDNSMode(ice.MulticastDNSModeDisabled) in "
                "pkg/webrtc.NewServerAPI (proposed for C10)."
                if wildcard_udp else ""
            ),
        }

        # ---- graceful stop ----------------------------------------------
        log("stopping engine instances via POST /api/exit?code=0")
        children_before = {role: process_children(inst.pid)
                           for role, inst in engines.items()}
        exit_results = {}
        for role, inst in engines.items():
            api_base = f"http://127.0.0.1:{ports['cam_api' if role == 'camera' else 'eng_api']}"
            response = http(api_base + "/api/exit?code=0", method="POST")
            exit_code = inst.wait_exit(timeout=15)
            exit_results[role] = {
                "pid": inst.pid,
                "http_status": response["status"],
                "http_error": response["error"],
                "note": "os.Exit(0) runs inside the handler, so the HTTP connection "
                        "is closed without a response (EOF expected); the process "
                        "exit code is the authoritative signal",
                "exit_code": exit_code,
                "log": str(inst.log_path),
            }
        stop_ok = all(v["exit_code"] == 0 for v in exit_results.values())
        # (e) no orphan: the PIDs must be gone and their port listeners closed.
        exited_pids = {role: entry["pid"] for role, entry in exit_results.items()}
        pids_alive = {role: process_is_alive(pid)
                      for role, pid in exited_pids.items()}
        leftover_children = []
        for role, children in children_before.items():
            for child in children:
                child_pid = child.get("ProcessId")
                if child_pid and process_is_alive(int(child_pid)):
                    leftover_children.append({"parent": role, **child})
        EVIDENCE.write_json("50_shutdown.json", {
            "processes": exit_results,
            "children_before_shutdown": children_before,
            "pids_alive_after_shutdown": pids_alive,
            "leftover_children_after_shutdown": leftover_children,
            "no_orphans": (not any(pids_alive.values())) and not leftover_children,
        }, "graceful shutdown via /api/exit; expected exit code 0 and no orphan")
        stop_ok = stop_ok and not any(pids_alive.values()) and not leftover_children

        # ---- signal shutdown (separate instance) -----------------------
        log("starting a fresh engine instance for the signal-shutdown check")
        signal_ports = {
            "cam_api": free_port(), "cam_rtsp": free_port(),
            "eng_api": free_port(), "eng_rtsp": free_port(),
            "eng_webrtc": free_webrtc_port(),
        }
        signal_configs = make_configs(workdir / "signal", signal_ports)
        signal_engine = Engine(engine_binary, signal_configs["engine"],
                               workdir / "engine-signal.log")
        cleanup_engines.append(("signal", signal_engine))
        signal_engine.start()
        wait_health(f"http://127.0.0.1:{signal_ports['eng_api']}")
        signal_children = process_children(signal_engine.pid)
        signal_result = signal_stop(signal_engine.proc)  # type: ignore[arg-type]
        signal_log = signal_engine.log_path.read_text(encoding="utf-8", errors="replace")
        signal_result["log_contains_exit_with_signal"] = "exit with signal" in signal_log
        signal_result["log_tail"] = signal_log.splitlines()[-5:]
        signal_result["children_before_signal"] = signal_children
        signal_result["pid_alive_after_signal"] = process_is_alive(signal_engine.pid)
        signal_engine.close()
        signal_ok = (signal_result.get("sent")
                     and signal_result.get("exit_code") == 0
                     and not signal_result["pid_alive_after_signal"])
        EVIDENCE.write_json("51_signal_shutdown.json", signal_result,
                            "CTRL_BREAK_EVENT (or SIGINT) shutdown of a fresh instance")

        # ---- metrics / summary ------------------------------------------
        rss = sampler.stop()
        sampler = None
        rss["rss_after_start_bytes"] = rss_after_start
        metrics = {
            "wall_clock_seconds": round(time.time() - started_wall, 3),
            "engine_rss": rss,
            "engine_binary_size_bytes": summary["engine_binary"]["size_bytes"],
            "camera_binary_size_bytes": summary["engine_binary"]["size_bytes"],
            "port_map": ports,
        }
        EVIDENCE.write_json("60_metrics.json", metrics, "wall clock and RSS metrics")

        matrix = []
        for result in RESULTS:
            for transport in ("webrtc", "mse"):
                cell = result[transport]
                if transport == "webrtc":
                    status = "PASS" if cell.get("ok") else "FAIL"
                else:
                    status = cell.get("status") or ("PASS" if cell.get("ok") else "FAIL")
                matrix.append({
                    "source": result["source"],
                    "expected_codec": result["expected_codec"],
                    "transport": transport,
                    "status": status,
                    "detail": cell,
                })
        required_ok = all(
            all(c["ok"] for c in result["checks"]) for result in RESULTS)
        no_stun_turn = all(not item["problems"] for item in loopback.values())
        summary.update({
            "finished_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "matrix": matrix,
            "results": RESULTS,
            "checks": {
                "config_loopback_only": config_ok,
                "no_stun_turn_or_external_sources": no_stun_turn,
                "webrtc_and_mse_required_checks": required_ok,
                "configured_listeners_loopback_only":
                    summary["network"]["configured_listeners_loopback_only"],
                "graceful_stop_exit_zero": stop_ok,
                "signal_stop_exit_zero": bool(signal_ok),
            },
            "findings": {
                "engine_sockets_loopback_only":
                    summary["network"]["all_engine_sockets_loopback_only"],
                "engine_sockets_finding": summary["network"].get("finding", ""),
                "g711_mse": "UNSUPPORTED (AAC-only fMP4 consumer, no transcode path)",
            },
            "evidence_manifest": EVIDENCE.manifest(),
            "metrics": metrics,
            "limitations": [
                "G.711 x MSE/fMP4 is UNSUPPORTED by this unmodified build: the fMP4 "
                "consumer only accepts AAC; go2rtc returns "
                "'streams: codecs not matched'. No transcoding path is enabled.",
                "WebRTC verification is signalling-level only (SDP answer, ICE "
                "candidates, consumer sender codec/RTP packets). Browser-side decode "
                "(WebView2) is C03/C04 scope.",
                "H.265 WebRTC is negotiated because this build registers the H265 "
                "codec (Safari path); actual browser playback was not exercised here.",
                "darwin/arm64 and linux/amd64 were only cross-compiled; they were not "
                "executed (no macOS/Linux hardware in this run).",
                "pion/ice opens wildcard UDP sockets for mDNS once WebRTC peers exist; "
                "strict loopback-only binding needs a code change scheduled for C10 "
                "(see findings.engine_sockets_finding).",
            ],
        })
        all_ok = all(summary["checks"].values())
        summary["overall"] = "PASS_WITH_FINDINGS" if all_ok else "FAIL"
        EVIDENCE.write_json("summary.json", summary, "machine-readable PoC summary")
        EVIDENCE.write_json("99_evidence_manifest.json", EVIDENCE.manifest(),
                            "sha256 of every evidence file")

        print()
        print("== synthetic RTSP -> WebRTC/MSE matrix ==")
        for cell in matrix:
            print(f"  {cell['source']:5s} x {cell['transport']:6s} : "
                  f"{cell['status']:12s} {json.dumps(cell['detail'])[:160]}")
        print()
        for name, ok in summary["checks"].items():
            print(f"  check {name:38s}: {'PASS' if ok else 'FAIL'}")
        print()
        for name, value in summary["findings"].items():
            print(f"  finding {name:36s}: {value!r}")
        print(f"  overall: {summary['overall']}   "
              f"(evidence: {EVIDENCE.root})")
        return 0 if all_ok else 1
    finally:
        # Always tear down every process this script started, including when a
        # check failed early (e.g. wait_health timeout, or the signal-shutdown
        # instance never becoming healthy): a failed run must not leave any engine
        # process behind.  ``cleanup_engines`` contains camera, engine AND signal.
        if sampler is not None:
            sampler.stop()
        cleanup: dict = {}
        for role, inst in cleanup_engines:
            pid = inst.proc.pid if inst.proc is not None else None
            entry: dict = {"pid": pid, "started": pid is not None}
            if pid is None:
                entry["alive_after_cleanup"] = False
                inst.close()
                cleanup[role] = entry
                continue
            try:
                children = process_children(pid)
                entry["children_before_cleanup"] = children
                inst.stop_terminate()
                entry["exit_code"] = inst.proc.poll() if inst.proc else None
                # Descendants of a wrapper/parent process must not survive either.
                leftover = [child for child in children
                            if child.get("ProcessId")
                            and process_is_alive(int(child["ProcessId"]))]
                entry["children_killed"] = [
                    int(child["ProcessId"]) for child in leftover
                    if terminate_process(int(child["ProcessId"]))]
                entry["leftover_children_after_cleanup"] = [
                    int(child["ProcessId"]) for child in leftover
                    if process_is_alive(int(child["ProcessId"]))]
                entry["alive_after_cleanup"] = process_is_alive(pid)
            except Exception as exc:  # noqa: BLE001 - cleanup must not mask the error
                entry["error"] = f"{type(exc).__name__}: {exc}"
            finally:
                inst.close()
            cleanup[role] = entry
        try:
            stop_publishers(publishers)
        except Exception as exc:  # noqa: BLE001
            cleanup.setdefault("publishers", {})["error"] = \
                f"{type(exc).__name__}: {exc}"
        for path_name in ("engine.log", "camera.log", "engine-signal.log"):
            src = workdir / path_name
            if src.is_file():
                try:
                    (EVIDENCE.root / f"90_{path_name}").write_bytes(src.read_bytes())
                except Exception:  # noqa: BLE001
                    pass
        if EVIDENCE is not None:
            # Strict: every *started* entry must be verified dead; never-started
            # entries are not alive by definition.  Children must be gone too.
            started_entries = [entry for entry in cleanup.values()
                               if isinstance(entry, dict) and "started" in entry]
            all_terminated = (
                bool(started_entries)
                and all(entry.get("alive_after_cleanup") is False
                        for entry in started_entries)
                and all(not entry.get("leftover_children_after_cleanup")
                        for entry in started_entries)
            )
            cleanup["all_terminated"] = all_terminated
            cleanup["tracked_engines"] = [role for role, _ in cleanup_engines]
            try:
                EVIDENCE.write_json("92_cleanup.json", cleanup,
                                    "process cleanup (always runs; proves no engine "
                                    "survives, including failed runs)")
                # Refresh the manifest *after* cleanup so it also covers
                # 92_cleanup.json and the copied 90_*.log files.
                EVIDENCE.write_manifest()
            except Exception as exc:  # noqa: BLE001
                print(f"[poc] WARN: could not write cleanup evidence: {exc}",
                      file=sys.stderr)
            log("cleanup: " + ", ".join(
                f"{role} pid={cleanup[role].get('pid')} "
                f"started={cleanup[role].get('started')} "
                f"alive_after_cleanup={cleanup[role].get('alive_after_cleanup')}"
                for role, _ in cleanup_engines))
            log(f"cleanup: all_terminated={all_terminated} "
                f"tracked={cleanup['tracked_engines']}")


if __name__ == "__main__":
    sys.exit(main())
